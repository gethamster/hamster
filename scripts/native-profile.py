#!/usr/bin/env python3
"""Prepare verified native archives and exec one foreground service; never supervise."""
import argparse
import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import struct
import sys
import tarfile
import tempfile

IDENTIFIER = re.compile(r"[a-z][a-z0-9_-]{0,63}\Z")
ENVIRONMENT = re.compile(r"[A-Z][A-Z0-9_]*\Z")
REPOSITORY = pathlib.Path(__file__).resolve().parents[1]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def relative(value):
    require(isinstance(value, str) and value, "Expected a relative file path")
    path = pathlib.PurePosixPath(value)
    require(not path.is_absolute() and ".." not in path.parts and str(path) == value,
            "Paths must be canonical and relative")
    return path


def architecture(value):
    return {"aarch64": "arm64", "amd64": "x86_64"}.get(value, value)


def exact_keys(value, required, optional=()):
    require(isinstance(value, dict) and set(required) <= set(value)
            and set(value) <= set(required) | set(optional), "Invalid native manifest fields")


def load(path):
    with path.open() as source:
        manifest = json.load(source)
    exact_keys(manifest, ["schemaVersion", "name", "artifacts", "services"])
    require(manifest["schemaVersion"] == 1 and IDENTIFIER.fullmatch(manifest["name"]), "Unsupported native profile")
    require(isinstance(manifest["artifacts"], dict) and manifest["artifacts"], "Native archives are required")
    for name, artifact in manifest["artifacts"].items():
        require(IDENTIFIER.fullmatch(name), "Invalid artifact name")
        exact_keys(artifact, ["archive", "sha256", "bytes", "platform", "sourceCommit"])
        relative(artifact["archive"])
        require(re.fullmatch(r"[a-f0-9]{64}", artifact["sha256"]), "Invalid archive digest")
        require(type(artifact["bytes"]) is int and artifact["bytes"] > 0, "Invalid archive size")
        require(re.fullmatch(r"[a-f0-9]{40}", artifact["sourceCommit"]), "Source commit is required")
        exact_keys(artifact["platform"], ["os", "architecture"])
        require(artifact["platform"]["os"] == platform.system().lower()
                and architecture(artifact["platform"]["architecture"]) == architecture(platform.machine()),
                "Archive platform does not match this host")
    require(isinstance(manifest["services"], dict) and manifest["services"], "Native services are required")
    ports = set()
    for name, service in manifest["services"].items():
        require(IDENTIFIER.fullmatch(name), "Invalid service name")
        exact_keys(service, ["artifact", "role", "executable", "arguments", "ports", "stateDirectories",
                             "environment", "inheritEnvironment"], ["interpreter"])
        require(service["artifact"] in manifest["artifacts"], "Service archive is missing")
        require(service["role"] in ["agent", "delivery", "service"], "Unsupported service role")
        relative(service["executable"])
        require(service.get("interpreter") in [None, "python3"], "Unsupported interpreter")
        require(isinstance(service["arguments"], list)
                and all(isinstance(argument, str) and "\0" not in argument for argument in service["arguments"]), "Invalid arguments")
        require(isinstance(service["ports"], dict), "Invalid service ports")
        for key, port in service["ports"].items():
            require(IDENTIFIER.fullmatch(key) and type(port) is int and 1024 <= port <= 65535,
                    "Invalid loopback port")
            require(port not in ports, "Services must not share listening ports")
            ports.add(port)
        require(isinstance(service["stateDirectories"], list), "Invalid state directories")
        for directory in service["stateDirectories"]:
            relative(directory)
        require(isinstance(service["environment"], dict) and isinstance(service["inheritEnvironment"], list),
                "Invalid environment inputs")
        for key in list(service["environment"]) + service["inheritEnvironment"]:
            require(isinstance(key, str) and ENVIRONMENT.fullmatch(key)
                    and not key.startswith("DOCKER_") and key != "ADAM_SANDBOX_NETWORK_BEST_EFFORT",
                    "Docker and best-effort sandbox variables are not native inputs")
        require(all(isinstance(value, str) and "\0" not in value for value in service["environment"].values()),
                "Environment values must be strings")
        if service["role"] == "agent":
            require(service["environment"].get("ADAM_SANDBOX", "process") == "process", "Native agents require the process backend")
    return manifest


