#!/usr/bin/env bash
#
# Compare our server, Redis and Valkey on this machine.
#
#   bash bench/run.sh           real benchmark, about 30 minutes
#   bash bench/run.sh --smoke   short trial, about 4 minutes; proves the script
#                               works, but its numbers mean nothing
#   bash bench/run.sh --value-size 1024
#                               use 1 KB values instead of 64 bytes; can be
#                               combined with --smoke
#
# What it does, for each round and each server:
#   1. start a fresh server container on CPU 0
#   2. load every key, and check that they are all there
#   3. measure SET and GET, without pipelining and with 16 commands at a time
#   4. measure SET and GET again at a fixed rate, the same for all servers. At
#      full speed, the time per request mostly shows how many requests wait in
#      line. At a rate that every server can handle, it shows real delays.
#   5. remove the container
# After that, SET is measured for our server and Redis with a log on disk.
#
# The servers take turns (ours, Redis, Valkey, ours, Redis, ...). If the laptop
# slows down from heat, all are affected, not just the one that ran last.

# Stop on the first error (-e), on an unset variable (-u), and when any part
# of a pipeline fails (pipefail). A benchmark must never carry on half broken.
set -euo pipefail

# ---------------------------------------------------------------- settings ---

ROUNDS=5            # how many times every test is repeated
TEST_SECONDS=10     # length of one measurement
KEYS=1000000        # number of different keys
VALUE_SIZE=64       # bytes per value; change it with --value-size
PIPELINES="1 16"    # commands sent before waiting for replies
FIXED_RATE=500      # requests per second for each connection, see below
LOG_ROUNDS=3        # rounds of the tests with a log on disk
LOG_MODES="everysec always"
MODE=full

SERVER_CPU=0        # CPU 1 shares a physical core with CPU 0, so it stays idle
CLIENT_CPUS=2,4,6   # one virtual CPU on each of the other three physical cores
THREADS=3           # client threads, one per client CPU
CONNS=17            # connections per thread: 3 x 17 = 51 in total
                    # so the fixed rate is 51 x 500 = 25,500 requests per second

MEMTIER_IMAGE=redislabs/memtier_benchmark:2.6.2
SERVERS="ours redis valkey"
OUR_IMAGE=cinderkv-bench:local
CLI_IMAGE=redis:8.12.2    # its redis-cli talks to all three servers
image_of() {        # which image belongs to which server
  case "$1" in
    ours)   echo "$OUR_IMAGE" ;;
    redis)  echo redis:8.12.2 ;;
    valkey) echo valkey/valkey:9.2.2 ;;
  esac
}

# Read the options given on the command line, one after another.
while [ $# -gt 0 ]; do
  case "$1" in
    --smoke) MODE=smoke; ROUNDS=1; LOG_ROUNDS=1; TEST_SECONDS=4; KEYS=100000 ;;
    --value-size)
      # Only 64 and 1024 are allowed, so results stay comparable with the plan.
      case "${2:-}" in
        64|1024) VALUE_SIZE=$2; shift ;;
        *) echo "--value-size needs 64 or 1024" >&2; exit 2 ;;
      esac ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

# ------------------------------------------------------- names and cleanup ---

# Date, time and process number make the names unique to this run, so they can
# never match a container from another project.
RUN_ID="$(date +%Y%m%d-%H%M%S)-$$"
SERVER_NAME="kvbench-$RUN_ID-server"
CLIENT_NAME="kvbench-$RUN_ID-client"
CLIENT_JOB=""       # process number of the running client, when there is one

cd "$(dirname "$0")/.."                 # work from the project folder
OUT="bench/results/$MODE-${VALUE_SIZE}b-$RUN_ID"
mkdir -p "$OUT/raw"

# Removes only the two containers named above. -f also stops them; -v also
# removes the unnamed volume that the server image created for itself.
remove_containers() {
  docker rm -fv "$SERVER_NAME" "$CLIENT_NAME" >/dev/null 2>&1 || true
}

