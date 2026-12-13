#!/usr/bin/env python3
"""Compare gzip write latency under repeated alert evaluations in a disposable embedded collector."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / "scripts/benchmark-ingest.py"))


def run(args):
    out = args.output.resolve()
    out.mkdir(mode=0o700, parents=True)
    subprocess.run(["java", "--class-path", str(ROOT / "collector/target/lib/*"),
                    ROOT / "scripts/fixtures/AlertLoadSeed.java", out / "mini-apm.duckdb",
                    ROOT / "collector-rust/src/schema.sql", str(bool(args.evaluations))], check=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    env.update(MINI_BIND_ADDRESS="127.0.0.1", MINI_HTTP_WORKERS="16", MINI_WRITE_QUEUE_CAPACITY="256",
               MINI_QUERY_CONNECTIONS="1", MINI_DUCKDB_MEMORY_MB="256", MINI_DUCKDB_THREADS="2")
    if args.saturate:
        env["MINI_ALERT_QUEUE_CAPACITY"] = "1"
    if args.shared:
        env["MINI_ALERT_QUEUE_CAPACITY"] = "0"
    with (out / "collector.log").open("w") as log:
        proc = subprocess.Popen([args.binary.resolve(), str(port), out], stdout=log, stderr=log, env=env)
        try:
            exercise(args, proc, port)
        finally:
            proc.terminate()
            proc.wait(timeout=30)


def exercise(args, proc, port):
    def connect():
        return HTTPConnection("127.0.0.1", port, timeout=20)

    def call(conn, path, body=None):
        headers = {"Content-Encoding": "gzip", "Content-Type": "application/json"} if body else {}
        conn.request("GET" if body is None else "POST", "/"+path, body, headers)
        with conn.getresponse() as resp:
            data = resp.read()
            if resp.status != 200:
                raise RuntimeError(f"{path} returned {resp.status}")
            return json.loads(data) if data != b"ok" else None

    with closing(connect()) as conn:
        for _ in range(100):
            try:
                state = call(conn, "api/system/status")
                break
            except OSError:
                conn.close()
                if proc.poll() is not None:
                    raise RuntimeError("Collector startup failed")
                time.sleep(.1)
        else:
            raise RuntimeError("Collector not ready")
        assert state["counts"]["metrics"] == 1000000 and state["counts"]["alertRules"] == 100
        mode = state.get("alertExecution", {}).get("mode", "shared")
        assert mode == ("shared" if args.shared else "isolated"), f"Unexpected queue mode: {mode}"
    start = time.time_ns() // 1000 - args.requests * 1000
    bodies = [fixture["trace"](i, start, 8) for i in range(args.requests)]
    stop = threading.Event()
    milestones = [threading.Event() for _ in range(args.evaluations)]
    step = args.requests // (args.evaluations or 1)
    completed = 0
    lock = threading.Lock()

    def writes(worker):
        nonlocal completed
        times = []
        with closing(connect()) as conn:
            for i in range(worker, len(bodies), args.writers):
                begin = time.perf_counter()
                call(conn, "v1/traces", bodies[i])
                times.append((time.perf_counter()-begin)*1000)
                with lock:
                    completed += 1
                    if milestones and (completed-1) % step == 0:
                        milestones[(completed-1) // step].set()
        return times

    def evaluate():
        times = []
        with closing(connect()) as conn:
            for i, ready in enumerate(milestones):
                if not ready.wait(25):
                    raise TimeoutError("Missing write milestone")
                begin = time.perf_counter()
                reply = call(conn, "api/alerts/evaluate", b"")
                times.append((time.perf_counter()-begin)*1000)
                assert reply["triggered"] == (100 if i == 0 else 0), reply
        return times

    def reads():
        times = []
        with closing(connect()) as conn:
            while not stop.is_set():
                begin = time.perf_counter()
                call(conn, "api/traces?limit=25")
                times.append((time.perf_counter()-begin)*1000)
                stop.wait(.1)
        return times

    def sample():
        rss = []
        while not stop.is_set():
            rss.append(int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(proc.pid)]))/1024)
            stop.wait(.1)
        return max(rss)

    with ThreadPoolExecutor(args.writers + 4) as pool:
        monitor = pool.submit(sample)
        queries = [pool.submit(reads) for _ in range(2)]
        alerts = pool.submit(evaluate)
        began = time.perf_counter()
        try:
            results = list(pool.map(writes, range(args.writers)))
            elapsed = time.perf_counter()-began
            evaluated = alerts.result()
        finally:
            stop.set()
    with closing(connect()) as conn:
        state = call(conn, "api/system/status")
        counts = state["counts"]
        assert counts["traces"] == args.requests and counts["spans"] == args.requests*8, counts
        assert counts["alertEvents"] == (100 if milestones else 0), counts
        execution = state.get("alertExecution", {})
        if execution.get("mode") == "isolated":
            assert execution["committed"] >= args.evaluations
            assert not any(execution[k] for k in ("failed", "rejected", "timedOut"))
        assert not any(state[k] for k in ("queueDepth", "queueBytes", "failedWrites", "rolledBackBatches", "rejectedWrites"))

    def distribution(values):
        values = sorted(values)
        return dict(count=len(values), **{f"p{p}Ms": fixture["percentile"](values, p/100)
                                         for p in (50, 95, 99) if values})

    summary = dict(mode=mode, writers=args.writers, tracesPerSecond=round(args.requests/elapsed, 2),
                   writes=distribution(v for row in results for v in row), evaluation=distribution(evaluated),
                   queries=distribution(v for q in queries for v in q.result()), rssPeakMiB=round(monitor.result(), 2),
                   **{k: state.get(k) for k in ("counts", "queueDepthPeak", "queueBytesPeak", "queueDepth",
                                               "queueBytes", "failedWrites", "rolledBackBatches", "rejectedWrites",
                                               "alertExecution", "telemetryBatches", "telemetryTiming")})
    if args.saturate:
        # Burst independently of the timed workload. Retry acknowledged trace IDs
        # to check idempotency while the admin queue refuses excess evaluations.
        ready = threading.Barrier(48, timeout=15)

        def burst(index):
            with closing(connect()) as conn:
                ready.wait()
                if index < 16:
                    call(conn, "v1/traces", bodies[index])
                    return "retried"
                conn.request("POST", "/api/alerts/evaluate", b"")
                with conn.getresponse() as response:
                    data = response.read()
                    if response.status == 503:
                        assert response.getheader("Retry-After") == "1"
                        return "busy"
                    assert response.status == 200 and not json.loads(data)["triggered"]
                    return "evaluated"

        with ThreadPoolExecutor(48) as pool:
            statuses = list(pool.map(burst, range(48)))
        with closing(connect()) as conn:
            current = call(conn, "api/system/status")
        queue = current["alertExecution"]
        assert queue["pendingPeak"] == 2 and queue["rejected"] >= statuses.count("busy") > 0
        assert statuses.count("evaluated") and statuses.count("retried") == 16
        assert current["counts"] == counts
        assert not any(current[k] for k in ("queueDepth", "queueBytes", "failedWrites", "rolledBackBatches", "rejectedWrites"))
        assert not any(queue[k] for k in ("pending", "failed", "timedOut"))
        summary["burst"] = {name: statuses.count(name) for name in ("busy", "evaluated", "retried")}
        summary["burst"]["alertExecution"] = queue
    print(json.dumps(summary), flush=True)
    (args.output / "result.json").write_text(json.dumps(summary, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--writers", type=int, default=16)
    parser.add_argument("--requests", type=int, default=10000)
    parser.add_argument("--evaluations", type=int, default=40)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--saturate", action="store_true", help="also test 32 simultaneous evaluations and 16 retries with one waiting slot")
    modes.add_argument("--shared", action="store_true", help="use the original shared writer queue")
    options = parser.parse_args()
    if not 1 <= options.writers <= 32 or not 100 <= options.requests <= 30000:
        parser.error("Expected 1–32 writers and 100–30000 requests")
    if not 0 <= options.evaluations <= options.requests//2 or options.requests % (options.evaluations or 1):
        parser.error("Use zero or a divisor of requests with at least two writes per evaluation")
    if options.saturate and not options.evaluations:
        parser.error("--saturate requires enabled rules")
    run(options)
