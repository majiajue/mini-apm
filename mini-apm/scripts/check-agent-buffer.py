#!/usr/bin/env python3
"""Measure a small-heap, instrumented Spring Boot app through an export outage and recovery."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import gzip
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import socket
import statistics
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parents[1]


def wait_for(check, seconds, description):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if check():
            return
        time.sleep(.1)
    raise TimeoutError(description)


def exercise(args, app, port, offline, stats):
    def get(conn, path):
        conn.request("GET", path)
        with conn.getresponse() as response:
            assert response.status == 200, response.status
            return json.loads(response.read())

    def ready():
        if app.poll() is not None:
            raise RuntimeError("Spring Boot stopped, check application.log")
        try:
            with closing(HTTPConnection("127.0.0.1", port, timeout=3)) as conn:
                return get(conn, "/api/health")["ok"] and stats["traces"] > 0
        except OSError:
            return False

    wait_for(ready, 45, "no agent trace")
    offline.set()
    started = time.monotonic()
    # Tomcat strips path parameters for routing but the probe sees the full URI.
    path = "/api/health;load=" + "x"*2048

    def worker(index):
        times = []
        with closing(HTTPConnection("127.0.0.1", port, timeout=10)) as conn:
            for i in range(index, args.requests, 16):
                start = time.perf_counter()
                assert get(conn, path+str(i))["ok"]
                times.append((time.perf_counter()-start)*1000)
        return times

    def rss():
        return int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(app.pid)]))/1024

    with ThreadPoolExecutor(16) as pool:
        jobs = [pool.submit(worker, i) for i in range(16)]
        samples = []
        while not all(j.done() for j in jobs) or time.monotonic()-started < args.seconds:
            samples.append(rss())
            time.sleep(.2)
        times = [t for job in jobs for t in job.result()]
    assert stats["unavailable"] > 0 and stats["maxTraceBytes"] >= 4096, stats
    # Full GC only after timed traffic. This measures retained heap, not total allocations.
    subprocess.run(["jcmd", str(app.pid), "GC.run"], stdout=subprocess.DEVNULL, check=True)
    heap = subprocess.check_output(["jcmd", str(app.pid), "GC.heap_info"], text=True)
    (args.output/"heap.txt").write_text(heap)
    used = int(re.search(r"heap\s+total \d+K, used (\d+)K", heap)[1])
    report = {"requests": len(times), "workers": 16, "unavailableSeconds": round(time.monotonic()-started, 2),
              "p95Ms": round(statistics.quantiles(times, n=100)[94], 2),
              "rssPeakMiB": round(max(samples), 2), "retainedHeapMiB": round(used/1024, 2),
              "unavailableResponses": stats["unavailable"], "maxTraceBytes": stats["maxTraceBytes"]}
    if args.baseline:
        return report

    # The ordinary queue is saturated. A real failed SQL query should still
    # retain its trace and exception until the exporter can reach the sink.
    with closing(HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
        conn.request("GET", "/api/stock/999999")
        with conn.getresponse() as response:
            response.read()
            assert response.status == 500
    offline.clear()
    start = time.monotonic()
    wait_for(lambda: stats["error"] and stats["metrics"].get("agent.export.dropped.capacity", 0) > 0
             and stats["metrics"].get("agent.export.dropped.send", 0) > 0
             and stats["metrics"].get("agent.export.pending") == 0, 45, "no error trace or fresh overload counters")
    # A fresh full JDBC request must be delivered after the backlog drains.
    with closing(HTTPConnection("127.0.0.1", port, timeout=10)) as conn:
        get(conn, "/api/stock/1")
    wait_for(lambda: stats["stock"], 10, "no recovered JDBC trace")
    metrics = stats["metrics"]
    assert 0 < metrics["agent.export.peak.bytes"] <= metrics["agent.export.limit.bytes"] == 4194304, metrics
    assert metrics["agent.export.dropped.send"] > 0, metrics
    assert (metrics["agent.export.batched.traces"] > 0) == args.batch, metrics
    report.update(errorTrace=stats["error"], recoverySeconds=round(time.monotonic()-start, 2), metrics=metrics)
    stats["stall"] = True
    previous = stats["unavailable"]
    offline.set()
    for i in range(40):
        with closing(HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
            get(conn, path+str(i))
    wait_for(lambda: stats["unavailable"] > previous, 5, "no second outage")
    start = time.monotonic()
    app.terminate()
    app.wait(timeout=8)
    report["shutdownSeconds"] = round(time.monotonic()-start, 2)
    assert report["shutdownSeconds"] < 4, report
    return report


def main(args):
    offline = threading.Event()
    stats = dict(traces=0, metrics={}, stock=False, error=False, unavailable=0, maxTraceBytes=0)

    class Sink(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            assert self.headers["Content-Encoding"] == "gzip"
            data = gzip.decompress(self.rfile.read(int(self.headers["Content-Length"])))
            obj = json.loads(data)
            batch = self.headers.get("X-Mini-Trace-Batch")
            if batch:
                assert args.batch and self.path == "/v1/traces" and batch == "1"
                assert isinstance(obj, list) and 2 <= len(obj) <= 64 and len(data) <= 256*1024
            elif self.path == "/v1/traces":
                stats["maxTraceBytes"] = max(len(data), stats["maxTraceBytes"])
            if offline.is_set():
                stats["unavailable"] += 1
                if stats.get("stall"):
                    time.sleep(6)
                    return
                self.send_error(503)
                return
            if self.path == "/v1/traces":
                for trace in (obj if batch else [obj]):
                    stats["traces"] += 1
                    root = trace["spans"][0]
                    if root["name"].endswith("/api/stock/999999"):
                        tags = root["tags"]
                        stats["error"] = bool(root["error"] and tags.get("http.status_code") == 500
                                              and "EmptyResultDataAccessException" in tags.get("error.stack", ""))
                    if root["name"].endswith("/api/stock/1"):
                        stats["stock"] = len(trace["spans"]) == 3
            if self.path == "/v1/metrics":
                stats["metrics"] = {m["name"]: m["value"] for m in obj["metrics"] if m["name"].startswith("agent.export.")}
            self.send_response(200)
            if args.batch and self.path == "/v1/traces":
                self.send_header("X-Mini-Trace-Batch", "1")
            self.send_header("Content-Length", "0")
            self.end_headers()

    client = args.output / "agent"
    args.output.mkdir(parents=True, mode=0o700)
    client.mkdir()
    for name in ["mini-bootstrap.jar", "agent-core.jar", "bridge.jar"]:
        shutil.copy2(args.agent / name, client)
    shutil.copytree(args.agent / "lib", client / "lib")
    with ThreadingHTTPServer(("127.0.0.1", 0), Sink) as sink, (args.output/"application.log").open("w") as log:
        threading.Thread(target=sink.serve_forever, daemon=True).start()
        (client/"agent.conf").write_text(f"collector.url=http://127.0.0.1:{sink.server_port}\nmetric.interval.ms=500\n")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        app = subprocess.Popen(["java", "-Xmx128m", "-XX:+UseG1GC", "-XX:ActiveProcessorCount=4",
                                f"-javaagent:{client}/mini-bootstrap.jar=pressure", "-jar",
                                ROOT/"demo/demo-stock/target/demo-stock.jar", "--server.address=127.0.0.1",
                                f"--server.port={port}"], stdout=log, stderr=log,
                               env={k: v for k, v in os.environ.items() if not k.startswith("MINI_")})
        try:
            report = exercise(args, app, port, offline, stats)
        finally:
            if app.poll() is None:
                app.kill()
            app.wait()
            sink.shutdown()
    (args.output/"result.json").write_text(json.dumps(report, indent=2))
    print(json.dumps(report))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--agent", type=Path, default=ROOT/"dist/agent")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--batch", action="store_true", help="advertise trace batching to the probe")
    modes.add_argument("--baseline", action="store_true", help="measure only the outage on an older agent")
    parser.add_argument("--requests", type=int, default=10000)
    parser.add_argument("--seconds", type=int, default=30)
    options = parser.parse_args()
    if options.requests < 2000 or options.seconds < 5:
        parser.error("use at least 2000 requests and 5 seconds")
    main(options)
