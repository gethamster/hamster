#!/bin/sh
set -eu
# Preserve the local launcher contract from Horde v0.6.49 containers/local/entrypoint.
# Worker environments clear CARGO_TARGET_DIR, so Cargo owns this persistent setting.
mkdir -p "$HOME/.cargo"
if [ ! -e "$HOME/.cargo/config.toml" ]; then
    printf '[build]\ntarget-dir = "/cache/target"\n' > "$HOME/.cargo/config.toml"
fi
exec /usr/local/bin/horde "$@"
