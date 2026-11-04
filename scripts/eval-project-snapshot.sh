#!/usr/bin/env bash
# Eval: per-project sandbox snapshots, end to end on a local `cargo dev` stack.
#
#   scripts/eval-project-snapshot.sh --build-only   E1, E7 (docker only; stack not needed)
#   (operator restarts `cargo dev up`, so access.json gains project_placements)
#   scripts/eval-project-snapshot.sh --live         E2-E6, E8 (needs the running stack)
#
# Inputs (environment):
#   PROJECT        project uuid that has the snapshot            (required)
#   OTHER_PROJECT  project uuid without a snapshot, with a team workspace (optional; E5 is skipped without it)
#   REPO           project source (default examples/local-projects/notes)
#   SUPABUILD_DEV_SLOT  the cargo dev stack slot (default 0); sets the defaults below
#   STATE          dev state dir (default ~/.local/share/supabuild/dev, dev-<n> in slot n)
#   ORIGIN         Studio web origin (default http://localhost:28765, +n*1000 in slot n)
#   PROJECT_THREAD / OTHER_THREAD
#                  thread uuids you already started (for example from the UI) in each project.
#                  When set, the script does not start work itself and only observes them.
#   DELEGATE_PROMPT  message sent to Chief to cause a delivery thread (see request_thread)
#   WAIT_SECONDS   longest wait for a thread to become ready (default 900)
#   TEST_DATABASE_URL  isolated PostgreSQL for the Studio half of E6 (optional)
#
# It creates threads only through the real Studio API. It never deletes anything: the
# threads and sandboxes it caused are printed at the end for you to retire.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# packages/system/src/dev/layout.rs Slot: slot n adds n*1000 to ports and -n to names.
SLOT="${SUPABUILD_DEV_SLOT:-0}"
case "$SLOT" in [0-9]) ;; *) echo "SUPABUILD_DEV_SLOT must be 0-9" >&2; exit 2 ;; esac
slot_name() { if [ "$SLOT" = 0 ]; then printf '%s' "$1"; else printf '%s-%s' "$1" "$SLOT"; fi; }
STATE="${STATE:-$HOME/.local/share/supabuild/$(slot_name dev)}"
REPO="${REPO:-examples/local-projects/notes}"
case "$REPO" in /*) ;; *) REPO="$ROOT/$REPO" ;; esac
ORIGIN="${ORIGIN:-http://localhost:$((28765 + SLOT * 1000))}"
WAIT_SECONDS="${WAIT_SECONDS:-900}"
PROJECT="${PROJECT:-}"
OTHER_PROJECT="${OTHER_PROJECT:-}"
PROJECT_THREAD="${PROJECT_THREAD:-}"
OTHER_THREAD="${OTHER_THREAD:-}"
DELEGATE_PROMPT="${DELEGATE_PROMPT:-Start a delivery thread now to run the tests of this project and report the result. Use the accepted scope for this project.}"
JOURNAL="$STATE/owner-journal.jsonl"
OPENSHELL="$STATE/bin/0.1.6-system.1/openshell"
GATEWAY="$(slot_name supabuild-dev)"   # layout.rs Slot::gateway
TENANT="$(slot_name local-team)"       # layout.rs Slot::tenant
TIMINGS="$STATE/eval-project-snapshot.timings"

CYAN=$'\033[36m'; GREEN=$'\033[32m'; RED=$'\033[31m'; DIM=$'\033[2m'; OFF=$'\033[0m'
RESULTS=()          # "E<n>|PASS/FAIL|evidence"
CREATED_THREADS=()  # for the final report
FAILED=0
SCRATCH="$(mktemp -d)"
COOKIES="$SCRATCH/cookies"
E7_FILE=""; E7_BACKUP=""
THREAD=""; CSRF=""; ORG=""

header() { printf '\n%s▶ %s%s\n' "$CYAN" "$1" "$OFF"; }
# stderr: several callers return their result on stdout.
waiting() { printf '%s… waiting for %s%s\n' "$DIM" "$1" "$OFF" >&2; }
pass() { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$2"; RESULTS+=("$1|PASS|$2"); }
skip() { printf '%sSKIP%s %s\n' "$DIM" "$OFF" "$2"; RESULTS+=("$1|SKIP|$2"); }
fail() { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$2"; RESULTS+=("$1|FAIL|$2"); FAILED=1; }
die() { printf '%s%s%s\n' "$RED" "$1" "$OFF" >&2; exit 2; }
need() { command -v "$1" >/dev/null || die "$1 is required"; }
record_time() { printf '%s=%s\n' "$1" "$2" >>"$TIMINGS"; }
read_time() { { grep "^$1=" "$TIMINGS" 2>/dev/null || true; } | tail -1 | cut -d= -f2-; }

cleanup() {
  if [ -n "$E7_FILE" ] && [ -f "$E7_BACKUP" ]; then
    cp "$E7_BACKUP" "$E7_FILE"
    printf '%sreverted %s%s\n' "$DIM" "$E7_FILE" "$OFF"
  fi
  rm -rf "$SCRATCH"
}
trap cleanup EXIT

summary() {
  printf '\n%s== Summary ==%s\n' "$CYAN" "$OFF"
  local row id verdict evidence
  for row in "${RESULTS[@]}"; do
    IFS='|' read -r id verdict evidence <<<"$row"
    case "$verdict" in
      PASS) printf '%s%-4s PASS%s  %s\n' "$GREEN" "$id" "$OFF" "$evidence" ;;
      SKIP) printf '%s%-4s SKIP%s  %s\n' "$DIM" "$id" "$OFF" "$evidence" ;;
      *) printf '%s%-4s FAIL%s  %s\n' "$RED" "$id" "$OFF" "$evidence" ;;
    esac
  done
  if [ "${#CREATED_THREADS[@]}" -gt 0 ]; then
    printf '\nThreads this run caused (nothing is deleted; retire them yourself):\n'
    printf '  %s\n' "${CREATED_THREADS[@]}"
  fi
  if [ "$FAILED" -ne 0 ]; then
    printf '%sOne or more cases failed.%s\n' "$RED" "$OFF"
    exit 1
  fi
}

# ---------------------------------------------------------------- E1, E7 (build)
cargo_dev_snapshot() { (cd "$ROOT" && cargo dev snapshot "$PROJECT" "$REPO" --allow-dirty 2>&1); }
image_of() { jq -r --arg p "$PROJECT" '.snapshots[]|select(.project==$p)|.image' "$STATE/snapshots.json"; }
layers_of() { docker image inspect --format '{{json .RootFS.Layers}}' "$1"; }

phase_build() {
  [ -n "$PROJECT" ] || die "PROJECT is required"
  need docker; need jq
  : >"$TIMINGS"

  header "E1: snapshot build, then again (second run must say 'snapshot up to date')"
  waiting "docker build of the project image (first run only)"
  local start out1 out2 secs
  start=$SECONDS
  if ! out1="$(cargo_dev_snapshot)"; then
    printf '%s\n' "$out1"; fail E1 "first snapshot build failed"; return 0
  fi
  secs=$((SECONDS - start)); record_time e1_build_seconds "$secs"
  printf '%s\n' "$out1" | tail -5
  if ! out2="$(cargo_dev_snapshot)"; then
    printf '%s\n' "$out2"; fail E1 "second snapshot run failed"; return 0
  fi
  printf '%s\n' "$out2" | tail -3
  if grep -q 'snapshot up to date' <<<"$out2" && [ -s "$STATE/snapshots.json" ]; then
    pass E1 "second run: $(grep 'snapshot up to date' <<<"$out2" | head -1) (first run ${secs}s)"
  else
    fail E1 "second run did not print 'snapshot up to date'"
  fi
  printf '%sNow restart "cargo dev up" so access.json gets project_placements, then run --live.%s\n' "$DIM" "$OFF"

  e7
}

# E7 runs in the build phase: it needs only docker, and a rebuild after the stack
# starts would move the registry image under the running stack.
e7() {
  header "E7: change a source file, rebuild; dependency layers must come from cache"
  local before after file shared total start secs
  before="$(image_of)"
  file="$(find "$REPO/src" -name '*.rs' | sort | head -1)"
  if [ -z "$file" ]; then fail E7 "no .rs file under $REPO/src"; return 0; fi
  E7_BACKUP="$SCRATCH/e7.backup"; cp "$file" "$E7_BACKUP"; E7_FILE="$file"
  printf '\n// eval-project-snapshot temporary change\n' >>"$file"
  waiting "docker rebuild after the source change"
  start=$SECONDS
  cargo_dev_snapshot | tail -4
  secs=$((SECONDS - start)); record_time e7_rebuild_seconds "$secs"
  after="$(image_of)"
  cp "$E7_BACKUP" "$file"; E7_FILE=""
  if [ "$before" = "$after" ]; then fail E7 "the image did not change after the source change"; return 0; fi
  # Layers identical from the bottom up are layers docker reused instead of rebuilding.
  shared="$(jq -n --argjson a "$(layers_of "$before")" --argjson b "$(layers_of "$after")" \
    '[range(0; ([$a,$b]|map(length)|min)) | select($a[.]==$b[.])] | length')"
  total="$(layers_of "$after" | jq length)"
  if [ "$shared" -ge 1 ] && [ "$shared" -lt "$total" ]; then
    pass E7 "rebuilt in ${secs}s; $shared of $total layers identical to the old image (cached dependency layers); source reverted"
  else
    fail E7 "rebuilt in ${secs}s but shared layers=$shared of $total (expected some, not all)"
  fi
  printf '%sRestoring the registry to the reverted source (cache hit).%s\n' "$DIM" "$OFF"
  cargo_dev_snapshot | tail -2
}

# ---------------------------------------------------------------- live helpers
studio_login() {
  local session
  # The stack's identity service disables smoke sign-in: use the real login form.
  node "$ROOT/scripts/eval-studio-signin.mjs" "$ORIGIN" "$STATE/fixture/logins.json" "$COOKIES" \
    || die "sign-in to $ORIGIN failed (is the stack up?)"
  session="$(curl -fsS -b "$COOKIES" "$ORIGIN/auth/session")"
  CSRF="$(jq -r .csrfToken <<<"$session")"
  ORG="$(jq -r --arg p "$PROJECT" '[.projects[]|select(.id==$p)|.orgId][0] // empty' <<<"$session")"
  [ -n "$ORG" ] || die "PROJECT $PROJECT is not visible to the local founder (see /auth/session .projects)"
}
api() { # method path [curl args]
  local m="$1" p="$2"; shift 2
  curl -fsS -b "$COOKIES" -X "$m" "$ORIGIN$p" -H "X-Studio-CSRF: $CSRF" -H "Origin: $ORIGIN" \
    -H 'Content-Type: application/json' "$@"
}
# Studio answers 503 while an agent session starts; it asks for a retry with the same
# operation ID, so the same request body is resent.
api_retry() { # method path body -> response body
  local out code tries=0
  out="$(mktemp)"
  while :; do
    code="$(curl -sS -o "$out" -w '%{http_code}' -b "$COOKIES" -X "$1" "$ORIGIN$2" \
      -H "X-Studio-CSRF: $CSRF" -H "Origin: $ORIGIN" -H 'Content-Type: application/json' -d "$3")"
    if [ "$code" = 503 ] && [ "$tries" -lt 40 ]; then tries=$((tries + 1)); sleep 15; continue; fi
    [ "${code:0:1}" = 2 ] || { cat "$out" >&2; rm -f "$out"; die "$1 $2 returned $code"; }
    cat "$out"; rm -f "$out"; return 0
  done
}
journal_created() { # since_epoch -> created events since then
  [ -f "$JOURNAL" ] || return 0
  jq -c --argjson t "$1" 'select(.event=="created" and (.at|tonumber)>=$t)' "$JOURNAL"
}
thread_project() { api GET "/api/v1/threads/$1" | jq -r '.projectId // empty'; }

# Real flow: Studio places a thread sandbox only for managed work (team_work.rs
# `external` team.start -> `minion::place_in_tx`), and the only caller that starts such
# work for a user is Chief's `team.delegate` (team_work.rs `delegate`). So open a Chief
# conversation in the project and ask it to delegate. Chief needs an accepted scope
# document in the project; without one it asks for it and no thread appears (then set
# PROJECT_THREAD / OTHER_THREAD to threads you started another way).
request_thread() { # project -> prints thread id
  local project="$1" since conv deadline line tid
  since="$(date +%s)"
  conv="$(api_retry POST /api/v1/conversations \
    "$(jq -n --arg o "$ORG" --arg p "$project" --arg op "eval-snap-conv-$RANDOM$RANDOM" \
      '{orgId:$o,projectId:$p,operationId:$op}')" | jq -r '.id // empty')"
  [ -n "$conv" ] || die "no conversation was created in project $project"
  api_retry POST "/api/v1/conversations/$conv/messages" \
    "$(jq -n --arg t "$DELEGATE_PROMPT" --arg op "eval-snap-msg-$RANDOM$RANDOM" '{operationId:$op,text:$t}')" >/dev/null
  waiting "Chief to delegate a thread in project ${project:0:8} (conversation $conv)"
  deadline=$((SECONDS + WAIT_SECONDS))
  while [ "$SECONDS" -lt "$deadline" ]; do
    while IFS= read -r line; do
      [ -n "$line" ] || continue
      tid="$(jq -r .threadId <<<"$line")"
      if [ "$(thread_project "$tid")" = "$project" ]; then printf '%s' "$tid"; return 0; fi
    done < <(journal_created "$since")
    sleep 5
  done
  return 1
}

wait_ready() { # thread -> prints the ready event line
  local tid="$1" deadline line
  deadline=$((SECONDS + WAIT_SECONDS))
  waiting "thread ${tid:0:8} sandbox to become ready"
  while [ "$SECONDS" -lt "$deadline" ]; do
    line="$(jq -c --arg t "$tid" 'select(.event=="ready" and .threadId==$t)' "$JOURNAL" 2>/dev/null | tail -1)"
    if [ -n "$line" ]; then printf '%s' "$line"; return 0; fi
    sleep 3
  done
  return 1
}

created_of() { jq -c --arg t "$1" 'select(.event=="created" and .threadId==$t)' "$JOURNAL" | tail -1; }

# Mirrors packages/system/src/dev/gateway.rs cli_with: cleared env, the stack's own
# openshell config/state dirs and the tenant workspace.
sbx() { # sandbox-name shell-command
  local name="$1" cmd="$2"
  env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin \
    XDG_CONFIG_HOME="$STATE/config" XDG_STATE_HOME="$STATE/state" \
    OPENSHELL_WORKSPACE="$TENANT" \
    "$OPENSHELL" --color never -g "$GATEWAY" sandbox exec "$name" --no-tty -- sh -c "$cmd" </dev/null
}

obtain_thread() { # project preset-thread label -> sets THREAD
  local project="$1" preset="$2" label="$3"
  if [ -n "$preset" ]; then
    THREAD="$preset"; printf 'using existing %s thread %s\n' "$label" "$THREAD"; return 0
  fi
  THREAD="$(request_thread "$project")" || return 1
  CREATED_THREADS+=("$label thread $THREAD (project $project)")
}

# ---------------------------------------------------------------- live phase
phase_live() {
  [ -n "$PROJECT" ] || die "PROJECT is required"
  need jq; need curl; need node; need docker
  # Chief starts its sandbox sessions from this image; without it no thread is delegated.
  docker image inspect adam-sandbox-base:latest >/dev/null 2>&1 \
    || die "adam-sandbox-base:latest is missing, so Chief cannot run and no thread starts. \
Build it as cargo dev does after PR #437 (sandboxes/native-agent/Dockerfile), then restart the stack"
  [ -x "$OPENSHELL" ] || die "openshell not found at $OPENSHELL"
  [ -f "$JOURNAL" ] || die "no owner journal at $JOURNAL (is the stack up?)"
  studio_login
  local want sb="" created ready ready_secs tpl
  want="snap-$(tr -d '-' <<<"$PROJECT" | tr 'A-F' 'a-f' | cut -c1-14)"

  header "E2: thread in the snapshot project gets template $want and reaches ready"
  if obtain_thread "$PROJECT" "$PROJECT_THREAD" snapshot-project; then
    created="$(created_of "$THREAD")"
    tpl="$(jq -r '.template // empty' <<<"$created")"
    sb="$(jq -r '.sandboxName // empty' <<<"$created")"
    if ready="$(wait_ready "$THREAD")"; then
      ready_secs="$(jq -r .seconds <<<"$ready")"; record_time e2_ready_seconds "$ready_secs"
      if [ "$tpl" = "$want" ]; then
        pass E2 "template=$tpl sandbox=$sb ready in ${ready_secs}s"
      else
        fail E2 "template=${tpl:-none}, expected $want"; sb=""
      fi
    else
      fail E2 "thread did not become ready within ${WAIT_SECONDS}s"; sb=""
    fi
  else
    fail E2 "no thread was created in the project (Chief did not delegate; see request_thread notes)"
  fi

  header "E3: cargo test and release build in /sandbox/app, and cargo test in a clean clone (offline)"
  if [ -n "$sb" ]; then
    local t0 out bout rc=0 brc=0 test_s build_s
    t0=$SECONDS
    out="$(sbx "$sb" 'cd /sandbox/app && cargo test --locked 2>&1')" || rc=$?
    test_s=$((SECONDS - t0)); printf '%s\n' "$out" | tail -8
    t0=$SECONDS
    bout="$(sbx "$sb" 'cd /sandbox/app && cargo build --release --locked 2>&1')" || brc=$?
    printf '%s\n' "$bout" | tail -3
    build_s=$((SECONDS - t0))
    record_time e3_test_seconds "$test_s"; record_time e3_build_seconds "$build_s"
    # A clone has only the tracked files, like a GitHub repository a thread clones into
    # /sandbox/repos: no target/ and no dependencies. It must build offline from the
    # snapshot's caches with a coding session's HOME and the snapshot's sandbox.env.
    # It is cloned beside /sandbox/repos, not into it, so later coding sessions of
    # this thread still start where they would.
    local cout crc=0
    # shellcheck disable=SC2016 # $rc expands inside the sandbox.
    cout="$(sbx "$sb" 'rm -rf /sandbox/.eval-clone && git clone -q /sandbox/app /sandbox/.eval-clone/app \
      && cd /sandbox/.eval-clone/app && mkdir -p /sandbox/.coding/home \
      && set -a && . /etc/system/sandbox.env && set +a \
      && HOME=/sandbox/.coding/home cargo test --locked --offline 2>&1; rc=$?; rm -rf /sandbox/.eval-clone; exit $rc')" || crc=$?
    printf '%s\n' "$cout" | grep -E '^(test result|error)' | head -2
    if [ "$rc" -eq 0 ] && [ "$brc" -eq 0 ] && [ "$crc" -eq 0 ] \
      && grep -q 'test result: ok. 4 passed' <<<"$out" && grep -q 'test result: ok. 4 passed' <<<"$cout"; then
      pass E3 "test result: ok. 4 passed in /sandbox/app and in a clean clone; cargo test ${test_s}s, release build ${build_s}s"
    else
      fail E3 "cargo test exit=$rc, release build exit=$brc, clone cargo test exit=$crc"
    fi
  else
    fail E3 "no usable E2 sandbox"
  fi

  header "E4: a shell cannot reach crates.io (only cargo may, read-only)"
  if [ -n "$sb" ]; then
    local o4 rc4
    o4="$(sbx "$sb" 'curl -sS -m 5 https://crates.io 2>&1; echo "curl-exit=$?"')" || true
    rc4="$(sed -n 's/.*curl-exit=\([0-9]*\).*/\1/p' <<<"$o4" | tail -1)"
    printf '%s\n' "$o4" | tail -3
    if [ -n "$rc4" ] && [ "$rc4" -ne 0 ] && [ "$rc4" -ne 127 ]; then
      pass E4 "curl failed as required (exit $rc4)"
    else
      fail E4 "curl exit=${rc4:-none}; the sandbox reached the network or has no curl"
    fi
  else
    fail E4 "no usable E2 sandbox"
  fi

  header "E5: thread in a project without a snapshot gets thread-minion and cannot run cargo"
  if [ -z "$OTHER_PROJECT" ]; then
    # Chief delegates only in a project with a team workspace; the local_team fixture
    # seeds one project, so a second project cannot start a thread there.
    skip E5 "no OTHER_PROJECT with a team workspace; the generic-image gap is proven offline"
  elif obtain_thread "$OTHER_PROJECT" "$OTHER_THREAD" other-project; then
    local sb5 tpl5 o5 rc5
    created="$(created_of "$THREAD")"
    tpl5="$(jq -r '.template // empty' <<<"$created")"
    sb5="$(jq -r '.sandboxName // empty' <<<"$created")"
    if ready="$(wait_ready "$THREAD")"; then
      record_time e5_ready_seconds "$(jq -r .seconds <<<"$ready")"
      o5="$(sbx "$sb5" 'cd /sandbox/app && cargo test 2>&1; echo "exit=$?"')" || true
      rc5="$(sed -n 's/.*exit=\([0-9]*\).*/\1/p' <<<"$o5" | tail -1)"
      printf '%s\n' "$o5" | tail -3
      if [ "$tpl5" = thread-minion ] && [ -n "$rc5" ] && [ "$rc5" -ne 0 ]; then
        pass E5 "template=$tpl5; cargo test fails without a snapshot (exit $rc5), so the gap exists"
      else
        fail E5 "template=${tpl5:-none} cargo exit=${rc5:-none}"
      fi
    else
      fail E5 "thread did not become ready within ${WAIT_SECONDS}s"
    fi
  else
    fail E5 "no thread was created in OTHER_PROJECT"
  fi

  e6
  e8
}

