#!/usr/bin/env python3
"""Benchmark gzip intake against a disposable collector and verify committed row counts."""
import argparse
import concurrent.futures
import gzip
import http.client
import json
import math
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time


def trace(index, start, span_count):
    base = index * span_count + 1
    root = f"{base:016x}"
    return gzip.compress(json.dumps({
        "service": "bench-orders", "instance": f"bench-{index % 8}", "traceId": f"{index + 1:032x}",
        "rootSpanId": root,
        "spans": [{
            "spanId": f"{base + j:016x}", "parentId": root if j else None,
            "kind": "EXIT" if j else "ENTRY", "component": "jdbc" if j else "http-server",
            "name": "SELECT stock" if j else "GET /orders/{id}",
            "startMicros": start + index * 1000 + j, "durationMicros": 100 if j else 6000,
            "error": False, "tags": {}
        } for j in range(span_count)]
    }, separators=(",", ":")).encode(), compresslevel=1)


def run(args, directory):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    with (directory / "collector.log").open("w") as log:
        env = dict(os.environ)
        env.pop("MINI_RETENTION_HOURS", None)
        proc = subprocess.Popen(
            ["java", "-cp", f"{Path(args.jar).resolve()}{os.pathsep}collector/target/lib/*",
             "mini.apm.collector.CollectorMain", str(port), str(directory)],
            stdout=log, stderr=subprocess.STDOUT, env=env,
        )
        try:
            for _ in range(100):
                if proc.poll() is not None:
                    raise RuntimeError((directory / "collector.log").read_text())
                try:
                    get(port, "/api/processes")
                    break
                except OSError:
                    time.sleep(0.1)
            else:
                raise RuntimeError("collector readiness timeout")
            start = time.time_ns() // 1000 - (args.requests + args.warmup) * 1000
            payloads = [trace(i, start, args.spans) for i in range(args.requests + args.warmup)]

            def send_range(indices, path="/v1/traces", bodies=payloads):
                connection = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
                latencies = []
                try:
                    for i in indices:
                        began = time.perf_counter()
                        connection.request("POST", path, bodies[i],
                                           {"Content-Encoding": "gzip", "Content-Type": "application/json"})
                        response = connection.getresponse()
                        body = response.read()
                        if response.status != 200 or body != b"ok":
                            raise RuntimeError(f"ingest returned {response.status} for trace {i}")
                        latencies.append((time.perf_counter() - began) * 1000)
                finally:
                    connection.close()
                return latencies

            with concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
                list(pool.map(send_range, (range(i, args.warmup, args.workers) for i in range(args.workers))))
                began = time.perf_counter()
                latencies = sorted(value for batch in pool.map(send_range, (
                    range(args.warmup + i, len(payloads), args.workers) for i in range(args.workers)
                )) for value in batch)
                elapsed = time.perf_counter() - began
            counts = get(port, "/api/system/status")["counts"]
            assert counts["traces"] == len(payloads) and counts["spans"] == len(payloads) * args.spans, counts
            summary = {
                "requests": args.requests, "spansPerRequest": args.spans, "clients": args.workers,
                "requestsPerSecond": round(args.requests / elapsed, 2),
                "spansPerSecond": round(args.requests * args.spans / elapsed, 2),
                "p50Ms": percentile(latencies, .5), "p95Ms": percentile(latencies, .95),
                "p99Ms": percentile(latencies, .99), "httpErrors": 0,
                "storedTracesIncludingWarmup": counts["traces"], "storedSpansIncludingWarmup": counts["spans"]
            }
            if args.query_baseline:
                from_ms = time.time_ns() // 1_000_000 - 24 * 3600_000
                samples = 24 * 60 * 12
                metrics = [gzip.compress(json.dumps({
                    "service": "bench-orders", "instance": "bench-0", "language": "java",
                    "timestamp": from_ms + i * 5000, "metrics": [
                        {"name": name, "type": "gauge", "labels": {}, "value": i}
                        for name in ("jvm.heap.used", "jvm.threads.live", "proc.cpu.percent")
                    ]
                }).encode(), compresslevel=1) for i in range(samples)]
                print("Trace ingestion verified. Loading 24 hours of metrics.", flush=True)
                with concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
                    list(pool.map(lambda i: send_range(range(i, samples, args.workers), "/v1/metrics", metrics),
                                  range(args.workers)))
                now_ms = from_ms + 24 * 3600_000
                metrics_path = ("/api/metrics?service=bench-orders&instance=bench-0"
                                f"&fromMs={now_ms - 3600_000}&toMs={now_ms}&limit=2000")
                assert len(get(port, metrics_path)["snapshots"]) == 720
                paths = {"list": "/api/traces?limit=50", "detail": "/api/traces/00000000000000000000000000000001",
                         "metrics1h": metrics_path}
                for name, path in paths.items():
                    times = []
                    for _ in range(30):
                        began = time.perf_counter()
                        get(port, path)
                        times.append((time.perf_counter() - began) * 1000)
                    summary[name + "QueryP95Ms"] = percentile(sorted(times), .95)
                summary["metricSnapshots24h"] = samples
            print(json.dumps(summary, ensure_ascii=False, indent=2), flush=True)
        finally:
            proc.terminate()
            proc.wait(timeout=35)


def percentile(values, fraction):
    return round(values[math.ceil(len(values) * fraction) - 1], 2)


def get(port, path):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        connection.request("GET", path)
        response = connection.getresponse()
        if response.status != 200:
            raise RuntimeError(f"{path} returned {response.status}")
        return json.loads(response.read())
    finally:
        connection.close()


if __name__ == "__main__":
    os.chdir(Path(__file__).resolve().parent.parent)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jar", default="collector/target/collector.jar")
    parser.add_argument("--requests", type=int, default=320)
    parser.add_argument("--warmup", type=int, default=32)
    parser.add_argument("--workers", type=int, default=8)
    parser.add_argument("--spans", type=int, default=8)
    parser.add_argument("--query-baseline", action="store_true", help="Also ingest 24 hours of metrics and time queries")
    args = parser.parse_args()
    if args.requests < 1 or args.warmup < 0 or args.workers < 1 or args.spans < 1:
        parser.error("requests, workers and spans must be positive, warmup must be nonnegative")
    with tempfile.TemporaryDirectory(prefix="mini-apm-bench-") as temporary:
        run(args, Path(temporary))
