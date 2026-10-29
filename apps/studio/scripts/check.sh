#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
python3 scripts/prepare-local-auth-test.py
cargo fmt --manifest-path server/Cargo.toml --all --check
cargo check --manifest-path server/Cargo.toml --locked
cargo test --manifest-path server/Cargo.toml --locked
npm --prefix web ci --no-audit --no-fund
npm --prefix web test
npm --prefix web run build

if [[ "${1:-}" == --qualify ]]; then
  : "${TEST_DATABASE_URL:?Set an isolated migrated scratch PostgreSQL URL}"
  : "${FOUNDRY_PUBLIC_ORIGIN:?Set the isolated Studio browser origin}"
  : "${FOUNDRY_SMOKE_TOKEN:?Set the isolated loopback smoke token}"
  export DECISION_FIXTURE_ORG="${DECISION_FIXTURE_ORG:-$(python3 -c 'import uuid;print(uuid.uuid4())')}"
  export DECISION_FIXTURE_ADDR="${DECISION_FIXTURE_ADDR:-127.0.0.1:18020}"
  export FOUNDRY_RELEASES_URL="http://$DECISION_FIXTURE_ADDR"
  export FOUNDRY_HORDE_URL="http://$DECISION_FIXTURE_ADDR"
  export FOUNDRY_ACCEPTANCE_KEY="$(python3 -c 'import secrets,base64;print(base64.b64encode(secrets.token_bytes(32)).decode())')"
  export FOUNDRY_ADAM_URL="http://$DECISION_FIXTURE_ADDR"
  export FOUNDRY_ADAM_SERVICE_SECRET="isolated-studio-qualification-secret-no-provider"
  export FOUNDRY_BACKEND_CREDENTIALS_JSON="{\"fixture\":{\"organizationId\":\"$DECISION_FIXTURE_ORG\",\"tenantId\":\"fixture\",\"hordeToken\":\"isolated-fixture-token\",\"releasesToken\":\"isolated-fixture-token\"}}"
  cargo test --manifest-path server/Cargo.toml --locked --lib postgres_ -- --ignored --test-threads=1 --skip postgres_teammate_question_preserves_author_executor_and_revocation
  npm --prefix web run test:browser
  node web/src/documents/smoke.mjs
elif [[ $# -gt 0 ]]; then
  echo 'Usage: apps/studio/scripts/check.sh [--qualify]' >&2
  exit 2
fi
