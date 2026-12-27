| Test | Server | Median ops/s | Min | Max | Spread | Last vs first | p50 ms | p99 ms | p99.9 ms | Server CPU | Client CPU |
|---|---|---|---|---|---|---|---|---|---|---|---|
| SET, pipeline 1 | ours | 52,259 | 38,094 | 57,635 | 51% | +7% | 0.87 | 2.50 | 6.40 | 100% | 55% |
| SET, pipeline 1 | redis | 62,174 | 42,708 | 64,490 | 51% | -4% | 0.76 | 1.98 | 5.50 | 100% | 55% |
| SET, pipeline 1 | valkey | 50,756 | 40,349 | 64,901 | 61% | -3% | 0.90 | 3.26 | 9.60 | 100% | 55% |
| GET, pipeline 1 | ours | 46,896 | 39,150 | 53,414 | 36% | -3% | 1.02 | 2.91 | 7.42 | 99% | 54% |
| GET, pipeline 1 | redis | 57,491 | 43,859 | 62,452 | 42% | -8% | 0.82 | 1.99 | 6.50 | 100% | 54% |
| GET, pipeline 1 | valkey | 54,578 | 35,081 | 59,177 | 69% | +2% | 0.87 | 3.90 | 9.21 | 100% | 54% |
| SET, pipeline 16 | ours | 513,021 | 344,302 | 567,481 | 65% | -1% | 1.41 | 4.22 | 11.78 | 100% | 54% |
| SET, pipeline 16 | redis | 400,939 | 324,174 | 536,050 | 65% | -25% | 1.82 | 5.25 | 11.71 | 100% | 54% |
| SET, pipeline 16 | valkey | 467,245 | 344,357 | 500,227 | 45% | -7% | 1.62 | 4.64 | 13.12 | 100% | 47% |
| GET, pipeline 16 | ours | 553,632 | 364,667 | 579,946 | 59% | -2% | 1.30 | 3.55 | 9.66 | 100% | 52% |
| GET, pipeline 16 | redis | 476,137 | 401,063 | 599,690 | 50% | -10% | 1.52 | 5.31 | 11.90 | 100% | 51% |
| GET, pipeline 16 | valkey | 533,262 | 406,280 | 593,699 | 46% | -10% | 1.42 | 3.63 | 10.56 | 100% | 49% |
| SET, pipeline 1, log everysec | ours | 64,814 | 63,224 | 67,256 | 6% | +4% | 0.69 | 2.08 | 4.74 | 100% | 54% |
| SET, pipeline 1, log everysec | redis | 56,750 | 49,792 | 58,080 | 17% | +17% | 0.79 | 2.40 | 10.69 | 100% | 50% |
| SET, pipeline 16, log everysec | ours | 490,967 | 446,700 | 560,962 | 26% | +14% | 1.53 | 4.13 | 12.35 | 100% | 47% |
| SET, pipeline 16, log everysec | redis | 333,707 | 333,416 | 366,050 | 10% | +10% | 2.17 | 6.82 | 15.36 | 100% | 34% |
| SET, pipeline 1, log always | ours | 7,374 | 7,260 | 7,482 | 3% | +2% | 5.54 | 18.69 | 45.82 | 26% | 9% |
| SET, pipeline 1, log always | redis | 7,210 | 6,956 | 7,228 | 4% | -4% | 5.79 | 18.43 | 43.01 | 27% | 7% |
| SET, pipeline 16, log always | ours | 77,316 | 71,893 | 82,926 | 15% | -7% | 9.98 | 28.54 | 61.70 | 32% | 12% |
| SET, pipeline 16, log always | redis | 69,512 | 68,155 | 70,929 | 4% | +2% | 11.33 | 28.03 | 72.70 | 36% | 11% |

Spread = (max - min) / min. Server CPU is the median round; client CPU is the worst round.

| Test | Ours as % of Redis (medians) | Lowest round | Highest round |
|---|---|---|---|
| SET, pipeline 1 | 84% | 81% | 92% |
| GET, pipeline 1 | 82% | 76% | 102% |
| SET, pipeline 16 | 128% | 96% | 159% |
| GET, pipeline 16 | 116% | 91% | 134% |
| SET, pipeline 1, log everysec | 114% | 111% | 130% |
| SET, pipeline 16, log everysec | 147% | 134% | 153% |
| SET, pipeline 1, log always | 102% | 101% | 106% |
| SET, pipeline 16, log always | 111% | 101% | 122% |

