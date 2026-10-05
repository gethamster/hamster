#!/bin/sh
set -eu
if [ "$(id -u)" = 0 ]; then
    mkdir -p /data /object-data
    chown 10001:10001 /data /object-data
    exec setpriv --reuid=10001 --regid=10001 --clear-groups "$0"
fi
. /usr/local/lib/system/children.sh
launch /usr/local/bin/rustfs /object-data
ready=0
for attempt in $(seq 1 60); do
    if curl -fsS http://127.0.0.1:9000/minio/health/live >/dev/null; then ready=1; break; fi
    sleep 1
 done
[ "$ready" = 1 ] || { stop_children; exit 1; }
# Curl signs the S3 request; no AWS CLI runtime or unsigned bucket mutation.
s3() {
    printf 'user = "%s:%s"\n' "$AWS_ACCESS_KEY_ID" "$AWS_SECRET_ACCESS_KEY" |
        curl --config - --aws-sigv4 "aws:amz:${AWS_DEFAULT_REGION:-us-east-1}:s3" \
            --header 'x-amz-content-sha256: e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855' \
            "$@" http://127.0.0.1:9000/walgit
}
if ! s3 --fail --silent --head >/dev/null; then s3 --fail --silent --request PUT >/dev/null; fi
launch /usr/local/bin/walgit-server --config /config/walgit.toml
monitor_children
