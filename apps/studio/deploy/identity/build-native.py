#!/usr/bin/env python3
"""Build the pinned headless Zitadel archive with a loopback-only listener.

Uses upstream's pinned Nx build (including generated protobuf/static artifacts).
No service is started, no database connection or credential creation is performed.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import urllib.request

REVISION = "f8e3005f65c55763697e6c7138773ca324a135c7"
VERSION = "4.20.0-system.2"
SOURCE_SHA256 = "18e08f6e2b07102ebe1647cd8a69f0f3339422a796dc242ffa69cb3c4279cd75"
BEFORE = 'lc.Listen(ctx, "tcp", fmt.Sprintf(":%d", port))'
AFTER = 'lc.Listen(ctx, "tcp", fmt.Sprintf("127.0.0.1:%d", port))'


def patch_listener(root: Path) -> None:
    path = root / "cmd/start/start.go"
    source = path.read_text()
    if source.count(AFTER) == 1 and BEFORE not in source:
        return
    if source.count(BEFORE) != 1:
        raise ValueError("pinned upstream listener changed; refusing an unverified patch")
    path.write_text(source.replace(BEFORE, AFTER))


def build_environments(environment: dict, host_os: str, host_arch: str) -> tuple[dict, dict, str, str]:
    target_os = environment.get("GOOS", host_os)
    target_arch = environment.get("GOARCH", host_arch)
    if target_os not in ("darwin", "linux") or target_arch not in ("arm64", "amd64"):
        raise ValueError("native identity supports Darwin/Linux arm64/amd64 targets")
    host = {key: value for key, value in environment.items() if key not in ("GOOS", "GOARCH")}
    target = host | {"GOOS": target_os, "GOARCH": target_arch, "CGO_ENABLED": "0"}
    return host, target, target_os, target_arch


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    work = args.work_dir.resolve()
    work.mkdir(parents=True, exist_ok=True)
    source = work / "source.tar.gz"
    if not source.exists():
        urllib.request.urlretrieve(f"https://codeload.github.com/gethamster/oss-zitadel/tar.gz/{REVISION}", source)
    if hashlib.sha256(source.read_bytes()).hexdigest() != SOURCE_SHA256:
        raise ValueError("pinned Zitadel source archive checksum mismatch")
    root = work / f"oss-zitadel-{REVISION}"
    if not root.exists():
        with tarfile.open(source) as archive:
            archive.extractall(work, filter="data")
    patch_listener(root)
    environment = os.environ | {"GOCACHE": str(work / "go-cache"), "GOMODCACHE": str(work / "go-modules"),
        "npm_config_cache": str(work / "npm-cache"), "NX_DAEMON": "false", "NX_NO_CLOUD": "true"}
    probe = {key: value for key, value in environment.items() if key not in ("GOOS", "GOARCH")}
    host_os = subprocess.check_output(["go", "env", "GOOS"], text=True, env=probe).strip()
    host_arch = subprocess.check_output(["go", "env", "GOARCH"], text=True, env=probe).strip()
    host_environment, target_environment, system, architecture = build_environments(environment, host_os, host_arch)
    # Protobuf plugins and Nx generators execute on the build host. Target GOOS/
    # GOARCH must reach only the final compiler, never those executable generators.
    for command in (["pnpm", "install", "--frozen-lockfile", "--store-dir", str(work / "pnpm-store")], ["pnpm", "nx", "run", "@zitadel/api:build"]):
        subprocess.run(command, cwd=root, env=host_environment, check=True)
    if (system, architecture) != (host_os, host_arch):
        target_binary = root / f".artifacts/bin/{system}/{architecture}/zitadel.local"
        target_binary.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["go", "build", "-o", str(target_binary), "-ldflags=-s -w"], cwd=root, env=target_environment, check=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    binary = output / "bin/zitadel"
    binary.parent.mkdir(exist_ok=True)
    shutil.copy2(root / f".artifacts/bin/{system}/{architecture}/zitadel.local", binary)
    receipt = {"version": VERSION, "upstreamCommit": REVISION, "sourceSha256": SOURCE_SHA256,
        "loopbackOnly": True, "listenerPatchSha256": hashlib.sha256((BEFORE + "\n" + AFTER).encode()).hexdigest(),
        "binarySha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "platform": {"os": system, "architecture": architecture}}
    (output / "identity-build.json").write_text(json.dumps(receipt, indent=2) + "\n")
    shutil.copy2(root / "LICENSE", output / "LICENSE")
    shutil.copy2(Path(__file__).with_name("run.py"), output / "bin/run.py")
    shutil.copy2(Path(__file__).with_name("authorization.py"), output / "bin/authorization.py")
    archive_path = output.parent / f"system-zitadel-{system}-{'x86_64' if architecture == 'amd64' else architecture}.tar.gz"
    with tarfile.open(archive_path, "w:gz") as archive:
        for path in sorted(output.rglob("*")):
            if path.is_file():
                archive.add(path, arcname=str(path.relative_to(output)), recursive=False)
    print(json.dumps({"archive": str(archive_path), "sha256": hashlib.sha256(archive_path.read_bytes()).hexdigest(),
        "bytes": archive_path.stat().st_size, "sourceCommit": REVISION, "loopbackOnly": True}))


if __name__ == "__main__":
    main()
