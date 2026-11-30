#!/usr/bin/env python3
"""Assemble the sandbox agent the lifecycle owner delivers into thread and team sandboxes.

Images carry only the operating system, toolchains and dependency caches. The owner
places this bundle in each sandbox at start (`apps/agent/src/sandbox_owner/agent_bundle.rs`),
so a sandbox always runs the agent of the installed release. The archive's
SHA256SUMS lists every file; its own SHA-256 is the bundle digest the sandbox
verifies before it runs anything from the bundle.

Layout (paths inside the archive, rooted at the delivered directory):
  bin/system-agent           the agent executable (Linux, the sandbox architecture)
  bin/system-minion-entry    apps/agent/sandbox/entry.sh
  bin/oss-verdict            the oss-verdict executable, when the build was given one
  licenses/oss-verdict/LICENSE   its license, beside it
  delivery/{compile,discovery}   Delivery definitions (thread sandboxes)
  discovery/{compile,discovery}  Discovery definitions (team workspace)
  app/                       the example application a thread starts with
  model.env                  the model profile the definitions were compiled with
  contract                   the image contract the bundle needs (sandbox/contract)
  SHA256SUMS
"""
import argparse
import gzip
import hashlib
import io
import json
import pathlib
import re
import tarfile

# The sandbox contract the bundle needs is apps/agent/sandbox/contract; the contract an
# image offers is sandboxes/environments/contract, installed in the image as
# /usr/local/share/system-sandbox/contract. Release tooling compares the two files.
# Contract 1: Linux with glibc 2.36 or later, /bin/sh with coreutils, tar and gzip,
# uid 1000 owning the /sandbox volume, the toolchain and seed layout under /usr/local,
# and /usr/local/bin/system-agent running the delivered agent as its child.
ARCHIVE = "agent.tar.gz"
RECORD = "agent.json"
MODEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9._/-]{0,127}")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def tree(root, prefix):
    files = {}
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), "Sandbox bundle sources must not contain symlinks")
        if path.is_file():
            files[f"{prefix}/{path.relative_to(root).as_posix()}"] = (path.read_bytes(), 0o444)
    require(files, f"Sandbox bundle source {root} is empty")
    return files


def definitions(root, prefix):
    names = {path.name for path in root.iterdir()}
    require(names == {"compile", "discovery"}, f"Compiled definitions in {root} are incomplete")
    return tree(root, prefix)


def required_contract(agent):
    text = (agent / "sandbox/contract").read_text()
    require(re.fullmatch(r"[1-9][0-9]{0,3}\n", text), "Invalid sandbox contract declaration")
    return int(text)


def verdict_files(directory):
    """`oss-verdict` and its `LICENSE` from a verified oss-verdict build output."""
    binary, license_file = directory / "oss-verdict", directory / "LICENSE"
    for path in (binary, license_file):
        require(path.is_file() and not path.is_symlink(), f"oss-verdict input lacks {path.name}")
    return {"bin/oss-verdict": (binary.read_bytes(), 0o555),
            "licenses/oss-verdict/LICENSE": (license_file.read_bytes(), 0o444)}


def contents(binary, agent, delivery, discovery, model_provider, model_id, verdict=None):
    require(MODEL.fullmatch(model_provider) and MODEL.fullmatch(model_id), "Invalid model profile")
    contract = required_contract(agent)
    files = {
        "bin/system-agent": (binary.read_bytes(), 0o555),
        "bin/system-minion-entry": ((agent / "sandbox/entry.sh").read_bytes(), 0o555),
        "model.env": (f"SYSTEM_AGENT_MODEL_PROVIDER='{model_provider}'\n"
                      f"SYSTEM_AGENT_MODEL_ID='{model_id}'\n".encode(), 0o444),
        "contract": (f"{contract}\n".encode(), 0o444),
    }
    files.update(definitions(delivery, "delivery"))
    files.update(definitions(discovery, "discovery"))
    files.update(tree(agent / "sandbox/app", "app"))
    if verdict is not None:
        files.update(verdict_files(verdict))
    sums = "".join(f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, (data, _) in sorted(files.items()))
    files["SHA256SUMS"] = (sums.encode(), 0o444)
    return files


