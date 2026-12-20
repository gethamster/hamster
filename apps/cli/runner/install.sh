#!/bin/sh
# Studio embeds the active P-384 release keys in this script.
set -eu

fail() {
    echo "Hamster: $*" >&2
    exit 1
}

fetch() {
    /usr/bin/curl -qfsS --proto '=https' --max-time 120 --max-filesize "$3" "$1" -o "$2"
}

field() {
    /usr/bin/plutil -extract "$2" raw -o - "$1"
}

verify() {
    envelope=$work/envelope
    fetch "$1" "$envelope" 2097152
    [ "$(field "$envelope" schema_version)" = 1 ] &&
        [ "$(field "$envelope" key_id)" = system-releases-v1 ] ||
        fail "Unknown release format. Get the latest installer from your instance."
    field "$envelope" payload | /usr/bin/openssl base64 -d -A > "$work/payload"
    field "$envelope" signature | /usr/bin/openssl base64 -d -A > "$work/signature"
    for key in "$work"/key-*.pem; do
        if /usr/bin/openssl dgst -sha384 -verify "$key" -signature "$work/signature" "$work/payload" >/dev/null 2>&1; then
            return 0
        fi
    done
    fail "The release signature did not match. Stop and contact your administrator."
}

install_hamster() {
    case "$(uname -s):$(uname -m)" in
        Darwin:arm64) arch=arm64 ;;
        Darwin:x86_64)
            arch=x86_64
            if [ "$(/usr/sbin/sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then arch=arm64; fi ;;
        *) fail "Run this installer on a Mac." ;;
    esac
    [ "$(id -u)" != 0 ] || fail "Run this installer as your desktop user."
    origin=https://dl.tryhamster.dev
    track=${SYSTEM_TRACK:-general-release}
    case "$track" in
        general-release|early-release|developer-preview) ;;
        *) fail "Choose general-release, early-release or developer-preview." ;;
    esac
    umask 077
    work=$(mktemp -d "${TMPDIR:-/tmp}/hamster.XXXXXXXX")
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    /usr/bin/awk -v dir="$work" '/BEGIN PUBLIC KEY/ {n++} NF {print > (dir "/key-" n ".pem")}' <<'KEYS'
@RELEASE_KEYS@
KEYS
    verify "$origin/channels/tracks.json"
    commit=$(field "$work/payload" "tracks.$track.components.studio.target_revisions.local-linux-x86_64.source_commit")
    case "$commit" in *[!a-f0-9]*) fail "Check the selected release track." ;; esac
    [ "${#commit}" = 40 ] || fail "Check the selected release track."
    base=$origin/releases/components/hamster/$commit
    verify "$base/manifest.json"
    [ "$(field "$work/payload" schema_version)" = 1 ] &&
        [ "$(field "$work/payload" component)" = hamster ] &&
        [ "$(field "$work/payload" source_commit)" = "$commit" ] ||
        fail "The Mac download does not match the release. Contact your administrator."
    expected=$(field "$work/payload" "sha384.$arch")
    fetch "$base/hamster-darwin-$arch" "$work/hamster" 33554432
    actual=$(/usr/bin/openssl dgst -sha384 -r "$work/hamster")
    [ "${actual%% *}" = "$expected" ] || fail "The Mac download failed verification. Run the installer again."
    chmod 755 "$work/hamster"
    "$work/hamster" --version

    for bin in "$HOME/.local/bin" "$HOME/bin" /opt/homebrew/bin /usr/local/bin; do
        case ":$PATH:" in *:"$bin":*) ;; *) continue ;; esac
        case "$bin" in "$HOME"/*) mkdir -p "$bin" ;; esac
        if [ -w "$bin" ]; then
            staging=$(mktemp -d "$bin/.hamster.XXXXXXXX")
            trap 'rm -rf "$work" "$staging"' EXIT
            mv "$work/hamster" "$staging/hamster"
            mv -f "$staging/hamster" "$bin/hamster"
            return
        fi
    done
    case ":$PATH:" in
        *:/usr/local/bin:*)
            echo "macOS needs administrator access to install hamster in /usr/local/bin."
            if [ ! -d /usr/local/bin ]; then /usr/bin/sudo /usr/bin/install -d -m 755 /usr/local/bin; fi
            /usr/bin/sudo /usr/bin/install -S -m 755 "$work/hamster" /usr/local/bin/hamster ;;
        *) fail 'Add $HOME/.local/bin to PATH and run the installer again.' ;;
    esac
}

install_hamster
