#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
config_path="${1:?Usage: scripts/run-local.sh /private/path/backend.env}"
[[ -f "$config_path" ]] || { echo 'Runtime configuration is missing' >&2; exit 1; }
set -a
# Runtime configuration is trusted operator-owned shell syntax, never browser input.
source "$config_path"
set +a
setup_token_path="$(python3 scripts/prepare-local-auth.py "$config_path")"
if [[ -n "$setup_token_path" ]]; then
  export FOUNDRY_LOCAL_AUTH=true
  export FOUNDRY_LOCAL_SETUP_TOKEN_FILE="$setup_token_path"
  printf 'Local setup code file: %s\n' "$setup_token_path" >&2
fi
exec "${CARGO_TARGET_DIR:-$PWD/server/target}/debug/foundry"
