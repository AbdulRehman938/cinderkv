"""Turn results.csv from run.sh into a readable table.

Usage: python3 bench/summary.py bench/results/<run>/results.csv
"""

import csv
import os
import statistics
import sys
from collections import defaultdict
from itertools import combinations

SPREAD_LIMIT = 15  # percent; above this, a server's rounds disagree too much
CLIENT_LIMIT = 85  # percent; above this, the client may be the bottleneck

CONNECTIONS = 51   # must match THREADS x CONNS in run.sh

# runs[test]["redis"] = the rows of all rounds, in order. A test is the
# operation, pipeline, rate per connection (0 = full speed) and log mode.
runs = defaultdict(lambda: defaultdict(list))
with open(sys.argv[1], newline="") as f:
    for row in csv.DictReader(f):
        # Older results have neither a rate nor a log mode.
        test = (row["op"], row["pipeline"], int(row.get("rate", 0)), row.get("log", "off"))
        runs[test][row["server"]].append(row)

notes = []


def numbers(rows, column):
    return [float(r[column]) for r in rows]


def overlaps(name, ranges):
    """Ranges that overlap could come from noise alone. One round has no range."""
    for (a, (a_low, a_high)), (b, (b_low, b_high)) in combinations(ranges.items(), 2):
        if a_low <= b_high and b_low <= a_high:
            notes.append(f"{name}: ranges overlap, no measurable difference between {a} and {b}.")


def name_of(test):
    op, pipeline, _, log = test
    return f"{op}, pipeline {pipeline}" + ("" if log == "off" else f", log {log}")


# ------------------------------------------------------------- full speed ---

print("| Test | Server | Median ops/s | Min | Max | Spread | Last vs first"
      " | p50 ms | p99 ms | p99.9 ms | Server CPU | Client CPU |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|")
for test, servers in runs.items():
    if test[2] > 0:
        continue
    name = name_of(test)
    ranges = {}
    for server, rows in servers.items():
        def median(column):
            return statistics.median(numbers(rows, column))

        ops = numbers(rows, "ops")
        low, high = min(ops), max(ops)
        ranges[server] = (low, high)
        spread = 100 * (high - low) / low          # fastest compared with slowest
        drift = 100 * (ops[-1] - ops[0]) / ops[0]  # negative: it slowed down
        client = max(numbers(rows, "client_cpu"))  # worst round
        print(f"| {name} | {server} | {median('ops'):,.0f} | {low:,.0f} | {high:,.0f}"
              f" | {spread:.0f}% | {drift:+.0f}% | {median('p50_ms'):.2f}"
              f" | {median('p99_ms'):.2f} | {median('p999_ms'):.2f}"
              f" | {median('server_cpu'):.0f}% | {client:.0f}% |")
        if spread > SPREAD_LIMIT:
            notes.append(f"UNSTABLE: {name}, {server}: rounds differ by {spread:.0f}%.")
        if client > CLIENT_LIMIT:
            notes.append(f"CLIENT LIMIT? {name}, {server}: a client CPU was {client:.0f}% busy.")
    if all(len(rows) > 1 for rows in servers.values()):
        overlaps(name, ranges)
print("\nSpread = (max - min) / min. Server CPU is the median round; client CPU is the worst round.")

# Our server compared with Redis. The range compares round by round: rounds with
# the same number ran right after each other, under the most similar conditions.
if any("ours" in servers and "redis" in servers for servers in runs.values()):
    print("\n| Test | Ours as % of Redis (medians) | Lowest round | Highest round |")
    print("|---|---|---|---|")
    for test, servers in runs.items():
        if test[2] == 0 and "ours" in servers and "redis" in servers:
            ours, redis = numbers(servers["ours"], "ops"), numbers(servers["redis"], "ops")
            rounds = [100 * a / b for a, b in zip(ours, redis)]
            ratio = 100 * statistics.median(ours) / statistics.median(redis)
            print(f"| {name_of(test)} | {ratio:.0f}% | {min(rounds):.0f}% | {max(rounds):.0f}% |")

# ------------------------------------------------- the same rate for all ---

fixed = {test: servers for test, servers in runs.items() if test[2] > 0}
if fixed:
    print("\n| Fixed rate | Server | Requests/s, wanted | reached (median)"
          " | p50 ms (min-max) | p99 ms (min-max) | p99.9 ms (min-max) | Server CPU |")
    print("|---|---|---|---|---|---|---|---|")
for test, servers in fixed.items():
    name = f"Fixed rate, {name_of(test)}"
    wanted = test[2] * CONNECTIONS
    p99_ranges = {}
    for server, rows in servers.items():
        cells = []
        for column in ("p50_ms", "p99_ms", "p999_ms"):
            values = numbers(rows, column)
            cells.append(f"{statistics.median(values):.2f} ({min(values):.2f}-{max(values):.2f})")
        p99 = numbers(rows, "p99_ms")
        p99_ranges[server] = (min(p99), max(p99))
        reached = numbers(rows, "ops")
        print(f"| {name_of(test)} | {server} | {wanted:,} | {statistics.median(reached):,.0f} | "
              + " | ".join(cells)
              + f" | {statistics.median(numbers(rows, 'server_cpu')):.0f}% |")
        if min(reached) < 0.97 * wanted:
            notes.append(f"RATE NOT REACHED: {name}, {server}: only {min(reached):,.0f}/s in one"
                         " round, so its times are not comparable.")
    if all(len(rows) > 1 for rows in servers.values()):
        overlaps(f"{name}, p99", p99_ranges)
    # The rate must be below what the slowest server can do.
    top = runs.get((test[0], test[1], 0, test[3]), {})
    if top:
        slowest = min(statistics.median(numbers(rows, "ops")) for rows in top.values())
        notes.append(f"{name}: the rate is {100 * wanted / slowest:.0f}% of the slowest"
                     " server's full speed.")

# Memory of the whole server process with all keys loaded.
memory_file = os.path.join(os.path.dirname(sys.argv[1]), "memory.csv")
if os.path.exists(memory_file):
    memory = defaultdict(list)
    with open(memory_file, newline="") as f:
        for row in csv.DictReader(f):
            memory[row["server"]].append(float(row["rss_kib"]) / 1024)
    print("\n| Server | Memory with all keys loaded, median |\n|---|---|")
    for server, values in memory.items():
        print(f"| {server} | {statistics.median(values):.0f} MiB |")

print()
for note in notes:
    print(f"- {note}")
