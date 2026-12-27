#!/usr/bin/env python3
"""Loads a running server and prints its memory before and after deleting.

Usage: bench/delete_memory.py PORT PID-OR-CONTAINER [KEYS]
Only for a server without data: it runs FLUSHDB at the end.
"""
import re
import socket
import subprocess
import sys
import time

port, server = int(sys.argv[1]), sys.argv[2]
keys = int(sys.argv[3]) if len(sys.argv) > 3 else 1_000_000
connection = socket.create_connection(("127.0.0.1", port))


def send(commands, reply):
    """Sends the commands, 1000 at a time, and checks every reply."""
    for start in range(0, len(commands), 1000):
        some = commands[start:start + 1000]
        connection.sendall(b"".join(
            b"*%d\r\n" % len(c) + b"".join(b"$%d\r\n%s\r\n" % (len(a), a) for a in c) for c in some))
        want, got = reply * len(some), b""
        while len(got) < len(want):
            got += connection.recv(1 << 20)
        assert got == want, got[:100]


def report(what):
    time.sleep(3)  # time to tidy up while idle
    if server.isdigit():
        command = ["cat", f"/proc/{server}/status"]
    else:
        # The server is the biggest process in its container.
        command = ["docker", "exec", server, "sh", "-c", "cat /proc/[0-9]*/status"]
    status = subprocess.run(command, capture_output=True, text=True).stdout
    kib = max(int(n) for n in re.findall(r"VmRSS:\s+(\d+)", status))
    print(f"{what:28}{kib / 1024:8.1f} MiB", flush=True)


names = [b"memtier-%d" % n for n in range(1, keys + 1)]
send([[b"DBSIZE"]], b":0\r\n")
report("empty")
send([[b"SET", name, b"x" * 64] for name in names], b"+OK\r\n")
report(f"{keys} keys")
send([[b"DEL", name] for name in names if not name.endswith(b"0")], b":1\r\n")
report("90% deleted")
start = time.monotonic()
send([[b"FLUSHDB"]], b"+OK\r\n")
took = (time.monotonic() - start) * 1000
report(f"FLUSHDB (took {took:.1f} ms)")
send([[b"SET", name, b"x" * 64] for name in names], b"+OK\r\n")
start = time.monotonic()
send([[b"FLUSHDB"]], b"+OK\r\n")
took = (time.monotonic() - start) * 1000
report(f"full, FLUSHDB ({took:.1f} ms)")
