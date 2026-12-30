#!/bin/sh
# Install the signed Hamster OSS `system` CLI for this host's exact platform.
set -eu

ORIGIN=https://dl.tryhamster.dev
TRACK=${SYSTEM_TRACK:-general-release}
PREFIX=${SYSTEM_PREFIX:-"$HOME/.local"}
TRACK_REQUESTED=${SYSTEM_TRACK:+1}

usage() {
  cat <<'EOF'
Usage: install.sh [--track TRACK] [--prefix PREFIX]
       curl -fsSL https://dl.tryhamster.dev/install.sh | sh -s -- [--track TRACK] [--prefix PREFIX]

Installs the signed Hamster OSS `system` CLI, makes sure Docker is running, then
installs and starts Hamster OSS. On a Mac it then opens Hamster OSS in your
browser; on Linux it prints its address. TRACK defaults to general-release;
SYSTEM_TRACK supplies the same default, and SYSTEM_PREFIX supplies the PREFIX
default.

Set SYSTEM_SKIP_INSTALL=1 to install only the CLI, SYSTEM_SKIP_DOCKER_CHECK=1 to
skip the Docker check, and SYSTEM_NO_OPEN=1 to keep the browser from opening.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --track) [ "$#" -ge 2 ] || { echo "install: --track requires a value" >&2; exit 2; }; TRACK=$2; TRACK_REQUESTED=1; shift 2 ;;
    --prefix) [ "$#" -ge 2 ] || { echo "install: --prefix requires a value" >&2; exit 2; }; PREFIX=$2; shift 2 ;;
    --help|-h) usage; exit 0 ;;
    *) echo "install: unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$(uname -s):$(uname -m)" in
  Darwin:arm64) PLATFORM=darwin-arm64; TARGET=local-darwin-arm64 ;;
  Linux:x86_64|Linux:amd64) PLATFORM=linux-amd64; TARGET=local-linux-x86_64 ;;
  Linux:aarch64|Linux:arm64) PLATFORM=linux-arm64; TARGET=local-linux-arm64 ;;
  MINGW*:*|MSYS*:*|CYGWIN*:*)
    echo "install: Windows is not supported; supported platforms are darwin-arm64 and linux-amd64" >&2
    exit 1 ;;
  *)
    if [ "$(uname -s)" = Darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
      echo "install: this terminal runs under Rosetta on an Apple silicon Mac; run the installer from a native arm64 terminal: curl -fsSL https://tryhamster.dev/install.sh | arch -arm64 sh (if you passed options, add -s -- and the same options after sh)" >&2
      exit 1
    fi
    echo "install: unsupported platform $(uname -s)/$(uname -m); supported platforms are darwin-arm64 and linux-amd64" >&2
    exit 1
    ;;
esac

# System's databases refuse to run as root, so a root install fails late, after the
# download. Stop before anything is downloaded.
if [ "$(id -u)" = 0 ] && [ "${SYSTEM_ALLOW_ROOT:-}" != 1 ]; then
  if [ "$PLATFORM" = darwin-arm64 ]; then
    echo "install: do not run this installer as root or with sudo. Run it as your own user." >&2
  else
    echo "install: do not run this installer as root or with sudo. Its database refuses to run as root." >&2
    echo "install: run it as a normal user who is in the docker group:" >&2
    echo "install:   sudo usermod -aG docker <user>    (then sign in again as <user>)" >&2
  fi
  exit 1
fi

# Check every prerequisite at once. The installer and System's own launchers use python3.
missing=
for tool in curl openssl python3 tar; do
  command -v "$tool" >/dev/null 2>&1 || missing="$missing $tool"
done
if [ -n "$missing" ]; then
  echo "install: these programs are required and missing:$missing" >&2
  if [ "$PLATFORM" = darwin-arm64 ]; then
    echo "install: install them (for example with Homebrew), then run this installer again." >&2
  elif command -v apt-get >/dev/null 2>&1; then
    echo "install: install them with: sudo apt-get install -y$missing ca-certificates" >&2
  elif command -v dnf >/dev/null 2>&1; then
    echo "install: install them with: sudo dnf install -y$missing" >&2
  else
    echo "install: install them with your package manager, then run this installer again." >&2
  fi
  exit 1
fi
# On a Mac without the Command Line Tools, /usr/bin/git and /usr/bin/python3 are stubs that
# ask for them when called. This installer runs python3; only a full install runs git.
if [ "$PLATFORM" = darwin-arm64 ] && ! xcode-select -p >/dev/null 2>&1 &&
  { [ "$(command -v python3)" = /usr/bin/python3 ] ||
    { [ "${SYSTEM_SKIP_INSTALL:-}" != 1 ] && [ "$(command -v git)" = /usr/bin/git ]; }; }; then
  echo "install: this Mac needs Apple's Command Line Tools." >&2
  echo "install: run xcode-select --install, then run this installer again." >&2
  echo "install: with no screen session, run touch /tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress, then sudo softwareupdate -i with the Command Line Tools label that softwareupdate --list shows." >&2
  exit 1
fi

# OpenShell's sandboxes confine each workload with Landlock ABI v3 (Linux 6.2 or
# later, with Landlock enabled). Ask the kernel for its Landlock version before
# anything is downloaded: the version query of landlock_create_ruleset (syscall 444
# on x86_64 and arm64) returns the ABI, or fails when Landlock is missing or off.
if [ "$PLATFORM" != darwin-arm64 ] && [ "${SYSTEM_SKIP_LANDLOCK_CHECK:-}" != 1 ]; then
  landlock=$(python3 -I -c 'import ctypes; libc = ctypes.CDLL(None, use_errno=True); print(max(libc.syscall(444, None, 0, 1), 0))' 2>/dev/null || echo 0)
  if [ "${landlock:-0}" -lt 3 ]; then
    echo "install: this Linux kernel ($(uname -r)) does not offer Landlock version 3, which System's sandboxes need." >&2
    case "$(uname -r)" in
      4.4.0-*-Microsoft)
        echo "install: this is WSL1, which runs a 4.4 kernel that cannot be upgraded, so a newer distribution does not help." >&2
        echo "install: use a Linux machine with Linux 6.2 or later with Landlock enabled. Ubuntu 24.04 and Debian 13 are supported." >&2
        ;;
      *)
        echo "install: use Linux 6.2 or later with Landlock enabled. Ubuntu 24.04 and Debian 13 are supported." >&2
        if [ "${landlock:-0}" -eq 0 ]; then
          echo "install: if the kernel is new enough, add landlock to its lsm= boot parameter, reboot and run this installer again." >&2
        fi
        ;;
    esac
    exit 1
  fi
