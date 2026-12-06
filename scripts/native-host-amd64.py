#!/usr/bin/env python3
"""Produce native AMD64 catalogs from pinned source builds and verified payloads.

Runs on the Studio builder, never on a tenant. The existing native catalog owns
service commands. This producer only replaces measured component archives and
architecture-specific paths. It never downloads an unverified distribution.
"""
import argparse
import base64
from native_catalog import retire_publishers
import native_signals
import copy
import gzip
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile

PLATFORM = {"os": "linux", "architecture": "x86_64"}
TARGET = "x86_64-unknown-linux-gnu"
CATALOG = "system-native-local-linux-x86_64.json"
COMMIT = re.compile(r"[0-9a-f]{40}")
NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")
SYSTEM_COMPONENTS = {"agent", "studio", "system-helper"}
SOURCE_REPOSITORIES = {
    "agent": "system", "studio": "system", "system-helper": "system",
    "signals": "signals", "releases": "releases",
    "walgit": "walgit", "clickstack": "hyperdx",
    "native-tools": "lsof",
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def load(path):
    return json.loads(Path(path).read_text())


def put(path, value):
    with Path(path).open("x") as stream:
        json.dump(value, stream, indent=2, sort_keys=True)
        stream.write("\n")



def agent_execution(value):
    require(isinstance(value, dict) and set(value) == {'profile', 'sandboxBackend', 'modelProvider', 'modelId', 'contextWindowTokens'},
            'Exact native Agent execution configuration required')
    require(value['profile'] == 'local' and value['sandboxBackend'] == 'process',
            'Linux native Agent requires the local process profile')
    require(value['modelProvider'] in {'openai', 'chatgpt', 'anthropic', 'tuara', 'vertex'}
            and isinstance(value['modelId'], str) and 0 < len(value['modelId']) <= 512
            and all(ord(char) > 32 for char in value['modelId'])
            and type(value['contextWindowTokens']) is int and 4096 <= value['contextWindowTokens'] <= 2000000,
            'Invalid native Agent model configuration')
    return copy.deepcopy(value)


def build_plan(catalog, system_commit, overrides=None):
    require(catalog.get("completeSystem") is True, "Reference must be a complete native catalog")
    require(COMMIT.fullmatch(system_commit), "System source commit must be exact")
    components = {}
    overrides = overrides or {}
    artifacts = retire_publishers(catalog)["profile"]["artifacts"]
    require(set(overrides).issubset(artifacts), "Unknown owning source override")
    for name, artifact in artifacts.items():
        require(NAME.fullmatch(name), "Invalid native artifact name")
        revision = artifact["sourceCommit"]
        if name in SYSTEM_COMPONENTS:
            revision = system_commit
        revision = overrides.get(name, revision)
        require(COMMIT.fullmatch(revision), "Artifact source commit must be exact: " + name)
        components[name] = {"sourceCommit": revision, "repository": SOURCE_REPOSITORIES.get(name),
                            "acquisition": "source" if name in SOURCE_REPOSITORIES else "verified-upstream-payload"}
        if name == "agent":
            execution = catalog.get("applications", {}).get("manifest", {}).get("applications", {}).get("agent", {}).get("local", {}).get("execution")
            if execution is not None:
                components[name]["execution"] = agent_execution(execution)
    return {"schemaVersion": 1, "platform": PLATFORM, "systemCommit": system_commit,
            "components": components}


def files(root):
    require(root.is_dir() and not root.is_symlink(), "Payload root must be a real directory")
    result = []
    for path in sorted(root.rglob("*")):
        mode = path.lstat().st_mode
        require(stat.S_ISDIR(mode) or stat.S_ISREG(mode), "Payload contains a link or special file: " + str(path))
        require(not mode & 0o7000, "Payload contains privileged mode bits")
        if path.is_file():
            result.append(path)
    require(result, "Empty component payload")
    return result


def platform_files(root):
    """Check every executable/object header, not merely the advertised command."""
    binaries = []
    for path in files(root):
        with path.open("rb") as stream:
            header = stream.read(20)
        if header[:4] == b"\x7fELF":
            require(len(header) == 20 and header[4:6] == b"\x02\x01"
                    and struct.unpack("<H", header[18:20])[0] == 62,
                    "Payload is not Linux AMD64: " + str(path))
            binaries.append(path.relative_to(root).as_posix())
        require(header[:4] not in (b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca")
                and header[:2] != b"MZ", "Foreign executable in native payload: " + str(path))
    return binaries


def inventory(root):
    return {p.relative_to(root).as_posix(): {"sha256": sha(p), "bytes": p.stat().st_size,
            "mode": stat.S_IMODE(p.stat().st_mode)} for p in files(root)}


def record_payload(plan, name, root, receipt_path, inputs):
    require(NAME.fullmatch(name) and name in plan["components"], "Unknown component")
    require(inputs and all(isinstance(row, dict) and re.fullmatch(r"[0-9a-f]{64}", row.get("sha256", ""))
                           and row.get("bytes", 0) > 0 for row in inputs), "Verified acquisition receipts required")
    for row in inputs:
        path = Path(row.get("path", ""))
        require(path.is_absolute() and path.is_file() and not path.is_symlink(), "Acquisition input must be an actual regular file")
        require(path.stat().st_size == row["bytes"] and sha(path) == row["sha256"], "Acquisition input integrity differs")
    if plan["components"][name].get("acquisition") == "source":
        require(any(row.get("sourceCommit") == plan["components"][name]["sourceCommit"]
                    and COMMIT.fullmatch(row.get("sourceTree", "")) for row in inputs),
                "Source acquisition must bind the selected owning commit and tree")
    binaries = platform_files(root)
    require(binaries or name=="clickstack", "Component contains no measured AMD64 executable")
    receipt = {"schemaVersion": 1, "artifact": name, "platform": PLATFORM,
               "sourceCommit": plan["components"][name]["sourceCommit"],
               "inputs": [{key: value for key, value in row.items() if key != "path"} for row in inputs],
               "files": inventory(root), "executables": binaries}
    put(receipt_path, receipt)
    return receipt


def archive_payload(root, output):
    """Stable metadata and plain files make payloads relocatable and reproducible.

    Level 6 matches Standalone archives: for Studio's 709 MB payload it takes
    32 s instead of level 9's 78 s, for an archive 0.6% larger."""
    with output.open("xb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0,
                                                 compresslevel=6) as compressed:
        with tarfile.open(fileobj=compressed, mode="w") as archive:
            for path in files(root):
                member = tarfile.TarInfo(path.relative_to(root).as_posix())
                member.size = path.stat().st_size
                member.mode = 0o755 if path.stat().st_mode & 0o111 else 0o644
                member.mtime = 0
                with path.open("rb") as stream:
                    archive.addfile(member, stream)


def reuse_archive(root, archive, output):
    """Copy an archive that archive_payload(root) already produced, after checking it member by member.

    Producing it again costs a single-threaded gzip pass over the whole payload
    (about 70 s for Studio); reading it back costs a few seconds."""
    expected = files(root)
    with tarfile.open(archive, mode="r:gz") as stored:
        members = iter(stored)
        for path in expected:
            member = next(members, None)
            require(member is not None and member.isreg() and member.name == path.relative_to(root).as_posix()
                    and member.size == path.stat().st_size and member.mtime == 0
                    and member.mode == (0o755 if path.stat().st_mode & 0o111 else 0o644),
                    "Archive differs from its payload: " + str(path.relative_to(root)))
            digest = hashlib.sha256()
            with stored.extractfile(member) as stream:
                for block in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(block)
            require(digest.hexdigest() == sha(path), "Archive differs from its payload: " + str(path.relative_to(root)))
        require(next(members, None) is None, "Archive has members outside its payload")
    shutil.copyfile(archive, output)


def architecture_paths(value):
    if isinstance(value, str):
        return value.replace("aarch64-unknown-linux-gnu", TARGET).replace("aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl").replace("linux-arm64", "linux-x86_64").replace("linux/arm64", "linux/amd64").replace("ld-linux-aarch64.so.1", "ld-linux-x86-64.so.2")
    if isinstance(value, list):
        return [architecture_paths(item) for item in value]
    if isinstance(value, dict):
        return {key: ("x86_64" if key=="architecture" and item=="arm64" else architecture_paths(item))
                for key, item in value.items()}
    return value


def verify_service_payloads(catalog, components):
    for service in catalog["profile"]["services"].values():
        interpreter = service.get("interpreter")
        require(interpreter in (None, "python3"), "Unsupported native interpreter")
        root = components / service["artifact"]
        for key in ("executable", "runtimeExecutable"):
            if key not in service:
                continue
            relative = Path(service[key])
            require(not relative.is_absolute() and ".." not in relative.parts, "Unsafe catalog executable")
            path = root / relative
            interpreted = key == "executable" and interpreter == "python3"
            require(path.is_file() and (interpreted or path.stat().st_mode & 0o111),
                    "Missing service executable: " + str(path))


def agent_identity(catalog, root, artifacts):
    package = root / catalog["applications"]["agentPath"]
    manifest = load(package / "manifest.json")
    require(manifest["platform"]["rustTarget"] == TARGET, "Native Agent target differs")
    require(manifest["source"]["gitCommit"] == artifacts["agent"]["sourceCommit"]
            and not manifest["source"]["dirty"], "Native Agent source differs")
    execution = manifest["build"]["execution"]
    require(execution["profile"] == "local" and execution["sandboxBackend"] == "process", "Host Agent requires local process backend")
    helper = package / "bin/native_package.py"
    subprocess.run(["python3", str(helper), "verify", "--package", str(package)], check=True)
    row = {**manifest["artifacts"], "asset": artifacts["agent"]["archive"],
           "execution": execution, "sourceRevision": manifest["application"]["revision"],
           "sourceCommit": manifest["source"]["gitCommit"], "adamSdk": manifest["adamSdk"]}
    catalog["applications"]["manifest"]["applications"]["agent"] = {"local": row}


def native_runtime_paths(catalog):
    services=catalog["profile"]["services"]
    for name in ("mongodb","rustfs","postgres"):
        if name in services:
            services[name]["runtimeExecutable"]=services[name]["executable"]
    if "walgit" in services:
        services["walgit"]["runtimeExecutable"]="libexec/system-native/walgit-server"


def node_runtime(catalog):
    for service in catalog["profile"]["services"].values():
        if service["artifact"]!="clickstack": continue
        service["artifact"]="node"
        service["executable"]="bin/node"
        service.pop("runtimeExecutable",None)
        service["arguments"]=[argument.replace("{artifact}","{artifact:clickstack}") for argument in service["arguments"]]
        service["environment"]={name:value.replace("{artifact}","{artifact:clickstack}")
                                for name,value in service.get("environment",{}).items()}


def system_source_tree(plan,evidence):
    trees={row["sourceTree"] for receipt in evidence.values() for row in receipt["inputs"]
           if row.get("sourceCommit")==plan["systemCommit"] and COMMIT.fullmatch(row.get("sourceTree",""))}
    require(len(trees)==1,"Native distribution requires one measured owning System source tree")
    return next(iter(trees))


def distribution_manifest(plan,catalog,evidence,output,version):
    require(isinstance(version,str) and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?",version),"Explicit native release version required")
    helper=catalog["profile"]["artifacts"]["system-helper"]
    assets={path.name:{"sha256":sha(path),"bytes":path.stat().st_size} for path in sorted(output.iterdir()) if path.is_file()}
    return {"schemaVersion":1,"version":version,"repository":"gethamster/system","sourceCommit":plan["systemCommit"],
        "sourceTree":system_source_tree(plan,evidence),"platform":TARGET,"nativeOnly":True,"compositionProfile":"native",
        "nativeCatalogs":{"local/linux-x86_64":{"asset":CATALOG,"sha256":sha(output / CATALOG)}},
        "cliPlatforms":{TARGET:{"asset":helper["archive"],"sourceCommit":helper["sourceCommit"],"provenance":"provenance.json"}},
        "applications":copy.deepcopy(catalog["applications"]["manifest"]["applications"]),"assets":assets}


def preparation_catalog(catalog, studio_payload):
    if not (studio_payload / 'studio/lib/dependency-preparation/installation.json').is_file():
        return
    spec = importlib.util.spec_from_file_location('native_preparation_catalog', Path(__file__).with_name('dependency-preparation-package.py'))
    package = importlib.util.module_from_spec(spec); spec.loader.exec_module(package)
    package.configure_catalog(catalog)


def assemble_into(reference, plan, components, output, version):
    require(plan["schemaVersion"] == 1 and plan["platform"] == PLATFORM, "Unsupported producer plan")
    catalog = architecture_paths(retire_publishers(reference))
    preparation_catalog(catalog, components / 'studio')
    native_signals.configure_catalog(catalog, native_signals.components_ready(components))
    require(set(plan["components"]) == set(catalog["profile"]["artifacts"]), "Producer must cover the complete catalog")
    require(not output.exists(), "Output already exists; reconcile rather than overwrite")
    output.mkdir(parents=True)
    artifacts, evidence = {}, {}
    for name, expected in plan["components"].items():
        require(NAME.fullmatch(name), "Invalid native artifact name")
        root = components / name
        receipt = load(components / (name + ".provenance.json"))
        require(receipt["artifact"] == name and receipt["sourceCommit"] == expected["sourceCommit"]
                and receipt["platform"] == PLATFORM, "Component provenance differs: " + name)
        require(receipt["files"] == inventory(root), "Component changed after production: " + name)
        require(platform_files(root) or name=="clickstack", "Component contains no measured AMD64 executable")
        pending = output / (name + ".pending.tar.gz")
        archive_payload(root, pending)
        digest = sha(pending)
        filename = "system-native-local-linux-x86_64-" + name + "-" + digest[:16] + ".tar.gz"
        pending.rename(output / filename)
        artifacts[name] = {"archive": filename, "sha256": digest, "bytes": (output / filename).stat().st_size,
                           "sourceCommit": expected["sourceCommit"], "platform": PLATFORM}
        evidence[name] = receipt
    catalog["profile"]["artifacts"] = artifacts
    node_runtime(catalog)
    for service in catalog["profile"]["services"].values():
        # Keep each signed/compiled executable byte-for-byte intact. Only the
        # producer's recursively resolved libraries are added to its search path.
        libraries="{artifact}/lib"
        if service["artifact"]=="node" and any("{artifact:clickstack}" in argument for argument in service["arguments"]):
            libraries += ":{artifact:clickstack}/lib"
        service.setdefault("environment", {})["LD_LIBRARY_PATH"] = libraries
    native_runtime_paths(catalog)
    refresh_sandbox_initializers(catalog)
    verify_service_payloads(catalog, components)
    agent_identity(catalog, components / "agent", artifacts)
    embedded = catalog["applications"]["manifest"]
    embedded["assets"] = {v["archive"]: {"sha256": v["sha256"], "bytes": v["bytes"]} for v in artifacts.values()}
    studio = components / "studio" / catalog["applications"]["studioPath"]
    embedded["applications"]["studio"] = {"asset": artifacts["studio"]["archive"],
        "binarySha256": sha(studio / "bin/studio"), "sourceCommit": artifacts["studio"]["sourceCommit"]}
    catalog["applications"]["manifest"]={"schemaVersion":1,"version":version,"repository":"gethamster/system",
        "sourceCommit":plan["systemCommit"],"sourceTree":system_source_tree(plan,evidence),"platform":TARGET,"compositionProfile":"native",
        "applications":embedded["applications"],"assets":embedded["assets"]}
    put(output / CATALOG, catalog)
    for binary in ("system",):
        source = components / "system-helper/bin" / binary
        require(source.is_file(), "Missing complete System CLI")
        (output / "bin").mkdir(exist_ok=True)
        shutil.copy2(source, output / "bin" / binary)
    put(output / "provenance.json", {"schemaVersion": 1, "platform": PLATFORM,
        "sourceCommit": plan["systemCommit"], "catalog": {"archive": CATALOG, "sha256": sha(output / CATALOG)},
        "artifacts": evidence, "qualification": "produced; runtime and tiny-profile qualification required"})
    put(output / "distribution-manifest.json",distribution_manifest(plan,catalog,evidence,output,version))
    return output / CATALOG


def assemble(reference, plan, components, output, version=None):
    require(plan["schemaVersion"] == 1 and plan["platform"] == PLATFORM, "Unsupported producer plan")
    require(set(plan["components"]) == set(retire_publishers(reference)["profile"]["artifacts"]),
            "Producer must cover the complete catalog")
    require(not output.exists(), "Output already exists; reconcile rather than overwrite")
    output.parent.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".native-release-",dir=output.parent) as temporary:
        pending=Path(temporary) / "release"
        assemble_into(reference,plan,components,pending,version)
        pending.rename(output)
    return output / CATALOG


def baseline_component(manifest, name, directory):
    """Download one artifact the signed native baseline manifest pins, checked against its pin."""
    envelope = json.loads(Path(manifest).read_bytes())
    payload = envelope.get("payload", envelope)
    if isinstance(payload, str):
        payload = json.loads(base64.b64decode(payload, validate=True))
    pin = payload["artifacts"][name]
    require(pin["uri"].startswith("https://") and 0 < pin["bytes"] <= 2 * 1024**3, "Unexpected baseline artifact pin")
    path = Path(directory) / (name + ".tar.gz")
    subprocess.run(["curl", "--fail", "--silent", "--show-error", "--proto", "=https", "--connect-timeout", "10",
                    "--max-time", "300", "--max-filesize", str(pin["bytes"]), "--output", str(path), pin["uri"]], check=True)
    require(path.stat().st_size == pin["bytes"] and sha(path) == pin["sha256"], "Baseline artifact differs from its pin")
    return path


def signals_collector_catalog(catalog, name, root, native_baseline):
    """Add the Signals collector once both its Signals and its System CLI are in the catalog.

    A point replaces one component, so the other comes from the signed baseline.
    """
    if native_signals.SERVICE in catalog["profile"]["services"] or native_baseline is None:
        return
    with tempfile.TemporaryDirectory(prefix="native-signals-") as temporary:
        def source(component):
            return root if component == name else baseline_component(native_baseline, component, temporary)
        native_signals.configure_catalog(catalog, native_signals.ready(source("signals"), source("system-helper")))


def refresh_sandbox_initializers(catalog):
    spec = importlib.util.spec_from_file_location(
        'native_sandbox_initializers', Path(__file__).with_name('native-local-darwin-sandbox.py'))
    recipe = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(recipe)
    recipe.refresh_initializers(catalog)


def splice(baseline, name, root, receipt, output, archive=None, native_baseline=None):
    """Replace one enrolled artifact in a signed baseline catalog.

    The new payload is archived exactly as assembly archives it; every other
    artifact, service and application row stays as signed, so the metadata
    producer can keep their pins byte-for-byte. A caller that already ran
    archive_payload on this root passes that archive to skip a second pass.
    """
    require(NAME.fullmatch(name) is not None, "Invalid component name")
    artifacts = baseline["profile"]["artifacts"]
    require(name in artifacts, "Baseline catalog lacks the component")
    require(receipt.get("artifact") == name and receipt.get("platform") == PLATFORM
            and COMMIT.fullmatch(receipt.get("sourceCommit", "")), "Component provenance differs: " + name)
    require(receipt.get("files") == inventory(root), "Component changed after production: " + name)
    require(platform_files(root) or name == "clickstack", "Component contains no measured AMD64 executable")
    require(not output.exists(), "Output already exists; reconcile rather than overwrite")
    catalog = copy.deepcopy(baseline)
    if name == 'studio': preparation_catalog(catalog, root)
    if name == 'system-helper': refresh_sandbox_initializers(catalog)
    signals_collector_catalog(catalog, name, root, native_baseline)
    services = {key: service for key, service in catalog["profile"]["services"].items() if service["artifact"] == name}
    with tempfile.TemporaryDirectory(prefix="native-splice-") as temporary:
        # verify_service_payloads resolves COMPONENTS/ARTIFACT; expose only this payload there.
        (Path(temporary) / name).symlink_to(root.resolve(), target_is_directory=True)
        verify_service_payloads({"profile": {"services": services}}, Path(temporary))
    output.mkdir(parents=True)
    pending = output / (name + ".pending.tar.gz")
    if archive is None:
        archive_payload(root, pending)
    else:
        reuse_archive(root, archive, pending)
    digest = sha(pending)
    filename = "system-native-local-linux-x86_64-" + name + "-" + digest[:16] + ".tar.gz"
    pending.rename(output / filename)
    artifacts = catalog["profile"]["artifacts"]
    artifacts[name] = {"archive": filename, "sha256": digest, "bytes": (output / filename).stat().st_size,
                       "sourceCommit": receipt["sourceCommit"], "platform": PLATFORM}
    applications = catalog["applications"]
    if name == "agent":
        agent_identity(catalog, root, artifacts)
    elif name == "studio":
        applications["manifest"]["applications"]["studio"] = {
            "asset": filename, "binarySha256": sha(root / applications["studioPath"] / "bin/studio"),
            "sourceCommit": receipt["sourceCommit"]}
    applications["manifest"]["assets"] = {row["archive"]: {"sha256": row["sha256"], "bytes": row["bytes"]}
                                          for row in artifacts.values()}
    put(output / CATALOG, catalog)
    return output / CATALOG


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("--catalog", required=True)
    plan.add_argument("--system-source-commit", required=True)
    plan.add_argument("--component-source", action="append", default=[], help="Explicit owning ARTIFACT=COMMIT override after an upstream release")
    plan.add_argument("--output", required=True)
    record = commands.add_parser("record")
    record.add_argument("--plan", required=True)
    record.add_argument("--artifact", required=True)
    record.add_argument("--root", required=True)
    record.add_argument("--inputs", required=True, help="JSON array of verified source/download acquisition receipts")
    record.add_argument("--output", required=True)
    assembly = commands.add_parser("assemble")
    assembly.add_argument("--catalog", required=True)
    assembly.add_argument("--plan", required=True)
    assembly.add_argument("--components", required=True)
    assembly.add_argument("--output", required=True)
    assembly.add_argument("--version", required=True, help="Explicit native-only release version; never changes Mac/ARM latest")
    splicing = commands.add_parser("splice", help="Replace one enrolled artifact in a signed baseline catalog")
    splicing.add_argument("--catalog", required=True, help="Catalog of the signed local-linux-x86_64 baseline")
    splicing.add_argument("--component", required=True)
    splicing.add_argument("--root", required=True, help="Payload root from native-host-amd64-build.py")
    splicing.add_argument("--receipt", required=True, help="That payload's provenance receipt")
    splicing.add_argument("--output", required=True)
    splicing.add_argument("--archive", help="archive_payload output for this root, checked and reused")
    splicing.add_argument("--native-baseline", help="Signed manifest of that baseline (default: manifest.json beside --catalog)")
    args = parser.parse_args()
    if args.command == "plan":
        overrides = {}
        for item in args.component_source:
            name, revision = item.split("=",1)
            require(name not in overrides,"Duplicate owning source override")
            overrides[name]=revision
        value = build_plan(load(args.catalog), args.system_source_commit, overrides)
        value["referenceCatalogSha256"] = sha(args.catalog)
        put(args.output, value)
    elif args.command == "record":
        plan = load(args.plan)
        require(plan["components"][args.artifact]["acquisition"] == "verified-upstream-payload",
                "Use the owning source builder or signed release importer for applications")
        record_payload(plan, args.artifact, Path(args.root), args.output, load(args.inputs))
    elif args.command == "splice":
        manifest = Path(args.native_baseline) if args.native_baseline else Path(args.catalog).with_name("manifest.json")
        print(splice(load(args.catalog), args.component, Path(args.root), load(args.receipt), Path(args.output),
                     Path(args.archive) if args.archive else None, manifest if manifest.is_file() else None))
    else:
        plan = load(args.plan)
        require(plan["referenceCatalogSha256"] == sha(args.catalog), "Reference catalog changed")
        assemble(load(args.catalog), plan, Path(args.components), Path(args.output),args.version)


if __name__ == "__main__":
    main()
