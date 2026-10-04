#!/bin/sh
set -eu
if [ "$(id -u)" = 0 ]; then
    mkdir -p /data
    chown 65532:65532 /data
    exec su-exec 65532:65532 "$0"
fi
. /usr/local/lib/system/children.sh
launch /signals
if [ "${SYSTEM_CLICKSTACK_ENABLED:-0}" = 1 ]; then
    export NODE_ENV=production IS_LOCAL_APP_MODE=REQUIRED_AUTH
    export HYPERDX_API_PORT=8000 HYPERDX_APP_PORT=8081 OPAMP_PORT=4320 HYPERDX_IMAGE=hyperdx
    export FRONTEND_URL="${HYPERDX_APP_URL:?Set authenticated ClickStack frontend URL}"
    export SERVER_URL=http://127.0.0.1:8000
    cd /app
    node /etc/local/refresh-env.js
    launch env PORT=8000 ./packages/api/bin/hyperdx api
    launch sh -c 'cd /app/packages/app/packages/app && HOSTNAME=0.0.0.0 PORT=8081 exec node server.js'
    launch ./packages/api/bin/hyperdx task check-alerts
fi
monitor_children