fi

say() { printf '%s\n' "$*"; }
STEPS=3

say "[1/$STEPS] Installing the system CLI…"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/system-install.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

cat >"$WORK/release-public-key.pem" <<'EOF'
-----BEGIN PUBLIC KEY-----
MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEl/murSjWmc69D0gjbLdQ1xdZXcwREIQo
30RYHSWujxyMDrc3Ya4YnysWqqb3iS9Ceah9GlFDuilwj6pPiwTffQEBf13ayJDL
4blPPa4HyGdKbxD3ukP4/4DCyhZ3n+Oh
-----END PUBLIC KEY-----
-----BEGIN PUBLIC KEY-----
MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEW+ooFIOBWlYAfWRelf9NNzNRINrRP8W0
TYe+ch80imiUAqCNaSrKtyHNfCO5r1NpwVxCFBAEAvEAcke5gUC/Ps4OIVPpi/S2
ZFulaV+bXIxU4CUrMKCPAg9PWYVp4blh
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
    if not 0 < len(payload) <= 2097152 or not 8 <= len(signature) <= 104:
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
  curl --fail --silent --show-error --max-time 60 --max-filesize 104 "$ORIGIN/channels/tracks.json.sig" -o "$WORK/tracks.json.sig"
fi
python3 - "$WORK" <<'PYTHON'
from pathlib import Path
import re
import subprocess
import sys
root = Path(sys.argv[1])
raw = (root / 'release-public-key.pem').read_bytes()
pattern = re.compile(rb'-----BEGIN PUBLIC KEY-----\s+[A-Za-z0-9+/=\s]+-----END PUBLIC KEY-----')
blocks = pattern.findall(raw)
if len(raw) > 16384 or not 1 <= len(blocks) <= 4 or pattern.sub(b'', raw).strip():
    raise SystemExit('install: invalid release trust keys')
