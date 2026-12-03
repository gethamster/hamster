#!/usr/bin/env python3
"""Plan and assemble existing complete Mac catalogs from owning build receipts.

This recipe does not build, download, sign, publish, install, or qualify runtimes.
It preserves the supplied complete topology and reports missing track pins rather
than reducing the product to the components whose archives happen to be present.
The legacy native postgresql artifact maps to canonical postgres without changing
service names, storage paths, or archive bytes; ambiguous dual names are rejected.

``plan --tracks tracks.json --catalog candidate.json --baseline-catalog current.json``
prints source/version work without writing files. ``assemble`` adds ``--inputs``
and a new ``--output`` directory. Inputs map each catalog artifact to either an
existing ``archive`` path or ``payload``, ``receipt``, ``repository`` paths. New
payloads use the owning native builder's schemaVersion/artifact/platform/
sourceCommit/inputs/files receipt. Source inputs must include the selected
sourceCommit and sourceTree. OpenShell release inputs retain both original asset
paths plus role (cli/gateway), asset name, sha256 and bytes. Their enclosing
receipt must match the selected version/source. OpenShell-Kata receipts also
identify the separate Linux ARM64 node archive. Receipt validation is build
evidence, never runtime qualification.
"""
import argparse
from native_catalog import retire_publishers
import copy
import gzip
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile

TARGET = "local-darwin-arm64"
PLATFORM = {"os": "darwin", "architecture": "arm64"}
MAX_ARCHIVE = 2 * 1024**3
MAX_PAYLOAD = 4 * 1024**3
MAX_METADATA = 8 * 1024**2
TRACKS = {"general-release", "early-release", "developer-preview"}
RECIPES = {
    "agent": "apps/agent/scripts/package.sh",
    "studio": "scripts/native-host-amd64-build.py:commands(studio), native Mac target",
    "system-helper": "scripts/native-host-amd64-build.py:commands(system-helper), native Mac target",
    "zitadel": "apps/studio/deploy/identity/build-native.py",
    "sandbox-access": "packages/sandbox-access/Cargo.toml",
    "sandbox-preview": "packages/sandbox-preview/Cargo.toml",
    "openshell-kata": "oss-openshell-kata/Cargo.toml (Mac controller; Linux ARM64 node separately)",
    "openshell": "qualified OpenShell release archives",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "duplicate JSON field")
        result[key] = value
    return result


def load(path):
    path = Path(path)
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_METADATA,
            "metadata must be a bounded regular file")
    return json.loads(path.read_bytes(), object_pairs_hook=unique,
                      parse_constant=lambda _: (_ for _ in ()).throw(ValueError("nonfinite JSON value")))


def encoded(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode() + b"\n"


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024**2), b""):
            digest.update(block)
    return digest.hexdigest()


def hexadecimal(value, length):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{%d}" % length, value) is not None


def relative(value):
    return (isinstance(value, str) and value and not value.startswith("/")
            and "\\" not in value and all(part not in {"", ".", ".."} for part in value.split("/"))
            and not any(ord(char) < 32 for char in value))


def topology(catalog, baseline):
    for value in (catalog, baseline):
        require(type(value.get("schemaVersion")) is int and value["schemaVersion"] == 1 and value.get("completeSystem") is True,
                "a complete schema-1 native catalog is required")
        profile = value.get("profile", {})
        require(profile.get("schemaVersion") == 1 and isinstance(profile.get("artifacts"), dict)
                and isinstance(profile.get("services"), dict), "native profile mappings required")
        services = profile["services"]
        require(all(isinstance(name, str) and re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,63}", name)
                    for name in profile["artifacts"]), "invalid component archive identifier")
        require(services and len(services) <= 128 and len(profile["artifacts"]) <= 128,
                "invalid complete service set")
        require(isinstance(value.get("order"), list) and len(value["order"]) == len(services)
                and set(value["order"]) == set(services), "complete service order required")
        for service in services.values():
            require(service.get("artifact") in profile["artifacts"] and relative(service.get("executable")),
                    "service must reference a declared artifact and executable")
            require("runtimeExecutable" not in service or relative(service["runtimeExecutable"]),
                    "service runtime executable must be relative")
    require(set(baseline["profile"]["services"]) <= set(catalog["profile"]["services"]),
            "recipe cannot remove existing services")
    require(set(baseline["profile"]["artifacts"]) <= set(catalog["profile"]["artifacts"]),
            "recipe cannot remove existing component archives")