def archive(files):
    """A reproducible gzip tar: sorted entries, fixed owners, times and modes."""
    directories = sorted({str(parent) for name in files
                          for parent in pathlib.PurePosixPath(name).parents if str(parent) != "."})
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for name in directories:
            entry = tarfile.TarInfo(name)
            entry.type, entry.mode = tarfile.DIRTYPE, 0o755
            tar.addfile(entry)
        for name, (data, mode) in sorted(files.items()):
            entry = tarfile.TarInfo(name)
            entry.size, entry.mode = len(data), mode
            tar.addfile(entry, io.BytesIO(data))
    compressed = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=compressed, mtime=0, compresslevel=6) as stream:
        stream.write(raw.getvalue())
    return compressed.getvalue()


def build(binary, agent, delivery, discovery, model_provider, model_id, output, verdict=None):
    """Write OUTPUT/agent.tar.gz and OUTPUT/agent.json; returns the record."""
    files = contents(binary, agent, delivery, discovery, model_provider, model_id, verdict)
    data = archive(files)
    record = {"schemaVersion": 1, "contract": required_contract(agent),
              "digest": hashlib.sha256(files["SHA256SUMS"][0]).hexdigest(),
              "archive": {"name": ARCHIVE, "sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}}
    output.mkdir(parents=True, exist_ok=True)
    (output / ARCHIVE).write_bytes(data)
    (output / RECORD).write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
    return record


def verify(directory):
    """The record of a bundle directory whose archive matches it."""
    record = json.loads((directory / RECORD).read_text())
    require(set(record) == {"schemaVersion", "contract", "digest", "archive"} and record["schemaVersion"] == 1
            and isinstance(record["contract"], int) and re.fullmatch("[a-f0-9]{64}", record["digest"])
            and set(record["archive"]) == {"name", "sha256", "bytes"} and record["archive"]["name"] == ARCHIVE,
            "Invalid sandbox agent record")
    data = (directory / ARCHIVE).read_bytes()
    require(len(data) == record["archive"]["bytes"] and hashlib.sha256(data).hexdigest() == record["archive"]["sha256"],
            "Sandbox agent archive differs from its record")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        members = {member.name: member for member in tar.getmembers()}
        require(all(member.isfile() or member.isdir() for member in members.values())
                and all(not name.startswith("/") and ".." not in name.split("/") for name in members),
                "Unsafe sandbox agent archive entry")
        sums = tar.extractfile(members["SHA256SUMS"]).read()
        require(hashlib.sha256(sums).hexdigest() == record["digest"], "Sandbox agent digest differs")
        listed = {}
        for line in sums.decode().splitlines():
            digest, name = line.split("  ", 1)
            listed[name] = digest
        files = {name for name, member in members.items() if member.isfile()}
        require(files == set(listed) | {"SHA256SUMS"}, "Sandbox agent files differ from SHA256SUMS")
        for name, digest in listed.items():
            require(hashlib.sha256(tar.extractfile(members[name]).read()).hexdigest() == digest,
                    f"Sandbox agent file {name} differs from SHA256SUMS")
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    make = commands.add_parser("build")
    make.add_argument("--binary", type=pathlib.Path, required=True)
    make.add_argument("--agent", type=pathlib.Path, required=True, help="the apps/agent source root")
    make.add_argument("--delivery", type=pathlib.Path, required=True, help="compiled Delivery .adam")
    make.add_argument("--discovery", type=pathlib.Path, required=True, help="compiled Discovery .adam")
    make.add_argument("--model-provider", required=True)
    make.add_argument("--model-id", required=True)
    make.add_argument("--output", type=pathlib.Path, required=True)
    make.add_argument("--verdict", type=pathlib.Path,
                      help="a verified oss-verdict build output holding oss-verdict and LICENSE")
    check = commands.add_parser("verify")
    check.add_argument("directory", type=pathlib.Path)
    args = parser.parse_args()
    if args.command == "build":
        record = build(args.binary, args.agent, args.delivery, args.discovery,
                       args.model_provider, args.model_id, args.output, args.verdict)
    else:
        record = verify(args.directory)
    print(json.dumps(record, sort_keys=True))


if __name__ == "__main__":
    main()