size = (root / 'tracks.json.sig').stat().st_size
if not 8 <= size <= 104:
    raise SystemExit('install: invalid release signature size')
keys = []
for index, block in enumerate(blocks):
    path = root / ('release-key-' + str(index) + '.pem')
    path.write_bytes(block + b'\n')
    result = subprocess.run(['openssl', 'pkey', '-pubin', '-in', str(path), '-text_pub', '-noout'],
                            capture_output=True)
    if result.returncode:
        raise SystemExit('install: invalid release trust key')
    if b'ASN1 OID: secp384r1' in result.stdout:
        keys.append((path, 'sha384', 104))
    else:
        raise SystemExit('install: unsupported release trust key')
for path, digest, bound in keys:
    if size <= bound and subprocess.run(['openssl', 'dgst', '-' + digest, '-verify', str(path),
                                        '-signature', str(root / 'tracks.json.sig'),
                                        str(root / 'tracks.json')], capture_output=True).returncode == 0:
        break
else:
    raise SystemExit('install: the release catalog signature is invalid')
PYTHON

python3 - "$WORK/tracks.json" "$TRACK" "$TARGET" "$PLATFORM" "$ORIGIN" >"$WORK/selection" <<'PYTHON'
import json
import re
import sys
from pathlib import Path

catalog, track, target, platform, origin = sys.argv[1:]
names = {"local-darwin-arm64": "darwin-arm64", "local-linux-x86_64": "linux-amd64", "local-linux-arm64": "linux-arm64"}
artifacts = {}
tracks = None
try:
    tracks = json.loads(Path(catalog).read_bytes())["tracks"]
    artifacts = tracks[track]["components"]["system-helper"]["artifacts"]
except (KeyError, TypeError, ValueError) as error:
    known = ", ".join(sorted(tracks)) if isinstance(tracks, dict) else ""
    raise SystemExit(
        f"install: the release catalog has no track {track!r}"
        + (f"; it has {known}." if known else ".")
    ) from error
try:
    artifact = artifacts[target]
except (KeyError, TypeError) as error:
    builds = ", ".join(sorted(names[key] for key in artifacts if key in names)) if isinstance(artifacts, dict) else ""
    raise SystemExit(
        f"install: track {track!r} has no build for {platform}; no other platform will be substituted."
        + (f" This track has builds for {builds}." if builds else "")
    ) from error
