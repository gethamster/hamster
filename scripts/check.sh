#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"
# Invalidate embedded resources when independent worktrees reuse one Cargo cache.
export SYSTEM_BUILD_REPOSITORY_ROOT="$repo_root"
if [[ $# -ne 0 ]]; then
  echo 'Usage: scripts/check.sh' >&2; exit 2
fi
cargo fmt --all --check
for project in hello calculator notes; do
  cargo test --locked --manifest-path "examples/local-projects/$project/Cargo.toml" --target-dir "${CARGO_TARGET_DIR:-$repo_root/target}/examples"
  cargo build --locked --manifest-path "examples/local-projects/$project/Cargo.toml" --target-dir "${CARGO_TARGET_DIR:-$repo_root/target}/examples"
done
npm ci --prefix examples/local-projects/hello-node --no-audit --no-fund
npm test --prefix examples/local-projects/hello-node
export SYSTEM_EXAMPLE_BIN_DIR="${CARGO_TARGET_DIR:-$repo_root/target}/examples/debug"
cargo test --locked -- --include-ignored
cargo clippy --locked --all-targets -- -D warnings
./tests/installed-resources.sh "${CARGO_TARGET_DIR:-$repo_root/target}/debug/system"
node --test signals/tests/native_listeners.test.mjs
python3 distribution/check_modules.py
python3 contracts/check_interfaces_test.py
python3 contracts/check_interfaces.py
python3 scripts/recipe_source_paths_check.py
python3 -W error distribution/runtime/test_runtime.py
python3 scripts/portable-native-release-test.py
python3 scripts/native_signals_test.py
python3 scripts/native-local-darwin-build-test.py
python3 scripts/managed-studio-test.py
python3 scripts/managed-agent-test.py
python3 scripts/native-local-darwin-release-test.py
python3 scripts/track_catalog_test.py
python3 scripts/package-kubernetes-track-test.py
python3 scripts/public_release_mirror_test.py
python3 scripts/native-local-darwin-smoke-test.py
python3 scripts/openshell-telemetry-check.py
(cd delivery/bridge && go test -mod=readonly ./... && go vet -mod=readonly ./...)
helm lint signals/charts/clickhouse
helm lint signals/charts/clickstack
if command -v tofu >/dev/null 2>&1; then
  tofu fmt -check -recursive foundations/infra/gcp
  tofu -chdir=foundations/infra/gcp init -backend=false -input=false
  tofu -chdir=foundations/infra/gcp validate
else
  echo 'OpenTofu unavailable: Terraform provider validation skipped' >&2
fi
# Each application retains its own lockfile and dependency/build cache.
CARGO_TARGET_DIR="${SYSTEM_STUDIO_TARGET_DIR:-$repo_root/apps/studio/server/target}" ./apps/studio/scripts/check.sh
CARGO_TARGET_DIR="${SYSTEM_AGENT_TARGET_DIR:-$repo_root/apps/agent/target}" ./apps/agent/scripts/check.sh

CARGO_TARGET_DIR="${SYSTEM_SANDBOX_ACCESS_TARGET_DIR:-${SYSTEM_AGENT_TARGET_DIR:-$repo_root/apps/agent/target}}" ./packages/sandbox-access/scripts/check.sh
CARGO_TARGET_DIR="${SYSTEM_MODEL_BROKER_TARGET_DIR:-${SYSTEM_AGENT_TARGET_DIR:-$repo_root/apps/agent/target}}" ./packages/model-broker/scripts/check.sh
CARGO_TARGET_DIR="${SYSTEM_SANDBOX_PREVIEW_TARGET_DIR:-${CARGO_TARGET_DIR:-$repo_root/target}}" ./packages/sandbox-preview/scripts/check.sh