def state_path(value, create):
    path = value.absolute()
    for parent in [path, *path.parents]:
        require(not parent.is_symlink(), "Private state must not traverse symlinks")
    resolved = path.resolve()
    require(resolved != REPOSITORY and REPOSITORY not in resolved.parents, "Private state must stay outside the checkout")
    if create:
        resolved.mkdir(parents=True, exist_ok=True, mode=0o700)
        resolved.chmod(0o700)
    require(resolved.is_dir(), "Prepare this private state directory first")
    return resolved


def target_path(root, name):
    path = root.joinpath(*relative(name).parts)
    for parent in [path, *path.parents]:
        if parent == root:
            break
        require(not parent.is_symlink(), "Native files must not traverse symlinks")
    return path


def inventory(root):
    files = {}
    for path in root.rglob("*"):
        require(not path.is_symlink(), "Native artifacts must not contain symlinks")
        if path.is_file() and path not in [root / "receipt.json", root / ".source.tar.gz"]:
            files[str(path.relative_to(root))] = digest(path)
    return files


def verify_prepared(root, artifact):
    require(root.is_dir() and not root.is_symlink(), "Prepare this native archive first")
    receipt_path = target_path(root, "receipt.json")
    receipt = json.loads(receipt_path.read_text())
    source = target_path(root, ".source.tar.gz")
    require(source.stat().st_size == artifact["bytes"] and digest(source) == artifact["sha256"],
            "Prepared source archive changed")
    expected = {}
    with tarfile.open(source, "r:gz") as archive:
        for entry in archive:
            if entry.isfile():
                result = hashlib.sha256()
                with archive.extractfile(entry) as reader:
                    header = reader.read(64)
                    verify_binary(header, artifact["platform"])
                    result.update(header)
                    for block in iter(lambda: reader.read(1024 * 1024), b""):
                        result.update(block)
                expected[entry.name] = result.hexdigest()
    require(receipt.get("artifact") == artifact and receipt.get("files") == expected
            and expected == inventory(root),
            "Prepared archive identity or file contents changed")


