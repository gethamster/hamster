#!/usr/bin/env bash
# Proves the boot block of apps/agent/sandbox/entry.sh (baked agent) consumes only the boot the owner
# uploads after this start. An earlier generation's whole boot, kept in boot/ across
# a restart, is discarded with everything in it; an upload already in progress at
# start is kept and consumed once its ready marker arrives.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
entry="$here/../../agent/sandbox/entry.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/boot-entry.XXXXXX")"
block_pid=
trap 'test -z "$block_pid" || kill "$block_pid" 2>/dev/null || true; rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# The boot block, with /sandbox moved under the scratch directory.
sed -n '/^# boot:begin$/,/^# boot:end$/p' "$entry" | sed "s|/sandbox|$work/sandbox|g" > "$work/block.sh"
test -s "$work/block.sh" || fail "boot block not found in entry.sh"
state="$work/sandbox/.system-minion"
# binding.json as the owner serializes it (crate::minion_owner::boot::Binding).
binding() { printf '{"bindingId":"b%s","kind":"thread","provider":"openshell","sandboxId":"s","sandboxName":"tm-x","generation":%s}' "$1" "$1"; }

start() {
  state="$state" sh -eu -c '. "$1"' boot "$work/block.sh" &
  block_pid=$!
  sleep 2
  kill -0 "$block_pid" 2>/dev/null || fail "$1"
}
finish() {
  for _ in $(seq 50); do kill -0 "$block_pid" 2>/dev/null || break; sleep 0.1; done
  wait "$block_pid" || fail "the boot block failed"
  block_pid=
  test "$(cat "$state/current/binding.json")" = "$(binding "$1")" || fail "current/ is not generation $1"
  test ! -e "$state/boot" || fail "the consumed boot is still in boot/"
}

# 1. Generation 3's upload completed while no entry waited, so a restart finds it whole.
rm -rf "$state" && mkdir -p "$state/boot/knowledge"
binding 3 > "$state/boot/binding.json"
echo 'stale' > "$state/boot/knowledge/page.md"
printf 3 > "$state/boot/ready"
start "the entry consumed the stale generation 3 boot"
test ! -e "$state/boot" || fail "the stale boot was not discarded"
mkdir -p "$state/boot"
binding 4 > "$state/boot/binding.json"
printf 4 > "$state/boot/ready"
finish 4
test ! -e "$state/current/knowledge" || fail "generation 3's knowledge reached generation 4"

# 2. The entry starts while generation 5's upload is overwriting generation 4's leftover:
# binding.json, uploaded first, is new; the ready marker, uploaded last, is still old.
rm -rf "$state" && mkdir -p "$state/boot"
binding 5 > "$state/boot/binding.json"
printf 4 > "$state/boot/ready"
start "the entry consumed a boot whose upload was still in progress"
test -f "$state/boot/binding.json" || fail "the entry discarded an upload in progress"
printf 5 > "$state/boot/ready"
finish 5

# 3. The entry starts after the first file of generation 6's upload, with no leftover.
rm -rf "$state" && mkdir -p "$state/boot"
binding 6 > "$state/boot/binding.json"
start "the entry consumed a boot without its ready marker"
printf 6 > "$state/boot/ready"
finish 6

# 4. The owner before binding health: it reads current/binding.json where the entry
# moved it, and on another generation's binding clears boot/ (the unconsumed upload,
# generation 7 here) before rebooting. The next start then consumes generation 8.
test "$(cat "$state/current/binding.json")" = "$(binding 6)" || fail "current/binding.json unreadable"
mkdir -p "$state/boot"
binding 7 > "$state/boot/binding.json"
printf 7 > "$state/boot/ready"
rm -rf "$state/boot"
start "the entry consumed a boot after the owner cleared boot/"
mkdir -p "$state/boot"
binding 8 > "$state/boot/binding.json"
printf 8 > "$state/boot/ready"
finish 8
echo "ok: the entry consumes only the boot uploaded after its start"
