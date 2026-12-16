#!/bin/sh
# Boot exactly one owner-prepared generation of a thread minion or team workspace.
#
# The lifecycle owner delivers this entry with the installed release's agent: the
# sandbox command (`BOOTSTRAP` in apps/agent/src/sandbox_owner/agent_bundle.rs) waits for the
# owner to place the agent in /sandbox/.system-agent, verifies it against its digest and
# runs `entry.sh thread` or `entry.sh workspace` from there. Images that still carry
# their own agent run this file baked in as /usr/local/bin/system-minion-entry, with
# the agent path (or nothing) as its argument.
#
# The owner uploads boot/ after it starts this sandbox: binding.json first, the ready
# marker (the generation) last. boot/ persists across restarts, so a whole boot already
# here at start is an earlier generation's upload that no entry consumed: it is
# discarded (by the bootstrap for a delivered agent, before the owner delivers; here
# for a baked one), and this start waits for the binding uploaded for it. (Files an
# aborted upload left are overwritten, not removed.) The agent reports the binding it
# loaded on its minion health route; the owner reports a generation ready only when the
# binding moved into current/binding.json is its own.
set -eu
umask 077
# Step timing: one stderr line per phase, `step_timing entry step=<name> elapsed_ms=<n>`,
# so the container log shows where a start spends its time. Logging only.
now_ms() {
  t=$(date +%s%3N 2>/dev/null) || t=
  case $t in '' | *[!0-9]*) t=$(($(date +%s) * 1000)) ;; esac
  echo "$t"
}
t_start=$(now_ms)
t_last=$t_start
mark() {
  t_now=$(now_ms)
  echo "step_timing entry step=$1 elapsed_ms=$((t_now - t_last)) total_ms=$((t_now - t_start))" >&2
  t_last=$t_now
}
case "${1:-}" in
  thread | workspace)
    role=$1
    # The image's /usr/local/bin/system-agent runs the delivered agent beside this
    # entry as its child, so the sandbox policy's binary rules still name that path.
    bundle=$(cd "$(dirname "$0")/.." && pwd)
    agent=/usr/local/bin/system-agent
    ;;
  *)
    role=
    bundle=/usr/local/share/system-minion
    agent=${1:-/usr/local/bin/system-agent}
    ;;
esac
state=/sandbox/.system-minion
mkdir -p "$state"
chmod 700 "$state"
# boot:begin
# One whole upload: a ready marker naming the generation of the binding beside it.
# While an upload overwrites an earlier one, its binding is new and its marker old.
whole() {
  [ -f "$state/boot/ready" ] && [ -f "$state/boot/binding.json" ] &&
    grep -q "\"generation\":$(cat "$state/boot/ready")[,}]" "$state/boot/binding.json"
}
if [ -z "${role:-}" ] && whole; then rm -rf "$state/boot"; fi
# A short poll: the owner writes the ready marker last, and this start proceeds on it.
until whole; do sleep 0.2 2>/dev/null || sleep 1; done
rm -rf "$state/current"
mv "$state/boot" "$state/current"
chmod 700 "$state/current"
# boot:end
mark wait_boot_upload
# The delivered agent's compiled definitions: Delivery for a thread, Discovery for the
# team workspace. They belong to the agent, so each start replaces the previous ones;
# the rest of /sandbox/.adam (sessions and other runtime state) is kept.
if [ -n "$role" ]; then
  definitions=$bundle/discovery
  [ "$role" = thread ] && definitions=$bundle/delivery
  mkdir -p /sandbox/.adam
  for part in compile discovery; do
    if [ -e "/sandbox/.adam/$part" ]; then
      chmod -R u+w "/sandbox/.adam/$part"
      rm -rf "/sandbox/.adam/$part"
    fi
    cp -R "$definitions/$part" "/sandbox/.adam/$part"
    chmod -R u+w "/sandbox/.adam/$part"
  done
fi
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
# The thread's media (images, short videos, change evidence), read-only. The delivery
# run refreshes it in place when a member's message reaches the session.
if [ -d "$state/current/media" ]; then
  for old in /sandbox/media /sandbox/media.old /sandbox/.media-next; do
    if [ -d "$old" ]; then
      chmod -R u+w "$old"
      rm -rf "$old"
    fi
  done
  mv "$state/current/media" /sandbox/media
  find /sandbox/media -type d -exec chmod 555 {} +
  find /sandbox/media -type f -exec chmod 444 {} +
