#!/bin/sh
set -eu
. /usr/local/lib/system/children.sh
socket_group=$(stat -c %g /var/run/docker.sock)
native_uid=$(stat -c %u "${SYSTEM_NATIVE_STATE_ROOT:?Set scoped native state path}")
native_gid=$(stat -c %g "$SYSTEM_NATIVE_STATE_ROOT")
# The parser reads root-private files before dropping each child's identity.
launch /usr/local/bin/system runtime exec raw:/private/native-agent.env set:DOCKER_HOST=unix:///var/run/docker.sock -- setpriv --reuid="$native_uid" --regid="$native_gid" --groups="$socket_group" python3 /usr/local/lib/system/native_package.py launch --package /opt/system-agent -- --bind 0.0.0.0:17510
monitor_children
