# 0.5 against the Tokio baseline, 2026-12-29

The same cases and rates as `../2026-12-29-tokio`, at revision `385cf208`, with the
server on Tokio (`../2026-12-29-0.5-tokio`) and on the native backend
(`../2026-12-29-0.5-native`). Medians of 10 runs; latencies in microseconds unless
marked. The client of `client-call` is on Tokio and reqwest in all three.

| Case | Load | p50 base | p50 Tokio | p50 native | p99 base | p99 Tokio | p99 native | CPU/op base | CPU/op Tokio | CPU/op native |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| discover | 40 | 304.1 | 293.1 | 319 | 734.3 | 719.3 | 765.1 | 11.78 | 11.66 | 11.86 |
| discover | 70 | 667.4 | 638.8 | 731.1 | 1476 | 1498 | 1660 | 11.75 | 11.65 | 11.95 |
| tools-list | 40 | 316.8 | 280.6 | 286 | 776.8 | 695.8 | 706.5 | 30.66 | 28.24 | 28.26 |
| tools-list | 70 | 647.8 | 586.9 | 613.5 | 1504 | 1368 | 1363 | 30.44 | 28.32 | 28.49 |
| tools-call | 40 | 297.4 | 294.4 | 313.1 | 725.5 | 721.2 | 758.6 | 13.25 | 13.23 | 13.41 |
| tools-call | 70 | 638.7 | 634.5 | 715.5 | 1418 | 1440 | 1523 | 13.21 | 13.24 | 13.5 |
| tools-call-stream | 40 | 459.5 | 461.7 | 458.1 | 945.5 | 965.8 | 1195 | 84.15 | 84.4 | 95.09 |
| tools-call-stream | 70 | 932 | 956.3 | 89.8 ms | 2066 | 2138 | 181 ms | 99.46 | 101.8 | 136.6 |
| task-create | 40 | 310.5 | 450.4 | 432.8 | 70.7 ms | 71.4 ms | 76.2 ms | 20.72 | 24.69 | 25.7 |
| task-create | 70 | 720.9 | 1209 | 74.7 ms | 210 ms | 215 ms | 219 ms | 20.68 | 24.73 | 26.05 |
| resources-read | 40 | 321.1 | 272 | 289.5 | 76.6 ms | 666.1 | 701.5 | 13.94 | 12.32 | 12.54 |
| resources-read | 70 | 820.7 | 573 | 631.1 | 242 ms | 1346 | 1400 | 14.09 | 12.3 | 12.56 |
| prompts-get | 40 | 299.9 | 283.5 | 306.8 | 729.5 | 692.5 | 739.2 | 13.16 | 12.77 | 12.96 |
| prompts-get | 70 | 637.6 | 616 | 689.5 | 1428 | 1381 | 1478 | 13.12 | 12.68 | 13.05 |
| completion | 40 | 300.6 | 320.9 | 348.6 | 732.7 | 781.1 | 834.8 | 12.25 | 12.97 | 13.27 |
| completion | 70 | 637 | 710.6 | 801.1 | 1450 | 1552 | 1734 | 12.21 | 12.89 | 13.25 |
| client-call | 2000 | 48.5 | 49 | 48 | 87 | 88 | 85 | 26.25 | 26.25 | 25.94 |
| client-call | 8000 | 53 | 53 | 54 | 83 | 83 | 81 | 28.12 | 28.75 | 28.75 |
| cancel |  | 14 | 15 | 15 | 27.5 | 23.5 | 22 |  |  |  |
| listen |  | 288 | 288.5 | 282 | 367 | 365 | 359 |  |  |  |

## Read with these

- **Task creation was slower on Tokio** in these runs: p50 up 45% and 68%, processor
  time up 19%. Each creation was spawned and joined so that it survives a client that
  leaves. It now runs where it is awaited and is spawned only if dropped, and measures
  311.7 and 723.9 us p50, 21.05 and 20.97 us of processor time (medians of 3 runs),
  level with the baseline. The task rows of the table are from before that. On native it now keeps up
  with both rates, at 328 and 895 us p50.
- **The native backend does not keep up** with two of Tokio's rates in these runs: streamed calls
  at 70% load (2.3% short, p50 90 ms, processor time up 37%) and task creation at
  70% load (0.9% short).
- **turul-rt's experimental `TURUL_RT_NATIVE_STEAL=half` closes the streamed-call gap.**
  At revision `fd50f60b`, 27,800 streamed calls a second (medians of 3 runs) gave p50
  926 us and 95 us of processor time, against 961 us and 102 us on Tokio. Native
  without it gave p50 89 ms, 136 us and 2.1% short. Plain calls and task creation
  changed little. Status requests beside streamed calls stayed slower than on Tokio
  (p99 518 to 651 us against about 210 us). No other run in these results uses it. turul-rt
  makes it the default from `7cf613c`, which `ci/turul-rt.rev` now pins.
- **`resources-read` no longer leaks**, so its p99 is now comparable and is far
  below the baseline's.
- Status requests beside the load are answered sooner on native (p99 20% to 30%
  lower) except beside streamed calls (2.5 to 3 times higher).
