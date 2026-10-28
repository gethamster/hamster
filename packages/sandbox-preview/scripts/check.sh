#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
node web/build.mjs
../../apps/studio/web/node_modules/.bin/tsc --project web/tsconfig.json
cargo fmt --all --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo doc --locked --no-deps
