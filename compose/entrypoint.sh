#!/bin/sh
set -eu
# Delivery restores its own persisted execution profiles before scheduling.
exec /usr/local/bin/horde-local "$@"
