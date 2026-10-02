#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

bun install --cwd dashboard --frozen-lockfile
bun run --cwd dashboard lint
bun run --cwd dashboard test
bun run --cwd dashboard build

cargo fmt --all --check
for project in hello calculator notes; do
  cargo test --locked --manifest-path "examples/local-projects/$project/Cargo.toml" --target-dir target/examples
  cargo build --locked --manifest-path "examples/local-projects/$project/Cargo.toml" --target-dir target/examples
done
export SYSTEM_EXAMPLE_BIN_DIR="$repo_root/target/examples/debug"
cargo test --locked -- --include-ignored
cargo clippy --locked --all-targets -- -D warnings

(cd scripts/clickstack-sdk-canary && go test -mod=readonly -race -cover ./... && go vet -mod=readonly ./...)

helm lint charts/system
helm lint charts/clickhouse
helm lint charts/clickstack

if command -v tofu >/dev/null 2>&1; then
  tofu fmt -check -recursive infra/gcp
  tofu -chdir=infra/gcp init -backend=false -input=false
  tofu -chdir=infra/gcp validate
else
  echo 'OpenTofu unavailable: Terraform provider validation skipped' >&2
fi

# Contract schemas, negative cases, and signing vectors run in cargo test.