# Only replace known helpers that cannot authenticate the AWS-signed catalog.
# The pinned P-384 readers also trust previous Google signatures. This changes
# the bootstrap CLI only. The services still come from the requested track.
reader_bridge = {
    'local-linux-x86_64': {
        'supersedes': (
            '35d73d808a2d5b8a7927b9b539d6bfd9550746ee814bce074dab8f3a2f88aaa8',
            'ecd1c1875b4f2599670f6c6b0fc8cfcd84433bd0cc13ac6bbad5d5a49729007f',
            '63dd8942c066040eae1b5654250feb46df12d4330318c442b3b447f4c36c338b',
            'fc5b4898ccf9cc98dcd9d77b9b33ae81e9fc02ac3aad803c298ad00597142d17',
        ),
        'artifact': {
            'bytes': 6899442,
            'sha256': '6ae0e97538470ed0801d4d2d1839d67af90f02837c1783d05e5c54b981a33bb9',
            'uri': 'https://dl.tryhamster.dev/releases/components/system-helper/local-linux-x86_64/8fddc45cc3bf3804e07dd4f6d96b90ab7780e167/6ae0e97538470ed0801d4d2d1839d67af90f02837c1783d05e5c54b981a33bb9/system-native-local-linux-x86_64-system-helper-6ae0e97538470ed0.tar.gz',
        },
    },
    'local-darwin-arm64': {
        'supersedes': (
            'f3528b425cde5d3e15346842aa8f76a6687a007b5f06b68d033567ebb3facdd8',
            '22720b8e0bb7d72c34085b54f359a0e337d8510b3f4ac498904535dc783237c2',
            'fc5fc4c56878978a953467983c447ca549a075c437538a99e5b0f255328e18d5',
            '3af01a02d5cec57b734a7ebd9a8dcd7127575f363e9f195ae4594dfa148ad7ff',
        ),
        'artifact': {
            'bytes': 5810795,
            'sha256': '96d848958df57954ff0a532a2778831e32530bc47d65f0fc7c7e2b69fff0a63e',
            'uri': 'https://dl.tryhamster.dev/releases/components/system-helper/local-darwin-arm64/8fddc45cc3bf3804e07dd4f6d96b90ab7780e167/96d848958df57954ff0a532a2778831e32530bc47d65f0fc7c7e2b69fff0a63e/system-native-local-darwin-arm64-system-helper-96d848958df57954.tar.gz',
        },
    },
}
bridge = reader_bridge.get(target)
if bridge is not None and artifact.get("sha256") in bridge["supersedes"]:
    artifact = bridge["artifact"]
uri, checksum, size = artifact.get("uri"), artifact.get("sha256"), artifact.get("bytes")
name = uri.rsplit("/", 1)[-1] if isinstance(uri, str) else ""
if (not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,255}", name)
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
    # A GitHub release asset is read where the CLI reads it and the mirror writes it:
    # releases/{tag}/{name} on the public origin. The repositories and the tag and file
    # name shape are the CLI's (`github_asset` and `identifier` in host_update/model.rs).
    asset = re.fullmatch(r'https://github\.com/gethamster/(?:oss-)?system/releases/download/([^/]+)/([^/]+)', uri)
    identifier = r'[A-Za-z0-9](?:[A-Za-z0-9._-]{0,126}[A-Za-z0-9])?'
    if asset is None or not re.fullmatch(identifier, asset[1]) or not re.fullmatch(identifier, asset[2]):
        raise SystemExit('install: artifact escaped the public release origin')
    url = f"{origin}/releases/{asset[1]}/{asset[2]}"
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
[ ! -d "$PREFIX/bin/system" ] ||
  { echo "install: $PREFIX/bin/system is a folder; move it away, then run this installer again." >&2; exit 1; }
# Moved into place in one step, so a running system command keeps the file it started from.
# A folder that takes no new file can still hold a program this user may write over.
NEW=""
[ ! -w "$PREFIX/bin" ] || NEW=$(mktemp "$PREFIX/bin/.system.XXXXXX")
trap 'rm -rf "$WORK" "$NEW"' EXIT
place_program() {
  cp "$WORK/archive/bin/system" "${NEW:-$PREFIX/bin/system}" &&
    chmod 755 "${NEW:-$PREFIX/bin/system}" &&
    { [ -z "$NEW" ] || mv -f "$NEW" "$PREFIX/bin/system"; }
}
if ! copy_error=$(place_program 2>&1); then
  case "$copy_error" in
    *"Text file busy"*)
      echo "install: $PREFIX/bin/system is in use by a running system command (an install that has not finished, or an update check); wait for it to finish, then run this installer again." >&2 ;;
    *) printf '%s\n' "$copy_error" >&2 ;;
  esac
  exit 1
fi
say "      Installed the system CLI for $PLATFORM at $PREFIX/bin/system"

