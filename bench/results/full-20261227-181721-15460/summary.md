| Test | Server | Median ops/s | Min | Max | Spread | Last vs first | p50 ms | p99 ms | p99.9 ms | Server CPU | Client CPU |
|---|---|---|---|---|---|---|---|---|---|---|---|
| SET, pipeline 1 | redis | 54,570 | 43,625 | 62,570 | 43% | +15% | 0.85 | 2.16 | 5.57 | 100% | 58% |
| SET, pipeline 1 | valkey | 60,464 | 57,923 | 64,865 | 12% | -5% | 0.75 | 1.92 | 6.37 | 100% | 52% |
| GET, pipeline 1 | redis | 53,456 | 36,501 | 59,751 | 64% | -8% | 0.87 | 2.80 | 7.07 | 100% | 59% |
| GET, pipeline 1 | valkey | 58,877 | 52,223 | 61,924 | 19% | -5% | 0.81 | 2.02 | 6.50 | 100% | 57% |
| SET, pipeline 16 | redis | 400,137 | 350,929 | 517,056 | 47% | -30% | 1.70 | 7.55 | 16.00 | 100% | 53% |
| SET, pipeline 16 | valkey | 485,287 | 458,039 | 517,861 | 13% | -10% | 1.56 | 4.16 | 10.18 | 100% | 46% |
| GET, pipeline 16 | redis | 528,901 | 487,122 | 556,529 | 14% | +9% | 1.39 | 4.06 | 11.78 | 100% | 48% |
| GET, pipeline 16 | valkey | 583,182 | 456,951 | 598,583 | 31% | +2% | 1.29 | 3.66 | 8.96 | 100% | 48% |

Spread = (max - min) / min. Server CPU is the median round; client CPU is the worst round.

- UNSTABLE: SET, pipeline 1, redis: rounds differ by 43%.
- SET, pipeline 1: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: GET, pipeline 1, redis: rounds differ by 64%.
- UNSTABLE: GET, pipeline 1, valkey: rounds differ by 19%.
- GET, pipeline 1: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: SET, pipeline 16, redis: rounds differ by 47%.
- SET, pipeline 16: ranges overlap, no measurable difference between redis and valkey.
- UNSTABLE: GET, pipeline 16, valkey: rounds differ by 31%.
- GET, pipeline 16: ranges overlap, no measurable difference between redis and valkey.
