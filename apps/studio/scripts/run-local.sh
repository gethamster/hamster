#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
config_path="${1:?Usage: scripts/run-local.sh /private/path/backend.env}"
[[ -f "$config_path" ]] || { echo 'Runtime configuration is missing' >&2; exit 1; }
set -a
# Runtime configuration is trusted operator-owned shell syntax, never browser input.
source "$config_path"
set +a
# Identity provisioning is separate and reviewed because it creates persistent credentials.
# This launcher consumes its private backend.env; it never creates a native password store.
python3 scripts/prepare-local-auth.py "$config_path"
exec "${CARGO_TARGET_DIR:-$PWD/server/target}/debug/studio"
