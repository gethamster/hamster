#!/usr/bin/env python3
"""Build aggregate candidates from verified local image IDs and a Linux native package."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

RECIPES = {
    "discover": ("discovery/containers/host-docker/Dockerfile", {"DISCOVERY_IMAGE": "discover", "RUNS_IMAGE": "discover-runs"}),
    "deliver": ("delivery/containers/host-docker/Dockerfile", {"DELIVERY_IMAGE": "deliver", "BRIDGE_IMAGE": "deliver-bridge"}),
    "release": ("releases/containers/host-docker/Dockerfile", {"RELEASES_IMAGE": "release", "REGISTRY_IMAGE": "registry"}),
    "signals": ("signals/containers/host-docker/Dockerfile", {"SIGNALS_IMAGE": "signals", "CLICKSTACK_IMAGE": "clickstack"}),
    "walgit": ("foundations/containers/host-docker/Dockerfile", {"WALGIT_IMAGE": "walgit", "RUSTFS_IMAGE": "rustfs"}),
    "studio": ("apps/studio/Dockerfile", {}),
}


def run(*arguments):
    return subprocess.check_output(arguments, text=True).strip()


def image_input(record):
    identity = record["imageId"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", identity):
        raise ValueError("Input requires a complete immutable image ID")
    image = json.loads(run("docker", "image", "inspect", identity))[0]
    if image["Id"] != identity or image["Architecture"] != "arm64" or image["Os"] != "linux":
        raise ValueError("Input image identity/platform differs")
    # Build transport tags encode the exact image ID and are never runtime pins.
    tag = "system-build-input:" + identity[7:]
    run("docker", "image", "tag", identity, tag)
    if json.loads(run("docker", "image", "inspect", tag))[0]["Id"] != identity:
        raise ValueError("Input tag resolved to another image")
    return tag


def build_artifact(root, module, recipe, dependencies, inputs, tags, package, package_hash, commit):
    tag = f"system-host-candidate:{module}-{commit}"
    command = ["docker", "build", "--platform", "linux/arm64", "--label", f"org.opencontainers.image.revision={commit}", "-t", tag, "-f", str(root / recipe)]
    for argument, source in dependencies.items():
        command += ["--build-arg", f"{argument}={tags[source]}"]
    if module == "discover":
        command += ["--build-context", f"native_package={package}", "--build-arg", f"NATIVE_PACKAGE_MANIFEST_SHA256={package_hash}", "--build-arg", f"SYSTEM_SOURCE_COMMIT={commit}"]
    command += [str(root / "apps/studio" if module == "studio" else root)]
    subprocess.run(command, check=True)
    image = json.loads(run("docker", "image", "inspect", tag))[0]
    return {"imageId": image["Id"], "sourceCommit": commit, "recipe": recipe, "inputs": {key: inputs[name]["imageId"] for key, name in dependencies.items()}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inputs", required=True, help="JSON image records keyed by upstream service name")
    parser.add_argument("--native-package", required=True, help="Qualified Linux ARM64 native package directory")
    parser.add_argument("--output", required=True, help="New candidate image identity JSON path")
    args = parser.parse_args()
    output = Path(args.output)
    if output.exists():
        raise ValueError("Candidate output already exists")
    root = Path(__file__).resolve().parents[2]
    package = Path(args.native_package).resolve()
    manifest = package / "manifest.json"
    package_hash = hashlib.sha256(manifest.read_bytes()).hexdigest()
    native = json.loads(manifest.read_text())
    commit = run("git", "-C", str(root), "rev-parse", "HEAD")
    if run("git", "-C", str(root), "status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("Build aggregate release candidates from a clean reviewed checkout")
    if native["platform"]["os"] != "Linux" or native["platform"]["architecture"] != "aarch64" or native["source"]["gitCommit"] != commit or native["source"]["dirty"]:
        raise ValueError("Qualified Linux native package must match clean System source")
    subprocess.run(["python3", str(root / "apps/agent/scripts/native_package.py"), "verify", "--package", str(package), "--manifest-sha256", package_hash], check=True)
    inputs = json.loads(Path(args.inputs).read_text())
    tags = {name: image_input(record) for name, record in inputs.items()}
    results = {module: build_artifact(root, module, recipe, dependencies, inputs, tags, package, package_hash, commit)
               for module, (recipe, dependencies) in RECIPES.items()}
    output.write_text(json.dumps({"composition_profile": "host-docker", "images": results, "nativePackageManifestSha256": package_hash, "nativeDeploymentId": native["artifacts"]["nativeDeploymentId"]}, indent=2) + "\n")


if __name__ == "__main__":
    main()
