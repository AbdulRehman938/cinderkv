#!/usr/bin/env bash
#
# Builds the release image and tests it from outside, the way README.md
# describes it. Needs Docker and redis-cli.
#
#   bash tests/docker.sh

set -euo pipefail
cd "$(dirname "$0")/.."

IMAGE=cinderkv-test:local
NAME="cinderkv-test-$$"     # for the container and its volume
PORT=16379                  # not 6379, which may be in use

cleanup() {
  local code=$?
  if [ "$code" -ne 0 ]; then docker logs "$NAME" 2>&1 | tail -20 || true; fi
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  docker volume rm "$NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT

start() {
  docker run -d --name "$NAME" -p "127.0.0.1:$PORT:6379" -v "$NAME:/data" "$IMAGE" "$@" >/dev/null
  for _ in $(seq 50); do
    if [ "$(redis-cli -p "$PORT" PING 2>/dev/null)" = PONG ]; then return; fi
    sleep 0.1
  done
  echo "the server does not answer" >&2
  return 1
}

# check "what is tested" "expected" "got"
check() {
  if [ "$2" != "$3" ]; then
    echo "FAILED: $1: expected '$2', got '$3'" >&2
    exit 1
  fi
  echo "ok: $1"
}

docker build --quiet -t "$IMAGE" . >/dev/null
echo "image size: $(docker image inspect --format '{{.Size}}' "$IMAGE" | numfmt --to=iec)"

start
check "SET from outside" OK "$(redis-cli -p "$PORT" SET greeting hello)"
check "SET with an expiry time" OK "$(redis-cli -p "$PORT" SET session x EX 1000)"
check "the port is open on this computer only" "127.0.0.1:$PORT" "$(docker port "$NAME" 6379/tcp)"
check "the user is not root" nonroot "$(docker inspect --format '{{.Config.User}}' "$IMAGE" | sed 's/^65532.*/nonroot/')"
check "the missing password is mentioned" 1 "$(docker logs "$NAME" 2>&1 | grep -c 'no password')"

# Longer than 10 seconds would mean that Docker had to kill it.
SECONDS=0
docker stop "$NAME" >/dev/null
check "it stops cleanly" 0 "$(docker inspect --format '{{.State.ExitCode}}' "$NAME")"
check "it stops quickly" yes "$([ "$SECONDS" -lt 5 ] && echo yes || echo "after $SECONDS s")"

docker start "$NAME" >/dev/null
sleep 1
check "data survives a restart" hello "$(redis-cli -p "$PORT" GET greeting)"

docker kill "$NAME" >/dev/null
docker rm "$NAME" >/dev/null
start --log-file /data/cinderkv.log --fsync always
check "data survives a kill and a new container" hello "$(redis-cli -p "$PORT" GET greeting)"
ttl=$(redis-cli -p "$PORT" TTL session)
check "expiry times survive" yes "$([ "$ttl" -gt 900 ] && [ "$ttl" -le 1000 ] && echo yes || echo "$ttl")"
echo "All Docker tests passed."
