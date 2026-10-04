#!/bin/sh
set -eu
if [ "$(id -u)" = 0 ]; then
    mkdir -p /data /var/lib/registry
    chown 10001:10001 /data /var/lib/registry
    socket_group=$(stat -c %g /var/run/docker.sock)
    exec setpriv --reuid=10001 --regid=10001 --groups="$socket_group" "$0"
fi
. /usr/local/lib/system/children.sh
launch /usr/local/bin/registry serve /etc/docker/registry/config.yml
launch /usr/local/bin/releases serve
monitor_children
