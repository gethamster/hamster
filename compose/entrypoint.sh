#!/bin/sh
set -eu
python3 /opt/horde-system/execution.py restore
exec /usr/local/bin/horde-local "$@"
