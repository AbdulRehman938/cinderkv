#!/usr/bin/env python3
"""Draws the slowest inserts from two CSV files of examples/insert_pauses.rs.

Usage: bench/pause_graph.py OURS.csv HASHMAP.csv GRAPH.svg
"""
import csv
import math
import sys

WIDTH, HEIGHT = 900, 460
LEFT, RIGHT, TOP, BOTTOM = 80, 130, 90, 60
INK, SOFT, GRID = "#191919", "#666666", "#e6e6e6"
SERIES = [("Our table", "#257de0"), ("HashMap", "#f47230")]
LOW, HIGH = 1, 10_000_000  # microseconds


def read(path):
    with open(path) as file:
        return [(int(r["keys"]), float(r["repeated_us"])) for r in csv.DictReader(file)]


data = [read(path) for path in sys.argv[1:3]]
most = data[0][-1][0]


def x(keys):
    return LEFT + (WIDTH - LEFT - RIGHT) * keys / most


def y(us):
    part = math.log(max(us, LOW) / LOW) / math.log(HIGH / LOW)
    return HEIGHT - BOTTOM - (HEIGHT - TOP - BOTTOM) * part


def text(x, y, words, size=12, color=SOFT, anchor="start", weight="normal"):
    return (f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" fill="{color}" '
            f'text-anchor="{anchor}" font-weight="{weight}">{words}</text>')


def line(x1, y1, x2, y2, color, width=1, extra=""):
    return (f'<line x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" '
            f'stroke="{color}" stroke-width="{width}" {extra}/>')


out = [
    f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {WIDTH} {HEIGHT}" '
    'font-family="system-ui, sans-serif">',
    f'<rect width="{WIDTH}" height="{HEIGHT}" fill="#ffffff"/>',
    text(LEFT, 30, f"Slowest insert while growing to {most / 1e6:g} million keys", 18, INK, weight="600"),
    text(LEFT, 50, f"Each point: slowest of {most // len(data[0]):,} inserts, middle one of 3 runs. "
         "Each step up is 10 times slower."),
]
labels = ["1 µs", "10 µs", "100 µs", "1 ms", "10 ms", "100 ms", "1 s", "10 s"]
for power, label in enumerate(labels):
    out.append(line(LEFT, y(10**power), WIDTH - RIGHT, y(10**power), GRID))
    out.append(text(LEFT - 10, y(10**power) + 4, label, anchor="end"))
for million in range(int(most / 1e6) + 1):
    out.append(text(x(million * 1e6), HEIGHT - BOTTOM + 20, million, anchor="middle"))
out.append(text((LEFT + WIDTH - RIGHT) / 2, HEIGHT - 15, "Keys in the table, in millions", anchor="middle"))
out.append(line(LEFT, y(1000), WIDTH - RIGHT, y(1000), SOFT, 1.5, 'stroke-dasharray="6 4"'))
out.append(text(WIDTH - RIGHT + 8, y(1000) + 4, "Goal: below 1 ms"))
for n, ((name, color), points) in enumerate(zip(SERIES, data)):
    path = " ".join(f"{x(keys):.1f},{y(us):.1f}" for keys, us in points)
    out.append(f'<polyline points="{path}" fill="none" stroke="{color}" stroke-width="2" '
               'stroke-linejoin="round" stroke-linecap="round"/>')
    out.append(line(LEFT + n * 120, 70, LEFT + 20 + n * 120, 70, color, 2))
    out.append(text(LEFT + 26 + n * 120, 74, name, color=INK))
    keys, us = max(points, key=lambda point: point[1])
    label = f"{us / 1e6:.1f} s" if us >= 1e6 else f"{us / 1000:.0f} ms" if us >= 1000 else f"{us:.0f} µs"
    out.append(text(x(keys), y(us) - 7, f"{name}: {label}", color=INK, anchor="middle"))
out.append("</svg>")
with open(sys.argv[3], "w") as file:
    file.write("\n".join(out) + "\n")
