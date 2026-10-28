#!/usr/bin/env python3
"""Check the actual private dependency graph using a pinned source cache."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[2]
BARE_CONFIG = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n"


def extract(archive, destination):
    seen = set()
    total = 0
    with tarfile.open(archive, "r:gz") as tar:
        for item in tar:
            path = PurePosixPath(item.name)
            total += item.size
            if (path.is_absolute() or ".." in path.parts or not path.parts
                    or path.parts[0] != "adam.git" or path in seen
                    or not (item.isdir() or item.isfile())
                    or total > 64 * 1024 * 1024 or len(seen) >= 2048):
                raise ValueError("Unsafe dependency cache archive")
            seen.add(path)
            output = destination.joinpath(*path.parts)
            if item.isdir():
                output.mkdir(parents=True, exist_ok=True, mode=0o700)
            else:
                output.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                with tar.extractfile(item) as source, output.open("xb") as target:
                    shutil.copyfileobj(source, target)
                output.chmod(0o600)


def git_output(mirror, *args):
    return subprocess.check_output(
        ["git", f"--git-dir={mirror}", *args], text=True,
        env={**{key: value for key, value in os.environ.items() if not key.startswith("GIT_")},
             "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
    ).strip()


def check(archive_path=None):
    manifest = json.loads((ROOT / ".github/adam-source-cache.json").read_text())
    if manifest["upstream"] != "https://github.com/gethamster/adam.git":
        raise ValueError("Unexpected private dependency source")
    with tempfile.TemporaryDirectory(prefix="system-adam-cache-") as temporary:
        root = Path(temporary)
        if archive_path is None:
            subprocess.run([
                "gh", "release", "download", manifest["release"], "--repo", manifest["repository"],
                "--pattern", manifest["asset"], "--dir", str(root)
            ], check=True)
            archive = root / manifest["asset"]
        else:
            archive = Path(archive_path)
        if archive.stat().st_size != manifest["bytes"] or hashlib.sha256(archive.read_bytes()).hexdigest() != manifest["sha256"]:
            raise ValueError("Dependency cache checksum mismatch")
        extract(archive, root)
        mirror = root / "adam.git"
        if (mirror / "config").read_text() != BARE_CONFIG:
            raise ValueError("Dependency cache must not carry remote or credential configuration")
        if (mirror / "hooks").exists() or (mirror / "objects/info/alternates").exists():
            raise ValueError("Dependency cache must be self-contained and have no hooks")
        if (mirror / "shallow").read_text().strip() != manifest["revision"]:
            raise ValueError("Dependency cache must contain exactly the pinned shallow revision")
        if git_output(mirror, "rev-parse", "HEAD") != manifest["revision"]:
            raise ValueError("Dependency cache revision mismatch")
        if git_output(mirror, "rev-parse", "HEAD^{tree}") != manifest["tree"]:
            raise ValueError("Dependency cache source tree mismatch")
        git_output(mirror, "fsck", "--full")
        config = root / "gitconfig"
        subprocess.run([
            "git", "config", "--file", str(config),
            f"url.{mirror.as_uri()}.insteadOf", manifest["upstream"]
        ], check=True)
        # Git network transports are disabled: missing or additional Git sources fail closed.
        env = {key: value for key, value in os.environ.items()
               if not key.startswith("GIT_") and key not in ("GH_TOKEN", "GITHUB_TOKEN")}
        env.update(GIT_CONFIG_GLOBAL=str(config), GIT_CONFIG_NOSYSTEM="1",
                   GIT_ALLOW_PROTOCOL="file", GIT_TERMINAL_PROMPT="0",
                   CARGO_NET_GIT_FETCH_WITH_CLI="true")
        subprocess.run([
            "python3", "-B", str(ROOT / "apps/agent/scripts/dependency_security_test.py")
        ], env=env, cwd=ROOT, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--archive", type=Path, help="Use a local copy of the same checksum-pinned cache")
    check(parser.parse_args().archive)
