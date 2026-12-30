#!/usr/bin/env python3
"""Measures the benchmark server and client. README.md has the method.

run.py check     BIN_DIR CHECK.json           check every reply of each operation
run.py calibrate BIN_DIR RATES.json           find the two rates of each operation
run.py measure   BIN_DIR RATES.json OUT.tsv   run every case RUNS times
run.py summary   OUT.tsv                      print the medians as a table

Environment: CASES (screen for the screening cases), BENCH_BACKEND, BENCH_TUNED, RUNS (10), WARM_S (4), MEASURE_S (8), SERVER_CPUS (0-3), LOAD_CPUS (6-11,18-23).
"""

import contextlib
import csv
import datetime
import hashlib
import json
import os
import pathlib
import platform
import re
import statistics
import subprocess
import sys
import time
import urllib.request

RUNS = int(os.environ.get("RUNS", "10"))
WARM_S = float(os.environ.get("WARM_S", "4"))
MEASURE_S = float(os.environ.get("MEASURE_S", "8"))
SERVER_CPUS = os.environ.get("SERVER_CPUS", "0-3")
LOAD_CPUS = os.environ.get("LOAD_CPUS", "6-11,18-23")
WORKERS = 4
CONNECTIONS = 64
# The cases of a screen; `CASES=screen` measures these at the higher rate only.
SCREEN = ["tools-call", "tools-call-stream", "resources-read", "tasks-get", "tools-call-io",
          "tools-call-compute", "cancel", "listen"]
PROBE_CONNECTIONS, PROBE_RATE = 4, 500
SHARES = {"40": 0.40, "70": 0.70}
CLIENT_RATES = [2000, 8000]
TICK_US = 1_000_000 / os.sysconf("SC_CLK_TCK")
PROGRESS_EVENTS = 16
CHECKED = 200
COLUMNS = ["case", "load", "run", "offered", "count", "rate", "achieved_per_s", "p50_us", "p99_us",
           "cpu_us_per_op", "server_cpus_used", "probe_p50_us", "probe_p99_us"]

EXT = "io.modelcontextprotocol/tasks"


def body(method, params, meta=None, ext=False):
    caps = {"extensions": {EXT: {}}} if ext else {}
    full = {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "bench", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": caps,
        **(meta or {}),
    }
    return {"jsonrpc": "2.0", "id": 1, "method": method, "params": {**params, "_meta": full}}


# Each operation: the request, its Mcp-Name, and a check of the reply.
def text_is(wanted):
    return lambda reply: wanted in reply["result"]["content"][0]["text"]


OPERATIONS = {
    "discover": (body("server/discover", {}), None, lambda r: "capabilities" in r["result"]),
    "tools-list": (body("tools/list", {}), None, lambda r: len(r["result"]["tools"]) == 8),
    "tools-call": (body("tools/call", {"name": "echo", "arguments": {"text": "hi"}}), "echo", text_is("hi")),
    "tools-call-io": (body("tools/call", {"name": "fetch", "arguments": {"text": "hi"}}), "fetch", text_is("hi")),
    "tools-call-compute": (body("tools/call", {"name": "compute", "arguments": {}}), "compute",
                           text_is("computed")),
    # Its request names the task, so `load` makes it.
    "tasks-get": (None, None, None),
    "tools-call-stream": (
        body("tools/call", {"name": "stream", "arguments": {}}, meta={"progressToken": "p"}),
        "stream", text_is("done")),
    "task-create": (body("tools/call", {"name": "job", "arguments": {"text": "hi"}}, ext=True), "job",
                    lambda r: "taskId" in r["result"]),
    "resources-read": (body("resources/read", {"uri": "bench://text"}), "bench://text",
                       lambda r: r["result"]["contents"][0]["text"] == "text"),
    "prompts-get": (body("prompts/get", {"name": "review", "arguments": {"language": "rust"}}), "review",
                    lambda r: "rust" in r["result"]["messages"][0]["content"]["text"]),
    "completion": (
        body("completion/complete", {"ref": {"type": "ref/prompt", "name": "review"},
                                     "argument": {"name": "language", "value": "ru"}}),
        None, lambda r: r["result"]["completion"]["values"] == ["ruby", "rust"]),
}


