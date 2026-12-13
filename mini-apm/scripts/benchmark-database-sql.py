#!/usr/bin/env python3
"""Compare tenant read admission on one isolated million-span fixture. No remote targets."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import random
import socket
import subprocess
import threading
import time
from urllib.error import HTTPError
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]


def benchmark(args, workers, retry):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    env.update(MINI_BIND_ADDRESS="127.0.0.1", MINI_HTTP_WORKERS=str(workers), MINI_RETENTION_HOURS="0",
               MINI_DUCKDB_MEMORY_MB="128", MINI_DUCKDB_THREADS="2", MINI_QUERY_CONNECTIONS=str(args.connections))
    name = f"workers-{workers}" + ("-retry" if retry else "")
    with (args.output / (name + ".log")).open("w") as log:
        proc = subprocess.Popen([args.binary.resolve(), str(port), args.output], env=env, stdout=log, stderr=log)

    def get(path):
        with urlopen(f"http://127.0.0.1:{port}/api/" + path, timeout=60) as response:
            return json.load(response)

    def query(i):
        groups = i % 4 == 0
        target = (i // 4 if groups else i) % 4
        path = "sql/groups?" if groups else "sql/calls?service=inventory&fingerprint=" + sha256(
            str(i % 10000).encode()).hexdigest() + "&"
        path += f"dbSystem=postgresql&dbInstance=db-{target}&fromMs=1700000000000&toMs=1700000001000"
        start = time.monotonic()
        for attempt in range(2):
            try:
                result = get(path)
            except HTTPError as error:
                error.close()
                if error.code != 503:
                    raise
                if retry and not attempt and error.headers.get("Retry-After") == "1":
                    time.sleep(1 + random.random() * .25)
                    continue
                return None, attempt
            if groups:
                rows = result["slowSql"]
                assert result["hasMore"] and len(rows) == 12
                assert all(r["calls"] == 100 and int(r["sampleSpanId"], 16) % 4 == target for r in rows)
            else:
                rows = result["calls"]
                assert result["hasMore"] and len(rows) == 25
                assert all(r["dbInstance"] == f"db-{target}" and int(r["spanId"], 16) % 10000 == i % 10000 for r in rows)
            return (time.monotonic() - start) * 1000, attempt

    done = threading.Event()

    def sample():
        peak = 0
        while not done.is_set():
            peak = max(peak, int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(proc.pid)])))
            done.wait(.1)
        return round(peak / 1024, 2)

    try:
        for _ in range(150):
            if proc.poll() is not None:
                raise RuntimeError("Collector exited, check " + name + ".log")
            try:
                assert get("system/status")["counts"]["spans"] == 1_000_000
                break
            except OSError:
                time.sleep(.1)
        else:
            raise RuntimeError("Collector readiness timed out")
        with ThreadPoolExecutor(max_workers=args.clients + 1) as pool:
            rss = pool.submit(sample)
            start = time.monotonic()
            try:
                results = list(pool.map(query, range(args.requests)))
            finally:
                done.set()
            elapsed = time.monotonic() - start
            peak = rss.result()
        times = sorted(t for t, _ in results if t is not None)
        return dict(workers=workers, retryOnce=retry, clients=args.clients, connections=args.connections,
                    requests=args.requests, success=len(times), final503=args.requests-len(times),
                    retries=sum(n for _, n in results), elapsedSeconds=round(elapsed, 3),
                    successP95Ms=round(times[math.ceil(.95*len(times))-1], 2) if times else None,
                    peakRssMiB=peak, admission=get("system/status")["queryAdmission"])
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=30)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--clients", type=int, default=16)
    parser.add_argument("--requests", type=int, default=48)
    parser.add_argument("--connections", type=int, choices=range(1, 9), default=2)
    args = parser.parse_args()
    if not 1 <= args.clients <= 128 or args.requests < 1:
        parser.error("Expected 1–128 clients and a positive request count")
    args.output = args.output.resolve()
    args.output.mkdir(mode=0o700, parents=True)
    subprocess.run(["java", "--class-path", str(ROOT / "collector/target/lib/*"),
                    ROOT / "scripts/fixtures/DatabaseSqlSeed.java", args.output / "mini-apm.duckdb",
                    ROOT / "collector-rust/src/schema.sql"], check=True)
    report = []
    for workers, retry in [(8, False), (8, True), (16, False)]:
        row = benchmark(args, workers, retry)
        print(json.dumps(row), flush=True)
        report.append(row)
        (args.output / "result.json").write_text(json.dumps(report, indent=2))