cleanup() {
  local code=$?
  trap '' INT TERM HUP                  # a second Ctrl+C must not stop cleanup
  if [ -n "$CLIENT_JOB" ]; then
    kill -KILL "$CLIENT_JOB" 2>/dev/null || true
    wait "$CLIENT_JOB" 2>/dev/null || true
  fi
  if [ "$code" -ne 0 ]; then
    docker logs "$SERVER_NAME" >"$OUT/raw/server-at-failure.log" 2>&1 || true
    echo "Stopped early (exit code $code). Partial output: $OUT" >&2
  fi
  remove_containers
}
# "trap" runs a command when something happens. EXIT covers every ending,
# including errors. Ctrl+C is INT; it exits, and that triggers EXIT.
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# ----------------------------------------------- write down the conditions ---

# Rule: one benchmark at a time, or they would disturb each other.
if docker ps --format '{{.Names}}' | grep -q '^kvbench-'; then
  echo "Another benchmark container is already running. Stopping." >&2
  exit 1
fi

OTHERS=$(docker ps --format '{{.Names}}')
if [ -n "$OTHERS" ]; then
  echo "WARNING: other running containers may disturb the results:" >&2
  echo "$OTHERS" >&2
fi

# Build our server the way users would, then put it into a container image. This
# always happens, so the benchmark can never measure an old build.
echo "Building our server ..."
cargo build --release --quiet
docker build --quiet -t "$OUR_IMAGE" -f bench/Dockerfile target/release >/dev/null

# powercfg.exe is a Windows program that WSL can call. If it cannot be read,
# say so instead of failing. tr removes the Windows line ending.
power_plan() {
  local exe=/mnt/c/Windows/System32/powercfg.exe
  { timeout 10 "$exe" /getactivescheme 2>/dev/null || echo unreadable; } | tr -d '\r'
}

{
  echo "date:             $(date --iso-8601=seconds)"
  echo "mode:             $MODE"
  echo "git commit:       $(git describe --always --dirty 2>/dev/null || echo none)"
  echo "cpu:              $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | xargs)"
  echo "memory:           $(free -h | awk '/^Mem:/ {print $2 " total, " $7 " available"}')"
  echo "kernel:           $(uname -r)"
  echo "docker:           $(docker version --format '{{.Server.Version}}')"
  echo "power plan:       $(power_plan)"
  # Only the number is saved: the names belong to private projects.
  echo "other containers: $(printf '%s' "$OTHERS" | grep -c . || true)"
  echo "settings:         rounds=$ROUNDS seconds=$TEST_SECONDS keys=$KEYS value=$VALUE_SIZE pipelines=$PIPELINES"
  echo "fixed rate:       $((THREADS * CONNS * FIXED_RATE)) requests/s in total, $FIXED_RATE per connection"
  echo "log on disk:      rounds=$LOG_ROUNDS modes=$LOG_MODES"
  echo "cpus:             server=$SERVER_CPU client=$CLIENT_CPUS, connections=$((THREADS * CONNS))"
  # A tag can be rebuilt under the same name. The digest is the exact image.
  # Our own image was never downloaded, so it has only a local id.
  for image in $(for s in $SERVERS; do image_of "$s"; done) "$MEMTIER_IMAGE"; do
    echo "image:            $image $(docker image inspect --format '{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}{{.Id}}{{end}}' "$image")"
  done
} | tee "$OUT/environment.txt"

# ---------------------------------------------------------------- helpers ----

