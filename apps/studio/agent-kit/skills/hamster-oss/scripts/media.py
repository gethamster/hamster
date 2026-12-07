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

`media.py text <output.txt> --caption "<the command>"` turns raw text output (a test run, a
benchmark, a log, a response) into evidence the instance accepts: one .html page that shows
the text as it was printed, written beside the file as `<output>.html` (or to `--out`). Keep
both under `.hamster-oss/media/`, which is never committed, not in the repository root. It
prints the page's `file` and the `query` for `create media`. `-` reads the text from stdin
(then `--out` is needed). Attach this instead of retyping numbers in a description.

Standard library only, so it runs on any machine with Python 3.9 or newer.
"""

import argparse
import hashlib
import html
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
            data.decode("utf-8")
        except UnicodeDecodeError as error:
            raise Refused("Save the .html file as UTF-8 text.") from error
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


TEXT_PAGE = (
    '<!doctype html>\n<html lang="en"><head><meta charset="utf-8"><title>{title}</title><style>'
    ":root{{color-scheme:light dark}}body{{margin:0;padding:12px;font:12px/1.5 ui-monospace,"
    "SFMono-Regular,Menlo,Consolas,monospace;color:#1f2328;background:#fff}}"
    ':root[data-theme="dark"] body{{color:#e6edf3;background:#0d1117}}'
    "pre{{margin:0;white-space:pre-wrap;overflow-wrap:anywhere}}</style></head>"
    "<body><pre>{text}</pre></body></html>\n"
)
# Escape sequences a terminal prints for colour and cursor moves.
# An OSC sequence (a title, a hyperlink) ends in BEL or in ST (ESC \\).
ANSI = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")


def text_page(source, caption, out=None):
    """Writes the text of `source` (a file, or `-` for stdin) as one .html page that shows
    it as printed, and returns its description plus `file`."""
    if source == "-":
        if not out:
            raise Refused("Name where to write the page with --out when the text comes from stdin.")
        raw = sys.stdin.buffer.read()
    else:
        try:
            raw = Path(source).read_bytes()
        except OSError as error:
            raise Refused(f"Cannot read {source}: {error.strerror}.") from error
    text = ANSI.sub("", raw.decode("utf-8", errors="replace")).replace("\r\n", "\n").strip("\n")
    if not text.strip():
        raise Refused("The output is empty. Run the command again and keep what it prints.")
    page = TEXT_PAGE.format(title=html.escape(caption or "Output"), text=html.escape(text, quote=False))
    if len(page.encode()) > MAX_HTML_BYTES:
        raise Refused(
            "The output is over 2 MiB as a page. Keep the part that shows the result: the "
            "summary and the failing or measured lines."
        )
    out = Path(out) if out else Path(str(source) + ".html")
    try:
        out.write_text(page, encoding="utf-8")
    except OSError as error:
        raise Refused(f"Cannot write {out}: {error.strerror}.") from error
    return {**describe(out), "file": str(out)}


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
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    describing = commands.add_parser("describe", help="type, size and sha256 of a file")
    describing.add_argument("file")
    picturing = commands.add_parser("picture", help="a PNG picture of a chart, table or prototype (.html)")
    picturing.add_argument("page")
    picturing.add_argument("out")
    picturing.add_argument("--height", type=int, default=800)
    texting = commands.add_parser("text", help="raw text output as a page the instance accepts")
    texting.add_argument("file", help="the saved output, or - for stdin")
    texting.add_argument("--caption", default="", help="the page's title: the command that printed it")
    texting.add_argument("--out", help="where to write the page (default: <file>.html)")
    args = parser.parse_args(argv)
    try:
        if args.command == "text":
            print(json.dumps(text_page(args.file, args.caption, args.out)))
        elif args.command == "picture":
            print(json.dumps(picture(args.page, args.out, args.height)))
        else:
            print(json.dumps(describe(args.file)))
    except Refused as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