def headers(request, name):
    found = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
             "MCP-Protocol-Version": "2026-07-28", "Mcp-Method": request["method"]}
    if name:
        found["Mcp-Name"] = name
    return found


def send(url, request, name):
    """One request. Returns its messages and the bytes of the body."""
    call = urllib.request.Request(url, json.dumps(request).encode(), headers(request, name))
    with urllib.request.urlopen(call, timeout=5) as response:
        raw = response.read()
        if response.headers["Content-Type"].startswith("text/event-stream"):
            lines = [line for line in raw.decode().splitlines() if line.startswith("data:")]
            return [json.loads(line[5:]) for line in lines], len(raw)
        return [json.loads(raw)], len(raw)


def checked(url, operation):
    """Sends one request, checks the reply and returns its length."""
    request, name, passes = OPERATIONS[operation]
    messages, length = send(url, request, name)
    if "result" not in messages[-1] or not passes(messages[-1]):
        sys.exit(f"{operation}: a wrong reply: {messages[-1]}")
    events = [m for m in messages[:-1] if m.get("method") == "notifications/progress"]
    if len(events) != (PROGRESS_EVENTS if operation == "tools-call-stream" else 0):
        sys.exit(f"{operation}: {len(events)} progress events")
    return length


def cpu_us(pid):
    fields = pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) * TICK_US


@contextlib.contextmanager
def server(bins, cpus=SERVER_CPUS, extra=None):
    env = {**os.environ, "TOKIO_WORKER_THREADS": str(WORKERS), **(extra or {})}
    process = subprocess.Popen(["taskset", "-c", cpus, str(bins / "bench-server")],
                               stdout=subprocess.PIPE, text=True, env=env)
    try:
        address = process.stdout.readline().removeprefix("listening ").strip()
        if not address:
            sys.exit("the server did not start")
        yield f"http://{address}/mcp", process.pid
    finally:
        process.kill()
        process.wait()


def oha(url, request, name, connections, rate, seconds):
    args = ["taskset", "-c", LOAD_CPUS, "oha", "--no-tui", "--output-format", "json", "-w",
            "--latency-correction", "-m", "POST", "-c", str(connections), "-q", str(rate),
            "-z", f"{seconds}s", "-d", json.dumps(request)]
    for key, value in headers(request, name).items():
        args += ["-H", f"{key}: {value}"]
    return subprocess.Popen([*args, url], stdout=subprocess.PIPE, text=True)


def finish(process, rate, seconds, what):
    out = json.loads(process.communicate()[0])
    if process.returncode or out["errorDistribution"] or set(out["statusCodeDistribution"]) != {"200"}:
        sys.exit(f"{what}: errors: {out['errorDistribution']} {out['statusCodeDistribution']}")
    count = out["statusCodeDistribution"]["200"]
    return {"count": count, "achieved_per_s": count / max(seconds, out["summary"]["total"]),
            "size": out["summary"]["sizePerRequest"], "bytes": out["summary"]["totalData"],
            "p50_us": out["latencyPercentiles"]["p50"] * 1e6,
            "p99_us": out["latencyPercentiles"]["p99"] * 1e6}


@contextlib.contextmanager
def measured(bins, operation):
    """The server under test. For `tools-call-io` it has a peer beside the load, on Tokio
    whatever the server under test runs on."""
    if operation != "tools-call-io":
        with server(bins) as found:
            yield found
        return
    with server(bins, LOAD_CPUS, {"BENCH_BACKEND": "tokio"}) as (peer, _):
        with server(bins, extra={"BENCH_PEER": peer}) as found:
            yield found


def make_task_probe(url):
    """Makes a task, waits for it, and makes `tasks-get` ask for it."""
    job, _ = send(url, OPERATIONS["task-create"][0], "job")
    task = job[-1]["result"]["taskId"]
    probe = body("tasks/get", {"taskId": task}, ext=True)
    time.sleep(0.05)
    if send(url, probe, task)[0][-1]["result"]["status"] != "completed":
        sys.exit("the probe's task did not complete")
    OPERATIONS["tasks-get"] = (probe, task, lambda r: r["result"]["status"] == "completed")
    return probe, task


