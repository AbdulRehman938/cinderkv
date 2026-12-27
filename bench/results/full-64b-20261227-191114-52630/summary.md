| Test | Server | Median ops/s | Min | Max | Spread | Last vs first | p50 ms | p99 ms | p99.9 ms | Server CPU | Client CPU |
|---|---|---|---|---|---|---|---|---|---|---|---|
| SET, pipeline 1 | ours | 52,130 | 49,205 | 54,313 | 10% | -5% | 0.89 | 3.18 | 10.24 | 99% | 57% |
| SET, pipeline 1 | redis | 52,961 | 52,121 | 56,944 | 9% | -7% | 0.85 | 2.90 | 8.19 | 100% | 54% |
| SET, pipeline 1 | valkey | 52,218 | 52,119 | 63,175 | 21% | -17% | 0.86 | 2.99 | 6.82 | 100% | 54% |
| GET, pipeline 1 | ours | 48,669 | 48,150 | 53,500 | 11% | -10% | 0.94 | 3.15 | 9.54 | 99% | 58% |
| GET, pipeline 1 | redis | 51,841 | 45,599 | 55,745 | 22% | +14% | 0.90 | 2.90 | 7.20 | 100% | 54% |
| GET, pipeline 1 | valkey | 55,114 | 51,362 | 56,357 | 10% | -0% | 0.83 | 2.88 | 8.00 | 100% | 55% |
| SET, pipeline 16 | ours | 457,860 | 419,509 | 475,045 | 13% | -1% | 1.53 | 5.15 | 11.20 | 100% | 47% |
| SET, pipeline 16 | redis | 456,759 | 439,927 | 496,867 | 13% | -11% | 1.60 | 5.28 | 13.31 | 100% | 45% |
| SET, pipeline 16 | valkey | 432,802 | 284,769 | 435,585 | 53% | +53% | 1.67 | 6.17 | 14.91 | 100% | 46% |
| GET, pipeline 16 | ours | 463,507 | 425,636 | 470,969 | 11% | +0% | 1.53 | 5.12 | 11.39 | 100% | 43% |
| GET, pipeline 16 | redis | 495,442 | 473,697 | 509,844 | 8% | +3% | 1.46 | 5.12 | 12.80 | 100% | 46% |
| GET, pipeline 16 | valkey | 509,883 | 488,184 | 516,280 | 6% | +1% | 1.42 | 4.93 | 11.78 | 100% | 49% |

Spread = (max - min) / min. Server CPU is the median round; client CPU is the worst round.

- UNSTABLE: SET, pipeline 1, valkey: rounds differ by 21%.
- SET, pipeline 1: ranges overlap, no measurable difference between ours and redis.
- SET, pipeline 1: ranges overlap, no measurable difference between ours and valkey.
- SET, pipeline 1: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: GET, pipeline 1, redis: rounds differ by 22%.
- GET, pipeline 1: ranges overlap, no measurable difference between ours and redis.
- GET, pipeline 1: ranges overlap, no measurable difference between ours and valkey.
- GET, pipeline 1: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: SET, pipeline 16, valkey: rounds differ by 53%.
- SET, pipeline 16: ranges overlap, no measurable difference between ours and redis.
- SET, pipeline 16: ranges overlap, no measurable difference between ours and valkey.
- GET, pipeline 16: ranges overlap, no measurable difference between redis and valkey.

| Test | Ours as % of Redis (medians) | Lowest round | Highest round |
|---|---|---|---|
| SET, pipeline 1 | 98% | 92% | 104% |
| GET, pipeline 1 | 94% | 87% | 117% |
| SET, pipeline 16 | 100% | 93% | 107% |
| GET, pipeline 16 | 94% | 88% | 94% |

| Server | Memory with all keys loaded, median |
|---|---|
| ours | 207 MiB |
| redis | 158 MiB |
| valkey | 125 MiB |
