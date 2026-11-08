#!/usr/bin/env bash
# Proves both repository blocks of thread-minion/entry.sh point origin/HEAD at the
# branch the thread clones (Studio's base branch), not the remote's default, on
# the first boot and on every later one. walkthrough_base and code_checkpoint read
# refs/remotes/origin/HEAD as that branch.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
entry="$here/../server/examples/thread-minion/entry.sh"
work="$(mktemp -d "${TMPDIR:-/tmp}/base-branch-entry.XXXXXX")"
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
g() { git -c user.name=t -c user.email=t@t "$@"; }

# A remote whose default branch is main, with develop forked from it; main moves on
# after the fork, so the two branches give different fork points.
git init -q --initial-branch=main "$work/src"
g -C "$work/src" commit -q --allow-empty -m first
g -C "$work/src" branch develop
g -C "$work/src" commit -q --allow-empty -m main-moves-on
g -C "$work/src" switch -q develop
g -C "$work/src" commit -q --allow-empty -m develop-work
g -C "$work/src" switch -q main
git clone -q --bare "$work/src" "$work/org/project.git"
develop="$(git -C "$work/src" rev-parse develop)"
mkdir -p "$work/home"

block() {
  sed -n "/^# $1:begin\$/,/^# $1:end\$/p" "$entry" | sed "s|/sandbox|$work/sandbox|g" > "$work/$1.sh"
  test -s "$work/$1.sh" || fail "$1 block not found in entry.sh"
}
# The thread's work: a commit on top of what it cloned. Its Before base is origin/HEAD's fork point.
check() {
  local dir="$work/sandbox/repos/project"
  test "$(git -C "$dir" symbolic-ref refs/remotes/origin/HEAD)" = refs/remotes/origin/develop \
    || fail "$1: origin/HEAD is $(git -C "$dir" symbolic-ref refs/remotes/origin/HEAD), not origin/develop"
  test "$(git -C "$dir" merge-base HEAD origin/HEAD)" = "$develop" || fail "$1: fork point is not develop's"
}
# A checkout an earlier image cloned: origin/HEAD follows the remote's default.
earlier_image() { git -C "$work/sandbox/repos/project" remote set-head origin main; }

# 1. GitHub repositories; github.com is redirected to the local remote.
block github
run_github() {
  env -i PATH="$PATH" HOME="$work/home" GIT_CONFIG_COUNT=1 \
    GIT_CONFIG_KEY_0="url.file://$work/.insteadOf" GIT_CONFIG_VALUE_0=https://github.com/ \
    SYSTEM_REPOSITORIES="org/project:develop" sh -eu "$work/github.sh"
}
run_github
check "GitHub clone"
g -C "$work/sandbox/repos/project" commit -q --allow-empty -m thread-work
check "GitHub clone with work"
earlier_image
run_github
check "GitHub fetch"

# 2. Our Git repositories.
rm -rf "$work/sandbox"
block our-git
run_our_git() {
  env -i PATH="$PATH" HOME="$work/home" OUR_GIT_TOKEN=placeholder \
    SYSTEM_OUR_GIT_REPOSITORIES="org/project|develop|$work/org/project.git" sh -eu "$work/our-git.sh"
}
run_our_git
check "Our Git clone"
earlier_image
run_our_git
check "Our Git fetch"
echo "ok: origin/HEAD follows the cloned base branch on every boot"
