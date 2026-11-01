#!/bin/sh
# Boot exactly one owner-prepared generation of the thread minion.
# The external lifecycle owner uploads boot/ after each provider start. A consumed
# boot is never reused, so a restarted sandbox waits for its new generation binding.
set -eu
umask 077
# The prepared binding selects Discovery or Delivery in the same runtime.
agent=${1:-/usr/local/bin/system-agent}
case "$agent" in
  chief|minion)
    runtime=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
    role=$agent
    agent="$runtime/bin/system-agent"
    if [ "$role" = chief ]; then SYSTEM_AGENT_ROLE=discovery; else SYSTEM_AGENT_ROLE=delivery; fi
    export SYSTEM_AGENT_ROLE
    rm -rf /sandbox/.adam
    cp -R "$runtime/$role/.adam" /sandbox/.adam
    PATH="$runtime/bin:$PATH"
    export PATH
    ;;
esac
state=/sandbox/.system-minion
mkdir -p "$state/observations"
chmod 700 "$state" "$state/observations"
while [ ! -f "$state/boot/ready" ]; do sleep 1; done
rm -rf "$state/current"
mv "$state/boot" "$state/current"
chmod 700 "$state/current"
# Knowledge the delegation bound, at its exact revision, read-only for this generation.
if [ -d "$state/current/knowledge" ]; then
  if [ -d /sandbox/knowledge ]; then
    chmod -R u+w /sandbox/knowledge
    rm -rf /sandbox/knowledge
  fi
  mv "$state/current/knowledge" /sandbox/knowledge
  find /sandbox/knowledge -type d -exec chmod 555 {} +
  find /sandbox/knowledge -type f -exec chmod 444 {} +
fi
find "$state/current" -maxdepth 1 -type f -exec chmod 600 {} +
# Application source persists in the thread environment after first preparation.
if [ -d /usr/local/share/system-minion/app ] && [ ! -d /sandbox/app ]; then
  cp -R /usr/local/share/system-minion/app /sandbox/app
fi
# A member's Codex sign-in (when provided for this generation) reaches only Codex.
mkdir -p /sandbox/.coding/codex-home && chmod 700 /sandbox/.coding /sandbox/.coding/codex-home
if [ -f "$state/current/codex-auth.json" ]; then
  mv "$state/current/codex-auth.json" /sandbox/.coding/codex-home/auth.json
  chmod 600 /sandbox/.coding/codex-home/auth.json
fi
set -a
. "$state/current/minion.env"
set +a
SYSTEM_MINION_CONFIG="$state/current/binding.json"
SYSTEM_AGENT_INTERNAL_SECRET=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
SYSTEM_AGENT_PROFILE=${SYSTEM_AGENT_PROFILE:-local}
SYSTEM_AGENT_MODEL_PROVIDER=vertex
SYSTEM_AGENT_MODEL_ID=gemini-4-argon
SYSTEM_AGENT_SANDBOX_BACKEND=process
SYSTEM_OBSERVATION_SPOOL="$state/observations"
ADAM_FROZEN_ARTIFACTS=1
ADAM_COMPATIBLE_DEPLOYMENTS_JSON='[]'
export SYSTEM_MINION_CONFIG SYSTEM_AGENT_INTERNAL_SECRET SYSTEM_AGENT_PROFILE \
  SYSTEM_AGENT_MODEL_PROVIDER SYSTEM_AGENT_MODEL_ID SYSTEM_AGENT_SANDBOX_BACKEND \
  SYSTEM_OBSERVATION_SPOOL ADAM_FROZEN_ARTIFACTS ADAM_COMPATIBLE_DEPLOYMENTS_JSON
"$agent" system-relay &
relay_pid=$!
"$agent" serve --cwd /sandbox --bind 127.0.0.1:18785 \
  --public-url "$ADAM_PUBLIC_URL" --no-schedules &
agent_pid=$!
trap 'kill "$agent_pid" "$relay_pid" 2>/dev/null || true' EXIT INT TERM
wait "$agent_pid"
