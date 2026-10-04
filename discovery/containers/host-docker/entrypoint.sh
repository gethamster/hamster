#!/bin/sh
set -eu
. /usr/local/lib/system/children.sh
# Initialization touches only legacy service-volume roots, never native history.
mkdir -p /data /runs
chown 10001:10001 /data /runs
socket_group=$(stat -c %g /var/run/docker.sock)
native_uid=$(stat -c %u "${SYSTEM_NATIVE_STATE_ROOT:?Set scoped native state path}")
native_gid=$(stat -c %g "$SYSTEM_NATIVE_STATE_ROOT")
[ "$native_uid" -ne 0 ] || { echo 'Native state must belong to an unprivileged installation user' >&2; exit 2; }
# The parser reads root-private files before dropping each child's identity.
launch python3 /usr/local/lib/system/environment.py shell:/private/discover.env shell:/private/discover-provider.env -- setpriv --reuid=10001 --regid=10001 --clear-groups /usr/local/bin/branch-agent serve --bind 0.0.0.0:3000
launch python3 /usr/local/lib/system/environment.py shell:/private/discover-runs.env set:ADAM_RUNS_BIND=0.0.0.0:8080 -- setpriv --reuid=10001 --regid=10001 --clear-groups /usr/local/bin/adam-runs-server
launch python3 /usr/local/lib/system/environment.py raw:/private/native-agent.env set:DOCKER_HOST=unix:///var/run/docker.sock -- setpriv --reuid="$native_uid" --regid="$native_gid" --groups="$socket_group" python3 /usr/local/lib/system/native_package.py launch --package /opt/system-agent -- --bind 0.0.0.0:17510
monitor_children