# Starts one server, then waits until it answers. The log mode is off (nothing
# is written to disk), everysec or always. The log is in a new volume, so it
# is on the same disk for every server. remove_containers deletes the volume.
start_server() {
  local server=$1 log=${2:-off} try command
  case "$server-$log" in
    ours-off) command=() ;;
    ours-*)   command=(--log-file /data/bench.log --fsync "$log") ;;
    *-off)    command=("$server-server" --save '' --appendonly no) ;;
    # Redis would sometimes compact its log. Ours cannot, so neither does.
    *)        command=("$server-server" --save '' --appendonly yes
                --appendfsync "$log" --auto-aof-rewrite-percentage 0) ;;
  esac
  docker run -d --name "$SERVER_NAME" --cpuset-cpus "$SERVER_CPU" -v /data \
    "$(image_of "$server")" "${command[@]}" >/dev/null
  for try in $(seq 20); do
    if [ "$(ask PING 2>/dev/null)" = PONG ]; then return; fi
    sleep 0.2
  done
  echo "$server did not start" >&2
  return 1
}

# Sends one command to the running server, for example: ask DBSIZE
# redis-cli runs in its own container, because our image does not contain it.
ask() {
  docker run --rm --name "$CLIENT_NAME" --cpuset-cpus "$CLIENT_CPUS" \
    --network "container:$SERVER_NAME" "$CLI_IMAGE" redis-cli "$@"
}

# Runs the load generator. "--network container:" lets it share the server's
# network, so no port is opened on the laptop. Everything after the file name
# goes to memtier unchanged. The raw output goes to that file.
memtier() {
  local file=$1; shift
  docker run --rm --name "$CLIENT_NAME" --cpuset-cpus "$CLIENT_CPUS" \
    --network "container:$SERVER_NAME" "$MEMTIER_IMAGE" \
    -s 127.0.0.1 -p 6379 -t "$THREADS" -c "$CONNS" -d "$VALUE_SIZE" \
    --key-minimum=1 --key-maximum="$KEYS" --distinct-client-seed \
    --hide-histogram --print-percentiles=50,99,99.9 "$@" \
    >"$file.txt" 2>"$file.progress.log"
}

# Prints "<busy> <total>" clock ticks for one CPU since boot. Columns 5 and 6
# of /proc/stat are the ticks when the CPU had nothing to do.
cpu_ticks() {
  awk -v cpu="cpu$1" '$1 == cpu {
    for (i = 2; i <= 9; i++) total += $i
    print total - $5 - $6, total }' /proc/stat
}

# How busy was one CPU, in percent, between two readings?
busy_percent() {
  echo "$1 $2" | awk '{ printf "%.0f", ($3 > $1 || $4 > $2) ? 100 * ($3 - $1) / ($4 - $2) : 0 }'
}