def verify_binary(header, expected):
    binary = None
    if header.startswith(b"\x7fELF"):
        require(len(header) >= 20 and header[5] in [1, 2], "Invalid ELF header")
        machine = struct.unpack(("<" if header[5] == 1 else ">") + "H", header[18:20])[0]
        binary = ("linux", {62: "x86_64", 183: "arm64"}.get(machine))
    elif header[:4] in [b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf"]:
        require(len(header) >= 8, "Invalid Mach-O header")
        machine = struct.unpack(("<" if header[:4] == b"\xcf\xfa\xed\xfe" else ">") + "I", header[4:8])[0]
        binary = ("darwin", {0x01000007: "x86_64", 0x0100000c: "arm64"}.get(machine))
    elif header[:4] in [b"\xca\xfe\xba\xbe", b"\xca\xfe\xba\xbf"]:
        raise ValueError("Universal binaries require a qualified architecture-specific package")
    if binary:
        require(binary == (expected["os"], architecture(expected["architecture"])),
                "Archive binary does not match its declared platform")


def prepare_archive(source, artifact, state):
    require(source.is_file() and source.stat().st_size == artifact["bytes"]
            and digest(source) == artifact["sha256"], "Native archive length or SHA-256 differs")
    destination = target_path(state, "artifacts/" + artifact["sha256"])
    if destination.exists():
        verify_prepared(destination, artifact)
        return destination
    # Validate every entry before writing any extracted files. Links/devices are not executable inputs.
    with tarfile.open(source, "r:gz") as archive:
        entries = []
        names = set()
        for entry in archive:
            if entry.type == tarfile.XGLTYPE:
                continue
            name = entry.name.rstrip("/")
            relative(name)
            require(entry.isdir() or entry.isfile(), "Native archives permit only directories and regular files")
            require(name not in names and name.split("/")[0] not in ["receipt.json", ".source.tar.gz"], "Duplicate or reserved archive path")
            names.add(name)
            if entry.isfile():
                with archive.extractfile(entry) as reader:
                    verify_binary(reader.read(64), artifact["platform"])
            entries.append(entry)
        require(any(entry.isfile() for entry in entries), "Native archive is empty")
        with tempfile.TemporaryDirectory(prefix="native-stage-", dir=state) as temporary:
            stage = pathlib.Path(temporary)
            for entry in entries:
                path = target_path(stage, entry.name.rstrip("/"))
                if entry.isdir():
                    path.mkdir(parents=True, exist_ok=True, mode=0o700)
                else:
                    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                    with archive.extractfile(entry) as reader, path.open("xb") as writer:
                        shutil.copyfileobj(reader, writer)
                    path.chmod(0o700 if entry.mode & 0o111 else 0o600)
            shutil.copyfile(source, stage / ".source.tar.gz")
            (stage / ".source.tar.gz").chmod(0o600)
            receipt = {"artifact": artifact, "files": inventory(stage)}
            (stage / "receipt.json").write_text(json.dumps(receipt, indent=2))
            (stage / "receipt.json").chmod(0o600)
            destination.parent.mkdir(exist_ok=True, mode=0o700)
            require(not destination.parent.is_symlink(), "Artifact state must not traverse symlinks")
            stage.rename(destination)
    return destination


def prepare(manifest, manifest_path, state):
    prepared = {}
    for name, artifact in manifest["artifacts"].items():
        archive = target_path(manifest_path.parent.resolve(), artifact["archive"])
        prepared[name] = str(prepare_archive(archive, artifact, state))
    return {"profile": manifest["name"], "prepared": prepared, "completeSystem": False}


def expand(value, artifact, state, ports):
    values = {"artifact": str(artifact), "state": str(state)}
    values.update({"port:" + key: str(port) for key, port in ports.items()})
    def replacement(match):
        require(match[1] in values, "Unknown native launch substitution")
        return values[match[1]]
    return re.sub(r"\{([^{}]+)\}", replacement, value)


def launch(manifest, name, state):
    require(name in manifest["services"], "Native service is not declared")
    service = manifest["services"][name]
    artifact = manifest["artifacts"][service["artifact"]]
    root = target_path(state, "artifacts/" + artifact["sha256"])
    verify_prepared(root, artifact)
    executable = target_path(root, service["executable"])
    require(executable.is_file(), "Native service executable is missing")
    for directory in service["stateDirectories"]:
        target = target_path(state, directory)
        target.mkdir(parents=True, exist_ok=True, mode=0o700)
        target.chmod(0o700)
    # No ambient provider credentials, Docker context or mutable SDK sandbox selection.
    home = target_path(state, "home/" + name)
    home.mkdir(parents=True, exist_ok=True, mode=0o700)
    home.chmod(0o700)
    env = {"HOME": str(home)}
    env.update({key: os.environ[key] for key in ["PATH", "TMPDIR"] + service["inheritEnvironment"] if key in os.environ})
    env.update({key: expand(value, root, state, service["ports"]) for key, value in service["environment"].items()})
    if service["role"] == "agent":
        env["ADAM_SANDBOX"] = "process"
    arguments = [str(executable)] + [expand(value, root, state, service["ports"]) for value in service["arguments"]]
    if service.get("interpreter"):
        interpreter = shutil.which(service["interpreter"], path=env.get("PATH"))
        require(interpreter is not None, "Native interpreter is unavailable")
        arguments.insert(0, interpreter)
    os.chdir(state)
    os.execve(arguments[0], arguments, env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "run"])
    parser.add_argument("manifest", type=pathlib.Path)
    parser.add_argument("service", nargs="?")
    parser.add_argument("--state-dir", required=True, type=pathlib.Path)
    args = parser.parse_args()
    try:
        manifest = load(args.manifest)
        state = state_path(args.state_dir, create=args.action == "prepare")
        if args.action == "prepare":
            require(args.service is None, "Prepare selects archives, not a service")
            print(json.dumps(prepare(manifest, args.manifest, state), indent=2))
        else:
            require(args.service is not None, "Select one foreground native service")
            launch(manifest, args.service, state)
    except (ValueError, OSError, KeyError, TypeError, tarfile.TarError) as error:
        # Do not print manifest values, inherited credentials or raw external error bodies.
        message = str(error) if isinstance(error, ValueError) else "Native profile preparation or launch failed"
        print(message, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