# E6: the minion owner's sandbox-access credentials are private to the owner process
# (apps/agent/src/minion_owner/sandbox_access.rs); this script has no safe way to
# become the owner. So this case runs the unit tests that prove the refusal instead of
# faking a live check.
e6() {
  header "E6 (component proof): a project template is refused for another project's thread"
  local ok=1 studio="skipped"
  printf 'sandbox access: only the configured project may name its template\n'
  (cd "$ROOT" && cargo test --locked --manifest-path packages/sandbox-access/Cargo.toml --lib \
     only_project_template_placements_name_their_configured_project 2>&1 | tail -4) || ok=0
  if [ -n "${TEST_DATABASE_URL:-}" ]; then
    printf "Studio authorize_placement: template must belong to the thread's project (isolated test DB)\n"
    (cd "$ROOT" && cargo test --locked --manifest-path apps/studio/server/Cargo.toml -p studio --lib \
       postgres_placement_template_belongs_to_the_thread_project -- --ignored 2>&1 | tail -4) || ok=0
    studio="ran"
  else
    printf 'Studio test skipped: set TEST_DATABASE_URL to an isolated PostgreSQL (never the dev stack)\n'
  fi
  if [ "$ok" -eq 1 ]; then
    pass E6 "component proof only (no live 403 attempted); sandbox-access test ran, Studio DB test $studio"
  else
    fail E6 "a component test failed"
  fi
}

e8() {
  header "E8: timing summary"
  printf '  %-34s %s\n' \
    "E2 ready, snapshot project (s)" "$(read_time e2_ready_seconds)" \
    "E5 ready, thread-minion (s)" "$(read_time e5_ready_seconds)" \
    "E3 cargo test (s)" "$(read_time e3_test_seconds)" \
    "E3 release build (s)" "$(read_time e3_build_seconds)" \
    "E1 first image build (s)" "$(read_time e1_build_seconds)" \
    "E7 cached rebuild (s)" "$(read_time e7_rebuild_seconds)"
  pass E8 "timings printed (blank means that case did not run in this session)"
}

case "${1:-}" in
  --build-only) phase_build ;;
  --live) phase_live ;;
  *) printf 'usage: PROJECT=<uuid> [OTHER_PROJECT=<uuid>] %s --build-only | --live\n' "$0" >&2; exit 2 ;;
esac
summary
