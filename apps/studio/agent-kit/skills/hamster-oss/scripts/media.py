#!/usr/bin/env python3
"""Describe a screenshot, recording, or a chart, table or prototype (.html) before it goes on a thread as media.

`media.py describe <file>` prints JSON with the file's media `type`, `size` and
`sha256`, and the `query` to add to `create media?key=<key>&...&target=thread:<id>`.
It reads the type from the bytes, as the instance does, and exits 1 with one plain
sentence for a file the instance would refuse (SVG, HEIC, QuickTime, an unknown type,
or too large), so the agent does not spend a create call on it.

`media.py picture <chart.html> <picture.png>` takes the picture a chart, table or prototype needs for
chat apps that cannot run it: a 1,000 px wide screenshot in light theme, made with a
local headless Chrome or Chromium (`HAMSTER_OSS_CHROME` names one; otherwise the usual
install places are tried). Upload the picture first, then the page with `poster=<its id>`.

For change evidence, start from `templates/evidence.html`, fill it with observed results, and
run `media.py describe <page.html>`. Upload screenshots directly as native PNG/JPEG/WebP images.

Standard library only, so it runs on any machine with Python 3.9 or newer.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

MAX_IMAGE_BYTES = 10 << 20
MAX_VIDEO_BYTES = 50 << 20
MAX_HTML_BYTES = 2 << 20
UNSUPPORTED = (
    "The instance cannot show this file. Send a PNG, JPEG, WebP or GIF image, an MP4 or "
    "WebM video, or a chart, table or prototype as one .html file that starts with <!doctype html>."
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
    text = head[3:] if head.startswith(b"\xef\xbb\xbf") else head
    if text.lstrip().lower().startswith((b"<!doctype html", b"<html")):
        return "text/html"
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
    if media_type == "text/html":
        if len(data) > MAX_HTML_BYTES:
            raise Refused(
                f"The file is {len(data) >> 20} MiB; a chart, table or prototype can be at most 2 MiB. "
                "Keep it to one page with inline styles, SVG and data."
            )
        try:
            decoded = data.decode("utf-8")
        except UnicodeDecodeError as error:
            raise Refused("Save the .html file as UTF-8 text.") from error
        for warning in html_warnings(decoded):
            print(warning, file=sys.stderr)
    limit = {"video": MAX_VIDEO_BYTES, "image": MAX_IMAGE_BYTES, "text": MAX_HTML_BYTES}[media_type.split("/")[0]]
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


TEXT_REMOVED = (
    "`media.py text` was removed because raw <pre> text dumps are not reviewable evidence. "
    "Build a designed evidence page from `templates/evidence.html` and run `media.py describe <page.html>`, "
    "or upload screenshots directly as native PNG/JPEG/WebP images (`image/png`) with `media.py describe <image.png>`."
)
ESCAPED_DATA_IMAGE = re.compile(r"&lt;img\b[^<\n]*data:[a-z0-9.+-]+/", re.IGNORECASE)
HTML_STRUCTURE = re.compile(
    r"<(?:h[1-6]|table|main|section|article|figure|svg|canvas|img|ul|ol|dl|p|div)\b",
    re.IGNORECASE,
)


def html_warnings(text):
    """Warnings for an .html file that looks like a raw <pre> dump or escaped markup."""
    warnings = []
    if ESCAPED_DATA_IMAGE.search(text):
        warnings.append(
            "Warning: this .html file contains escaped `<img src=\"data:...\">` markup. "
            "Render real <img> elements inside a designed page from `templates/evidence.html`, "
            "or upload screenshots directly as native `image/png` files."
        )
    if not HTML_STRUCTURE.search(text):
        warnings.append(
            "Warning: this .html file has no structured HTML elements (headings, tables, "
            "sections, charts, or figures) and looks like a raw <pre> text dump. "
            "Build a designed evidence page from `templates/evidence.html` instead."
        )
    return warnings


CHROMES = (
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome-headless-shell",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
)


def chrome():
    """A local Chrome or Chromium to take a page's picture with, or Refused."""
    named = os.environ.get("HAMSTER_OSS_CHROME")
    for candidate in ([named] if named else []) + list(CHROMES):
        found = shutil.which(candidate) or (candidate if Path(candidate).is_file() else None)
        if found:
            return found
    raise Refused(
        "No Chrome or Chromium found for the picture. Set HAMSTER_OSS_CHROME to one, or "
        "screenshot the page yourself and upload that as its picture."
    )


def picture(page, out, height=800):
    """Screenshots `page` 1,000 px wide in light theme into `out` (PNG)."""
    page = Path(page).resolve()
    if describe(page)["type"] != "text/html":
        raise Refused(f"{page} is not an .html file that starts with <!doctype html>.")
    with tempfile.TemporaryDirectory() as profile:
        command = [
            chrome(), "--headless=new", "--disable-gpu", "--hide-scrollbars",
            "--no-first-run", "--no-default-browser-check", f"--user-data-dir={profile}",
            "--force-device-scale-factor=1", f"--window-size=1000,{height}",
            "--virtual-time-budget=5000", f"--screenshot={Path(out).resolve()}", page.as_uri(),
        ]
        try:
            subprocess.run(command, check=True, capture_output=True, timeout=30)
        except (OSError, subprocess.SubprocessError) as error:
            raise Refused(f"Chrome could not take the picture: {error}.") from error
    if not Path(out).is_file():
        raise Refused("Chrome made no picture. Screenshot the page yourself instead.")
    return describe(out)


def main(argv=None):
    raw_args = sys.argv[1:] if argv is None else list(argv)
    if raw_args and raw_args[0] == "text":
        print(TEXT_REMOVED, file=sys.stderr)
        return 1
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    describing = commands.add_parser("describe", help="type, size and sha256 of a file")
    describing.add_argument("file")
    picturing = commands.add_parser("picture", help="a PNG picture of a chart, table or prototype (.html)")
    picturing.add_argument("page")
    picturing.add_argument("out")
    picturing.add_argument("--height", type=int, default=800)
    args = parser.parse_args(raw_args)
    try:
        if args.command == "picture":
            print(json.dumps(picture(args.page, args.out, args.height)))
        else:
            print(json.dumps(describe(args.file)))
    except Refused as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
