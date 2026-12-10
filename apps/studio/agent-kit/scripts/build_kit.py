#!/usr/bin/env python3
"""Build the agent kit for one instance: the files its bundle holds, filled in with
the instance's MCP address.

    python3 build_kit.py --mcp-url https://acme.tryhamster.dev/mcp --out <folder> \
        [--release <studio release>] [--tar <file.tar.gz>]

`--out` receives the kit's files directly (unpack target, for example
`~/.hamster-oss/agent-kit/<version>/`). `--tar` also writes them as a gzipped tarball
whose members sit at its root. The version is `<release>+<first 8 hex of the sha256
over the kit's source files>`; the instance address does not change it, so every
instance on a release serves the same version. This is the reference layout Studio
serves (agent-kit step 2); `manifest.json` lists every file's sha256.
"""

import argparse
import hashlib
import io
import json
import re
import shutil
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS = ("hooks.py", "kit.py", "git_credential.py", "design.py", "lesson_triggers.py")
# The clients and their minimum versions: shared with Studio, which serves the kit.
_SETTINGS = json.loads((ROOT / "kit.json").read_text())
CLIENTS = _SETTINGS["clients"]
COORDINATORS = _SETTINGS["coordinators"]
MINIMUM_CLIENT = _SETTINGS["minimumClient"]


def source_files():
    """The kit's source files that ship, as {relative path: bytes}."""
    files = {}
    for path in sorted((ROOT / "skills").rglob("*")):
        if path.is_file() and "__pycache__" not in path.parts:
            files[path.relative_to(ROOT).as_posix()] = path.read_bytes()
    for name in SCRIPTS:
        files[f"scripts/{name}"] = (ROOT / "scripts" / name).read_bytes()
    for path in [p for client in ("claude", "codex", "cursor", "antigravity", "capy")
                 for p in sorted((ROOT / client).rglob("*"))]:
        if path.is_file():
            files[path.relative_to(ROOT).as_posix()] = path.read_bytes()
    return files


def kit_version(files, release):
    digest = hashlib.sha256()
    for name, data in sorted(files.items()):
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).digest())
    return f"{release}+{digest.hexdigest()[:8]}"


def instance(mcp_url, name=None):
    url = mcp_url.strip().rstrip("/")
    if not re.match(r"^https?://[^/]+/mcp$", url):
        raise SystemExit("Give the instance's MCP address, for example https://acme.tryhamster.dev/mcp")
    origin = url[: -len("/mcp")]
    host = re.match(r"^https?://([^./:]+)", url).group(1)
    return {"name": name or host, "mcpUrl": url, "origin": origin}


def bundle(files, version, own):
    """Every file of the built kit, as {relative path: bytes}."""
    out = dict(files)
    plugin = json.loads(files["claude/plugin/.claude-plugin/plugin.json"])
    out["claude/plugin/.claude-plugin/plugin.json"] = _json({**plugin, "version": version})
    market = json.loads(files["claude/.claude-plugin/marketplace.json"])
    market["plugins"] = [{**p, "version": version} for p in market["plugins"]]
    out["claude/.claude-plugin/marketplace.json"] = _json(market)
    # The Claude Code and Capy plugins carry the coder skill only; the coordinator skill is for Grok Bot.
    for name, data in files.items():
        if name.startswith(("skills/hamster-oss/", "scripts/")):
            out[f"claude/plugin/{name}"] = data
        if name.startswith("skills/hamster-oss/"):
            out[f"capy/{name}"] = data
    server = own["name"] if own["name"].startswith("hamster-") else f"hamster-{own['name']}"
    capy_plugin_raw = files["capy/plugin.json"].decode().replace("{{MCP_SERVER}}", server)
    capy_plugin = json.loads(capy_plugin_raw)
    out["capy/plugin.json"] = _json({**capy_plugin, "version": version})
    capy_mcp_raw = (files["capy/mcp.json"].decode()
                    .replace("{{MCP_SERVER}}", server)
                    .replace("{{MCP_URL}}", own["mcpUrl"]))
    out["capy/mcp.json"] = _json(json.loads(capy_mcp_raw))
    out["instance.json"] = _json(own)
    manifest = {
        "version": version,
        "instance": own,
        "clients": CLIENTS,
        "coordinators": COORDINATORS,
        "minimumClient": MINIMUM_CLIENT,
        "files": {n: hashlib.sha256(d).hexdigest() for n, d in sorted(out.items())},
    }
    out["manifest.json"] = _json(manifest)
    return out


def _json(value):
    return (json.dumps(value, indent=2) + "\n").encode()


def write_folder(files, folder):
    folder = Path(folder)
    if folder.exists():
        shutil.rmtree(folder)
    for name, data in files.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        if name.endswith(".py"):
            path.chmod(0o755)


def write_tar(files, target):
    with tarfile.open(target, "w:gz") as archive:
        for name, data in sorted(files.items()):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o755 if name.endswith(".py") else 0o644
            archive.addfile(info, io.BytesIO(data))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mcp-url", required=True)
    parser.add_argument("--name", help="the instance's short name (default: its host's first label)")
    parser.add_argument("--release", default="dev", help="the Studio release (default: dev)")
    parser.add_argument("--out", help="folder to write the kit's files into (replaced)")
    parser.add_argument("--tar", help="also write a gzipped tarball here")
    args = parser.parse_args(argv)
    files = source_files()
    version = kit_version(files, args.release)
    built = bundle(files, version, instance(args.mcp_url, args.name))
    if args.out:
        write_folder(built, args.out)
    if args.tar:
        write_tar(built, args.tar)
    return {"version": version, "files": len(built), "out": args.out, "tar": args.tar}


if __name__ == "__main__":
    print(json.dumps(main(), indent=2))
    sys.exit(0)
