#!/usr/bin/env bash
set -euo pipefail
binary="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
fixture="$(mktemp -d "${TMPDIR:-/tmp}/system-installed-resources.XXXXXX")"
trap 'rm -rf "$fixture"' EXIT
cp "$binary" "$fixture/system"
cd "$fixture"
./system --version
./system resources export resources
helm lint resources/helm/system
[[ -f resources/examples/local-projects/calculator/src/main.rs ]]
[[ -f resources/host-docker.template.json ]]
