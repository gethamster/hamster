#!/usr/bin/env python3
"""Build the agent kit: the files its bundle holds.

    python3 build_kit.py --out <folder> [--release <studio release>] [--tar <file.tar.gz>]
    python3 build_kit.py --capy-plugin <folder> [--release <studio release>]

`--out` receives the kit's files directly (unpack target, for example
`~/.hamster-oss/agent-kit/<version>/`). `--tar` also writes them as a gzipped tarball
whose members sit at its root. The version is `<release>+<first 8 hex of the sha256
over the kit's source files and settings>`. The bundle holds no instance: `hooks.py install --url
<MCP address>` names the instance the kit is installed for, so every instance on a
release serves the same bytes. This is the reference layout Studio serves (agent-kit
step 2); `manifest.json` lists every file's sha256.

`--capy-plugin` writes the Capy plugin as it is published in its public repository
(`CAPY_PLUGIN_REPOSITORY`): the plugin manifest, its hooks and the hamster-oss skill.
It holds no instance and no secret; the person picks the instance at connect time.
`--mcp-url` is still accepted and ignored, for older callers.
"""

import argparse
import hashlib
import io
import json
import shutil
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
from kit import CAPY_PLUGIN_REPOSITORY  # noqa: E402 - the plugin's public repository
SCRIPTS = ("hooks.py", "kit.py", "git_credential.py", "design.py", "lesson_triggers.py")
# The clients and their minimum versions: shared with Studio, which serves the kit.
_SETTINGS_BYTES = (ROOT / "kit.json").read_bytes()
_SETTINGS = json.loads(_SETTINGS_BYTES)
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
    for path in [p for client in ("claude", "codex", "cursor", "antigravity", "capy", "omp")
                 for p in sorted((ROOT / client).rglob("*"))]:
        if path.is_file():
            files[path.relative_to(ROOT).as_posix()] = path.read_bytes()
    return files


def kit_version(files, release):
    digest = hashlib.sha256()
    for name, data in sorted([*files.items(), ("kit.json", _SETTINGS_BYTES)]):
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).digest())
    return f"{release}+{digest.hexdigest()[:8]}"


def bundle(files, version):
    """Every file of the built kit, as {relative path: bytes}. No instance is in it."""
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
    capy_plugin = json.loads(files["capy/plugin.json"])
    out["capy/plugin.json"] = _json({**capy_plugin, "version": version})
    manifest = {
        "version": version,
        "clients": CLIENTS,
        "coordinators": COORDINATORS,
        "minimumClient": MINIMUM_CLIENT,
        "files": {n: hashlib.sha256(d).hexdigest() for n, d in sorted(out.items())},
    }
    out["manifest.json"] = _json(manifest)
    return out


def capy_plugin(files, version):
    """The Capy plugin's public repository contents, as {relative path: bytes}."""
    built = bundle(files, version)
    out = {name[len("capy/"):]: data for name, data in built.items()
           if name.startswith("capy/")}
    out["README.md"] = CAPY_README.format(version=version).encode()
    return out


CAPY_README = """# Hamster OSS plugin for Capy

The hamster-oss skill and session hooks for Capy, kit version `{version}`.
It holds no instance address and no secret: you pick your Hamster instance when you connect.

1. Open your instance's connect page (`https://<your instance>/connect.md?client=capy`) and
   follow it: it adds your instance's MCP server in Capy and installs the agent kit on this
   device with `hooks.py install --client capy --url <your instance>/mcp`.
2. In any Capy thread, add this plugin from its repository.
3. Approve its hooks for this device in Settings, Devices, Plugin hooks.

The hooks run the installed kit (`~/.hamster-oss/agent-kit/current/scripts/hooks.py`) and stay
quiet until it is installed and the checkout is one of your project's repositories.
This repository is published from oss-system `apps/studio/agent-kit` (`build_kit.py --capy-plugin`).
"""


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
    parser.add_argument("--mcp-url", help="ignored: the bundle holds no instance")
    parser.add_argument("--name", help="ignored: the bundle holds no instance")
    parser.add_argument("--release", default="dev", help="the Studio release (default: dev)")
    parser.add_argument("--out", help="folder to write the kit's files into (replaced)")
    parser.add_argument("--tar", help="also write a gzipped tarball here")
    parser.add_argument("--capy-plugin", help="write the Capy plugin's public repository here")
    args = parser.parse_args(argv)
    files = source_files()
    version = kit_version(files, args.release)
    if args.capy_plugin:
        write_folder(capy_plugin(files, version), args.capy_plugin)
        return {"version": version, "capyPlugin": args.capy_plugin,
                "repository": CAPY_PLUGIN_REPOSITORY}
    built = bundle(files, version)
    if args.out:
        write_folder(built, args.out)
    if args.tar:
        write_tar(built, args.tar)
    return {"version": version, "files": len(built), "out": args.out, "tar": args.tar}


if __name__ == "__main__":
    print(json.dumps(main(), indent=2))
    sys.exit(0)
