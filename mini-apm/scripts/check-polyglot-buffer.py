#!/usr/bin/env python3
"""Real Node/Python HTTP probes, keep-alive propagation, overload, downgrade and recovery."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
import gzip
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import threading
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
LIMIT = 131072


def wait(check, seconds=15):
    end = time.monotonic()+seconds
    while time.monotonic() < end:
        value = check()
        if value:
            return value
        time.sleep(.025)
    raise AssertionError("timeout waiting for " + check.__name__)


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


class Sink(ThreadingHTTPServer):
    request_queue_size = 128

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.lock = threading.Lock()
        self.active = self.peak = self.batches = self.attempts = 0
        self.traces = []
        self.metrics = {}
        self.failures = []
        self.errors = []
        self.release = threading.Event()
        self.release.set()
        self.holding = threading.Event()
        self.stall_start = False
        self.down = self.reject_batch = False
        self.rejected = 0
        self.registered = False


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def reply(self, body, status, negotiate=False):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        if negotiate:
            self.send_header("X-Mini-Trace-Batch", "1")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.headers.get("X-Fixture") != "present":
            self.reply(b"missing header", 400)
        else:
            self.reply(self.headers.get("traceparent", "").encode(), 200)

    def do_POST(self):
        sink = self.server
        with sink.lock:
            sink.active += 1
            sink.peak = max(sink.peak, sink.active)
        if sink.stall_start:
            sink.holding.set()
            sink.release.wait(8)
            self.close_connection = True
            return
        status = 200
        try:
            assert "traceparent" not in self.headers
            assert self.headers.get("Content-Encoding") == "gzip"
            data = self.rfile.read(int(self.headers["Content-Length"]))
            raw = gzip.decompress(data)
            node = json.loads(raw)
            batch = self.headers.get("X-Mini-Trace-Batch") == "1"
            assert batch == isinstance(node, list)
            if batch:
                assert self.path == "/v1/traces" and 2 <= len(node) <= 64 and len(raw) <= 262144
            if self.path == "/v1/traces" and not sink.release.is_set():
                sink.holding.set()
                assert sink.release.wait(4)
            with sink.lock:
                if sink.down:
                    status = 503
                    sink.attempts += 1
                    sink.failures.append(hashlib.sha256(data).hexdigest())
                elif batch and sink.reject_batch:
                    sink.rejected += 1
                    sink.reject_batch = False
                    status = 413
                elif self.path == "/v1/traces":
                    sink.batches += int(batch)
                    for trace in node if batch else [node]:
                        sink.traces.append(trace)
                elif self.path == "/v1/processes":
                    sink.registered = True
                elif self.path == "/v1/metrics":
                    sink.metrics = {m["name"]: m["value"] for m in node["metrics"]}
        except Exception as exc:
            sink.errors.append(repr(exc))
            status = 500
        finally:
            with sink.lock:
                sink.active -= 1
        self.reply(b"ok", status, self.path == "/v1/traces" and status == 200)


def startup(language, stack):
    # The application should start and exit even if registration never gets a reply.
    sink = stack.enter_context(Sink())
    sink.stall_start = True
    sink.release.clear()
    threading.Thread(target=sink.serve_forever, daemon=True).start()
    stack.callback(sink.shutdown)
    stack.callback(sink.release.set)
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    env["MINI_COLLECTOR"] = "http://127.0.0.1:" + str(sink.server_port)
    if language == "node":
        cmd = ["node", "-r", ROOT/"node-agent/mininode.js", "-e", "setTimeout(()=>{},500)"]
    else:
        env["PYTHONPATH"] = str(ROOT/"python-agent")
        cmd = [sys.executable, "-c", "import time; time.sleep(.5)"]
    start = time.monotonic()
    subprocess.run(cmd, env=env, timeout=3, check=True, stdout=subprocess.DEVNULL)
    assert sink.holding.is_set(), "expected a stalled registration"
    print("PASS", language, "startup and exit during stalled registration", round(time.monotonic()-start, 2), flush=True)


def exercise(args, language, stack):
    sink = stack.enter_context(Sink())
    thread = threading.Thread(target=sink.serve_forever, daemon=True)
    thread.start()
    stack.callback(sink.shutdown)
    origin = "http://127.0.0.1:" + str(sink.server_port)
    log = args.output/(language+".log")
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    env.update(MINI_COLLECTOR=origin, MINI_SERVICE=language+"-probe",
               MINI_FLUSH_MS="200", MINI_FLUSH_S="0.2", MINI_QUEUE_BYTES=str(LIMIT),
               MINI_QUEUE_CAPACITY="128", MINI_TRACE_MAX_SPANS="64", MINI_SLOW_MS="200",
               MINI_SAMPLING_RATE="0" if args.unsampled else "1")
    if language == "node":
        cmd = ["node", "--max-old-space-size=48", "-r", ROOT/"node-agent/mininode.js", HERE/"fixtures/ProbeClient.js"]
    else:
        env["PYTHONPATH"] = str(ROOT/"python-agent")
        cmd = [sys.executable, "-u", HERE/"fixtures/probe_client.py"]
    output = stack.enter_context(log.open("w"))
    proc = subprocess.Popen([*cmd, origin], env=env, stdout=output, stderr=output)
    stack.callback(stop, proc)
    port = wait(lambda: next((int(line.split()[1]) for line in log.read_text().splitlines()
                              if line.startswith("PORT ")), 0))

    def get(conn, path, parent=None, status=200):
        conn.request("GET", path, headers={"traceparent": parent} if parent else {})
        with conn.getresponse() as res:
            assert res.status == status, (path[:32], res.status)
            return res.read().decode()

    def connect():
        return HTTPConnection("127.0.0.1", port, timeout=10)

    def find(path):
        return next((r for r in sink.traces if r["spans"][0]["name"] == "GET " + path), None)

    def counter(key):
        return sink.metrics.get("agent.export." + key)

    wait(lambda: sink.registered and counter("limit.bytes") == LIMIT)
    if args.unsampled:
        with closing(connect()) as conn:
            for _ in range(30):
                get(conn, "/relay")
            get(conn, "/slow")
            get(conn, "/error", status=500)
        wait(lambda: find("/error"))
        assert len(sink.traces) == 2 and find("/slow") and not sink.errors
        print("PASS", language, "zero sampling retains slow and error roots", flush=True)
        return

    with closing(connect()) as conn:
        for i, trace_id in enumerate([1, 2, 2]):
            tid, parent = f"{trace_id:032x}", f"{i+1:016x}"
            path = f"/relay?i={i}"
            downstream = get(conn, path, f"00-{tid}-{parent}-01")
            row = wait(lambda: find(path))
            root, child = row["spans"]
            assert row["traceId"] == tid and row["rootSpanId"] == root["spanId"]
            assert root["kind"] == "ENTRY" and root["parentId"] == parent
            assert child["kind"] == "EXIT" and child["parentId"] == root["spanId"]
            assert child["tags"]["http.status_code"] == 200 and not child["error"]
            assert downstream == f'00-{tid}-{child["spanId"]}-01'
            assert conn.sock is not None
        for path in ("/many", "/wide"):
            assert get(conn, path) == "100"
            spans = wait(lambda: find(path))["spans"]
            assert (len(spans) == 64 if path == "/many" else 1 < len(spans) < 64)
            assert spans[0]["tags"]["mini_apm.spans.dropped"] == 101 - len(spans)
            assert all(s["parentId"] == spans[0]["spanId"] for s in spans[1:])
    wait(lambda: sink.metrics.get("agent.trace.truncated") == 2)
    assert len(sink.traces) == 5, "phantom request or split trace"
    print("PASS", language, "keep-alive, parent IDs, shared trace, span count and byte limits", flush=True)

    # Force one 413 after negotiation and verify that the exact queue prefix survives.
    sink.reject_batch = True
    sink.release.clear()
    with closing(connect()) as conn:
        get(conn, "/hold")
        assert sink.holding.wait(3)
        for i in range(12):
            get(conn, f"/downgrade?{i}")
    sink.release.set()
    wait(lambda: find("/downgrade?11"))
    assert sink.rejected == 1 and len(sink.traces) == 18
    assert len({r["rootSpanId"] for r in sink.traces}) == 18

    sink.down = True
    path = "/load?" + "x"*2048
    def worker(n):
        elapsed = []
        with closing(connect()) as conn:
            for i in range(n, args.requests, 16):
                t = time.monotonic()
                assert get(conn, path+str(i)) == "ok"
                elapsed.append((time.monotonic()-t)*1000)
        return elapsed

    started = time.monotonic()
    peak = 0
    with ThreadPoolExecutor(16) as workers:
        jobs = [workers.submit(worker, n) for n in range(16)]
        while not all(j.done() for j in jobs) or time.monotonic()-started < args.seconds:
            rss = subprocess.check_output(["ps", "-p", str(proc.pid), "-o", "rss="], text=True)
            peak = max(peak, int(rss))
            time.sleep(.1)
        times = [ms for j in jobs for ms in j.result()]
    assert sink.attempts >= 3 and len(set(sink.failures[:3])) == 1
    with closing(connect()) as conn:
        get(conn, "/error", status=500)
    recovered = time.monotonic()
    sink.down = False
    wait(lambda: find("/error"))
    wait(lambda: counter("dropped.capacity") and not counter("pending") and not counter("bytes"))
    recovery = time.monotonic()-recovered
    error = find("/error")["spans"][0]
    assert error["error"] and error["tags"]["http.status_code"] == 500
    assert sink.peak == 1 and not sink.errors, (sink.peak, sink.errors[:3])
    assert 0 < counter("peak.bytes") <= LIMIT and not counter("dropped.oversize")
    assert counter("dropped.send") and counter("batched.traces")
    with closing(connect()) as conn:
        get(conn, "/relay?recovered")
    assert len(wait(lambda: find("/relay?recovered"))["spans"]) == 2
    result = dict(requests=len(times), workers=16, unavailableSeconds=round(recovered-started, 2),
                  p95Ms=round(statistics.quantiles(times, n=100)[94], 3), rssPeakMiB=round(peak/1024, 2),
                  peakPosts=sink.peak, recoverySeconds=round(recovery, 2), metrics=sink.metrics)
    (args.output/(language+".json")).write_text(json.dumps(result, indent=2))
    print("PASS", language, result, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--requests", type=int, default=10000)
    parser.add_argument("--seconds", type=float, default=30)
    parser.add_argument("--unsampled", action="store_true")
    args = parser.parse_args()
    if args.requests < 128 or not 3 <= args.seconds <= 300:
        parser.error("use at least 128 requests and 3–300 seconds")
    args.output.mkdir(mode=0o700, parents=True)
    for language in ("node", "python"):
        with ExitStack() as stack:
            startup(language, stack)
        with ExitStack() as stack:
            exercise(args, language, stack)
