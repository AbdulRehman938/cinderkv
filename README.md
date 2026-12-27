# CinderKV

CinderKV is a small in-memory key-value server that understands the Redis protocol. Your usual tools, such as `redis-cli`, node-redis and ioredis, can talk to it. It is written in Rust, with its own event loop, protocol parser, hash table and crash-safe log.

It is a **learning and hobby project, not for production**. If other people depend on your data, use [Redis](https://redis.io) or [Valkey](https://valkey.io).

## Try it

You need Linux (or WSL2) with Git and Docker. The build itself takes less than a minute; the first time, Docker also downloads the Rust image.

```bash
git clone https://github.com/AbdulRehman938/cinderkv.git
cd cinderkv
docker build -t cinderkv .
docker run -d --name cinderkv -p 127.0.0.1:6379:6379 -v cinderkv-data:/data cinderkv
```

If port 6379 is in use, write another one in the middle, for example `127.0.0.1:6380:6379`.

Talk to it with `redis-cli`, here from the Redis image, so that you do not have to install it:

```bash
docker run --rm --network container:cinderkv redis:8.12.2 redis-cli SET greeting hello EX 60
docker run --rm --network container:cinderkv redis:8.12.2 redis-cli GET greeting
```

The data is in the volume `cinderkv-data` and survives `docker restart cinderkv`. To remove everything again:

```bash
docker rm -f cinderkv
docker volume rm cinderkv-data
```

> **Never leave out `127.0.0.1:` in `-p`.** There is no password. Without it, everyone in your network can read and delete your data. `docker logs cinderkv` always shows a warning about this, because inside its container the server cannot see how you published the port.

### Without Docker

With [Rust](https://rustup.rs) 1.100 or newer and a C linker (`sudo apt install gcc` on Ubuntu):

```bash
cargo run --release -- --log-file my-data.log
```

| Option | Default | Meaning |
|---|---|---|
| `--port PORT` | 6379 | 0 picks a free one |
| `--bind ADDRESS` | 127.0.0.1 | Any address that others can reach prints a warning: there is no password |
| `--log-file PATH` | none | Saves every change there. **Without it, a restart loses all data** |
| `--fsync MODE` | everysec | `always` or `everysec`, see [Data safety](#data-safety) |
| `--max-clients N` | 10000 | More connections are refused |
| `--max-buffers BYTES` | 268435456 | Memory for all client buffers together |

## Use it from Node.js

With the server running on port 6379:

```bash
mkdir cinderkv-example && cd cinderkv-example
npm init -y && npm install redis@6.4.0
```

Save this as `example.mjs` and run `node example.mjs`:

```js
import { createClient } from 'redis';

const client = await createClient({ url: 'redis://127.0.0.1:6379' })
  .on('error', (error) => console.error(error))
  .connect();

await client.set('user:1', 'Sara', { expiration: { type: 'EX', value: 60 } });
console.log(await client.get('user:1')); // Sara
console.log(await client.ttl('user:1')); // 60

// A simple rate limiter: count requests in a window of 10 seconds.
const requests = await client.incr('requests:sara');
await client.expire('requests:sara', 10, 'NX');
console.log(`request number ${requests}`);

await client.close();
```

ioredis works as well, and so do Express sessions with [connect-redis](https://github.com/tj/connect-redis). The tests cover node-redis 6.4.0, ioredis 6.2.0 and connect-redis 11.0.0.

## Commands

| Group | Commands |
|---|---|
| Values | `GET`, `SET` (with `NX`, `XX`, `EX`, `PX`), `MGET`, `MSET`, `DEL`, `EXISTS`, `INCR`, `DECR` |
| Expiry | `EXPIRE` and `PEXPIRE` (with `NX`), `TTL`, `PTTL`, `PERSIST` |
| Database | `DBSIZE`, `FLUSHDB`, `INFO` (short), `SELECT 0` |
| Connection | `PING`, `ECHO`, `HELLO`, `QUIT`, `CLIENT` (`ID`, `GETNAME`, `SETNAME`, `SETINFO`) |

`AUTH` exists only to refuse passwords with a clear error.

## How it works

```text
 clients ──► event loop ──► parser ──► commands ──► hash table (keys, values, expiry times)
   ▲         (net.rs)     (resp.rs)   (cmd.rs,         (db.rs, table.rs, store.rs)
   │                                  expiry.rs)                 │
   │                                                             │ every change
   │                                                             ▼
   └──────────── replies, after the changes are saved ◄──── log file (log.rs)
```

- **One thread runs all commands**, so each command is atomic without locks. It watches all sockets with epoll and gives each ready client a short turn.
- **The hash table grows and shrinks gradually.** Each write moves one bucket to the new table, so there is no long pause. In our test with 5 million keys, `HashMap` paused for 1.7 seconds once; this table never repeatedly took more than 0.2 milliseconds ([data](bench/results/table-20261227/pauses.txt)).
- **Keys and values are packed tightly** in blocks by size, without one allocation for each. That saves memory.
- **No `unsafe`** in the code of this project. Its few dependencies do contain some.

## Data safety

With `--log-file`, every change is added to a file. After a restart the server reads the file and has its data back.

| `--fsync` | When changes reach the disk itself | If only the server crashes | If the whole computer stops |
|---|---|---|---|
| `always` | Before the client gets its reply | No confirmed write is lost | Designed to lose no confirmed write, **but not tested** |
| `everysec` | About once per second | No confirmed write is lost | About the last second can be lost, **not tested** |

- **Checksums:** every record has them. If a crash cut off the last record, the server removes it and prints a warning. If anything else is damaged, it refuses to start. It never loads damaged data silently.
- **Disk errors:** if a write or flush fails, or the disk is full, the server refuses all writes until you restart it. Reads keep working. It never retries a failed flush, because the second try could report success although data is lost.
- **Tests:** the server is killed 100 times under load, the log is cut at every byte, every single bit is flipped, and disk errors are simulated.
- **Untested: power loss.** Only crashes of the server program were tested.

## Benchmarks

These results do **not** show that CinderKV is faster than Redis. It has far fewer features, so it does far less work per command, and most differences below are noise.

**Conditions:** one laptop (Intel i5-8250U, 16 GB RAM with about 8 GB for WSL2, plugged in, Windows power plan "Balanced"), 2026-12-27. Each server had one CPU, and the client three others. 51 connections, 1 million keys, 64-byte values, memtier 2.6.2. The servers took turns, 10 seconds per test. All tables show the median, with the lowest and highest round in brackets.

### Full speed, without a log

Requests per second, 5 rounds:

| Test | CinderKV | Redis 8.12.2 | Valkey 9.2.2 |
|---|---|---|---|
| SET | 52,259 (38,094–57,635) | **62,174** (42,708–64,490) | 50,756 (40,349–64,901) |
| GET | 46,896 (39,150–53,414) | **57,491** (43,859–62,452) | 54,578 (35,081–59,177) |
| SET, 16 at a time | **513,021** (344,302–567,481) | 400,939 (324,174–536,050) | 467,245 (344,357–500,227) |
| GET, 16 at a time | **553,632** (364,667–579,946) | 476,137 (401,063–599,690) | 533,262 (406,280–593,699) |

**No measurable difference in any row: all ranges overlap.** The laptop was unsteady, and the rounds of one server differ by 36 to 69%. Bold marks only the highest median.

Without pipelining, **Redis was probably ahead anyway**: it beat CinderKV in all 5 rounds of SET and in 4 of 5 rounds of GET. Valkey also had the higher median for GET.

### Delays at the same fixed rate

20,400 requests per second for every server, 5 rounds, in milliseconds. "p99" means that 99% of the requests were at least this fast.

| Test | | CinderKV | Redis 8.12.2 | Valkey 9.2.2 |
|---|---|---|---|---|
| SET | p50 | **0.21** (0.21–0.27) | 0.25 (0.24–0.39) | 0.27 (0.25–0.39) |
| | p99 | **1.52** (1.24–4.64) | 2.64 (1.69–5.82) | 2.14 (1.61–5.47) |
| | p99.9 | 5.95 (5.18–11.58) | 6.66 (4.89–14.59) | **5.63** (4.99–11.52) |
| GET | p50 | **0.24** (0.21–0.26) | 0.26 (0.24–0.53) | 0.26 (0.24–0.30) |
| | p99 | 2.17 (1.80–4.01) | 2.51 (1.05–5.82) | **2.08** (1.46–4.35) |
| | p99.9 | **4.86** (4.61–7.46) | **4.86** (3.71–11.90) | 6.27 (4.58–7.55) |

**No measurable difference here either.** Redis missed the rate in one GET round (19,641 per second). The time counts from when a request was really sent, so delays before sending are not included.

### SET with a log on disk

Requests per second, 3 rounds. Valkey was not tested.

| `--fsync` | | CinderKV | Redis 8.12.2 |
|---|---|---|---|
| `everysec` | one at a time | **64,814** (63,224–67,256) | 56,750 (49,792–58,080) |
| | 16 at a time | **490,967** (446,700–560,962) | 333,707 (333,416–366,050) |
| `always` | one at a time | 7,374 (7,260–7,482) | 7,210 (6,956–7,228) |
| | 16 at a time | **77,316** (71,893–82,926) | 69,512 (68,155–70,929) |

CinderKV was ahead here, and the ranges do not overlap. With `always`, one at a time, the gap is only 2%, so treat it as equal. There were only 3 rounds, and the automatic log compaction of Redis was switched off, because CinderKV has none.

### Memory

With all 1 million keys loaded, the whole process used 88 MiB (CinderKV), 158 MiB (Redis) and 125 MiB (Valkey). This holds for small text values only.

All raw results are in [bench/results](bench/results/full-64b-20261227-220000-133388/summary.md), where CinderKV is called "ours". To repeat the benchmark, close other programs and run `bash bench/run.sh`. It takes about 25 minutes.

## Limitations

- **The log only grows.** There is no compaction yet. A counter that changes all the time can fill your disk, and a long log makes the start slow. To start over, stop the server and delete the file; that deletes your data.
- **No memory limit.** Nothing is evicted, so the server can use all of your memory. Use expiry times and small datasets.
- **No password, no encryption.** Never make it reachable from the internet.
- **Only string values.** No lists, hashes, sets, sorted sets, streams, transactions, pub/sub, scripts, `SCAN`, replication or cluster.
- **Linux only.** It was developed and measured on WSL2.

<details>
<summary><b>Differences from Redis 8.12.2 in what is supported</b></summary>

The automated tests send the same bytes to both servers and compare the replies. These differences are known:

- `EXPIRE` and `PEXPIRE` have only `NX`, not `XX`, `GT` and `LT`.
- Other `SET` options, such as `GET`, `KEEPTTL` and `EXAT`, are a syntax error.
- There is one database. `SELECT` with another number fails.
- `AUTH`, also inside `HELLO`, is always refused.
- `COMMAND` does not exist, and `CLIENT` has only the four subcommands above.
- `HELLO` and `INFO` show the name and version of this server. `INFO` is short.
- Commands as plain text without the protocol (`PING` typed into telnet) are refused.
- The `\r\n` after each argument is checked.
- Limits: 16 MiB per argument, 32 MiB and 1,048,576 arguments per command, 64 MiB per `MGET` reply.
- The log file has its own format. It cannot be exchanged with Redis files.

</details>

## Run the tests

You need Rust (the project is tested with 1.101), Docker, Node.js 22, `redis-cli`, `strace`, `prlimit` and `pkill`. On Ubuntu:

```bash
sudo apt install gcc redis-tools strace util-linux procps
npm ci --prefix tests/clients --ignore-scripts
cargo test
```

`bash tests/docker.sh` tests the Docker image. `bash bench/run.sh` runs the benchmark, and `bash bench/stability.sh` the stability test.

## Who wrote this

Claude Code, an AI tool, wrote the code, the tests and this text under my direction. I made the decisions. The work was checked with automated tests and written reports. I had not yet reviewed the code line by line when version 0.1.0 was made; that is my next step.

## Licence and trademarks

CinderKV has the [MIT licence](LICENSE).

CinderKV implements a subset of commands compatible with Redis® Open Source 8.12.2. It is not endorsed, supported or certified by Redis. Redis is a registered trademark of Redis Ltd. Any rights therein are reserved to Redis Ltd.