def postgres_names(values):
    require(not {"postgres", "postgresql"} <= set(values), "ambiguous postgres and postgresql entries")
    return {("postgres" if name == "postgresql" else name):value for name,value in values.items()}


def normalized_catalog(catalog):
    result = retire_publishers(catalog)
    profile = result.get("profile", {})
    profile["artifacts"] = postgres_names(profile.get("artifacts", {}))
    for reference in [*profile.get("services", {}).values(), *result.get("initialise", [])]:
        if reference.get("artifact") == "postgresql":
            reference["artifact"] = "postgres"
        if "arguments" in reference:
            reference["arguments"] = [value.replace("{artifact:postgresql}", "{artifact:postgres}")
                                      if isinstance(value, str) else value for value in reference["arguments"]]
    return result


def plan(manifest, track, catalog, baseline):
    require(track in TRACKS and type(manifest.get("schema_version")) is int and manifest["schema_version"] == 1,
            "unsupported track manifest")
    require(set(manifest.get("tracks", {})) == TRACKS, "exactly three release tracks required")
    original_catalog, original_baseline = catalog, baseline
    aliases = {"postgresql":"postgres"} if any("postgresql" in value.get("profile", {}).get("artifacts", {})
                                               for value in (catalog, baseline)) else {}
    catalog, baseline = normalized_catalog(catalog), normalized_catalog(baseline)
    topology(catalog, baseline)
    release = manifest["tracks"][track]
    components = release.get("components", {})
    require(not {"postgres", "postgresql"} <= set(components), "ambiguous postgres component pins")
    missing = sorted(set(catalog["profile"]["artifacts"]) - set(components))
    require(not missing, "selected track omits catalog components: " + ", ".join(missing))
    rows = {}
    for name in sorted(catalog["profile"]["artifacts"]):
        pin = components[name]
        require(hexadecimal(pin.get("source_commit"), 40) and isinstance(pin.get("version"), str)
                and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", pin["version"]),
                "exact component source and version required: " + name)
        old = baseline["profile"]["artifacts"].get(name, {})
        target_pin = pin.get("artifacts", {}).get(TARGET)
        reusable = old.get("sourceCommit") == pin["source_commit"] and (target_pin is None or (
            old.get("sha256") == target_pin.get("sha256") and old.get("bytes") == target_pin.get("bytes")))
        rows[name] = {"version": pin["version"], "source_commit": pin["source_commit"],
                      "artifact_id": "postgresql" if name == "postgres" and "postgresql" in original_catalog["profile"]["artifacts"] else name,
                      "action": "reuse" if reusable else "assemble-owning-build",
                      "owner_recipe": RECIPES.get(name, "retain existing owning component recipe")}
    return {"schema_version": 1, "track": track, "target": TARGET,
            "release_id": release["release_id"], "entry_digest": hashlib.sha256(encoded(release).rstrip(b"\n")).hexdigest(),
            "recipe_sha256":sha(Path(__file__)),
            "baseline_digest": hashlib.sha256(encoded(original_baseline)).hexdigest(),
            "catalog_digest": hashlib.sha256(encoded(original_catalog)).hexdigest(), "components": rows,
            "artifact_aliases": aliases,
            "runtime_qualified": False}


