# Performance baselines

Measures the 2026-07-28 server and client on one Linux machine, so that a
change of runtime or HTTP stack can be compared with what came before.

| File | What it is |
| --- | --- |
| `src/bin/bench-server.rs` | A server with one of each operation and an in-memory task store |
| `src/bin/bench-load.rs` | Cancellation, notification delivery and the client, which `oha` cannot measure |
| `run.py` | Runs every case and writes one row per run |
| `results/` | Recorded results: the rows, the environment, the rates and the `Cargo.lock` |

## Method

- The server has 4 Tokio workers on processors 0 to 3. The load runs on 6 to 11
  and 18 to 23. Nothing else may run on the machine.
- Each operation is offered at a fixed rate on 64 connections. Beside it,
  `tasks/get` runs at 500 a second on 4 connections, to show whether status
  requests stay quick under load.
- Each operation has two rates, at which the server uses about 40% and 70% of
  its four processors. `calibrate` finds them once. A comparison reuses the same
  rates file.
- Each run has a fresh server, 4 s of warm-up and 8 s measured. There are 10
  runs, each starting at a different case. `CASES=screen` measures a shorter set
  at the higher rate, for 3 runs of each server in turn.
- `tools-call-io` calls `echo` on a second server, which runs beside the load on
  Tokio. `tools-call-compute` computes for about a millisecond without yielding;
  `BENCH_TUNED=1` runs it under `block_in_place` on Tokio and on compute workers
  on native.
- Latency counts from when a request was due, so a stall is not hidden. For a
  streamed reply it is the time to the last event.
- `cancel` is the time from closing a response stream until the handler is
  dropped. `listen` is the time from sending a notification until each of 64
  listeners reads it. `client-call` is `turul-mcp-client` calling a tool, and
  its processor time is the client's.
- A run fails on any error, a wrong first or last reply, bytes that are not the
  replies' length, or less than 99% of its rate. `run.py check` checks every reply
  at a low rate, once for a build; its file is kept with the rows.

## Run it

Needs `oha`, `taskset` and Python 3.11.

```bash
cargo build --release -p turul-mcp-bench
bins=${CARGO_TARGET_DIR:-target}/release
benchmarks/run.py check "$bins" check.json           # once per build
benchmarks/run.py calibrate "$bins" rates.json       # once per machine
benchmarks/run.py measure "$bins" rates.json out.tsv
benchmarks/run.py summary out.tsv
```

`BENCH_BACKEND=native` measures the server on turul-rt's native backend, with the
same 4 workers. The client of `client-call` stays on Tokio. There a shortfall of the
rate is recorded in the `achieved_per_s` column rather than failing the run.

`RUNS=1 WARM_S=0.5 MEASURE_S=1` checks the harness in under a minute. Its figures are
not a baseline.
