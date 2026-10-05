#!/bin/sh
set -eu
if [ "$(id -u)" = 0 ]; then
    . /usr/local/lib/system/workspace.sh
    link_workspace "${HORDE_EXECUTION_WORKSPACE_ROOT:?missing persistent workspace root}" /workspace
    mkdir -p /data /home/horde/.cargo /cache/target /data/admission /run/system/telemetry
    chown 10001:10001 /data /home/horde/.cargo /cache/target /data/admission
    chmod 700 /run/system/telemetry
    chown 10001:10001 /run/system/telemetry
    # Populate the same scoped files formerly written by the init-data job.
    cp /private/signals-deliver-token /run/system/telemetry/token.next
    cp /private/operational-exporter.json /run/system/telemetry/exporter.next
    chmod 600 /run/system/telemetry/token.next /run/system/telemetry/exporter.next
    chown 10001:10001 /run/system/telemetry/token.next /run/system/telemetry/exporter.next
    mv /run/system/telemetry/token.next /run/system/telemetry/token
    mv /run/system/telemetry/exporter.next /run/system/telemetry/exporter.json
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
