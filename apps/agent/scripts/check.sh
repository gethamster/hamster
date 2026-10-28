#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
python3 -B scripts/native_package_test.py
python3 -B scripts/dependency_security_test.py
cargo fmt --all --check
cargo test --manifest-path extensions/model-federation/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" --locked
cargo clippy --manifest-path extensions/model-federation/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" --locked --all-targets -- -D warnings
cargo test --locked
# This signed HTTP fixture owns process environment and must run in isolation.
cargo test --locked --lib budgets::smoke::native_byte_receipts_bound_streams_and_reconcile_lost_replies -- --ignored --exact --test-threads=1
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
