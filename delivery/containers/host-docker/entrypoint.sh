#!/bin/sh
set -eu
if [ "$(id -u)" = 0 ]; then
    mkdir -p /data /home/horde/.cargo /cache/target /data/admission
    chown 10001:10001 /data /home/horde/.cargo /cache/target /data/admission
    socket_group=$(stat -c %g /var/run/docker.sock)
    exec setpriv --reuid=10001 --regid=10001 --groups="$socket_group" "$0"
fi
. /usr/local/lib/system/children.sh
launch /usr/local/bin/horde-local --data-dir /data/horde daemon
launch /usr/local/bin/horde-bridge
launch /usr/local/bin/horde-local --data-dir /data/horde setup-serve --listen 0.0.0.0:8091
launch /usr/local/bin/system-admission serve --config /run/system/admission.json
launch /usr/local/bin/horde --data-dir /data/horde observations-export --config /run/system/telemetry/exporter.json
monitor_children
