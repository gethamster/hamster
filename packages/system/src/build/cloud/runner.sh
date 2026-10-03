set -euo pipefail
command -v jq >/dev/null || { echo 'pinned builder image requires jq' >&2; exit 2; }
while ! test -f /source/ready; do sleep 1; done
export DOCKER_CONFIG=/source/docker-auth
mkdir -m700 "$DOCKER_CONFIG"
while ! docker info >/dev/null 2>&1; do sleep 1; done
collect_receipt() {
 status="$1"
 jq -n --arg revision "$SOURCE_REV" --argjson epoch "$SOURCE_DATE_EPOCH" \
  --argjson cache "$CACHE_ONLY" --arg profile "$PROFILE" --argjson exit "$status" \
  '{sourceRevision:$revision,sourceDateEpoch:$epoch,cacheOnly:$cache,profile:$profile,exitCode:$exit,images:{}}' > /source/receipt.json
 for metadata in /source/*.metadata.json; do
  test -f "$metadata" || continue
  target=$(basename "$metadata" .metadata.json)
  digest=$(jq -er '."containerimage.digest"' "$metadata") || continue
  jq --arg target "$target" --arg digest "$digest" '.images[$target]=$digest' /source/receipt.json > /source/receipt.next
  mv /source/receipt.next /source/receipt.json
 done
 if test -n "${started:-}"; then
  finished=$(date +%s)
  jq --argjson seconds "$((finished-started))" '.compileSeconds=$seconds' /source/receipt.json > /source/receipt.next
  mv /source/receipt.next /source/receipt.json
 fi
 cp /source/receipt.json /dev/termination-log
}
finish() {
 status=$?
 trap - EXIT
 collect_receipt "$status" || true
 docker builder prune --all -f --keep-storage 120GB >/dev/null 2>&1 || true
 rm -rf /source/docker-auth
 exit "$status"
}
trap finish EXIT
docker builder prune --all -f --keep-storage 120GB >/dev/null
free_kib=$(df -Pk /cache | awk 'NR==2 {print $4}')
case "$free_kib" in ''|*[!0-9]*) echo 'invalid cache capacity' >&2; exit 2;; esac
test "$free_kib" -ge 41943040 || { echo 'cache disk has less than 40 GiB free; build held' >&2; exit 2; }
curl -fsS -H 'Metadata-Flavor: Google' \
 http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token \
 | jq -er '.access_token' \
 | docker login -u oauth2accesstoken --password-stdin us-central1-docker.pkg.dev >/dev/null
__PREFLIGHT__
mkdir /source/src
tar xf /source/source.tar -C /source/src
cd /source/src
started=$(date +%s)
__BUILDS__
