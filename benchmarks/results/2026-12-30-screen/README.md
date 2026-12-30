# Screen, Tokio against native, 2026-12-30

Revision `dd78d387`, turul-rt `7cf613c`, default settings unless marked. 4 server
workers on processors 0 to 3, load on 6 to 11 and 18 to 23, 4 s warm-up, 8 s
measured, medians of 3 rounds with Tokio and native in turn. Rates are 70% of
Tokio's, fixed before the rounds (`rates.json`). Every reply of each build and
setting was checked once (`check-*.json`). Every rate was met. Latencies are in
microseconds, CPU is per operation, and "status" is the `tasks/get` probe beside
the load. Three rounds screen for differences; they are not a comparison to quote.

| Case | Rate | p50 Tokio | p50 native | p99 Tokio | p99 native | CPU Tokio | CPU native | status p99 Tokio | status p99 native |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| tools-call | 215,700 | 667 | 722 | 1493 | 1576 | 13.3 | 13.65 | 427 | 375 |
| tools-call-stream | 27,600 | 936 | 902 | 2071 | 2224 | 100.7 | 94.4 | 214 | 640 |
| resources-read | 230,000 | 634 | 726 | 1426 | 1588 | 12.35 | 12.59 | 385 | 345 |
| tasks-get | 200,300 | 641 | 706 | 1424 | 1553 | 14.16 | 14.36 | 445 | 395 |
| tools-call-io | 86,400 | 811 | 873 | 1707 | 1745 | 32.67 | 33.5 | 509 | 385 |
| tools-call-compute | 1,900 | 1460 | 1465 | 2884 | 2759 | 1147 | 1147 | 1255 | 1239 |
| tools-call-compute, tuned | 1,900 | 1461 | 1651 | 2926 | 3271 | 1149 | 1153 | 1255 | 1378 |
| cancel | | 15 | 15 | 24 | 26 | | | | |
| listen (64 listeners) | | 287 | 282 | 363 | 361 | | | | |

Tuned: Tokio runs the computing tool under `block_in_place`; native gives it the
`Cpu` class and 4 compute workers.

- Streamed calls now keep Tokio's rate on native, with less processor time.
- Native p50 is 8% to 15% higher on `tools-call`, `resources-read`, `tasks-get`
  and `tools-call-io`; p99 is 2% to 11% higher.
- Status requests beside streamed calls are still slower on native (p99 640
  against 214).
- On the computing tool, compute workers made native slower (p50 13%, p99 19%).