fi
find "$state/current" -maxdepth 1 -type f -exec chmod 600 {} +
mark definitions_and_knowledge
# Coding credentials are gateway references. Client wrappers prepare any
# nonsecret client files at launch; no sign-in blob is uploaded by the owner.
mkdir -p /sandbox/.coding/codex-home && chmod 700 /sandbox/.coding /sandbox/.coding/codex-home
set -a
. "$state/current/minion.env"
set +a
export SYSTEM_MINION_CONFIG="$state/current/binding.json"
# SQLite spills a large checkpoint or a large write's statement journal to a temp file,
# even when its database is writable. Its default /var/tmp is outside the sandbox's
# writable paths, so the write fails with "unable to open database file" and the agent's
# workflow store cannot finish a turn step. This is the only place SQLITE_TMPDIR is set.
# sqlite:begin
SQLITE_TMPDIR=/sandbox/.adam/sqlite-tmp
mkdir -p "$SQLITE_TMPDIR"
chmod 700 "$SQLITE_TMPDIR"
export SQLITE_TMPDIR
# sqlite:end
# Recovery uses the same repository authorization as a regular checkout.
"$agent" system-relay &
relay_pid=$!
agent_pid=
trap 'kill ${agent_pid:+"$agent_pid"} "$relay_pid" 2>/dev/null || true' EXIT INT TERM
mark env_and_relay
# Only previously requested checkouts needed by recovery are placed by the owner.
if [ -f "$state/current/repositories.json" ]; then
  "$agent" source-restore "$state/current/repositories.json" ||
    echo "A repository could not be prepared for code recovery" >&2
fi
mark source_restore
# A replacement sandbox continues from the thread's last code checkpoint, which
# the owner placed in this boot. Restore only writes into pristine clones and an
# absent application, and reports to /sandbox/.coding/restore.json; a failed
# restore is reported there, never fatal.
if [ -d "$state/current/code" ]; then
  "$agent" code-restore "$state/current/code" || echo "code checkpoint restore failed" >&2
fi
mark code_restore
# Package-manager toolchain seeds belong to the standard image.
if [ -d /usr/local/share/system-minion/seed/.corepack ] && [ ! -e /sandbox/.corepack ]; then
  cp -R /usr/local/share/system-minion/seed/.corepack /sandbox/.corepack
fi
mark corepack_seed
# The image's Rust toolchain is read-only, but RUSTUP_HOME is /sandbox/.rustup (see
# DEFAULTS in apps/agent/src/sandbox_env.rs) so rust-toolchain.toml channels install
# there. Link the image's toolchains in and make its own the default on every boot, so
# an image update moves the default with it; links into an older image are removed.
# Rustup never updates itself here. A failure leaves Rust usable through a pinned
# channel and is never fatal.
rust=/usr/local/toolchains/rust
if [ -d "$rust/rustup/toolchains" ]; then
  mkdir -p /sandbox/.rustup/toolchains
  find /sandbox/.rustup/toolchains -maxdepth 1 -type l ! -exec test -e {} \; -delete
  for toolchain in "$rust"/rustup/toolchains/*; do
    ln -sfn "$toolchain" "/sandbox/.rustup/toolchains/${toolchain##*/}"
  done
  default=$(sed -n 's/^default_toolchain = "\(.*\)"/\1/p' "$rust/rustup/settings.toml")
  RUSTUP_HOME=/sandbox/.rustup CARGO_HOME=/sandbox/.cargo sh -c \
    "rustup default '$default' && rustup set auto-self-update disable && rustup set profile minimal" \
    >/dev/null 2>&1 || echo "linking the image's Rust toolchain failed" >&2
fi
mark rust_toolchain
# Migration for retained environments: an earlier snapshot recipe vendored every crate
# into /sandbox/.cargo and wrote a global cargo config with a source replacement and
# `[net] offline = true`. The seed is skipped for such an environment, so that config
# would keep cargo offline forever. Move it aside only when it is exactly that
# generated config (vendor directory and offline setting); other configs stay.
cargo_config=/sandbox/.cargo/config.toml
if [ -f "$cargo_config" ] && grep -qx 'offline = true' "$cargo_config" \
  && grep -qF 'directory = "/sandbox/.cargo/vendor"' "$cargo_config"; then
  mv "$cargo_config" "$cargo_config.pre-snapshot" \
    && echo "moved the offline vendored cargo config to $cargo_config.pre-snapshot" >&2
