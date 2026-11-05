#!/bin/sh
# Boot exactly one owner-prepared generation of the thread minion.
# The external lifecycle owner uploads boot/ after each provider start. A consumed
# boot is never reused, so a restarted sandbox waits for its new generation binding.
set -eu
umask 077
agent=${1:-/usr/local/bin/system-agent}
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
# Coding credentials are gateway references. Client wrappers prepare any
# nonsecret client files at launch; no sign-in blob is uploaded by the owner.
mkdir -p /sandbox/.coding/codex-home && chmod 700 /sandbox/.coding /sandbox/.coding/codex-home
set -a
. "$state/current/minion.env"
set +a
# The project's GitHub repositories persist in the thread environment: cloned on
# the first boot, fetched on later ones. git only ever sees credential
# placeholders; the gateway substitutes the member's token (to push as them) or
# the project's installation token (clone and fetch only).
if [ -n "${SYSTEM_REPOSITORIES:-}" ]; then
  GIT_CONFIG_GLOBAL=/sandbox/.coding/gitconfig
  export GIT_CONFIG_GLOBAL
  mkdir -p /sandbox/.coding /sandbox/repos
  git config --global credential.helper \
    '!f() { test "$1" = get || exit 0; echo username=x-access-token; echo "password=${GITHUB_USER_TOKEN:-$GITHUB_INSTALLATION_TOKEN}"; }; f'
  git config --global init.defaultBranch main
  if [ -n "${SYSTEM_GIT_AUTHOR_NAME:-}" ]; then
    git config --global user.name "$SYSTEM_GIT_AUTHOR_NAME"
    git config --global user.email "$SYSTEM_GIT_AUTHOR_EMAIL"
  fi
  for entry in $SYSTEM_REPOSITORIES; do
    name=${entry%%:*}
    branch=${entry#*:}
    dir=/sandbox/repos/${name#*/}
    if [ -d "$dir/.git" ]; then
      git -C "$dir" fetch --quiet origin || echo "fetching $name failed" >&2
    else
      git clone --quiet --branch "$branch" "https://github.com/$name.git" "$dir" \
        || echo "cloning $name failed" >&2
    fi
  done
fi
# Our Git uses the repository-scoped bearer placeholder supplied by OpenShell.
# Neither a merge credential nor a real token is part of this boot document.
# The placeholder never enters git config: `git config --list` output reaches the
# model, and a placeholder in a model request body is refused by the proxy. A git
# credential helper reads it at run time instead. Our Git accepts the token as a
# Basic password, and the gateway substitutes the placeholder in that header.
# our-git:begin
if [ -n "${SYSTEM_OUR_GIT_REPOSITORIES:-}" ]; then
  : "${OUR_GIT_TOKEN:?Our Git credential is unavailable}"
  GIT_CONFIG_GLOBAL=/sandbox/.coding/gitconfig
  export GIT_CONFIG_GLOBAL
  mkdir -p /sandbox/.coding /sandbox/repos
  # Coding sessions do not inherit OUR_GIT_TOKEN; the helper falls back to this file.
  printf '%s' "$OUR_GIT_TOKEN" > /sandbox/.coding/our-git-token
  chmod 600 /sandbox/.coding/our-git-token
  printf '%s\n' "$SYSTEM_OUR_GIT_REPOSITORIES" | while IFS='|' read -r name branch remote; do
    dir=/sandbox/repos/${name#*/}
    # An empty value resets helpers inherited from other sections (the GitHub one).
    git config --global --replace-all "credential.$remote.helper" ''
    git config --global --add "credential.$remote.helper" \
      '!f() { test "$1" = get || exit 0; echo username=x; echo "password=${OUR_GIT_TOKEN:-$(cat /sandbox/.coding/our-git-token)}"; }; f'
    git config --global "credential.$remote.useHttpPath" true
    if [ -d "$dir/.git" ]; then
      [ "$(git -C "$dir" remote get-url origin)" = "$remote" ] || {
        echo "Our Git repository does not match the retained checkout" >&2
        exit 1
      }
      # Earlier boots stored the placeholder in the repository config; remove it.
      if git -C "$dir" config --local --get-all "http.$remote.extraHeader" | grep -q 'openshell:resolve:'; then
        git -C "$dir" config --local --unset-all "http.$remote.extraHeader"
      fi
      git -C "$dir" -c http.followRedirects=false fetch --quiet origin
    else
      git -c http.followRedirects=false clone --quiet --branch "$branch" "$remote" "$dir"
    fi
    git -C "$dir" config http.followRedirects false
    git -C "$dir" config user.name "${SYSTEM_GIT_AUTHOR_NAME:-System delivery}"
    git -C "$dir" config user.email "${SYSTEM_GIT_AUTHOR_EMAIL:-delivery@localhost}"
    if [ -n "${SYSTEM_SOURCE_BRANCH:-}" ]; then
      if git -C "$dir" show-ref --verify --quiet "refs/heads/$SYSTEM_SOURCE_BRANCH"; then
        git -C "$dir" switch --quiet "$SYSTEM_SOURCE_BRANCH"
      elif git -C "$dir" show-ref --verify --quiet "refs/remotes/origin/$SYSTEM_SOURCE_BRANCH"; then
        git -C "$dir" switch --quiet --track "origin/$SYSTEM_SOURCE_BRANCH"
      else
        git -C "$dir" switch --quiet --create "$SYSTEM_SOURCE_BRANCH" "origin/$branch"
      fi
    fi
  done
fi
# our-git:end
# A replacement sandbox continues from the thread's last code checkpoint, which
# the owner placed in this boot. Restore only writes into pristine clones and an
# absent application, and reports to /sandbox/.coding/restore.json; a failed
# restore is reported there, never fatal.
if [ -d "$state/current/code" ]; then
  "$agent" code-restore "$state/current/code" || echo "code checkpoint restore failed" >&2
fi
# A project snapshot keeps its dependency caches (CARGO_HOME, npm's cache) in the
# image under /usr/local/share/system-minion/seed, mirroring /sandbox. On hosted Kata
# /sandbox is an empty persistent volume mounted over the image, so nothing the image
# holds there is visible; the sandbox filesystem policy also admits writes only to
# /sandbox and /tmp. Each entry is copied into /sandbox once (a retained
# environment keeps its own, possibly grown, cache) through a temporary name, so an
# interrupted copy is never taken for a cache. The copy is synchronous: cargo and npm
# do not reliably tolerate a half-copied cache, so the agent starts after it. GNU cp
# (the Ubuntu base) shares blocks where the volume supports it (--reflink=auto) and
# copies bytes otherwise.
#
# The Cargo seed holds the crate archives of every workspace the snapshot knows.
# A thread copies only the archives that the Cargo.lock files of its clones (above)
# name; cargo downloads any other crate from crates.io as usual. Extracted sources
# (registry/src, git/checkouts) are never copied: cargo re-creates them offline.
seed_copy() {
  cp -R --reflink=auto --preserve=mode,timestamps "$@"
}
# name-version.crate of every crates.io package in the clones' Cargo.lock files.
cloned_crates() {
  find /sandbox/repos -name Cargo.lock -not -path '*/target/*' -not -path '*/node_modules/*' \
    -exec awk '/^\[\[package\]\]/ { n = ""; v = "" }
      /^name = / { n = $3 } /^version = / { v = $3 }
      /^source = "(registry|sparse)\+/ { gsub(/"/, "", n); gsub(/"/, "", v); print n "-" v ".crate" }' {} + \
    2>/dev/null | sort -u
}
# Copy the Cargo seed $1 into the new directory $2, keeping only the cloned crates.
seed_cargo() {
  mkdir -p "$2/registry" || return 1
  for entry in "$1"/.[!.]* "$1"/* "$1"/registry/*; do
    [ -e "$entry" ] || continue
    case ${entry#"$1"/} in
      registry | registry/cache | registry/src | git) continue ;;
      registry/*) seed_copy "$entry" "$2/registry/" || return 1 ;;
      *) seed_copy "$entry" "$2/" || return 1 ;;
    esac
  done
  if [ -d "$1/git/db" ]; then
    mkdir -p "$2/git" && seed_copy "$1/git/db" "$2/git/" || return 1
  fi
  crates=$(cloned_crates)
  for dir in "$1"/registry/cache/*/; do
    [ -d "$dir" ] || continue
    out=$2/registry/cache/$(basename "$dir")
    mkdir -p "$out" || return 1
    for crate in $crates; do
      [ ! -f "$dir$crate" ] || seed_copy "$dir$crate" "$out/" || return 1
    done
  done
}
if [ -d /usr/local/share/system-minion/seed ]; then
  for seed in /usr/local/share/system-minion/seed/.[!.]* /usr/local/share/system-minion/seed/*; do
    [ -e "$seed" ] || continue
    target=/sandbox/${seed##*/}
    [ -e "$target" ] && continue
    rm -rf "$target.seeding"
    if [ "${seed##*/}" = .cargo ]; then
      seed_cargo "$seed" "$target.seeding"
    else
      seed_copy "$seed" "$target.seeding"
    fi && mv "$target.seeding" "$target" || echo "seeding $target failed" >&2
  done
fi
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
# The example application persists in the thread environment after first
# preparation (or its restore). It is a local git repository, so a project without GitHub
# repositories still delivers on a branch with reviewable commits.
if [ -d /usr/local/share/system-minion/app ] && [ ! -d /sandbox/app ]; then
  # Keep file times: a prepared build (a warm target/) looks stale to cargo after a plain copy.
  cp -R --preserve=mode,timestamps /usr/local/share/system-minion/app /sandbox/app
  git -C /sandbox/app init --quiet --initial-branch=main
  git -C /sandbox/app add -A
  git -C /sandbox/app -c user.name=System -c user.email=system@localhost \
    commit --quiet -m "Example application"
fi
SYSTEM_MINION_CONFIG="$state/current/binding.json"
SYSTEM_AGENT_INTERNAL_SECRET=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')
SYSTEM_AGENT_PROFILE=${SYSTEM_AGENT_PROFILE:-local}
# Native calls keep Studio model budgets for local providers too.
SYSTEM_AGENT_NATIVE_BUDGETS=${SYSTEM_AGENT_NATIVE_BUDGETS:-1}
# The model profile this image was compiled for (build arguments MODEL_PROVIDER/MODEL_ID).
. /usr/local/share/system-minion/model.env
SYSTEM_AGENT_SANDBOX_BACKEND=process
SYSTEM_OBSERVATION_SPOOL="$state/observations"
ADAM_FROZEN_ARTIFACTS=1
ADAM_COMPATIBLE_DEPLOYMENTS_JSON='[]'
export SYSTEM_MINION_CONFIG SYSTEM_AGENT_INTERNAL_SECRET SYSTEM_AGENT_PROFILE SYSTEM_AGENT_NATIVE_BUDGETS \
  SYSTEM_AGENT_MODEL_PROVIDER SYSTEM_AGENT_MODEL_ID SYSTEM_AGENT_SANDBOX_BACKEND \
  SYSTEM_OBSERVATION_SPOOL ADAM_FROZEN_ARTIFACTS ADAM_COMPATIBLE_DEPLOYMENTS_JSON
"$agent" system-relay &
relay_pid=$!
"$agent" serve --cwd /sandbox --bind 127.0.0.1:18785 \
  --public-url "$ADAM_PUBLIC_URL" --no-schedules &
agent_pid=$!
trap 'kill "$agent_pid" "$relay_pid" 2>/dev/null || true' EXIT INT TERM
wait "$agent_pid"