# One measurement. Adds one line to results.csv. The rate is per connection; 0
# means as fast as possible.
measure() {
  local round=$1 server=$2 op=$3 pipeline=$4 rate=${5:-0} log=${6:-off}
  local ratio cpu before after client_busy=0 server_busy busy limit=()
  local file="$OUT/raw/round$round-$server-$op-p$pipeline-rate$rate-log$log"
  if [ "$rate" -gt 0 ]; then limit=(--rate-limiting="$rate"); fi
  if [ "$op" = SET ]; then ratio=1:0; else ratio=0:1; fi

  # Run the client in the background (&), so CPU use can be read meanwhile.
  # The first 2 seconds and the last second are left out: they include
  # starting and stopping the container.
  memtier "$file" --ratio="$ratio" --key-pattern=R:R --pipeline="$pipeline" \
    --test-time="$TEST_SECONDS" "${limit[@]}" &
  CLIENT_JOB=$!
  sleep 2
  before=$(for cpu in $SERVER_CPU ${CLIENT_CPUS//,/ }; do cpu_ticks "$cpu"; done)
  sleep $((TEST_SECONDS - 3))
  after=$(for cpu in $SERVER_CPU ${CLIENT_CPUS//,/ }; do cpu_ticks "$cpu"; done)
  wait "$CLIENT_JOB"
  CLIENT_JOB=""

  # Line 1 is the server CPU. The others are client CPUs: keep the busiest,
  # because one full client thread is enough to hold the test back.
  server_busy=$(busy_percent "$(sed -n 1p <<<"$before")" "$(sed -n 1p <<<"$after")")
  for cpu in 2 3 4; do
    busy=$(busy_percent "$(sed -n ${cpu}p <<<"$before")" "$(sed -n ${cpu}p <<<"$after")")
    if [ "$busy" -gt "$client_busy" ]; then client_busy=$busy; fi
  done

  # memtier's "Totals" row: ops/s, hits/s, misses/s, average, p50, p99, p99.9, KB/s
  local ops misses p50 p99 p999
  read -r ops misses p50 p99 p999 < <(awk '$1 == "Totals" {print $2, $4, $6, $7, $8}' "$file.txt")
  if [ "$op" = GET ] && [ "$misses" != 0.00 ]; then
    echo "GET found missing keys ($misses/s): the load step is broken" >&2
    return 1
  fi
  echo "$round,$server,$op,$pipeline,$rate,$log,$ops,$p50,$p99,$p999,$server_busy,$client_busy" >>"$OUT/results.csv"
  printf 'round %s  %-6s %s pipeline %-2s rate %-3s log %-8s %8.0f ops/s  p99 %6s ms  server CPU %3s%%  client CPU %3s%%\n' \
    "$round" "$server" "$op" "$pipeline" "$rate" "$log" "$ops" "$p99" "$server_busy" "$client_busy"
}

# --------------------------------------------------------------- main loop ---

echo "round,server,rss_kib" >"$OUT/memory.csv"
echo "round,server,op,pipeline,rate,log,ops,p50_ms,p99_ms,p999_ms,server_cpu,client_cpu" >"$OUT/results.csv"

for round in $(seq "$ROUNDS"); do
  for server in $SERVERS; do
    start_server "$server"

    # Write every key once (P:P = in order, shared between the connections).
    # Without this, GET would mostly measure "key not found", which is cheaper.
    memtier "$OUT/raw/round$round-$server-load" \
      --ratio=1:0 --key-pattern=P:P -n allkeys --pipeline=16
    loaded=$(ask DBSIZE)
    if [ "$loaded" != "$KEYS" ]; then
      echo "$server holds $loaded keys, expected $KEYS" >&2
      exit 1
    fi
    # The stored values must have the size we asked for.
    # tr removes the line end that redis-cli adds; wc -c counts bytes.
    stored=$(ask GET memtier-1 | tr -d '\n' | wc -c)
    if [ "$stored" != "$VALUE_SIZE" ]; then
      echo "$server stores $stored-byte values, expected $VALUE_SIZE" >&2
      exit 1
    fi
    ask INFO >"$OUT/raw/round$round-$server-info.txt"
    # Memory with all keys loaded, as Linux sees it, so all servers are
    # measured the same way. The server is by far the largest process in its
    # container; it is not always process 1.
    memory=$(docker exec "$SERVER_NAME" sh -c 'cat /proc/[0-9]*/status' |
      awk '/^VmRSS:/ && $2 > max {max = $2} END {print max}')
    echo "$round,$server,$memory" >>"$OUT/memory.csv"

    for pipeline in $PIPELINES; do
      for op in SET GET; do
        measure "$round" "$server" "$op" "$pipeline"
      done
    done
    for op in SET GET; do
      measure "$round" "$server" "$op" 1 "$FIXED_RATE"
    done
    remove_containers
  done
done

# With a log on disk. Every measurement starts with an empty server and log.
for round in $(seq "$LOG_ROUNDS"); do
  for log in $LOG_MODES; do
    for server in ours redis; do
      start_server "$server" "$log"
      for pipeline in $PIPELINES; do
        measure "$round" "$server" SET "$pipeline" 0 "$log"
      done
      remove_containers
    done
  done
done

# ----------------------------------------------------------------- summary ---

echo "power plan at end: $(power_plan)" >>"$OUT/environment.txt"
python3 bench/summary.py "$OUT/results.csv" | tee "$OUT/summary.md"
echo "Saved in $OUT"