fi
# The image's thread defaults for Cargo (see sandboxes/environments/Dockerfile), when
# CARGO_HOME has no config of its own yet. A seeded or edited config is kept.
if [ ! -e "$cargo_config" ] && [ -f /usr/local/share/system-minion/cargo-config.toml ]; then
  mkdir -p /sandbox/.cargo && cp /usr/local/share/system-minion/cargo-config.toml "$cargo_config" \
    || echo "writing $cargo_config failed" >&2
fi
mark cargo_config
# Restore verified project dependencies before any coding session or installer runs.
if [ -f "$state/current/dependencies/index.json" ]; then
  python3 /usr/local/lib/system/dependency-preparation/preparation.py restore-boot \
    --boot "$state/current/dependencies" --sandbox /sandbox \
    || echo "dependency preparation unavailable; installing normally" >&2
fi
mark dependencies_restore
# The example application persists in the thread environment after first
# preparation (or its restore). It is a local git repository, so a project without GitHub
# repositories still delivers on a branch with reviewable commits.
if [ "$role" != workspace ] && [ -d "$bundle/app" ] && [ ! -d /sandbox/app ]; then
  # Keep file times: a prepared build (a warm target/) looks stale to cargo after a plain copy.
  cp -R --preserve=mode,timestamps "$bundle/app" /sandbox/app
  chmod -R u+w /sandbox/app
  git -C /sandbox/app init --quiet --initial-branch=main
  git -C /sandbox/app add -A
  git -C /sandbox/app -c user.name=System -c user.email=system@localhost \
    commit --quiet -m "Example application"
fi
mark example_app
SYSTEM_AGENT_INTERNAL_SECRET=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
SYSTEM_AGENT_PROFILE=${SYSTEM_AGENT_PROFILE:-local}
# Native calls keep Studio model budgets for local providers too.
SYSTEM_AGENT_NATIVE_BUDGETS=${SYSTEM_AGENT_NATIVE_BUDGETS:-1}
# The AWS owner can select the broker's Particle-1 binding. Keep that exact
# relay selection when starting a sandbox from its shared Bedrock bundle.
relay_particle=0
if [ "${SYSTEM_AGENT_MODEL_BROKER_RELAY:-}" = 1 ] &&
   [ "${SYSTEM_AGENT_MODEL_PROVIDER:-}" = openrouter ] &&
   [ "${SYSTEM_AGENT_MODEL_ID:-}" = particle-ai/particle-1 ]; then
  relay_particle=1
fi
. "$bundle/model.env"
if [ "$relay_particle" = 1 ] && [ "$SYSTEM_AGENT_MODEL_PROVIDER" = bedrock ]; then
  SYSTEM_AGENT_MODEL_PROVIDER=openrouter
  SYSTEM_AGENT_MODEL_ID=particle-ai/particle-1
fi
SYSTEM_AGENT_SANDBOX_BACKEND=process
ADAM_FROZEN_ARTIFACTS=1
# Preserve the operator-reviewed list supplied by the lifecycle owner.
ADAM_COMPATIBLE_DEPLOYMENTS_JSON="${ADAM_COMPATIBLE_DEPLOYMENTS_JSON-[]}"
export SYSTEM_AGENT_INTERNAL_SECRET SYSTEM_AGENT_PROFILE SYSTEM_AGENT_NATIVE_BUDGETS \
  SYSTEM_AGENT_MODEL_PROVIDER SYSTEM_AGENT_MODEL_ID SYSTEM_AGENT_SANDBOX_BACKEND \
  ADAM_FROZEN_ARTIFACTS ADAM_COMPATIBLE_DEPLOYMENTS_JSON SQLITE_TMPDIR
mark env_before_serve
# run:begin
# The agent writes why it cannot start to SYSTEM_AGENT_START_FAILURE. When it stops, its
# exit status and that cause go to current/stopped. The owner reads that file while it
# waits for this generation to serve, and reports the cause at once (boot::AgentStopped).
SYSTEM_AGENT_START_FAILURE=$state/current/start-failure
export SYSTEM_AGENT_START_FAILURE
"$agent" serve --cwd /sandbox --bind 127.0.0.1:18785 \
  --public-url "$ADAM_PUBLIC_URL" --no-schedules &
agent_pid=$!
status=0
wait "$agent_pid" || status=$?
{ echo "exit status $status"; cat "$SYSTEM_AGENT_START_FAILURE" 2>/dev/null || true; } \
  >"$state/current/stopped.part" &&
  mv "$state/current/stopped.part" "$state/current/stopped" || true
exit "$status"
# run:end