| Fixed rate | Server | Requests/s, wanted | reached (median) | p50 ms (min-max) | p99 ms (min-max) | p99.9 ms (min-max) | Server CPU |
|---|---|---|---|---|---|---|---|
| SET, pipeline 1 | ours | 20,400 | 20,367 | 0.21 (0.21-0.27) | 1.52 (1.24-4.64) | 5.95 (5.18-11.58) | 33% |
| SET, pipeline 1 | redis | 20,400 | 20,371 | 0.25 (0.24-0.39) | 2.64 (1.69-5.82) | 6.66 (4.89-14.59) | 42% |
| SET, pipeline 1 | valkey | 20,400 | 20,381 | 0.27 (0.25-0.39) | 2.14 (1.61-5.47) | 5.63 (4.99-11.52) | 45% |
| GET, pipeline 1 | ours | 20,400 | 20,379 | 0.24 (0.21-0.26) | 2.17 (1.80-4.01) | 4.86 (4.61-7.46) | 39% |
| GET, pipeline 1 | redis | 20,400 | 20,374 | 0.26 (0.24-0.53) | 2.51 (1.05-5.82) | 4.86 (3.71-11.90) | 50% |
| GET, pipeline 1 | valkey | 20,400 | 20,383 | 0.26 (0.24-0.30) | 2.08 (1.46-4.35) | 6.27 (4.58-7.55) | 43% |

| Server | Memory with all keys loaded, median |
|---|---|
| ours | 88 MiB |
| redis | 158 MiB |
| valkey | 125 MiB |

- UNSTABLE: SET, pipeline 1, ours: rounds differ by 51%.
- UNSTABLE: SET, pipeline 1, redis: rounds differ by 51%.
- UNSTABLE: SET, pipeline 1, valkey: rounds differ by 61%.
- SET, pipeline 1: ranges overlap, no measurable difference between ours and redis.
- SET, pipeline 1: ranges overlap, no measurable difference between ours and valkey.
- SET, pipeline 1: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: GET, pipeline 1, ours: rounds differ by 36%.
- UNSTABLE: GET, pipeline 1, redis: rounds differ by 42%.
- UNSTABLE: GET, pipeline 1, valkey: rounds differ by 69%.
- GET, pipeline 1: ranges overlap, no measurable difference between ours and redis.
- GET, pipeline 1: ranges overlap, no measurable difference between ours and valkey.
- GET, pipeline 1: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: SET, pipeline 16, ours: rounds differ by 65%.
- UNSTABLE: SET, pipeline 16, redis: rounds differ by 65%.
- UNSTABLE: SET, pipeline 16, valkey: rounds differ by 45%.
- SET, pipeline 16: ranges overlap, no measurable difference between ours and redis.
- SET, pipeline 16: ranges overlap, no measurable difference between ours and valkey.
- SET, pipeline 16: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: GET, pipeline 16, ours: rounds differ by 59%.
- UNSTABLE: GET, pipeline 16, redis: rounds differ by 50%.
- UNSTABLE: GET, pipeline 16, valkey: rounds differ by 46%.
- GET, pipeline 16: ranges overlap, no measurable difference between ours and redis.
- GET, pipeline 16: ranges overlap, no measurable difference between ours and valkey.
- GET, pipeline 16: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: SET, pipeline 1, log everysec, redis: rounds differ by 17%.
- UNSTABLE: SET, pipeline 16, log everysec, ours: rounds differ by 26%.
- UNSTABLE: SET, pipeline 16, log always, ours: rounds differ by 15%.
- Fixed rate, SET, pipeline 1, p99: ranges overlap, no measurable difference between ours and redis.
- Fixed rate, SET, pipeline 1, p99: ranges overlap, no measurable difference between ours and valkey.
- Fixed rate, SET, pipeline 1, p99: ranges overlap, no measurable difference between redis and valkey.
- Fixed rate, SET, pipeline 1: the rate is 40% of the slowest server's full speed.
- RATE NOT REACHED: Fixed rate, GET, pipeline 1, redis: only 19,641/s in one round, so its times are not comparable.
- Fixed rate, GET, pipeline 1, p99: ranges overlap, no measurable difference between ours and redis.
- Fixed rate, GET, pipeline 1, p99: ranges overlap, no measurable difference between ours and valkey.
- Fixed rate, GET, pipeline 1, p99: ranges overlap, no measurable difference between redis and valkey.
- Fixed rate, GET, pipeline 1: the rate is 44% of the slowest server's full speed.
