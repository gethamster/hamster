#!/usr/bin/env bash
# Proves the boot block of apps/agent/sandbox/entry.sh (baked agent) consumes only the boot the owner
# uploads after this start. An earlier generation's whole boot, kept in boot/ across
# a restart, is discarded with everything in it; an upload already in progress at
# start is kept and consumed once its ready marker arrives. The run block records why
# the agent stopped, for the owner to report at once.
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
# binding.json as the owner serializes it (crate::sandbox_owner::boot::Binding).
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

# 5. The agent exits at its start, as with a configuration it refuses: the run block
# records its exit status and the cause the agent wrote, in current/stopped.
sed -n '/^# run:begin$/,/^# run:end$/p' "$entry" | sed "s|/sandbox|$work/sandbox|g" > "$work/run.sh"
test -s "$work/run.sh" || fail "run block not found in entry.sh"
printf '#!/bin/sh\nprintf %%s "Vertex requires the OpenShell sandbox backend" > "$SYSTEM_AGENT_START_FAILURE"\nexit 2\n' > "$work/agent"
chmod +x "$work/agent"
status=0
state="$state" agent="$work/agent" ADAM_PUBLIC_URL=http://agent.invalid \
  sh -eu -c '. "$1"' run "$work/run.sh" || status=$?
test "$status" = 2 || fail "the run block exited $status, not as the agent did"
test "$(cat "$state/current/stopped")" = "exit status 2
Vertex requires the OpenShell sandbox backend" || fail "current/stopped: $(cat "$state/current/stopped")"
echo "ok: the entry records why the agent stopped"

# SQLite must spill inside the writable sandbox, regardless of an inherited path.
sed -n '/^# sqlite:begin$/,/^# sqlite:end$/p' "$entry" | sed "s|/sandbox|$work/sandbox|g" > "$work/sqlite.sh"
test -s "$work/sqlite.sh" || fail "SQLite setup block not found in entry.sh"
# Exactly one value applies: no later line in the entry sets SQLITE_TMPDIR again.
assignments=$(grep -cE '^[[:space:]]*(export[[:space:]]+)?SQLITE_TMPDIR=' "$entry")
test "$assignments" = 1 || fail "entry.sh sets SQLITE_TMPDIR $assignments times; only the SQLite block may set it"
mkdir -p "$work/sandbox/.adam/sqlite-tmp"
chmod 755 "$work/sandbox/.adam/sqlite-tmp"
cat > "$work/sqlite-child.sh" <<'SH'
test "$SQLITE_TMPDIR" = "$1"
touch "$SQLITE_TMPDIR/spill"
SH
SQLITE_TMPDIR=/var/tmp sh -eu -c '. "$1"; exec sh -eu "$2" "$3"' \
  sqlite "$work/sqlite.sh" "$work/sqlite-child.sh" "$work/sandbox/.adam/sqlite-tmp"
test -f "$work/sandbox/.adam/sqlite-tmp/spill" || fail "SQLite temporary directory is not writable by a child"
python3 - "$work/sandbox/.adam/sqlite-tmp" <<'PY'
import os
import stat
import sys

assert stat.S_IMODE(os.stat(sys.argv[1]).st_mode) == 0o700
PY
echo "ok: SQLite receives a private writable temporary directory"
