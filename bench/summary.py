"""Turn results.csv from run.sh into a readable table.

Usage: python3 bench/summary.py bench/results/<run>/results.csv
"""

import csv
import statistics
import sys
from collections import defaultdict

SPREAD_LIMIT = 15  # percent; above this, a server's rounds disagree too much
CLIENT_LIMIT = 85  # percent; above this, the client may be the bottleneck

# runs[("GET", "16")]["redis"] = the rows of all rounds, in order
runs = defaultdict(lambda: defaultdict(list))
with open(sys.argv[1], newline="") as f:
    for row in csv.DictReader(f):
        runs[(row["op"], row["pipeline"])][row["server"]].append(row)

print("| Test | Server | Median ops/s | Min | Max | Spread | Last vs first"
      " | p50 ms | p99 ms | p99.9 ms | Server CPU | Client CPU |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|")

notes = []
for (op, pipeline), servers in runs.items():
    test = f"{op}, pipeline {pipeline}"
    ranges = {}
    for server, rows in servers.items():
        def median(column):
            return statistics.median(float(r[column]) for r in rows)

        ops = [float(r["ops"]) for r in rows]
        low, high = min(ops), max(ops)
        ranges[server] = (low, high)
        spread = 100 * (high - low) / low          # fastest compared with slowest
        drift = 100 * (ops[-1] - ops[0]) / ops[0]  # negative: it slowed down
        client = max(float(r["client_cpu"]) for r in rows)  # worst round
        print(f"| {test} | {server} | {median('ops'):,.0f} | {low:,.0f} | {high:,.0f}"
              f" | {spread:.0f}% | {drift:+.0f}% | {median('p50_ms'):.2f}"
              f" | {median('p99_ms'):.2f} | {median('p999_ms'):.2f}"
              f" | {median('server_cpu'):.0f}% | {client:.0f}% |")
        if spread > SPREAD_LIMIT:
            notes.append(f"UNSTABLE: {test}, {server}: rounds differ by {spread:.0f}%.")
        if client > CLIENT_LIMIT:
            notes.append(f"CLIENT LIMIT? {test}, {server}: a client CPU was {client:.0f}% busy.")

    # Ranges that overlap could come from noise alone. One round has no range.
    if len(ranges) == 2 and all(len(r) > 1 for r in servers.values()):
        (a, (a_low, a_high)), (b, (b_low, b_high)) = ranges.items()
        if a_low <= b_high and b_low <= a_high:
            notes.append(f"{test}: ranges overlap, no measurable difference between {a} and {b}.")

print("\nSpread = (max - min) / min. Server CPU is the median round; client CPU is the worst round.\n")
for note in notes:
    print(f"- {note}")
