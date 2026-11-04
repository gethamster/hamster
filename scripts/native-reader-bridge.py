#!/usr/bin/env python3
"""Prepare an unsigned, helper-only update for an existing schema-1 native catalog.

The authenticated baseline owns every service, credential reference, component
pin and compatibility claim. Only its system-helper artifact is replaced using
an owning build receipt. The output still needs the existing release authority's
signature and reader qualification; this command never installs or publishes.
Use an explicitly selected migration prerelease on Mac or immutable GCS release
on managed Linux, with no fresh installer or standalone CLI assets. Do not change
default discovery or the shared stable channel.
"""
import argparse
from native_catalog import retire_publishers
import base64
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

_spec = importlib.util.spec_from_file_location("native_mac_recipe", Path(__file__).with_name("native-local-darwin.py"))
mac = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mac)
require = mac.require
PREFIX = "https://github.com/gethamster/system/releases/download/"
PUBLIC_KEY = Path(__file__).resolve().parents[1] / "distribution/native/release-public-key.pem"
CATALOG = "system-native-local-darwin-arm64.json"
PAYLOAD = "system-update-local-darwin-arm64.payload.json"
LIMIT = 2 * 1024 * 1024
PLATFORMS = {"darwin-arm64": {"os": "darwin", "architecture": "arm64"},
             "linux-x86_64": {"os": "linux", "architecture": "x86_64"}}


def names(platform):
    if platform == "darwin-arm64":
        return CATALOG, PAYLOAD
    return "system-native-local-linux-x86_64.json", "manifest.payload.json"


def location(platform, release_id, filename, baseline_uri=None):
    prefix = PREFIX
    if platform != "darwin-arm64":
        require(isinstance(baseline_uri, str) and baseline_uri.startswith("gs://")
                and "/releases/" in baseline_uri, "native baseline must select its artifact bucket")
        prefix = baseline_uri.split("/releases/", 1)[0] + "/releases/"
    return prefix + release_id + "/" + filename


def identifier(value):
    return isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9._-]{0,126}[A-Za-z0-9])?", value)


def authenticated(path, public_key):
    require(path.stat().st_size <= LIMIT, "baseline envelope exceeds reader limit")
    envelope = mac.load(path)
    require(set(envelope) == {"schema_version", "key_id", "payload", "signature"}
            and envelope["schema_version"] == 1 and identifier(envelope["key_id"]), "invalid legacy envelope")
    payload = base64.b64decode(envelope["payload"], validate=True)
    signature = base64.b64decode(envelope["signature"], validate=True)
    require(len(payload) <= LIMIT and 8 <= len(signature) <= 80, "invalid baseline signature bounds")
    with tempfile.TemporaryDirectory(prefix="reader-bridge-verify-") as temporary:
        root = Path(temporary)
        (root / "payload").write_bytes(payload)
        (root / "signature").write_bytes(signature)
        checked = subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(public_key),
            "-signature", str(root / "signature"), str(root / "payload")], capture_output=True)
        require(checked.returncode == 0, "baseline signature does not verify with trusted release key")
        release = mac.load(root / "payload")
    require(release.get("schema_version") == 1 and release.get("platform") in PLATFORMS,
            "baseline must be a supported schema-1 native release")
    require(release["platform"] != "darwin-arm64" or release.get("image") is None,
            "portable Mac baseline cannot carry a managed image")
    require(set(release) <= {"schema_version", "generation", "release_id", "system_version", "platform",
                            "catalog", "artifacts", "compatibility", "image"}, "unsupported legacy payload field")
    require(type(release.get("generation")) is int and 0 < release["generation"] < 2**64
            and identifier(release.get("release_id")) and identifier(release.get("system_version")),
            "invalid baseline release identity")
    filename, _ = names(release["platform"])
    require(release["catalog"]["uri"] == location(release["platform"], release["release_id"], filename, release["catalog"]["uri"]),
            "baseline catalog must retain its signed scope and legacy release source")
    return release


