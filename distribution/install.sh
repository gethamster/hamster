#!/bin/sh
# Install the signed Supabuild bootstrap for this host's exact platform.
set -eu

ORIGIN=https://dl.tryhamster.dev
TRACK=${SUPABUILD_TRACK:-general-release}
PREFIX=${SUPABUILD_PREFIX:-"$HOME/.local"}

usage() {
  cat <<'EOF'
Usage: install.sh [--track TRACK] [--prefix PREFIX]

Installs the signed Supabuild system bootstrap. TRACK defaults to
general-release; SUPABUILD_TRACK supplies the same default.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --track) [ "$#" -ge 2 ] || { echo "install: --track requires a value" >&2; exit 2; }; TRACK=$2; shift 2 ;;
    --prefix) [ "$#" -ge 2 ] || { echo "install: --prefix requires a value" >&2; exit 2; }; PREFIX=$2; shift 2 ;;
    --help|-h) usage; exit 0 ;;
    *) echo "install: unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$(uname -s):$(uname -m)" in
  Darwin:arm64) PLATFORM=darwin-arm64; TARGET=local-darwin-arm64 ;;
  Linux:x86_64|Linux:amd64) PLATFORM=linux-amd64; TARGET=local-linux-x86_64 ;;
  Linux:aarch64|Linux:arm64) PLATFORM=linux-arm64; TARGET=local-linux-arm64 ;;
  *) echo "install: unsupported platform $(uname -s)/$(uname -m); supported platforms are darwin-arm64, linux-amd64, and linux-arm64" >&2; exit 1 ;;
esac

command -v curl >/dev/null 2>&1 || { echo "install: curl is required" >&2; exit 1; }
command -v openssl >/dev/null 2>&1 || { echo "install: openssl is required" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "install: python3 is required" >&2; exit 1; }
command -v tar >/dev/null 2>&1 || { echo "install: tar is required" >&2; exit 1; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/supabuild-install.XXXXXX")
trap 'rm -rf "$WORK"' EXIT HUP INT TERM

cat >"$WORK/release-public-key.pem" <<'EOF'
-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAERsYMj6/Bh1zCVPhU84Lb9dW35Ebx
ty1GYO6VQtI3cIWmtyZl60uJg4+CjS9GfbIr/eoXty/u07H6Sz4rHM/NOQ==
-----END PUBLIC KEY-----
EOF

curl --fail --location --silent --show-error "$ORIGIN/channels/tracks.json" -o "$WORK/tracks.json"
curl --fail --location --silent --show-error "$ORIGIN/channels/tracks.json.sig" -o "$WORK/tracks.json.sig"
openssl dgst -sha256 -verify "$WORK/release-public-key.pem" -signature "$WORK/tracks.json.sig" "$WORK/tracks.json" >/dev/null ||
  { echo "install: the release catalog signature is invalid" >&2; exit 1; }

python3 - "$WORK/tracks.json" "$TRACK" "$TARGET" "$PLATFORM" "$ORIGIN" >"$WORK/selection" <<'PYTHON'
import json
import re
import sys
from pathlib import Path

catalog, track, target, platform, origin = sys.argv[1:]
try:
    entry = json.loads(Path(catalog).read_bytes())["tracks"][track]
    artifact = entry["components"]["system-helper"]["artifacts"][target]
    version = entry["release_id"]
except (KeyError, TypeError, ValueError) as error:
    raise SystemExit(
        f"install: track {track!r} has no build for {platform}; no other platform will be substituted"
    ) from error
uri, checksum, size = artifact.get("uri"), artifact.get("sha256"), artifact.get("bytes")
name = uri.rsplit("/", 1)[-1] if isinstance(uri, str) else ""
if (not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,255}", name)
        or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,255}", version)
        or not re.fullmatch(r"[0-9a-f]{64}", checksum or "")
        or type(size) is not int or size <= 0):
    raise SystemExit("install: signed track entry has invalid bootstrap artifact metadata")
print(f"{origin}/releases/{version}/{name}\n{checksum}\n{size}\n{name}")
PYTHON

URL=$(sed -n '1p' "$WORK/selection")
SHA256=$(sed -n '2p' "$WORK/selection")
BYTES=$(sed -n '3p' "$WORK/selection")
ARCHIVE="$WORK/$(sed -n '4p' "$WORK/selection")"
curl --fail --location --silent --show-error "$URL" -o "$ARCHIVE"
python3 - "$ARCHIVE" "$SHA256" "$BYTES" <<'PYTHON'
import hashlib
import hmac
import sys
from pathlib import Path

path, expected, size = Path(sys.argv[1]), sys.argv[2], int(sys.argv[3])
if path.stat().st_size != size:
    raise SystemExit("install: downloaded artifact size differs from the signed catalog")
digest = hashlib.sha256()
with path.open("rb") as source:
    for chunk in iter(lambda: source.read(1 << 20), b""):
        digest.update(chunk)
actual = digest.hexdigest()
if not hmac.compare_digest(actual, expected):
    raise SystemExit("install: downloaded artifact checksum differs from the signed catalog")
PYTHON

mkdir "$WORK/archive"
tar -xzf "$ARCHIVE" -C "$WORK/archive"
[ -f "$WORK/archive/bin/system" ] && [ ! -L "$WORK/archive/bin/system" ] ||
  { echo "install: bootstrap archive does not contain bin/system" >&2; exit 1; }
mkdir -p "$PREFIX/bin"
cp "$WORK/archive/bin/system" "$PREFIX/bin/system"
chmod 755 "$PREFIX/bin/system"
echo "Installed Supabuild bootstrap for $PLATFORM at $PREFIX/bin/system"
