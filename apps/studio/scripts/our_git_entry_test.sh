#!/usr/bin/env bash
# Proves the Our Git block of thread-minion/entry.sh keeps the credential
# placeholder out of git config, still authenticates fetches, and removes a header
# stored by earlier boots. The block runs against a fake Our Git server.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
entry="$here/../server/examples/thread-minion/entry.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/our-git-entry.XXXXXX")"
server_pid=
trap 'test -z "$server_pid" || kill "$server_pid" 2>/dev/null || true; rm -rf "$work"' EXIT
placeholder='openshell:resolve:env:v1_OUR_GIT_TOKEN'
fail() { echo "FAIL: $*" >&2; exit 1; }

# Source repository and a smart-HTTP server that accepts only the placeholder as a Basic password.
git init -q --initial-branch=main "$work/origin"
git -C "$work/origin" -c user.name=t -c user.email=t@t commit -q --allow-empty -m first
cat > "$work/server.py" <<'PY'
import base64, http.server, subprocess, sys
repo, log = sys.argv[1], sys.argv[2]
class H(http.server.BaseHTTPRequestHandler):
    def authorized(self):
        auth = self.headers.get("Authorization", "")
        open(log, "a").write(auth + "\n")
        if auth.startswith("Basic "):
            return base64.b64decode(auth[6:]).decode().partition(":")[2] == sys.argv[3]
        return False
    def deny(self):
        self.send_response(401); self.send_header("WWW-Authenticate", 'Basic realm="t"')
        self.send_header("Content-Length", "0"); self.end_headers()
    def reply(self, kind, body):
        self.send_response(200); self.send_header("Content-Type", kind); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        if not self.authorized(): return self.deny()
        out = subprocess.run(["git", "upload-pack", "--stateless-rpc", "--advertise-refs", repo], capture_output=True).stdout
        self.reply("application/x-git-upload-pack-advertisement", b"001e# service=git-upload-pack\n0000" + out)
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if not self.authorized(): return self.deny()
        out = subprocess.run(["git", "upload-pack", "--stateless-rpc", repo], input=body, capture_output=True).stdout
        self.reply("application/x-git-upload-pack-result", out)
    def log_message(self, *a): pass
s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
print(s.server_address[1], flush=True)
s.serve_forever()
PY
python3 "$work/server.py" "$work/origin/.git" "$work/auth.log" "$placeholder" > "$work/port" &
server_pid=$!; disown
for _ in $(seq 50); do test -s "$work/port" && break; sleep 0.1; done
remote="http://127.0.0.1:$(cat "$work/port")/org/project.git"

# The Our Git block, with /sandbox moved under the scratch directory.
sed -n '/^# our-git:begin$/,/^# our-git:end$/p' "$entry" | sed "s|/sandbox|$work/sandbox|g" > "$work/block.sh"
test -s "$work/block.sh" || fail "Our Git block not found in entry.sh"
run_block() {
  env -i PATH="$PATH" HOME="$work/home" OUR_GIT_TOKEN="$placeholder" \
    SYSTEM_OUR_GIT_REPOSITORIES="org/project|main|$remote" sh -eu "$work/block.sh"
}
mkdir -p "$work/home"

# 1. First boot clones with the helper and stores no placeholder.
run_block
dir="$work/sandbox/repos/project"
test -d "$dir/.git" || fail "clone did not run"
grep -q '^Basic ' "$work/auth.log" || fail "server saw no Basic credential"
leak() { { GIT_CONFIG_GLOBAL="$work/sandbox/.coding/gitconfig" git -C "$dir" config --list --show-origin; } | grep -c 'openshell:resolve' || true; }
test "$(leak)" = 0 || fail "git config --list shows the placeholder"

# 2. A coding session has no OUR_GIT_TOKEN in its environment; fetch still authenticates.
: > "$work/auth.log"
env -i PATH="$PATH" HOME="$work/home" GIT_CONFIG_GLOBAL="$work/sandbox/.coding/gitconfig" \
  git -C "$dir" fetch --quiet origin || fail "fetch without OUR_GIT_TOKEN failed"
grep -q '^Basic ' "$work/auth.log" || fail "session fetch sent no credential"

# 3. A header stored by an earlier boot is removed; unrelated headers stay.
git -C "$dir" config "http.$remote.extraHeader" "Authorization: Bearer $placeholder"
run_block
test "$(leak)" = 0 || fail "old extraHeader was not removed"
git -C "$dir" config "http.$remote.extraHeader" "X-Keep: 1"
run_block
test "$(git -C "$dir" config --local "http.$remote.extraHeader")" = "X-Keep: 1" || fail "unrelated header was removed"
echo "ok: Our Git credential stays out of git config and fetch authenticates"
