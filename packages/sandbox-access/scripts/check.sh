#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
rustfmt --check --edition 2024 ../../apps/agent/extensions/sandbox-network-profile/src/lib.rs
cargo test --locked --package system-sandbox-network-profile
cargo clippy --locked --package system-sandbox-network-profile --all-targets -- -D warnings
rustfmt --check --edition 2024 ../../apps/agent/extensions/sandbox-placement-policy/src/lib.rs
cargo test --locked --package system-sandbox-placement-policy
cargo clippy --locked --package system-sandbox-placement-policy --all-targets -- -D warnings
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --manifest-path ../sandbox-credential-relay/Cargo.toml --all --check
cargo test --locked --manifest-path ../sandbox-credential-relay/Cargo.toml
cargo clippy --locked --manifest-path ../sandbox-credential-relay/Cargo.toml --all-targets -- -D warnings
