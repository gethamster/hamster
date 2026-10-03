#!/usr/bin/env bash
set -euo pipefail
config_path="${1:?Usage: validate-candidate.sh /private/path/candidate.env}"
[[ -f "$config_path" ]] || { echo 'Candidate configuration is missing' >&2; exit 1; }
set -a
# Trusted operator-owned shell syntax; do not accept a browser-supplied path.
source "$config_path"
set +a
[[ "${CANDIDATE:-}" == foundry || "${CANDIDATE:-}" == local ]] || {
  echo 'Use the isolated foundry or local candidate name' >&2; exit 1;
}
for image_key in CANDIDATE_ADAM_IMAGE CANDIDATE_HORDE_IMAGE CANDIDATE_BRIDGE_IMAGE CANDIDATE_RELEASES_IMAGE CANDIDATE_SIGNALS_IMAGE; do
  image="${!image_key:-}"
  [[ "$image" =~ (^sha256:[a-f0-9]{64}$|@sha256:[a-f0-9]{64}$) ]] || {
    echo "$image_key must identify an immutable qualified image" >&2; exit 1;
  }
  docker image inspect "$image" >/dev/null
done
resource_root="$(mktemp -d)"
trap 'rm -rf "$resource_root"' EXIT
"${SYSTEM_COMMAND:-system}" resources export "$resource_root/resources"
docker compose --env-file "$config_path" -f "$resource_root/resources/studio-candidate.compose.json" config --quiet
echo 'Candidate image references and Compose configuration are valid.'
