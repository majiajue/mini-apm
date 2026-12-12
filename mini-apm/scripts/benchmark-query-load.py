#!/usr/bin/env python3
"""Measure concurrent Rust HTTP queries with writes on a private copy of a closed QueryLoadSeed DB."""
import argparse
import concurrent.futures
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import shutil
import socket
import subprocess
import threading
import time


def request(port, path, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=120)
    try:
        conn.request(
            "POST" if body else "GET", path, body, {"Content-Type": "application/json"}
        )
        with conn.getresponse() as res:
            raw = res.read()
            if res.status != 200:
                raise RuntimeError(f"{path.split('?')[0]} returned {res.status}")
            return raw
    finally:
        conn.close()


def run(args):
    out = args.output.resolve()
    out.mkdir(mode=0o700)
    if Path(str(args.fixture) + ".wal").exists():
        raise ValueError("fixture requires a checkpoint and closed writer")
    shutil.copyfile(args.fixture, out / "mini-apm.duckdb")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    env.update(
        MINI_BIND_ADDRESS="127.0.0.1",
        MINI_HTTP_WORKERS="32",
        MINI_DUCKDB_THREADS="4",
        MINI_DUCKDB_MEMORY_MB="768",
    )
    with (out / "collector.log").open("w") as log:
        proc = subprocess.Popen(
            [args.binary.resolve(), str(port), out], env=env, stdout=log, stderr=log
        )
    done = threading.Event()
    try:
        for _ in range(150):
            try:
                status = json.loads(request(port, "/api/system/status"))
                break
            except OSError:
                if proc.poll() is not None:
                    raise RuntimeError("collector startup failed")
                time.sleep(0.1)
        else:
            raise RuntimeError("collector readiness timed out")
        assert status["counts"]["spans"] == 1_200_000
        paths = {
            "list": "/api/traces?service=orders&fromMicros=1700000000000000&limit=50",
            "detail": "/api/traces/" + format(111111, "032X"),
            "metrics1h": "/api/metrics?service=orders&instance=a&fromMs=1700082800000&toMs=1700086400000&limit=20000",
        }
        page = json.loads(request(port, paths["list"]))
        assert len(page["traces"]) == 50 and all(
            r["spanCount"] == 8 and r["serviceCount"] == 2 for r in page["traces"]
        )

        def digest(raw):
            return hashlib.sha256(raw).hexdigest()

        checks = {}
        for label, query in {
            "cursor": "&cursor=" + page["nextCursor"],
            "error": "&error=true",
            "participant": "&participantService=stock&participantInstance=b",
            "last": "&toMicros=1700000000001000",
            "keyword": "&q=orders",
            "missing": "&q=missing",
            "duration": "&minDurationMs=8&maxDurationMs=8",
        }.items():
            checks[label] = digest(request(port, paths["list"] + query))
        mixed_keys = list(paths)
        paths["metrics24h"] = paths["metrics1h"].replace(
            "1700082800000", "1700000000000"
        )
        expected = {}
        response_bytes = {}
        for key, path in paths.items():
            raw = request(port, path)
            expected[key] = digest(raw)
            response_bytes[key] = len(raw)
        del raw
        digests = {**expected, **checks}
        if args.reference:
            reference = json.loads(args.reference.read_text())["digests"]
            changed = sorted(
                k
                for k in reference.keys() | digests.keys()
                if reference.get(k) != digests.get(k)
            )
            if changed:
                raise ValueError(
                    "responses differ from reference: " + ", ".join(changed)
                )

        def read(key):
            start = time.perf_counter()
            raw = request(port, paths[key])
            elapsed = (time.perf_counter() - start) * 1000
            assert digest(raw) == expected[key], key
            return key, elapsed

        def write():
            count = 0
            while not done.is_set():
                request(
                    port,
                    "/v1/events",
                    json.dumps(
                        {
                            "service": "writer",
                            "instance": "a",
                            "type": "benchmark",
                            "timestamp": 1700000000000 + count,
                            "message": "write during query",
                        }
                    ).encode(),
                )
                count += 1
                done.wait(0.05)
            return count

        def memory():
            peak = 0
            while not done.is_set():
                peak = max(
                    peak,
                    int(
                        subprocess.check_output(
                            ["ps", "-o", "rss=", "-p", str(proc.pid)]
                        )
                    ),
                )
                done.wait(0.25)
            return round(peak / 1024, 2)

        with concurrent.futures.ThreadPoolExecutor(
            max_workers=args.clients + 2
        ) as pool:
            writer = pool.submit(write)
            rss = pool.submit(memory)
            start = time.perf_counter()
            try:
                rows = list(pool.map(read, mixed_keys * args.repeats))
                elapsed = time.perf_counter() - start
                with concurrent.futures.ThreadPoolExecutor(
                    max_workers=args.wide_clients
                ) as wide_pool:
                    wide_start = time.perf_counter()
                    wide = list(
                        wide_pool.map(read, ["metrics24h"] * args.wide_requests)
                    )
                    wide_elapsed = time.perf_counter() - wide_start
            finally:
                done.set()
            writes = writer.result()
            peak = rss.result()
        state = json.loads(request(port, "/api/system/status"))
        assert (
            state["counts"]["events"] == status["counts"]["events"] + writes
            and writes > 0
        )
        assert state["queueDepth"] == 0 and state["failedWrites"] == 0
        times = {}
        for key in paths:
            values = sorted(ms for k, ms in rows + wide if k == key)
            times[key] = {
                "p50Ms": round(values[math.ceil(len(values) * 0.5) - 1], 2),
                "p95Ms": round(values[math.ceil(len(values) * 0.95) - 1], 2),
            }
        result = {
            "clients": args.clients,
            "requests": len(rows),
            "qps": round(len(rows) / elapsed, 2),
            "wideClients": args.wide_clients,
            "wideRequests": len(wide),
            "wideQps": round(len(wide) / wide_elapsed, 2),
            "responseBytes": response_bytes,
            "latency": times,
            "writes": writes,
            "rssMiB": peak,
            "queueDepthPeak": state["queueDepthPeak"],
            "queueDepthFinal": state["queueDepth"],
            "failedWrites": state["failedWrites"],
            "digests": digests,
        }
        (out / "result.json").write_text(json.dumps(result, indent=2))
        print(
            json.dumps({k: v for k, v in result.items() if k != "digests"}), flush=True
        )
    finally:
        done.set()
        proc.terminate()
        proc.wait(timeout=30)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--clients", type=int, default=16)
    parser.add_argument("--repeats", type=int, default=100)
    parser.add_argument("--wide-clients", type=int, default=2)
    parser.add_argument("--wide-requests", type=int, default=12)
    parser.add_argument(
        "--reference",
        type=Path,
        help="compare wire response digests against a baseline result.json",
    )
    args = parser.parse_args()
    if min(args.clients, args.repeats, args.wide_clients, args.wide_requests) < 1:
        parser.error("client and request counts must be positive")
    run(args)