def load(bins, operation, rate, warm, seconds, searching=False):
    """A fresh server, a warm-up, then the operation and the status probe side by side."""
    with measured(bins, operation) as (url, pid):
        probe, task = make_task_probe(url)
        request, name, _ = OPERATIONS[operation]
        length = checked(url, operation)
        oha(url, request, name, CONNECTIONS, rate, warm).communicate()
        before, began = cpu_us(pid), time.monotonic()
        main = oha(url, request, name, CONNECTIONS, rate, seconds)
        side = oha(url, probe, task, PROBE_CONNECTIONS, PROBE_RATE, seconds)
        row = finish(main, rate, seconds, operation)
        probed = finish(side, PROBE_RATE, seconds, "probe")
        used, elapsed = cpu_us(pid) - before, time.monotonic() - began
        last = checked(url, operation)
    # oha counts any 200 as a success, so a reply of another length is caught here. The ids of
    # stream events gain digits as the server runs, so the length may grow from the first to the last.
    # Where every reply has one length, the bytes received are exactly that many replies.
    if length == last and operation != "tools-call-stream":
        if row["bytes"] != row["count"] * length:
            sys.exit(f"{operation}: {row['bytes']} bytes, not {row['count']} replies of {length}")
    elif not length - 1 <= row["size"] <= last + 1:
        sys.exit(f"{operation}: {row['size']} bytes a reply, not {length} to {last}")
    row |= {"offered": rate * seconds, "cpu_us_per_op": used / (row["count"] + probed["count"]), "server_cpus_used": used / elapsed / 1e6,
            "probe_p50_us": probed["p50_us"], "probe_p99_us": probed["p99_us"]}
    for what, got, wanted in [(operation, row, rate), ("probe", probed, PROBE_RATE)]:
        if not searching and got["achieved_per_s"] < 0.99 * wanted:
            short = f"{what}: {got['achieved_per_s']:.0f} a second of {wanted}"
            # Another backend not keeping up with Tokio's rate is a result, and is recorded.
            if os.environ.get("BENCH_BACKEND", "tokio") == "tokio":
                sys.exit(f"{short}; this is not a baseline")
            print(short, file=sys.stderr)
    return row


def check(bins, out):
    """Checks every reply of each operation at a low rate, once for a build and not timed."""
    checked_replies = {}
    for operation in OPERATIONS:
        with measured(bins, operation) as (url, _):
            if operation == "tasks-get":
                make_task_probe(url)
            for _ in range(CHECKED):
                checked(url, operation)
        checked_replies[operation] = CHECKED
    result = {"environment": environment(bins), "replies_checked": checked_replies}
    pathlib.Path(out).write_text(json.dumps(result, indent=2) + "\n")


def calibrate(bins, rates_file):
    rates = {}
    for operation in OPERATIONS:
        if os.environ.get("CASES") == "screen" and operation not in SCREEN:
            continue
        rate = 2000
        found = {}
        for label, share in SHARES.items():
            # The cost of a request changes with the load, for a stream upwards, so a full step
            # would overshoot. Four damped ones settle it.
            for _ in range(4):
                row = load(bins, operation, rate, 0.5, 2, searching=True)
                step = (share * WORKERS / row["server_cpus_used"]) ** 0.7
                rate = max(100, int(round(rate * step, -2)))
            row = load(bins, operation, rate, 0.5, 2)
            print(f"{operation} {rate}: {row['server_cpus_used'] / WORKERS:.0%}", file=sys.stderr)
            found[label] = rate
        rates[operation] = found
    pathlib.Path(rates_file).write_text(json.dumps(rates, indent=2) + "\n")


def tool(bins, *args):
    return json.loads(subprocess.run(["taskset", "-c", LOAD_CPUS, str(bins / "bench-load"), *map(str, args)],
                                     stdout=subprocess.PIPE, check=True, text=True).stdout)


