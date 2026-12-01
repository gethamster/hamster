#!/usr/bin/env python3
"""Package the owner sandbox images as the ``sandbox-images`` native component.

``system sandbox prepare`` loads ``thread-minion`` and ``team-workspace`` from this
component into the user's Docker. The archive holds ``images.json`` and one gzipped
``docker save`` tar per image; ``docker load`` reads gzip directly, so the unpacked
component on disk stays at its download size.

``images.json`` records each image's ID (Docker's classic image store) and the
manifest digest of the saved image (the containerd image store, the default for new
Docker Engine installs). ``system sandbox prepare`` accepts either.

Images come from a ``delivery-threads`` artifact (its ``standard`` images, the
ones OpenShell's Docker driver runs) or from explicit references:

``native-local-sandbox-images.py --delivery-threads delivery-threads.json --platform linux/amd64 --output DIR``
``native-local-sandbox-images.py --image thread-minion=REF --image team-workspace=REF --platform linux/amd64 --output DIR``

Pulling needs registry access for the references; run it where the release
publisher already has it. The output directory receives
``sandbox-images-<platform>.tar.gz`` and ``component.json``.
"""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile

NAMES = ("thread-minion", "team-workspace")
DIGEST = re.compile(r"sha256:[0-9a-f]{64}\Z")
PLATFORMS = {"linux/amd64": "linux-x86_64", "linux/arm64": "linux-arm64"}


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def references(args):
    if args.delivery_threads:
        value = json.loads(Path(args.delivery_threads).read_bytes())
        images = value["images"]
        refs = {"thread-minion": images["thread"]["standard"], "team-workspace": images["workspace"]["standard"]}
        source = value.get("system_commit", "")
    else:
        refs = dict(item.split("=", 1) for item in args.image)
        source = args.source_commit or ""
    require(set(refs) == set(NAMES), f"exactly these images are required: {', '.join(NAMES)}")
    for name, ref in refs.items():
        require("@sha256:" in ref, f"{name} must be pinned by digest: {ref}")
    return refs, source


def save(docker, name, ref, platform, work):
    subprocess.run([docker, "pull", "--quiet", "--platform", platform, ref], check=True, stdout=subprocess.DEVNULL)
    raw = work / f"{name}.tar"
    subprocess.run([docker, "save", "--platform", platform, "--output", raw, ref], check=True)
    with tarfile.open(raw) as saved:
        index = json.load(saved.extractfile("index.json"))
        manifest = json.load(saved.extractfile("manifest.json"))
    require(len(manifest) == 1 and len(index["manifests"]) == 1, f"{name} must save exactly one image")
    entry = {"file": f"{name}.tar.gz", "id": "sha256:" + manifest[0]["Config"].rsplit("/", 1)[1],
             "manifest": index["manifests"][0]["digest"], "reference": ref}
    require(DIGEST.fullmatch(entry["id"]) and DIGEST.fullmatch(entry["manifest"]), f"{name} has no image digests")
    with raw.open("rb") as source, gzip.GzipFile(work / entry["file"], "wb", mtime=0) as target:
        shutil.copyfileobj(source, target, 1 << 20)
    raw.unlink()
    return entry


def pack(work, index, output):
    # The image tars are already gzipped; the outer archive only stores them.
    with tarfile.open(output, "w:gz", compresslevel=1) as archive:
        for name in ["images.json", *(index[name]["file"] for name in NAMES)]:
            info = archive.gettarinfo(work / name, arcname=name)
            info.mtime, info.uid, info.gid, info.uname, info.gname, info.mode = 0, 0, 0, "", "", 0o644
            with (work / name).open("rb") as stream:
                archive.addfile(info, stream)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--delivery-threads", type=Path)
    source.add_argument("--image", action="append", default=[], metavar="NAME=REF")
    parser.add_argument("--source-commit")
    parser.add_argument("--platform", required=True, choices=sorted(PLATFORMS))
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--docker", default="docker")
    args = parser.parse_args()
    refs, commit = references(args)
    require(not args.output.exists(), "output must be a new directory")
    with tempfile.TemporaryDirectory(prefix="sandbox-images-") as temporary:
        work = Path(temporary)
        index = {name: save(args.docker, name, refs[name], args.platform, work) for name in NAMES}
        (work / "images.json").write_text(json.dumps(index, indent=2, sort_keys=True) + "\n")
        args.output.mkdir(parents=True)
        archive = args.output / f"sandbox-images-{PLATFORMS[args.platform]}.tar.gz"
        pack(work, index, archive)
    component = {"schema_version": 1, "component": "sandbox-images", "platform": PLATFORMS[args.platform],
                 "archive": archive.name, "sha256": sha256(archive), "bytes": archive.stat().st_size,
                 "source_commit": commit, "images": index}
    (args.output / "component.json").write_text(json.dumps(component, indent=2, sort_keys=True) + "\n")
    print(json.dumps({key: component[key] for key in ("archive", "sha256", "bytes")}))


if __name__ == "__main__":
    main()