def files(root):
    require(root.is_absolute() and root.is_dir() and not root.is_symlink(), "payload must be a real absolute directory")
    result, total = {}, 0
    for path in sorted(root.rglob("*")):
        metadata = path.lstat()
        require(stat.S_ISREG(metadata.st_mode) or stat.S_ISDIR(metadata.st_mode), "payload contains a link or special file")
        require(not metadata.st_mode & 0o7000, "payload contains privileged permissions")
        if not stat.S_ISREG(metadata.st_mode):
            continue
        require(path.name not in {".env", "auth.json", "credentials.json", "id_rsa"}
                and not path.name.endswith((".db", ".sqlite", ".sqlite3", ".env")),
                "private runtime state cannot enter a component archive")
        with path.open("rb") as stream:
            header = stream.read(1024)
        require(not any(marker in header for marker in (b"BEGIN PRIVATE KEY", b"BEGIN RSA PRIVATE KEY", b"BEGIN EC PRIVATE KEY")),
                "private signing keys cannot enter a component archive")
        total += metadata.st_size
        require(len(result) < 100000 and total <= MAX_PAYLOAD, "payload exceeds extraction limits")
        result[path.relative_to(root).as_posix()] = {"sha256": sha(path), "bytes": metadata.st_size,
                                                    "mode": stat.S_IMODE(metadata.st_mode)}
    require(result, "payload is empty")
    return result


# Mach-O load commands that name a library or a library search path (what `otool -L` and
# `otool -l` show): LC_ID_DYLIB, LC_LOAD_DYLIB, LC_LAZY_LOAD_DYLIB, LC_LOAD_WEAK_DYLIB,
# LC_REEXPORT_DYLIB, LC_LOAD_UPWARD_DYLIB and LC_RPATH.
LINK_COMMANDS = {0xD: "id", 0xC: "load", 0x20: "load", 0x80000018: "load", 0x8000001F: "load",
                 0x80000023: "load", 0x8000001C: "rpath"}
SYSTEM_LINKS = ("/usr/lib/", "/System/")


def macho_links(path):
    """(kind, path) for each library link, library id and search path of an ARM64 Mach-O."""
    with path.open("rb") as stream:
        header = stream.read(32)
        require(len(header) == 32, "truncated Mach-O header")
        commands, size = struct.unpack("<II", header[16:24])
        require(size <= 16 * 1024**2, "Mach-O load commands exceed their limit")
        table = stream.read(size)
    require(len(table) == size, "truncated Mach-O load commands")
    links, offset = [], 0
    for _ in range(commands):
        require(offset + 8 <= size, "truncated Mach-O load command")
        command, length = struct.unpack("<II", table[offset:offset + 8])
        require(8 <= length <= size - offset, "invalid Mach-O load command size")
        if command in LINK_COMMANDS:
            require(length >= 12, "invalid Mach-O link command")
            start = struct.unpack("<I", table[offset + 8:offset + 12])[0]
            require(12 <= start < length, "invalid Mach-O link name")
            name = table[offset + start:offset + length].split(b"\0", 1)[0].decode("utf-8", "replace")
            links.append((LINK_COMMANDS[command], name))
        offset += length
    return links


def foreign_links(root, name):
    """Links a Mac binary would resolve outside macOS and its own folder: a build folder,
    Homebrew or another machine's path. Relative (@rpath, @loader_path,
    @executable_path) and macOS system links stay."""
    return [link for link in macho_links(root / name)
            if not link[1].startswith("@") and not link[1].startswith(SYSTEM_LINKS)]


# A user's home folder in shipped text names the person whose Mac built it.
HOME_FOLDER = re.compile(rb"/(?:Users|home)/[A-Za-z0-9._-]+/")


def build_folders(receipt):
    """Folders the owning build ran in, as its receipt's build steps record them."""
    return sorted({step["cwd"] for item in receipt.get("inputs", []) if isinstance(item, dict)
                   for step in item.get("buildSteps", []) or [] if isinstance(step, dict)
                   and isinstance(step.get("cwd"), str) and step["cwd"].startswith("/")})


