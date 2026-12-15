#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Isolated fixture identities for database tests; no provider is ever called.
fixture_environment() {
  : "${TEST_DATABASE_URL:?Set an isolated scratch PostgreSQL URL}"
  : "${STUDIO_PUBLIC_ORIGIN:?Set the isolated Studio browser origin}"
  : "${STUDIO_SMOKE_TOKEN:?Set the isolated loopback smoke token}"
  : "${SYSTEM_KNOWLEDGE_S3_ENDPOINT:?Set an isolated S3-compatible knowledge endpoint}"
  export DECISION_FIXTURE_ORG="${DECISION_FIXTURE_ORG:-$(python3 -c 'import uuid;print(uuid.uuid4())')}"
  export DECISION_FIXTURE_ADDR="${DECISION_FIXTURE_ADDR:-127.0.0.1:18020}"
  export STUDIO_RELEASES_URL="http://$DECISION_FIXTURE_ADDR"
  export STUDIO_HORDE_URL="http://$DECISION_FIXTURE_ADDR"
  export STUDIO_ACCEPTANCE_KEY="$(python3 -c 'import secrets,base64;print(base64.b64encode(secrets.token_bytes(32)).decode())')"
  export STUDIO_HARNESS_URL="http://$DECISION_FIXTURE_ADDR"
  export STUDIO_HARNESS_SERVICE_SECRET="isolated-studio-qualification-secret-no-provider"
  export STUDIO_BACKEND_CREDENTIALS_JSON="{\"fixture\":{\"organizationId\":\"$DECISION_FIXTURE_ORG\",\"tenantId\":\"fixture\",\"hordeToken\":\"isolated-fixture-token\",\"releasesToken\":\"isolated-fixture-token\"}}"
}

# Schema snapshot, migrate, then every database test against the scratch server.
database_checks() {
  fixture_environment
  python3 -I scripts/migrations.py snapshot
  DATABASE_URL="$TEST_DATABASE_URL" cargo run --manifest-path server/Cargo.toml --locked -q -- migrate
  # One process per test: smokes set process-wide STUDIO_* variables.
  python3 -I scripts/database_tests.py
}

if [[ "${1:-}" == --database ]]; then
  database_checks
  exit 0
fi

if [[ "${1:-}" != --web ]]; then
  python3 scripts/prepare-local-auth-test.py
  cargo fmt --manifest-path server/Cargo.toml --all --check
  cargo clippy --manifest-path server/Cargo.toml --workspace --all-targets --locked -- -D warnings
  cargo test --manifest-path server/Cargo.toml --workspace --locked
  python3 -I scripts/check_settings_links.py
  (cd scripts && python3 -m unittest migrations_test check_settings_links_test)
  if git merge-base origin/main HEAD >/dev/null 2>&1; then
    if squawk_bin="$(command -v squawk 2>/dev/null)"; then
      python3 -I scripts/migrations.py guard --base origin/main --squawk "$squawk_bin"
    else
      python3 -I scripts/migrations.py guard --base origin/main
    fi
  fi
  bash scripts/boot_entry_test.sh
fi
npm --prefix web ci --no-audit --no-fund
npm --prefix web test
npm --prefix web run build

if [[ $# -gt 0 && "${1:-}" != --web ]]; then
  echo 'Usage: apps/studio/scripts/check.sh [--database | --web]' >&2
  exit 2
fi
