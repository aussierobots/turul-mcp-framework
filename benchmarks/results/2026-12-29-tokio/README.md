# Tokio baseline, 2026-12-29

The 0.4 server and client on Tokio, hyper and reqwest. Medians of 10 runs, with
the lowest and highest. `environment.json` has the revision and the machine.

| Case | Load | rate | p50_us | p99_us | cpu_us_per_op | server_cpus_used | probe_p50_us | probe_p99_us |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| discover | 40 | 128800 | 304.1 (298.2 to 305) | 734.3 (723.8 to 764.7) | 11.78 (11.72 to 11.9) | 1.504 (1.497 to 1.52) | 32.17 (31.82 to 32.7) | 329.7 (319.3 to 339.7) |
| discover | 70 | 243200 | 667.4 (648.1 to 676.5) | 1476 (1425 to 1563) | 11.75 (11.65 to 11.85) | 2.8 (2.775 to 2.823) | 142.6 (137 to 147.4) | 379.5 (367 to 385.6) |
| tools-list | 40 | 50400 | 316.8 (313 to 322.1) | 776.8 (770.2 to 829.1) | 30.66 (30.58 to 30.83) | 1.552 (1.548 to 1.561) | 32.84 (32.69 to 32.99) | 585.8 (562.6 to 606.6) |
| tools-list | 70 | 92300 | 647.8 (639.6 to 655.5) | 1504 (1490 to 2846) | 30.44 (30.3 to 30.59) | 2.798 (2.786 to 2.813) | 187.4 (177.6 to 199.5) | 898.9 (861.5 to 962.9) |
| tools-call | 40 | 114100 | 297.4 (293 to 300.7) | 725.5 (712.6 to 738.1) | 13.25 (13.16 to 13.44) | 1.503 (1.492 to 1.524) | 31.97 (31.47 to 32.35) | 364.7 (351 to 374) |
| tools-call | 70 | 215200 | 638.7 (627 to 646.6) | 1418 (1391 to 1457) | 13.21 (13.14 to 13.27) | 2.795 (2.778 to 2.805) | 148 (140.3 to 160) | 415.6 (408.5 to 426.5) |
| tools-call-stream | 40 | 18600 | 459.5 (445.8 to 467.7) | 945.5 (939.7 to 950.4) | 84.15 (83.32 to 84.5) | 1.603 (1.588 to 1.61) | 37.39 (36.92 to 37.7) | 196 (183.3 to 206.8) |
| tools-call-stream | 70 | 27800 | 932 (925 to 939.6) | 2066 (2028 to 2182) | 99.46 (99.13 to 99.83) | 2.806 (2.796 to 2.816) | 52.05 (51.06 to 52.81) | 213.7 (195.2 to 227.5) |
| task-create | 40 | 74100 | 310.5 (307.2 to 312.1) | 7.067e+04 (6.788e+04 to 7.388e+04) | 20.72 (20.65 to 20.78) | 1.535 (1.529 to 1.539) | 32.3 (31.79 to 32.7) | 5.259e+04 (5.162e+04 to 5.462e+04) |
| task-create | 70 | 137000 | 720.9 (714.7 to 729.5) | 2.102e+05 (2.071e+05 to 2.234e+05) | 20.68 (20.6 to 20.75) | 2.808 (2.797 to 2.817) | 240.2 (227 to 250.5) | 1.581e+05 (1.538e+05 to 1.709e+05) |
| resources-read | 40 | 113800 | 321.1 (318.6 to 325.1) | 7.658e+04 (7.537e+04 to 7.816e+04) | 13.94 (13.89 to 14) | 1.577 (1.571 to 1.583) | 32.55 (32.37 to 33.1) | 5.353e+04 (5.174e+04 to 5.423e+04) |
| resources-read | 70 | 211300 | 820.7 (811 to 829.7) | 2.423e+05 (2.384e+05 to 2.461e+05) | 14.09 (14.04 to 14.11) | 2.925 (2.915 to 2.928) | 192.8 (188 to 199.2) | 1.828e+05 (1.777e+05 to 1.865e+05) |
| prompts-get | 40 | 114700 | 299.9 (295.1 to 301.2) | 729.5 (725.2 to 733.5) | 13.16 (13.12 to 13.23) | 1.499 (1.495 to 1.507) | 31.98 (31.69 to 32.53) | 359.8 (354.7 to 370.6) |
| prompts-get | 70 | 215700 | 637.6 (633.5 to 644.3) | 1428 (1397 to 1493) | 13.12 (12.97 to 13.19) | 2.78 (2.746 to 2.794) | 146.9 (133.3 to 157.4) | 414.8 (402.2 to 438.5) |
| completion | 40 | 125000 | 300.6 (297.7 to 305.3) | 732.7 (728.6 to 741.2) | 12.25 (12.13 to 12.32) | 1.518 (1.504 to 1.528) | 31.34 (31.16 to 31.64) | 339 (327.5 to 353.5) |
| completion | 70 | 233200 | 637 (633 to 647.6) | 1450 (1400 to 1531) | 12.21 (12.18 to 12.29) | 2.793 (2.785 to 2.811) | 142.8 (135.8 to 145.9) | 385.5 (371.5 to 396.2) |
| client-call | 2000 | 2000 | 48.5 (48 to 49) | 87 (85 to 89) | 26.25 (25.62 to 26.25) |  |  |  |
| client-call | 8000 | 8000 | 53 (53 to 53) | 83 (82 to 84) | 28.12 (27.97 to 28.28) |  |  |  |
| cancel |  |  | 14 (14 to 15) | 27.5 (22 to 31) |  |  |  |  |
| listen |  |  | 288 (283 to 294) | 367 (361 to 370) |  |  |  |  |

## Read with these

- **`TCP_NODELAY` is set.** The released 0.4 server does not set it, and a
  streamed reply then waits for the client's delayed acknowledgement. The other
  runtimes set it, so a baseline without it would credit them with this fix.
  `tools-call-stream` on 64 connections, one run of 3 s each:

  | Offered per second | Without: served, p50 | With: served, p50 |
  | ---: | ---: | ---: |
  | 1000 | 999, 69 us | 1000, 68 us |
  | 2000 | 1542, 362 ms | 1998, 73 us |
  | 8000 | 1565, 1229 ms | 7996, 143 us |

- **`resources-read` leaks memory**, about 200 bytes a call, so its p99 contains
  the growth of a map. Compare its p50 and processor time only.
- **`task-create`** keeps every task, so its p99 contains the growth of the
  in-memory store, on any runtime.
- `cancel` has 200 samples a run, so its p99 is only indicative.
