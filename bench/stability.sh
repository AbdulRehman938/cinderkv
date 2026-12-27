#!/usr/bin/env bash
#
# Keeps CinderKV busy for a long time and checks that its memory stays stable.
#
#   bash bench/stability.sh [MINUTES]     default 15
#
# 51 clients send about 20,000 requests per second: writes of different sizes
# with and without expiry times, reads and deletes. They reconnect all the time.
# The log file is on. At the end the server is stopped and started again, and
# must have the same number of keys.

set -euo pipefail
cd "$(dirname "$0")/.."

MINUTES=${1:-15}
NAME="kvbench-stability-$$"
OUT="bench/results/stability-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$OUT"

cleanup() { docker rm -fv "$NAME" "$NAME-client" >/dev/null 2>&1 || true; }
trap cleanup EXIT

cargo build --release --quiet
docker build --quiet -t cinderkv-bench:local -f bench/Dockerfile target/release >/dev/null
# This Redis image only provides redis-cli.
ask() { docker run --rm --network "container:$NAME" redis:8.12.2 redis-cli "$@"; }

docker run -d --name "$NAME" --cpuset-cpus 0 -v /data cinderkv-bench:local \
  --log-file /data/test.log >/dev/null
docker run -d --name "$NAME-client" --cpuset-cpus 2,4,6 --network "container:$NAME" \
  redislabs/memtier_benchmark:2.6.2 -s 127.0.0.1 -p 6379 -t 3 -c 17 --hide-histogram \
  --rate-limiting=400 --reconnect-interval=5000 --distinct-client-seed \
  --key-minimum=1 --key-maximum=300000 --data-size-range=1-600 --test-time=$((MINUTES * 60)) \
  --command="SET __key__ __data__ EX 20" --command-ratio=3 --command-key-pattern=R \
  --command="SET __key__ __data__" --command-ratio=1 --command-key-pattern=R \
  --command="EXPIRE __key__ 5" --command-ratio=1 --command-key-pattern=R \
  --command="DEL __key__" --command-ratio=1 --command-key-pattern=R \
  --command="GET __key__" --command-ratio=4 --command-key-pattern=R >/dev/null

echo "seconds,rss_kib,open_files,log_mib" >"$OUT/memory.csv"
SECONDS=0
while [ "$(docker inspect --format '{{.State.Running}}' "$NAME-client")" = true ]; do
  sample=$(docker exec "$NAME" sh -c \
    'awk "/^VmRSS/ {print \$2}" /proc/1/status; ls /proc/1/fd | wc -l; du -m /data/test.log | cut -f1')
  echo "$SECONDS,$(echo "$sample" | paste -sd,)" >>"$OUT/memory.csv"
  sleep 10
done
docker logs "$NAME-client" >"$OUT/client.txt" 2>&1
code=$(docker inspect --format '{{.State.ExitCode}}' "$NAME-client")

{
  echo "date: $(date --iso-8601=seconds), $MINUTES minutes, commit $(git describe --always --dirty)"
  echo "client exit code: $code"
  grep -E '^(Type|Totals)' "$OUT/client.txt" || true
  # Compares the average of two long parts, after one fifth for warming up.
  awk -F, 'NR > 1 {t[NR] = $1; m[NR] = $2; f[NR] = $3; last = $1}
    END {
      for (n in t) {
        if (t[n] < last / 5) continue
        part = t[n] < last * 3 / 5 ? 1 : 2
        sum[part] += m[n]; count[part]++
        if (!low || m[n] < low) low = m[n]
        if (m[n] > high) high = m[n]
        if (f[n] > files) files = f[n]
      }
      a = sum[1] / count[1]; b = sum[2] / count[2]
      printf "memory: first half %.1f MiB, second half %.1f MiB (%+.1f%%), lowest %.1f, highest %.1f\n",
        a / 1024, b / 1024, 100 * (b - a) / a, low / 1024, high / 1024
      printf "open files: at most %d\n", files
      exit !(b < a * 1.05)
    }' "$OUT/memory.csv" && echo "RESULT: memory is stable" || echo "RESULT: MEMORY GROWS"
  # Keys with an expiry time are gone after 20 seconds, so the rest must match.
  sleep 25
  before=$(ask DBSIZE)
  docker stop "$NAME" >/dev/null
  echo "server exit code: $(docker inspect --format '{{.State.ExitCode}}' "$NAME")"
  docker start "$NAME" >/dev/null
  start=$SECONDS
  until [ "$(ask PING 2>/dev/null)" = PONG ]; do sleep 0.5; done
  sleep 3 # expired keys from the log are removed now
  echo "keys before the restart: $before, after: $(ask DBSIZE)"
  echo "log: $(tail -1 "$OUT/memory.csv" | cut -d, -f4) MiB, loaded in at most $((SECONDS - start)) s"
} | tee "$OUT/summary.txt"
