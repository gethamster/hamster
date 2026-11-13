#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
python3 -B scripts/native_package_test.py
python3 -B scripts/dependency_security_test.py
cargo fmt --all --check
rustfmt --check --edition 2024 extensions/sandbox-network-profile/src/lib.rs
cargo test --manifest-path Cargo.toml --package system-sandbox-network-profile --target-dir "${CARGO_TARGET_DIR:-target}" --locked
cargo clippy --manifest-path Cargo.toml --package system-sandbox-network-profile --target-dir "${CARGO_TARGET_DIR:-target}" --locked --all-targets -- -D warnings
cargo test --manifest-path extensions/model-federation/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" --locked
cargo clippy --manifest-path extensions/model-federation/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" --locked --all-targets -- -D warnings
cargo test --manifest-path extensions/service-lifecycle/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" --locked
cargo clippy --manifest-path extensions/service-lifecycle/Cargo.toml --target-dir "${CARGO_TARGET_DIR:-target}" --locked --all-targets -- -D warnings
cargo test --locked
# These signed HTTP fixtures own process environment and must run in isolation.
cargo test --locked --lib budgets::smoke::native_byte_receipts_bound_streams_and_reconcile_lost_replies -- --ignored --exact --test-threads=1
cargo test --locked --lib model_broker::tests::authenticated_enrollment_refusal_keeps_typed_details_without_sending_a_provider_call -- --ignored --exact --test-threads=1
cargo test --locked --lib model_broker::tests::a_two_second_broker_outage_is_waited_out_with_one_request_hash -- --ignored --exact --test-threads=1
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
SYSTEM_AGENT_STAGED_COMPILE_TARGET="${CARGO_TARGET_DIR:-target}" python3 -B scripts/native_package_test.py IsolatedSnapshotCompileTests
