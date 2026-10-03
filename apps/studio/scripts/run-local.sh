#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
config_path="${1:?Usage: scripts/run-local.sh /private/path/backend.env}"
[[ -f "$config_path" ]] || { echo 'Runtime configuration is missing' >&2; exit 1; }
set -a
# Runtime configuration is trusted operator-owned shell syntax, never browser input.
source "$config_path"
set +a
exec "${CARGO_TARGET_DIR:-$PWD/server/target}/debug/foundry"
