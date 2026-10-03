#!/bin/sh
set -eu
export COMPOSE_PROJECT_NAME=hordeaxcanary
trap 'docker compose down --remove-orphans >/dev/null 2>&1 || true' EXIT
! grep -q 'docker.sock' /proc/self/mountinfo
docker info --format '{{.Driver}}'
docker build -t horde-ax-canary:local .
docker compose up -d
for i in 1 2 3 4 5 6 7 8 9 10; do
  if curl -fsS --max-time 2 http://127.0.0.1:18080/ > /tmp/canary-response; then break; fi
  sleep 1
done
grep -qx horde-ax-canary-ok /tmp/canary-response
printf 'Docker build and Compose HTTP test passed inside AX gVisor.\n' > proof.txt
git add proof.txt
git -c user.name='Horde AX Canary' -c user.email='canary@invalid' commit -m 'test: record sandbox Docker canary'