# Make `system` reachable from new terminals.
case ":$PATH:" in
  *":$PREFIX/bin:"*) ;;
  *)
    case "${SHELL:-}" in
      */zsh) PROFILE="$HOME/.zprofile" ;;
      "") if [ "$(uname -s)" = Darwin ]; then PROFILE="$HOME/.zprofile"; else PROFILE="$HOME/.profile"; fi ;;
      *) PROFILE="$HOME/.profile" ;;
    esac
    PATH_LINE="export PATH=\"$PREFIX/bin:\$PATH\""
    if [ -d "$(dirname "$PROFILE")" ]; then
      if ! grep -qsF "$PATH_LINE" "$PROFILE"; then
        printf '\n# Added by the System installer\n%s\n' "$PATH_LINE" >>"$PROFILE"
      fi
      if [ "$PROFILE" = "$HOME/.profile" ]; then
        say "      Added $PREFIX/bin to your PATH in $PROFILE; new terminals get it after you sign in again. Until then, run \`. $PROFILE\` in the terminal you are using, or run $PREFIX/bin/system now."
      else
        say "      Added $PREFIX/bin to your PATH in $PROFILE (open a new terminal to use \`system\`, or run $PREFIX/bin/system now)."
      fi
    else
      say "      Add $PREFIX/bin to your PATH to use \`system\` from a new terminal, or run $PREFIX/bin/system now."
    fi
    PATH="$PREFIX/bin:$PATH"
    ;;
esac

# --- Docker -----------------------------------------------------------------
APPS=${SYSTEM_APPLICATIONS_DIR:-/Applications}
POLL=${SYSTEM_DOCKER_POLL_SECONDS:-3}
if [ "$PLATFORM" = darwin-arm64 ]; then
  DOCKER_URL=https://www.docker.com/products/docker-desktop/
else
  DOCKER_URL=https://docs.docker.com/engine/install/
fi

# SYSTEM_DOCKER names another Docker-compatible CLI.
DOCKER=${SYSTEM_DOCKER:-docker}
docker_ready() { command -v "$DOCKER" >/dev/null 2>&1 && "$DOCKER" info >/dev/null 2>&1; }

# Docker Desktop and OrbStack keep their command line tools inside the app.
add_docker_paths() {
  for dir in "$APPS/Docker.app/Contents/Resources/bin" "$HOME/.orbstack/bin"; do
    if [ -d "$dir" ]; then
      case ":$PATH:" in *":$dir:"*) ;; *) PATH="$PATH:$dir" ;; esac
    fi
  done
}

# Name of an installed Docker app, if any.
docker_app() {
  if [ -d "$APPS/Docker.app" ]; then echo Docker
  elif [ -d "$APPS/OrbStack.app" ]; then echo OrbStack
  fi
}

wait_for_docker() {
  limit=$1
  waited=0
  launched=
  say "      Waiting for Docker…"
  while :; do
    add_docker_paths
    docker_ready && return 0
    [ "$waited" -lt "$limit" ] || return 1
    if [ -z "$launched" ]; then
      app=$(docker_app)
      if [ -n "$app" ]; then launched=1; open -a "$app" >/dev/null 2>&1 || true; fi
    fi
    sleep "$POLL"
    waited=$((waited + POLL))
    if [ $((waited % 30)) -lt "$POLL" ]; then say "      Still waiting for Docker… (${waited}s)"; fi
  done
}

tty_usable() { [ -r /dev/tty ] && ( : </dev/tty ) 2>/dev/null; }

docker_missing_exit() {
  if [ "$PLATFORM" = darwin-arm64 ]; then
    echo "install: Docker is required. Install Docker Desktop from $DOCKER_URL, open it, then run this installer again." >&2
  else
    echo "install: Docker is required. Install Docker Engine from $DOCKER_URL, then add your user to the docker group:" >&2
    echo "install:   sudo usermod -aG docker \"\$USER\"    (then sign in again and run this installer again)" >&2
  fi
  exit 1
}

# On Linux the daemon usually runs, but a user outside the docker group cannot use it.
linux_docker_exit() {
  if "$DOCKER" info 2>&1 | grep -qi 'permission denied'; then
    echo "install: Docker is running, but your user cannot use it. Add your user to the docker group:" >&2
    echo "install:   sudo usermod -aG docker \"\$USER\"" >&2
    echo "install: then sign in again (or run \`newgrp docker\`) and run this installer again." >&2
  else
    echo "install: Docker is installed but not running. Start it with \`sudo systemctl start docker\`, then run this installer again." >&2
  fi
  exit 1
}

