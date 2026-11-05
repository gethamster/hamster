#!/bin/sh
# Install the signed Hamster OSS `system` CLI for this host's exact platform.
set -eu

ORIGIN=https://dl.tryhamster.dev
TRACK=${SYSTEM_TRACK:-general-release}
PREFIX=${SYSTEM_PREFIX:-"$HOME/.local"}

usage() {
  cat <<'EOF'
Usage: install.sh [--track TRACK] [--prefix PREFIX]

Installs the signed Hamster OSS `system` CLI. TRACK defaults to
general-release; SYSTEM_TRACK supplies the same default, and SYSTEM_PREFIX
supplies the PREFIX default.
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

curl --fail --silent --show-error --max-time 60 --max-filesize 2097152 "$ORIGIN/channels/tracks.json" -o "$WORK/catalog.json"
python3 - "$WORK" <<'PYTHON'
import base64
import json
import sys
from pathlib import Path
root = Path(sys.argv[1])
raw = (root / 'catalog.json').read_bytes()
value = json.loads(raw)
if set(value) == {'schema_version', 'key_id', 'payload', 'signature'}:
    if value['schema_version'] != 1 or value['key_id'] != 'system-releases-v1':
        raise SystemExit('install: unsupported signed catalog')
    payload = base64.b64decode(value['payload'], validate=True)
    signature = base64.b64decode(value['signature'], validate=True)
    if not 0 < len(payload) <= 2097152 or not 8 <= len(signature) <= 72:
        raise SystemExit('install: signed catalog exceeds its limits')
    (root / 'tracks.json').write_bytes(payload)
    (root / 'tracks.json.sig').write_bytes(signature)
else:
    # Historical public catalogs use the same signed payload with a detached signature.
    if 'tracks' not in value or 'payload' in value or 'signature' in value:
        raise SystemExit('install: invalid release catalog')
    (root / 'tracks.json').write_bytes(raw)
PYTHON
if [ ! -f "$WORK/tracks.json.sig" ]; then
  curl --fail --silent --show-error --max-time 60 --max-filesize 72 "$ORIGIN/channels/tracks.json.sig" -o "$WORK/tracks.json.sig"
fi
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
        or type(size) is not int or not 0 < size <= 2 * 1024**3):
    raise SystemExit("install: signed track entry has invalid bootstrap artifact metadata")
if uri.startswith(origin + '/'):
    key = uri[len(origin) + 1:]
    if (not key.startswith(('releases/', 'components/'))
            or not re.fullmatch(r'[A-Za-z0-9_./-]+', key)
            or any(part in ('', '.', '..') for part in key.split('/'))):
        raise SystemExit('install: artifact escaped the public release origin')
    url = uri
else:
    url = f"{origin}/releases/{version}/{name}"
print(f"{url}\n{checksum}\n{size}\n{name}")
PYTHON

URL=$(sed -n '1p' "$WORK/selection")
SHA256=$(sed -n '2p' "$WORK/selection")
BYTES=$(sed -n '3p' "$WORK/selection")
ARCHIVE="$WORK/$(sed -n '4p' "$WORK/selection")"
curl --fail --silent --show-error --max-time 3600 --max-filesize "$BYTES" "$URL" -o "$ARCHIVE"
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
echo "Installed the Hamster OSS \`system\` CLI for $PLATFORM at $PREFIX/bin/system"
