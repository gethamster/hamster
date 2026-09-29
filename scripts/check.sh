#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

cargo fmt --all --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings

(cd scripts/clickstack-sdk-canary && go test -mod=readonly -race -cover ./... && go vet -mod=readonly ./...)

if command -v uv >/dev/null 2>&1; then
  uv run --with pyyaml python -m unittest discover -s tests -v
else
  python3 -m unittest discover -s tests -v
fi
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

if command -v uv >/dev/null 2>&1; then
  uv run --with jsonschema python contracts/check.py
else
  python3 contracts/check.py
fi
