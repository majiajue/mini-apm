#!/usr/bin/env python3
"""Compare trace search with/without two adaptive rules and report polling on identical copies."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import math
from pathlib import Path
import random
import runpy
import subprocess
import threading
import time

suite = runpy.run_path(str(Path(__file__).with_name("check-anomalies.py")))
call = suite["call"]


def summary(values):
    ordered = sorted(values)
    return dict(n=len(ordered), p95Ms=round(ordered[math.ceil(.95*len(ordered))-1], 2)) if ordered else dict(n=0)


def run(args, enabled, index, anchor):
    config = argparse.Namespace(output=args.output/str(index), binary=args.binary, keep=False,
                                http_workers=max(16, 2 * args.clients), otlp_port=suite["port"]())
    with suite["helpers"]["collector"](config, seed=args.seed) as (proc, _, connect, _, tokens):
        admin, read = (tokens["default"][key] for key in ("admin", "query"))
        with closing(connect()) as c:
            # Keep the latest completed minute populated on both sides of the comparison.
            now = int(time.time()//60)*60000
            for i in range((now-anchor)//60000):
                batch = suite["traces"]("checkout", anchor+i*60000, 5000+i, 52, False, False, random.Random(i))
                call(c, tokens["default"]["ingest"], "/v1/traces", batch)
            adaptive = [r for r in call(c, read, "/api/alerts")["rules"] if r["metric"] in suite["METRICS"]]
            assert {r["metric"] for r in adaptive} == set(suite["METRICS"])
            for r in adaptive:
                call(c, admin, "/api/alerts/rules", dict(r, enabled=enabled))
            call(c, admin, "/api/alerts/evaluate", {})
            report = call(c, read, "/api/anomalies?service=checkout")
            assert report["points"][-1]["latencyHigh"] is not None
        queries = {"list": [], "detail": [], "report": [], "evaluate": []}
        started = []
        gate = threading.Barrier(args.clients+2, action=lambda: started.append(time.perf_counter()), timeout=30)
        rss = []

        def sample():
            gate.wait()
            while time.perf_counter()-started[0] < args.seconds:
                rss.append(int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(proc.pid)]))/1024)
                time.sleep(.1)

        def request(c, kind, token, path, body=None):
            t = time.perf_counter()
            obj = call(c, token, path, body)
            queries[kind].append(1000*(time.perf_counter()-t))
            return obj

        def background():
            with closing(connect()) as c:
                c.connect()
                gate.wait()
                for second in range(args.seconds):
                    time.sleep(max(0, started[0]+second-time.perf_counter()))
                    if second % 5 == 0:
                        request(c, "evaluate", admin, "/api/alerts/evaluate", {})
                    if enabled and second % 2 == 0:
                        request(c, "report", read, "/api/anomalies?service=checkout")

        def worker(i):
            with closing(connect()) as c:
                c.connect()
                gate.wait()
                j = i
                while time.perf_counter()-started[0] < args.seconds:
                    if j % 4 == 0:
                        end = anchor*1000 - (j*17 % 1000000)
                        result = request(c, "list", read, f"/api/traces?limit=10&fromMicros={end-900000000}&toMicros={end}")
                        assert len(result["traces"]) == 10
                    else:
                        tid = f"{(j%960)*100+1:032x}"
                        result = request(c, "detail", read, "/api/traces/"+tid)
                        assert len(result["spans"]) == 2
                    j += 1
            return time.perf_counter()

        with ThreadPoolExecutor(max_workers=args.clients+2) as pool:
            monitor, evaluate = pool.submit(sample), pool.submit(background)
            tasks = [pool.submit(worker, i) for i in range(args.clients)]
            elapsed = max(t.result() for t in tasks)-started[0]
            evaluate.result()
            monitor.result()
        total = len(queries["list"])+len(queries["detail"])
        return dict(adaptive=enabled, seconds=round(elapsed, 3), clients=args.clients, httpWorkers=config.http_workers,
                    traceQps=round(total/elapsed, 2), peakRssMiB=round(max(rss), 2),
                    **{k: summary(v) for k, v in queries.items()})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "output", "seed"):
        parser.add_argument("--"+name, type=Path, required=True)
    parser.add_argument("--clients", type=int, default=32)
    parser.add_argument("--seconds", type=int, default=30)
    args = parser.parse_args()
    if not 1 <= args.clients <= 64 or not 5 <= args.seconds <= 600:
        parser.error("use 1..64 clients and 5..600 seconds")
    if (args.seed/"mini-apm.duckdb.wal").exists():
        parser.error("close the replay collector first")
    anchor = json.loads((args.seed/"replay.json").read_text())["anchorMs"]
    if not 0 <= time.time()*1000-anchor <= 30*60000:
        parser.error("replay a fresh seed within 30 minutes of starting the benchmark")
    args.output.mkdir(mode=0o700, parents=True)
    rows = []
    for index, enabled in enumerate((False, True, True, False)):
        rows.append(run(args, enabled, index, anchor))
        print(json.dumps(rows[-1]), flush=True)
        (args.output/"result.json").write_text(json.dumps(rows, indent=2))
