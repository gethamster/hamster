#!/usr/bin/env python3
"""Describe a screenshot or recording before it goes on a thread as media.

`media.py describe <file>` prints JSON with the file's media `type`, `size` and
`sha256`, and the `query` to add to `create media?key=<key>&...&target=thread:<id>`.
It reads the type from the bytes, as the instance does, and exits 1 with one plain
sentence for a file the instance would refuse (SVG, HEIC, QuickTime, an unknown type,
or too large), so the agent does not spend a create call on it.

Standard library only, so it runs on any machine with Python 3.9 or newer.
"""

import argparse
import hashlib
import json
import sys
from pathlib import Path

MAX_IMAGE_BYTES = 10 << 20
MAX_VIDEO_BYTES = 50 << 20
UNSUPPORTED = (
    "This file is not an image or video the instance can show. Send a PNG, JPEG, WebP "
    "or GIF image, or an MP4 or WebM video."
)
QUICKTIME = (
    "QuickTime (.mov) recordings are refused. Convert it first, for example "
    "`ffmpeg -i in.mov -c:v libx264 -pix_fmt yuv420p -an out.mp4`."
)
HEIF_BRANDS = {b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1", b"avif", b"avis"}


class Refused(Exception):
    """The instance would refuse this file; the message says why and what to do."""


def sniff(head):
    """The media type of a file from its first bytes, or Refused."""
    if head.startswith(b"\x89PNG\r\n\x1a\n"):
        return "image/png"
    if head.startswith(b"\xff\xd8\xff"):
        return "image/jpeg"
    if head[:6] in (b"GIF87a", b"GIF89a"):
        return "image/gif"
    if head[:4] == b"RIFF" and head[8:12] == b"WEBP":
        return "image/webp"
    if head[:4] == b"\x1a\x45\xdf\xa3":
        if b"webm" in head[:64]:
            return "video/webm"
        raise Refused(UNSUPPORTED)
    if len(head) >= 12 and head[4:8] == b"ftyp":
        major = head[8:12]
        if major == b"qt  ":
            raise Refused(QUICKTIME)
        if major in HEIF_BRANDS:
            raise Refused("HEIC and AVIF images are refused. Export the image as PNG or JPEG.")
        return "video/mp4"
    if head.lstrip().startswith((b"<svg", b"<?xml")):
        raise Refused("SVG images are refused, because they can carry script. Export a PNG.")
    raise Refused(UNSUPPORTED)


def describe(path):
    path = Path(path)
    try:
        data = path.read_bytes()
    except OSError as error:
        raise Refused(f"Cannot read {path}: {error.strerror}.") from error
    media_type = sniff(data[:64])
    limit = MAX_VIDEO_BYTES if media_type.startswith("video/") else MAX_IMAGE_BYTES
    if len(data) > limit:
        raise Refused(
            f"The file is {len(data) >> 20} MiB; a {media_type.split('/')[0]} can be at most "
            f"{limit >> 20} MiB. Crop it, lower its quality or shorten it."
        )
    if not data:
        raise Refused("The file is empty.")
    digest = hashlib.sha256(data).hexdigest()
    return {
        "type": media_type,
        "size": len(data),
        "sha256": digest,
        "query": f"type={media_type}&size={len(data)}&sha256={digest}",
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    describing = commands.add_parser("describe", help="type, size and sha256 of a file")
    describing.add_argument("file")
    args = parser.parse_args(argv)
    try:
        print(json.dumps(describe(args.file)))
    except Refused as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