def bound_catalog(path, release):
    mac.check_file(path, release["catalog"]["sha256"], release["catalog"]["bytes"])
    require(path.stat().st_size <= LIMIT, "baseline catalog exceeds reader limit")
    catalog = mac.load(path)
    require(catalog.get("completeSystem") is True and catalog.get("schemaVersion") == 1,
            "complete historical catalog required")
    artifacts = catalog["profile"]["artifacts"]
    require(set(artifacts) == set(release["artifacts"]) and "system-helper" in artifacts,
            "signed baseline component set differs")
    # This flag describes the baseline's application migration, not the reader.
    # Preserve it exactly; a helper-only bridge cannot assert new compatibility.
    require(release["artifacts"]["system-helper"]["kind"] == "application"
            and type(release["compatibility"]["backward_compatible"]) is bool,
            "baseline requires an application helper and an explicit compatibility claim")
    for name, artifact in artifacts.items():
        pin = release["artifacts"][name]
        require((artifact["sha256"], artifact["bytes"], artifact["sourceCommit"])
                == (pin["sha256"], pin["bytes"], pin["source_commit"]), "baseline artifact binding differs")
        require(artifact["platform"] == PLATFORMS[release["platform"]], "baseline artifact platform differs")
    return catalog


def helper_input(path, platform, repository=None):
    helper = mac.load(path)
    require(helper.get("component") == "system-helper", "only the system-helper component may change")
    archive, root = Path(helper["archive"]), Path(helper["payload"])
    mac.check_file(archive, helper["sha256"], helper["bytes"])
    receipt = mac.load(helper["receipt"])
    version, commit = receipt.get("version"), receipt.get("sourceCommit")
    require(mac.hexadecimal(commit, 40) and helper.get("sourceCommit") == commit,
            "helper version and source must match its owning receipt")
    repository = repository or helper.get("repository")
    require(repository is not None, "helper source checkout is required to verify its recorded tree")
    require(receipt.get("schemaVersion") == 1 and receipt.get("artifact") == "system-helper"
            and receipt.get("platform") == PLATFORMS[platform], "helper receipt platform or identity differs")
    inventory = mac.files(root)
    require(receipt.get("files") == inventory, "helper payload differs from its recorded inventory")
    sources = [item for item in receipt.get("inputs", []) if isinstance(item, dict)
               and item.get("sourceCommit") == commit and mac.hexadecimal(item.get("sourceTree"), 40)]
    require(sources, "helper receipt must bind its owning source tree")
    for source in sources:
        mac.source_identity(Path(repository), commit, source["sourceTree"])
    if version is None and platform == "linux-x86_64":
        # The Linux owning receipt records source and output identities; its
        # build report carries the version. Bind that label to the exact source.
        package = subprocess.check_output(["git", "show", commit + ":packages/system/Cargo.toml"], cwd=repository)
        source_package = tomllib.loads(package.decode())["package"]
        version = helper.get("version")
        require(source_package.get("name") == "system-setup" and source_package.get("version") == version,
                "Linux helper version differs from its owning source package")
    require(identifier(version), "helper version and source must match its owning receipt")
    if platform == "darwin-arm64":
        mac.host_binaries(root, inventory)
    required = {"bin/system"}
    require(required <= set(inventory) and all(inventory[name]["mode"] & 0o111 for name in required),
            "System CLI executable is required")
    for name in inventory:
        with (root / name).open("rb") as binary:
            header = binary.read(20)
        if platform == "darwin-arm64" and name in required:
            require(header[:4] == b"\xcf\xfa\xed\xfe", "helper executable must be a native Mac binary")
        if platform == "linux-x86_64":
            if name in required or header.startswith(b"\x7fELF"):
                require(len(header) >= 20 and header[:6] == b"\x7fELF\x02\x01"
                        and int.from_bytes(header[18:20], "little") == 62,
                        "helper executable must be native Linux x86_64 ELF")
            require(header[:4] not in {b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca"}
                    and header[:2] != b"MZ", "Linux helper payload contains a foreign executable")
    with tarfile.open(archive) as bundle:
        seen = set()
        for member in bundle:
            require(member.name in inventory and member.name not in seen,
                    "helper archive differs from owning payload inventory")
            seen.add(member.name)
            expected = inventory[member.name]
            require(member.isfile() and member.size == expected["bytes"]
                    and member.mode == (0o755 if expected["mode"] & 0o111 else 0o644),
                    "helper archive file differs from owning receipt")
            digest = hashlib.sha256()
            with bundle.extractfile(member) as stream:
                for block in iter(lambda: stream.read(1024**2), b""):
                    digest.update(block)
            require(digest.hexdigest() == expected["sha256"], "helper archive checksum differs from owning receipt")
        require(seen == set(inventory), "helper archive omits an owning payload file")
    require(identifier(archive.name) and archive.name.endswith(".tar.gz"),
            "helper archive filename must be a flat legacy tar.gz identifier")
    return helper, version, commit


def generate(envelope, catalog_path, helper_path, release_id, generation, system_version, output, *, public_key=PUBLIC_KEY,
             helper_source=None):
    release = authenticated(envelope, public_key)
    catalog = bound_catalog(catalog_path, release)
    platform = release["platform"]
    catalog_name, payload_name = names(platform)
    helper, version, commit = helper_input(helper_path, platform, helper_source)
    require(identifier(release_id) and release_id != release["release_id"] and identifier(system_version),
            "a distinct explicit bridge release identity is required")
    require(type(generation) is int and release["generation"] < generation < 2**64,
            "bridge generation must advance within the legacy reader range")
    require(output.is_absolute() and not output.exists() and not output.is_symlink(), "output must be a new absolute directory")
    old = catalog["profile"]["artifacts"]["system-helper"]
    require(helper["sha256"] != old["sha256"], "bridge must replace the old helper")
    next_catalog = retire_publishers(catalog, drop_composition=False)
    artifact = {**old, "archive": Path(helper["archive"]).name, "sha256": helper["sha256"],
                "bytes": helper["bytes"], "sourceCommit": commit}
    next_catalog["profile"]["artifacts"]["system-helper"] = artifact
    assets = next_catalog["applications"]["manifest"]["assets"]
    require(old["archive"] in assets and (artifact["archive"] == old["archive"] or artifact["archive"] not in assets),
            "embedded helper asset is missing or collides with another component")
    del assets[old["archive"]]
    assets[artifact["archive"]] = {"sha256": helper["sha256"], "bytes": helper["bytes"]}
    catalog_bytes = mac.encoded(next_catalog)
    next_release = copy.deepcopy(release)
    next_release.update(release_id=release_id, generation=generation, system_version=system_version)
    next_release["catalog"] = {"uri": location(platform, release_id, catalog_name, release["catalog"]["uri"]),
        "sha256": hashlib.sha256(catalog_bytes).hexdigest(), "bytes": len(catalog_bytes)}
    next_release["artifacts"]["system-helper"] = {**release["artifacts"]["system-helper"],
        "version": version, "source_commit": commit, "sha256": helper["sha256"], "bytes": helper["bytes"],
        "uri": location(platform, release_id, artifact["archive"], release["catalog"]["uri"])}
    require(len(catalog_bytes) <= LIMIT and len(mac.encoded(next_release)) <= LIMIT, "bridge exceeds reader metadata limit")
    proof = {"schema_version": 1, "platform": platform, "signed": False, "runtime_qualified": False, "migration_only": True,
        "baseline_envelope_sha256": mac.sha(envelope), "baseline_catalog_sha256": mac.sha(catalog_path),
        "helper_receipt_sha256": mac.sha(helper["receipt"]), "helper_archive_sha256": helper["sha256"],
        "helper_archive": artifact["archive"],
        "helper_version": version, "helper_source_commit": commit, "release_id": release_id,
        "preserved_artifacts": sorted(set(release["artifacts"]) - {"system-helper"}),
        "catalog_sha256": next_release["catalog"]["sha256"],
        "payload_sha256": hashlib.sha256(mac.encoded(next_release)).hexdigest()}
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".reader-bridge-", dir=output.parent) as temporary:
        staging = Path(temporary) / "release"
        staging.mkdir()
        (staging / catalog_name).write_bytes(catalog_bytes)
        (staging / payload_name).write_bytes(mac.encoded(next_release))
        (staging / "bridge-proof.json").write_bytes(mac.encoded(proof))
        copied = staging / artifact["archive"]
        shutil.copyfile(helper["archive"], copied)
        mac.check_file(copied, helper["sha256"], helper["bytes"])
        require(not output.exists() and not output.is_symlink(), "output appeared during bridge preparation")
        staging.rename(output)
    return proof


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-envelope", type=Path, required=True)
    parser.add_argument("--baseline-catalog", type=Path, required=True)
    parser.add_argument("--helper-artifact", type=Path, required=True)
    parser.add_argument("--helper-source", type=Path,
                        help="Owning source checkout, required when the producer's build.json omits repository")
    parser.add_argument("--release-id", required=True)
    parser.add_argument("--generation", type=int, required=True)
    parser.add_argument("--system-version", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(generate(args.baseline_envelope, args.baseline_catalog, args.helper_artifact,
                              args.release_id, args.generation, args.system_version, args.output,
                              helper_source=args.helper_source)))


if __name__ == "__main__":
    main()