def environment(bins):
    root = pathlib.Path(__file__).resolve().parent.parent
    run = lambda *a: subprocess.run(a, cwd=root, stdout=subprocess.PIPE, text=True).stdout.strip()
    governor = pathlib.Path("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
    return {
        "date": datetime.datetime.now(datetime.UTC).isoformat(timespec="seconds"),
        "revision": run("git", "rev-parse", "HEAD"),
        "uncommitted": bool(run("git", "status", "--porcelain", "--untracked-files=no")),
        "rustc": run("rustc", "--version"), "oha": run("oha", "--version"), "kernel": platform.release(),
        "processor": re.search(r"model name\s*: (.*)", pathlib.Path("/proc/cpuinfo").read_text())[1],
        "governor": governor.read_text().strip() if governor.exists() else "unknown",
        "backend": os.environ.get("BENCH_BACKEND", "tokio"), "tuned": os.environ.get("BENCH_TUNED") == "1",
        "server_cpus": SERVER_CPUS, "load_cpus": LOAD_CPUS, "server_workers": WORKERS,
        "warm_s": WARM_S, "measure_s": MEASURE_S, "runs": RUNS, "load_average_before": os.getloadavg(),
        "sha256": {b: hashlib.sha256((bins / b).read_bytes()).hexdigest() for b in ["bench-server", "bench-load"]},
    }


def measure(bins, rates_file, out):
    rates = json.loads(pathlib.Path(rates_file).read_text())
    cases = [(op, label, rate) for op, found in rates.items() for label, rate in found.items()]
    cases += [("client-call", str(rate), rate) for rate in CLIENT_RATES] + [("cancel", "", 0), ("listen", "", 0)]
    if os.environ.get("CASES") == "screen":
        cases = [c for c in cases if c[0] in SCREEN and c[1] != "40"]
    env = environment(bins)
    with open(out, "w", newline="") as file:
        rows = csv.DictWriter(file, COLUMNS, delimiter="\t", lineterminator="\n", extrasaction="ignore")
        rows.writeheader()
        for run in range(RUNS):
            # Each run starts at another case, so that a drift of the machine does not fall on one.
            shift = run * 5 % len(cases)
            for case, label, rate in cases[shift:] + cases[:shift]:
                if case in rates:
                    row = load(bins, case, rate, WARM_S, MEASURE_S)
                else:
                    with server(bins) as (url, _):
                        if case == "client-call":
                            row = tool(bins, "client", url, CONNECTIONS, rate, MEASURE_S)
                            if row["achieved_per_s"] < 0.99 * rate:
                                sys.exit(f"client: {row['achieved_per_s']:.0f} a second of {rate}")
                        elif case == "cancel":
                            row = tool(bins, "cancel", url, 200)
                        else:
                            row = tool(bins, "listen", url, CONNECTIONS, 200)
                row = {k: f"{v:.4g}" if isinstance(v, float) and v < 1000 else round(v) for k, v in row.items()}
                rows.writerow({"case": case, "load": label, "run": run, "rate": rate or "", **row})
                file.flush()
            print(f"run {run + 1} of {RUNS}", file=sys.stderr)
    env["load_average_after"] = os.getloadavg()
    pathlib.Path(out).with_suffix(".env.json").write_text(json.dumps(env, indent=2) + "\n")


def summary(out):
    groups = {}
    with open(out, newline="") as file:
        for row in csv.DictReader(file, delimiter="\t"):
            groups.setdefault((row["case"], row["load"]), []).append(row)
    if len({len(rows) for rows in groups.values()}) != 1:
        sys.exit("the cases were not all run the same number of times")
    shown = ["rate", "p50_us", "p99_us", "cpu_us_per_op", "server_cpus_used", "probe_p50_us", "probe_p99_us"]
    print("| Case | Load | " + " | ".join(shown) + " |")
    print("| --- | ---: |" + " ---: |" * len(shown))
    for (case, label), rows in groups.items():
        cells = []
        for column in shown:
            values = [float(row[column]) for row in rows if row[column]]
            if not values:
                cells.append("")
            elif column == "rate":
                cells.append(f"{values[0]:.0f}")
            else:
                cells.append(f"{statistics.median(values):.4g} ({min(values):.4g} to {max(values):.4g})")
        print(f"| {case} | {label} | " + " | ".join(cells) + " |")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["check", bins, out]:
            check(pathlib.Path(bins), out)
        case ["calibrate", bins, rates]:
            calibrate(pathlib.Path(bins), rates)
        case ["measure", bins, rates, out]:
            measure(pathlib.Path(bins), rates, out)
        case ["summary", out]:
            summary(out)
        case _:
            sys.exit(__doc__)