def text_paths(root, inventory, folders=()):
    """Refuse shipped text that names a folder the build ran in or a user's home folder.

    pkg-config files and makefiles record their build prefix by absolute path, which
    carries the builder's user name and means nothing on another Mac. Binary files
    (Mach-O, or any file with a NUL byte in its first 8 KiB) are not text here."""
    needles = set()
    for folder in folders:
        folder = folder.rstrip("/")
        if len(folder) > 1:
            needles.add(folder.encode())
            if folder.startswith("/private/"):
                needles.add(folder[len("/private"):].encode())
            elif folder.startswith(("/tmp/", "/var/")):
                needles.add(("/private" + folder).encode())
    for name in inventory:
        path = root / name
        with path.open("rb") as stream:
            head = stream.read(8192)
        if head[:4] == b"\xcf\xfa\xed\xfe" or b"\0" in head:
            continue
        data = path.read_bytes()
        require(not any(needle in data for needle in needles) and not HOME_FOLDER.search(data),
                f"payload text file {name} names a build or home folder")


def host_binaries(root, inventory):
    for name in inventory:
        with (root / name).open("rb") as stream:
            header = stream.read(20)
        if header[:4] == b"\xcf\xfa\xed\xfe":
            require(len(header) >= 8 and struct.unpack("<I", header[4:8])[0] == 0x100000C,
                    "payload contains a non-ARM64 Mach-O")
            foreign = foreign_links(root, name)
            require(not foreign, f"payload binary {name} links outside macOS and its own folder: "
                                 + ", ".join(sorted({path for _, path in foreign})[:3]))
        elif header[:4] in {b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca", b"\x7fELF"} or header[:2] == b"MZ":
            raise ValueError("payload contains a foreign or universal executable; node archives must remain separately identified")


def check_file(path, digest, size):
    require(path.is_absolute() and path.is_file() and not path.is_symlink(), "input must be an absolute regular file")
    require(type(size) is int and 0 < size <= MAX_ARCHIVE and path.stat().st_size == size
            and hexadecimal(digest, 64) and sha(path) == digest, "input checksum or size differs")


def source_identity(repository, commit, tree):
    require(repository.is_absolute() and repository.is_dir() and hexadecimal(tree, 40), "owning source tree required")
    actual = subprocess.check_output(["git", "rev-parse", commit + "^{tree}"], cwd=repository, text=True).strip()
    require(actual == tree, "owning source tree differs from build receipt")


def openshell_roles(version):
    """Archives an OpenShell release ships for this Mac, by role, and their executables.

    From 0.1.11-system.1 the gateway starts the Docker compute driver as a separate
    program found next to it, so the release carries that driver too."""
    roles = {"cli": "openshell", "gateway": "openshell-gateway"}
    if not str(version).startswith("0.1.6-system."):
        roles["driver-docker"] = "openshell-driver-docker"
    return roles


def owning_payload(name, row, root, receipt, repository, catalog):
    require(receipt.get("schemaVersion") == 1 and receipt.get("artifact") == row.get("artifact_id", name)
            and receipt.get("sourceCommit") == row["source_commit"] and receipt.get("platform") == PLATFORM,
            "owning build receipt identity differs")
    require(receipt.get("version", row["version"]) == row["version"], "owning build version differs")
    inventory = files(root)
    require(receipt.get("files") == inventory, "owning build payload differs from its recorded inventory")
    if name == "openshell":
        require(receipt.get("version") == row["version"], "owning OpenShell release version differs")
        inputs = receipt.get("inputs", [])
        require(isinstance(inputs, list) and all(isinstance(item, dict) for item in inputs),
                "owning OpenShell CLI and gateway provenance required")
        roles = openshell_roles(row["version"])
        acquisitions = [item for item in inputs if item.get("role") in roles]
        owners = [item for item in inputs if hexadecimal(item.get("buildId"), 64)]
        require(len(acquisitions) == len(roles) and {item["role"] for item in acquisitions} == set(roles)
                and len(owners) <= 1 and len(inputs) == len(roles) + len(owners),
                "owning OpenShell CLI and gateway provenance required")
        for owner in owners:
            require(owner.get("sourceCommit") == row["source_commit"], "owning OpenShell source differs")
            source_identity(repository, row["source_commit"], owner.get("sourceTree"))
        require(all(relative(item.get("asset")) for item in acquisitions)
                and len({item["asset"] for item in acquisitions}) == len(roles), "distinct owning OpenShell assets required")
        for acquisition in acquisitions:
            executable = roles[acquisition["role"]]
            source = Path(acquisition.get("path", ""))
            check_file(source, acquisition.get("sha256"), acquisition.get("bytes"))
            with tarfile.open(source) as bundle:
                members = bundle.getmembers()
                require(all(relative(member.name.rstrip("/")) and (member.isdir() or member.isfile())
                            for member in members), "unsafe owning OpenShell archive")
                matches = [member for member in members if member.isfile() and PurePosixPath(member.name).name == executable]
                require(len(matches) == 1 and matches[0].size <= MAX_ARCHIVE, "owning OpenShell executable missing or ambiguous")
                expected = hashlib.sha256()
                with bundle.extractfile(matches[0]) as stream:
                    for block in iter(lambda: stream.read(1024**2), b""):
                        expected.update(block)
                require(sha(root / "bin" / executable) == expected.hexdigest(), "normalized OpenShell differs from owning archive")
    else:
        sources = [item for item in receipt.get("inputs", []) if item.get("sourceCommit") == row["source_commit"]
                   and hexadecimal(item.get("sourceTree"), 40)]
        require(sources, "owning build receipt must bind its source tree")
        for source in sources:
            source_identity(repository, row["source_commit"], source["sourceTree"])
    host_binaries(root, inventory)
    text_paths(root, inventory, build_folders(receipt))
    application = None
    if name == "agent":
        package_path = catalog.get("applications", {}).get("agentPath")
        require(relative(package_path), "catalog must identify the owning Agent package")
        package = root / package_path
        manifest = load(package / "manifest.json")
        require(manifest["source"]["gitCommit"] == row["source_commit"] and manifest["source"]["dirty"] is False,
                "Agent package source differs")
        require(manifest["platform"] == {"os":"Darwin", "architecture":"arm64", "rustTarget":"aarch64-apple-darwin"},
                "Agent package platform differs")
        backend = catalog["profile"]["services"]["agent"].get("environment", {}).get("SYSTEM_AGENT_SANDBOX_BACKEND", "process")
        require(manifest["build"]["execution"]["sandboxBackend"] == backend, "Agent execution backend differs from catalog")
        expected = catalog["applications"]["manifest"]["applications"]["agent"]["local"].get("execution")
        require(isinstance(expected, dict) and manifest["build"]["execution"] == expected,
                "Agent execution identity differs from the selected local profile")
        verifier = repository / "apps/agent/scripts/native_package.py"
        require(verifier.is_file(), "owning Agent verifier missing")
        recorded = subprocess.check_output(["git", "show", row["source_commit"] + ":apps/agent/scripts/native_package.py"], cwd=repository)
        require(verifier.read_bytes() == recorded, "owning Agent verifier differs from selected source")
        subprocess.run(["python3", str(verifier), "verify", "--package", str(package)], check=True)
        application = {**manifest["artifacts"], "execution":manifest["build"]["execution"],
                       "sourceRevision":manifest["application"]["revision"],
                       "sourceCommit":row["source_commit"], "adamSdk":manifest["adamSdk"]}
    if name == "studio":
        service = catalog["profile"]["services"]["studio"]
        executable = service.get("runtimeExecutable", service["executable"])
        require(relative(executable) and executable in inventory, "Studio runtime executable is missing")
        with (root / executable).open("rb") as stream:
            require(stream.read(4) == b"\xcf\xfa\xed\xfe", "Studio runtime must be the owning Mach-O binary")
        application = {"binarySha256":inventory[executable]["sha256"], "sourceCommit":row["source_commit"]}
    if name == "zitadel":
        identity = load(root / "identity-build.json")
        require(identity.get("upstreamCommit") == row["source_commit"] and identity.get("loopbackOnly") is True
                and identity.get("platform") == PLATFORM and identity.get("binarySha256") == sha(root / "bin/zitadel"),
                "owning identity build receipt differs")
    if name == "openshell-kata":
        node = receipt.get("node")
        require(isinstance(node, dict) and node.get("platform") == {"os":"linux", "architecture":"arm64"}
                and hexadecimal(node.get("source_commit"), 40), "separate Linux ARM64 node identity required")
        require(relative(node.get("archive")), "node archive must be a separate payload file")
        check_file(root / node["archive"], node.get("sha256"), node.get("bytes"))
    return inventory, application


def archive(root, inventory, output):
    with output.open("xb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as zipped:
        with tarfile.open(fileobj=zipped, mode="w") as bundle:
            for name, item in inventory.items():
                header = tarfile.TarInfo(name)
                header.size, header.mtime = item["bytes"], 0
                header.mode = 0o755 if item["mode"] & 0o111 else 0o644
                with (root / name).open("rb") as stream:
                    bundle.addfile(header, stream)
    with tarfile.open(output) as bundle:
        members = bundle.getmembers()
        require(len(members) == len(inventory) and {member.name for member in members} == set(inventory),
                "assembled archive inventory differs")
        for member in members:
            expected = inventory[member.name]
            require(member.isfile() and member.size == expected["bytes"], "assembled file size differs")
            digest = hashlib.sha256()
            with bundle.extractfile(member) as stream:
                for block in iter(lambda: stream.read(1024**2), b""):
                    digest.update(block)
            require(digest.hexdigest() == expected["sha256"], "payload changed during archive assembly")


def assemble(manifest, track, catalog, baseline, inputs, output):
    planned = plan(manifest, track, catalog, baseline)
    catalog, baseline, inputs = normalized_catalog(catalog), normalized_catalog(baseline), postgres_names(inputs)
    require(set(inputs) == set(planned["components"]), "inputs must cover exactly the complete catalog artifacts")
    require(output.is_absolute() and not output.exists() and not output.is_symlink(), "output must be a new absolute directory")
    result = copy.deepcopy(catalog)
    receipts = {}
    # Qualify every input before writing any requested output.
    for name, row in planned["components"].items():
        item = inputs[name]
        if set(item) == {"archive"}:
            previous = baseline["profile"]["artifacts"].get(name, {})
            require(row["action"] == "reuse", "changed component requires its owning build receipt")
            path = Path(item["archive"])
            check_file(path, previous.get("sha256"), previous.get("bytes"))
            require(previous.get("platform") == PLATFORM, "reused archive platform differs")
            receipts[name] = {"kind":"reused", "path":path, "sha256":previous["sha256"], "bytes":previous["bytes"]}
        else:
            require(set(item) == {"payload", "receipt", "repository"}, "owning payload, receipt and source repository required")
            root, receipt = Path(item["payload"]), load(item["receipt"])
            inventory, application = owning_payload(name, row, root, receipt, Path(item["repository"]), catalog)
            receipts[name] = {"kind":"assembled", "path":root, "inventory":inventory,
                              "owning_receipt_sha256":sha(item["receipt"])}
            if application is not None:
                receipts[name]["application"] = application
            if name == "openshell-kata":
                receipts[name]["controller"] = {"platform":PLATFORM,"source_commit":row["source_commit"]}
                receipts[name]["node"] = receipt["node"]
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".native-local-", dir=output.parent) as temporary:
        staged = Path(temporary) / "release"
        staged.mkdir()
        for name, receipt in receipts.items():
            filename = name + ".tar.gz"
            destination = staged / filename
            if receipt["kind"] == "reused":
                shutil.copyfile(receipt["path"], destination)
                check_file(destination, receipt["sha256"], receipt["bytes"])
            else:
                archive(receipt["path"], receipt["inventory"], destination)
            digest, size = sha(destination), destination.stat().st_size
            require(size <= MAX_ARCHIVE, "assembled archive exceeds release limit")
            expected = manifest["tracks"][track]["components"][name].get("artifacts", {}).get(TARGET)
            require(expected is None or (digest == expected.get("sha256") and size == expected.get("bytes")),
                    "assembled bytes differ from the selected immutable target pin")
            final_name = "system-native-local-darwin-arm64-" + name + "-" + digest[:16] + ".tar.gz"
            destination.rename(staged / final_name)
            row = planned["components"][name]
            result["profile"]["artifacts"][name] = {"archive":final_name, "sha256":digest,
                "bytes":size, "sourceCommit":row["source_commit"], "platform":PLATFORM}
            applications = result.get("applications", {}).get("manifest", {}).get("applications", {})
            if name in ("agent", "studio") and name in applications:
                binding = applications[name].get("local") if name == "agent" else applications[name]
                require(isinstance(binding, dict), "missing local application binding")
                binding.update(receipt.get("application", {}))
                binding["asset"] = final_name
            receipts[name] = {key:value for key,value in receipt.items() if key not in {"path","inventory","application"}}
            receipts[name].update({"sha256":digest,"bytes":size,"version":row["version"],"source_commit":row["source_commit"],"artifact_id":row["artifact_id"]})
        for service in result["profile"]["services"].values():
            interpreter = service.get("interpreter")
            require(interpreter in (None, "python3"), "unsupported native interpreter")
            artifact = result["profile"]["artifacts"][service["artifact"]]
            with tarfile.open(staged / artifact["archive"]) as bundle:
                for key in ("executable", "runtimeExecutable"):
                    if key in service:
                        member = bundle.getmember(service[key])
                        interpreted = key == "executable" and interpreter == "python3"
                        require(member.isfile() and (interpreted or member.mode & 0o111),
                                "service executable missing from assembled archive")
        if isinstance(result.get("applications", {}).get("manifest"), dict):
            result["applications"]["manifest"]["assets"] = {item["archive"]:{"sha256":item["sha256"],"bytes":item["bytes"]}
                for item in result["profile"]["artifacts"].values()}
        (staged / "system-native-local-darwin-arm64.json").write_bytes(encoded(result))
        (staged / "assembly-receipt.json").write_bytes(encoded({**planned, "artifacts":receipts,
            "catalog_sha256":hashlib.sha256(encoded(result)).hexdigest(), "runtime_qualified":False}))
        require(not output.exists() and not output.is_symlink(), "output appeared during assembly; preserve it")
        staged.rename(output)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["plan", "assemble"])
    parser.add_argument("--tracks", required=True, type=Path)
    parser.add_argument("--track", choices=sorted(TRACKS), default="general-release")
    parser.add_argument("--catalog", required=True, type=Path)
    parser.add_argument("--baseline-catalog", required=True, type=Path)
    parser.add_argument("--inputs", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    manifest, catalog, baseline = load(args.tracks), load(args.catalog), load(args.baseline_catalog)
    if args.action == "plan":
        print(encoded(plan(manifest,args.track,catalog,baseline)).decode(),end="")
    else:
        require(args.inputs is not None and args.output is not None, "assemble requires inputs and output")
        result = assemble(manifest,args.track,catalog,baseline,load(args.inputs),args.output)
        print(json.dumps({"status":"assembled","catalog":str(args.output / "system-native-local-darwin-arm64.json"),
                          "components":len(result["profile"]["artifacts"]),"runtime_qualified":False}))


if __name__ == "__main__":
    main()
