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
            prior = json.loads(args.reference.read_text())
            reference = prior["digests"]
            changed = sorted(
                k
                for k in reference.keys() | digests.keys()
                if reference.get(k) != digests.get(k)
            )
            if changed:
                raise ValueError(
                    "responses differ from reference: " + ", ".join(changed)
                )

        baseline = json.loads(request(port, "/api/system/status?light=true"))

        def read(job):
            index, key = job
            path = paths[key]
            if args.distinct_windows:
                # Vary an actual time bound outside the fixture. The expected
                # results stay byte-identical without reusing any query key.
                if key == "list":
                    path += f"&toMicros={1700086400000000 + index}"
                elif key.startswith("metrics"):
                    path = path.replace("toMs=1700086400000", f"toMs={1700086400000 + index}")
            elif args.sliding_windows:
                # Select different *data*, not just different keys. Keep the
                # detail lookup aligned with its time slice in QueryLoadSeed.
                step = index // len(mixed_keys)
                if key == "list":
                    path += f"&toMicros={1700000050000000 - step * 1000}"
                elif key == "detail":
                    path = "/api/traces/" + format(150000 - step * 3, "032X")
                elif key == "metrics1h":
                    path = path.replace("1700082800000", str(1700082800000 - step * 10000))
                    path = path.replace("1700086400000", str(1700086400000 - step * 10000 - 1))
                else:
                    path = path.replace("1700086400000", str(1700086400000 - index * 10000 - 1))
            start = time.perf_counter()
            raw = request(port, path)
            elapsed = (time.perf_counter() - start) * 1000
            fingerprint = digest(raw)
            if not args.sliding_windows:
                assert fingerprint == expected[key], key
            return key, elapsed, fingerprint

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
                rows = list(pool.map(read, enumerate(mixed_keys * args.repeats)))
                elapsed = time.perf_counter() - start
                midpoint = json.loads(request(port, "/api/system/status?light=true"))
                with concurrent.futures.ThreadPoolExecutor(
                    max_workers=args.wide_clients
                ) as wide_pool:
                    wide_start = time.perf_counter()
                    wide = list(
                        wide_pool.map(read, enumerate(["metrics24h"] * args.wide_requests))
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
        sliding = {}
        for key in paths:
            if args.sliding_windows:
                hashes = [h for k, _, h in rows + wide if k == key]
                assert len(set(hashes)) == len(hashes), (key, "repeated response")
                sliding[key] = hashes
                if args.reference and prior.get("slidingDigests", {}).get(key) != hashes:
                    raise ValueError("sliding responses differ from reference: " + key)
            values = sorted(ms for k, ms, _ in rows + wide if k == key)
            times[key] = {
                "p50Ms": round(values[math.ceil(len(values) * 0.5) - 1], 2),
                "p95Ms": round(values[math.ceil(len(values) * 0.95) - 1], 2),
            }
        result = {
            "clients": args.clients,
            "requests": len(rows),
            "distinctWindows": args.distinct_windows,
            "slidingWindows": args.sliding_windows,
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
        if args.sliding_windows:
            result["slidingDigests"] = sliding
        if "queryCoalescing" in state:
            totals = {}
            for name, requests in (("traceLists", args.repeats),
                                   ("metrics", args.repeats + args.wide_requests)):
                after = state["queryCoalescing"][name]
                before = baseline["queryCoalescing"][name]
                totals[name] = {k: after[k] - before[k] for k in ("joined", "executions")}
                assert after["pendingGroups"] == 0 and sum(totals[name].values()) == requests
                if args.distinct_windows or args.sliding_windows:
                    assert totals[name]["joined"] == 0
                if "fetch" in after:
                    # Average elapsed time per executed group, excluding warm-up.
                    phases = [("mixed", before, midpoint["queryCoalescing"][name])]
                    if name == "metrics":
                        phases.append(("wide", midpoint["queryCoalescing"][name], after))
                    for phase, left, right in phases:
                        n = right["executions"] - left["executions"]
                        assert n > 0
                        means = {}
                        for field in ("wait", "fetch", "encode"):
                            assert right[field]["count"] - left[field]["count"] == n
                            us = right[field]["totalUs"] - left[field]["totalUs"]
                            means[field] = round(us / n / 1000, 3)
                        totals[name][phase + "MeanMs"] = means
            result["queryCoalescing"] = totals
        if "largeResponses" in state:
            result["largeResponses"] = state["largeResponses"]
            assert state["largeResponses"]["timedOut"] == 0
        (out / "result.json").write_text(json.dumps(result, indent=2))
        print(
            json.dumps({k: v for k, v in result.items() if k not in ("digests", "slidingDigests")}), flush=True
        )
    finally:
        done.set()
        proc.terminate()
        proc.wait(timeout=30)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    windows = parser.add_mutually_exclusive_group()
    windows.add_argument("--sliding-windows", action="store_true",
                         help="slide the window inside the fixture and compare each response")
    windows.add_argument("--distinct-windows", action="store_true",
                        help="use unique time bounds to measure queries without sharing")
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
    if args.sliding_windows and (args.repeats > 8281 or args.wide_requests > 8640):
        parser.error("sliding windows exceed the fixture time range")
    run(args)