ensure_docker() {
  add_docker_paths
  if docker_ready; then say "      Docker is running."; return 0; fi
  app=$(docker_app)
  if [ -n "$app" ]; then
    say "      $app is installed but not running. Starting it…"
    open -a "$app" >/dev/null 2>&1 || true
    if wait_for_docker 120; then say "      Docker is running."; return 0; fi
    echo "install: Docker did not start within two minutes. Open $app, wait until it is running, then run this installer again." >&2
    exit 1
  fi
  if command -v "$DOCKER" >/dev/null 2>&1; then
    [ "$PLATFORM" = darwin-arm64 ] || linux_docker_exit
    echo "install: Docker is installed but not running. Start it, then run this installer again." >&2
    exit 1
  fi
  [ "$PLATFORM" = darwin-arm64 ] || docker_missing_exit
  tty_usable || docker_missing_exit
  say "      System runs its sandboxes in Docker, and Docker is not installed yet."
  while :; do
    say "      How would you like to get it?"
    say "        1) Docker Desktop (recommended)"
    say "        2) Podman (coming soon)"
    printf '      Choose 1 or 2 [1]: '
    choice=
    read -r choice </dev/tty || docker_missing_exit
    case "$choice" in
      2) say "      Podman support is coming soon, so we will use Docker for now."; break ;;
      ""|1) break ;;
      *) say "      Please type 1 or 2." ;;
    esac
  done
  say "      Opening the Docker Desktop download page: $DOCKER_URL"
  say "      Install it, open it, and finish its setup. This continues on its own."
  if [ "$(uname -s)" = Darwin ]; then open "$DOCKER_URL" >/dev/null 2>&1 || true; fi
  wait_for_docker 1800 || docker_missing_exit
  say "      Docker is running."
}

if [ "${SYSTEM_SKIP_INSTALL:-}" = 1 ]; then
  say "Installed only the CLI because SYSTEM_SKIP_INSTALL is set. Run \`system install\` when you are ready."
  exit 0
fi

# The one-command install needs a CLI (0.1.12 or later) that downloads from the
# public release origin and sets up local sandboxes. Older releases stop here.
CLI_STATUS=0
CLI_OUTPUT=$("$PREFIX/bin/system" --version 2>&1) || CLI_STATUS=$?
if [ "$CLI_STATUS" -ne 0 ]; then
  [ -z "$CLI_OUTPUT" ] || printf '%s\n' "$CLI_OUTPUT" >&2
  if [ "$PLATFORM" = darwin-arm64 ]; then SUPPORTED=; else SUPPORTED=" Ubuntu 24.04 and Debian 13 are supported."; fi
  echo "install: the installed CLI at $PREFIX/bin/system does not run on this machine (exit status $CLI_STATUS).$SUPPORTED" >&2
  exit 1
fi
CLI_VERSION=$(printf '%s\n' "$CLI_OUTPUT" | sed -n 's/^system \([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\).*/\1/p')
if ! printf '%s\n' "$CLI_VERSION" | awk -F. 'NF == 3 && ($1 > 0 || $2 > 1 || ($2 == 1 && $3 >= 12)) { ok = 1 } END { exit !ok }'; then
  say "This release installs the system CLI only. The one-command install arrives with the next release."
  exit 0
fi

if [ "${SYSTEM_SKIP_DOCKER_CHECK:-}" = 1 ]; then
  say "[2/$STEPS] Skipping the Docker check."
else
  say "[2/$STEPS] Checking that Docker is running…"
  ensure_docker
fi

say "[3/$STEPS] Installing System (this can take a while)…"
status=0
if [ -n "${TRACK_REQUESTED:-}" ]; then set -- install --track "$TRACK"; else set -- install; fi
if tty_usable; then
  "$PREFIX/bin/system" "$@" </dev/tty || status=$?
else
  "$PREFIX/bin/system" "$@" || status=$?
fi
if [ "$status" -ne 0 ]; then
  echo "install: System did not finish installing. Fix the problem above, then run \`system install\` to continue." >&2
fi
exit "$status"
