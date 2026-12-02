#!/bin/sh
# Clean-machine eval: the README quickstart, exactly as written, on a fresh Linux host.
#
# Run it on a fresh Ubuntu x86_64 machine (a VM, not Docker-in-Docker) as a normal
# user with sudo, after installing only Docker Engine (with the user in the docker
# group), curl, openssl, python3 and tar: what the installer asks for.
# It is the terminal half of the `just-run` journey
# (apps/studio/web/src/flows/31-just-run.json); the browser half (first account,
# Chief's model, Chief's answer) follows that journey's steps with agent-browser.
#
#   sh scripts/clean-machine-eval.sh [OUTPUT_DIR]
#
# INSTALL_URL overrides the README's installer address (for a candidate build).
# Writes install.log, root.log, missing.log and result.json to OUTPUT_DIR.
set -eu

OUT=${1:-"$HOME/clean-machine-eval"}
URL=${INSTALL_URL:-https://dl.tryhamster.dev/install.sh}
STATE="$HOME/.local/share/hamster-system/local"
mkdir -p "$OUT"
fail() { echo "clean-machine-eval: FAIL: $*" >&2; exit 1; }

# 0. Landlock ABI v3 is available (the sandboxes need it; the installer checks it too).
python3 -I -c 'import ctypes,sys; sys.exit(ctypes.CDLL(None).syscall(444, None, 0, 1) < 3)' ||
  fail "this kernel lacks Landlock v3; use a VM with Linux 6.2+ (not a container-based VM)"

# 1. Root is refused before anything is downloaded.
if sudo -n true 2>/dev/null; then
  status=0
  sudo sh -c "curl -fsSL '$URL' | HOME=/root sh" >"$OUT/root.log" 2>&1 || status=$?
  [ "$status" -ne 0 ] || fail "the installer accepted root"
  grep -q "do not run this installer as root" "$OUT/root.log" || fail "root refusal does not say why"
  sudo test ! -e /root/.local/share/hamster-system || fail "the installer wrote state as root"
fi

# 2. A missing prerequisite is named at once (in a throwaway container without python3).
if docker info >/dev/null 2>&1; then
  docker run --rm --name clean-machine-eval-missing ubuntu:24.04 sh -c \
    "apt-get update -qq >/dev/null && apt-get install -y -qq curl ca-certificates openssl >/dev/null 2>&1 && useradd -m sam && su sam -c 'curl -fsSL $URL | sh'" \
    >"$OUT/missing.log" 2>&1 || true
  grep -q "required and missing: python3" "$OUT/missing.log" || fail "a missing python3 is not named"
fi

# 3. The one command, as a normal user in the docker group.
id -nG | tr ' ' '\n' | grep -qx docker || fail "run this as a user in the docker group"
before=$(df -B1 --output=used / | tail -1)
start=$(date +%s)
status=0
SYSTEM_NO_OPEN=1 sh -c "curl -fsSL '$URL' | sh" >"$OUT/install.log" 2>&1 || status=$?
seconds=$(( $(date +%s) - start ))
[ "$status" -eq 0 ] || fail "the install exited $status; see $OUT/install.log"
grep -q "System is installed and running" "$OUT/install.log" || fail "the install did not report Studio"
grep -q "Studio asks for Chief's model" "$OUT/install.log" || fail "the install does not say how Chief gets a model"

# 4. Every service is ready (Studio, sandbox access, the gateway and the sandbox
#    owner included), and the sandbox images are in Docker.
studio=$(sed -n 's/^Studio: //p' "$OUT/install.log" | tail -1)
curl -fsS "$studio/healthz" >/dev/null || fail "Studio does not answer at $studio"
"$HOME/.local/bin/system" status 2>/dev/null | python3 -I -c '
import json, sys
status = json.load(sys.stdin)
waiting = sorted(name for name, service in status["services"].items() if not service["ready"])
required = {"studio", "sandbox-access", "openshell-gateway", "sandbox-owner"}
missing = sorted(required - set(status["services"]))
if waiting or missing:
    raise SystemExit(f"clean-machine-eval: FAIL: not ready {waiting}, missing {missing}")
' || exit 1
# The delivery thread image may be left for the first delivery to load (access.json's
# local_images); then its archive must exist instead.
images=$(python3 -I -c "
import json, sys
prepared, access = (json.load(open(path)) for path in sys.argv[1:3])
lazy = (access.get('local_images') or {}).get('archives', {})
print(' '.join(v for k, v in prepared.items() if k.endswith('_image') and v not in lazy))
for archive in lazy.values(): open(archive, 'rb').close()
" "$STATE/config/sandbox/prepared.json" "$STATE/config/sandbox/access.json") || fail "a delivery image archive is missing"
for image in $images; do docker image inspect "$image" >/dev/null || fail "sandbox image $image is not in Docker"; done

# 5. What it cost: time, download and disk.
downloaded=$(sed -n 's/^Downloaded [^:]*: \([0-9]*\) \/.*/\1/p' "$OUT/install.log" | awk '{s+=$1} END {print s+0}')
after=$(df -B1 --output=used / | tail -1)
state=$(du -sb "$STATE" | cut -f1)
docker_bytes=$(docker system df --format '{{.Type}} {{.Size}}' | awk '$1=="Images"{print $2}')
cat >"$OUT/result.json" <<EOF
{"passed": true, "install_seconds": $seconds, "downloaded_bytes": $downloaded,
 "disk_used_bytes": $((after - before)), "state_bytes": $state, "docker_images": "$docker_bytes",
 "studio": "$studio"}
EOF
cat "$OUT/result.json"

# 6. Reinstalling over a running install and stopping leave nothing running: no
#    listener on the installation's ports and no process from inside it.
leftovers() {
  ports=$(ss -ltn | grep -cE '(127\.0\.0\.1|\[::1\]):174[0-9][0-9] ' || true)
  procs=0
  for pid in $(ps -u "$USER" -o pid=); do
    case "$(readlink "/proc/$pid/exe" 2>/dev/null)" in "$STATE"/*) procs=$((procs + 1)) ;; esac
  done
  echo "$ports $procs"
}
SYSTEM_NO_OPEN=1 "$HOME/.local/bin/system" install >"$OUT/reinstall.log" 2>&1 || fail "reinstalling over a running install failed; see $OUT/reinstall.log"
"$HOME/.local/bin/system" stop >"$OUT/stop.log" 2>&1 || fail "system stop failed; see $OUT/stop.log"
set -- $(leftovers)
[ "$1" -eq 0 ] && [ "$2" -eq 0 ] || fail "after system stop, $1 ports still listen and $2 installation processes still run"
"$HOME/.local/bin/system" start >"$OUT/start.log" 2>&1 || fail "system start after stop failed; see $OUT/start.log"
echo "clean-machine-eval: terminal steps passed. Next: the journey's browser steps against $studio."
