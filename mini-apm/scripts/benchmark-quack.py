#!/usr/bin/env python3
"""Benchmark an isolated Java or Rust Collector and sample Collector and DuckDB RSS."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import gzip
import http.client
import json
import os
from pathlib import Path
import runpy
import secrets
import socket
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlencode

bench = runpy.run_path(str(Path(__file__).resolve().with_name("benchmark-ingest.py")))


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request(p, path, payload=None, method=None):
    conn = http.client.HTTPConnection("127.0.0.1", p, timeout=15)
    try:
        headers = {}
        if isinstance(payload, dict):
            payload = json.dumps(payload, ensure_ascii=False).encode()
            headers["Content-Type"] = "application/json"
        elif payload is not None:
            headers["Content-Encoding"] = "gzip"
        conn.request(method or ("GET" if payload is None else "POST"), path, payload, headers)
        response = conn.getresponse()
        return response.status, response.read(), response.getheader("Retry-After")
    finally:
        conn.close()


def wait_for(work, process):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline and process.poll() is None:
        try:
            value = work()
            if value:
                return value
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(.1)
    raise RuntimeError("Process failed readiness check")


def run(args, workdir):
    remote = args.backend == "quack"
    qport, cport = port(), port()
    while qport == cport:
        cport = port()
    token = workdir / "token"
    token.touch(mode=0o600)
    token.write_text(secrets.token_hex(24))
    env = {**os.environ,
           "MINI_STORAGE_BACKEND": args.backend,
           "MINI_QUACK_URI": f"quack:127.0.0.1:{qport}",
           "MINI_QUACK_EXTENSION_DIR": str(args.extensions or ""),
           "MINI_QUACK_TOKEN_FILE": str(token),
           "MINI_BIND_ADDRESS": "127.0.0.1",
           "MINI_INGEST_MAX_MIB": "1", "MINI_RETENTION_HOURS": "0",
           "MINI_HTTP_WORKERS": str(args.workers + 2),
           "MINI_DUCKDB_THREADS": "2", "MINI_DUCKDB_MEMORY_MB": "256",
           "MINI_WRITE_QUEUE_CAPACITY": "10000", "MINI_WRITE_BATCH_SIZE": "500",
           "MINI_WRITE_FLUSH_MS": "10", "MINI_WRITE_TIMEOUT_MS": "10000"}
    dbfile = workdir / "remote.duckdb"
    running = []
    active = {}
    peaks = {"collector": 0, "duckdb": 0, "simultaneous": 0}
    sample_count = 0
    end = threading.Event()

    def sample():
        nonlocal sample_count
        while not end.is_set():
            processes = dict(active)
            if processes:
                raw = subprocess.run(["ps", "-o", "pid=,rss=", "-p",
                                      ",".join(str(proc.pid) for proc in processes.values())],
                                     text=True, capture_output=True)
                rss = {int(pid): int(size) for pid, size in
                       (line.split() for line in raw.stdout.splitlines() if line.strip())}
                for name, proc in processes.items():
                    peaks[name] = max(peaks[name], rss.get(proc.pid, 0))
                if len(processes) == 2 and all(proc.pid in rss for proc in processes.values()):
                    peaks["simultaneous"] = max(peaks["simultaneous"],
                                                   sum(rss[proc.pid] for proc in processes.values()))
                sample_count += 1
            end.wait(.1)

    def launch(name, entry, heap, *argv, binary=None):
        command = [str(binary)] if binary else [
            "java", "-Xms32m", f"-Xmx{heap}", "-cp",
            "collector/target/collector.jar:collector/target/lib/*", entry]
        with (workdir / (name + ".log")).open("ab") as log:
            proc = subprocess.Popen([*command, *map(str, argv)], env=env, stdout=log, stderr=subprocess.STDOUT)
        running.append(proc)
        active[name] = proc
        return proc

    def quack():
        proc = launch("duckdb", "mini.apm.collector.storage.QuackServerMain",
                      "128m", dbfile, qport, 256, 2)
        def listening():
            with socket.create_connection(("127.0.0.1", qport), timeout=.2):
                return True
        wait_for(listening, proc)
        return proc

    def status():
        code, body, _ = request(cport, "/api/system/status")
        return json.loads(body) if code == 200 else None

    def start_collector():
        return launch("collector", "mini.apm.collector.CollectorMain", "256m",
                      cport, workdir / "collector", binary=args.collector_bin)

    def post(path, payload, expected=200):
        code, value, retry_after = request(cport, path, payload)
        if code != expected:
            raise AssertionError((path, code, value[:200], expected))
        if code == 503 and retry_after != "1":
            raise AssertionError("Missing Retry-After")
        return value

    def stop(proc, kill=False):
        if proc.poll() is None:
            proc.kill() if kill else proc.terminate()
            proc.wait(15)

    thread = threading.Thread(target=sample)
    thread.start()
    try:
        if remote:
            server = quack()
        collector = start_collector()
        ready = wait_for(status, collector)
        assert ready.get("backend", "embedded") == args.backend
        if remote:
            assert ready["quackWriteConnections"] == 1
        start = time.time_ns() // 1000 - args.requests * 1000
        payloads = [bench["trace"](i, start, 8) for i in range(args.requests)]
        for i in range(8):
            post("/v1/processes", dict(service="bench-orders", instance=f"bench-{i}", language="java"))
        batch_counter = "quackTelemetryBatches" if remote else "committedBatches"
        before_load = status()[batch_counter]

        # Exercise injection-shaped text, Unicode and question marks in both writes and bound filters.
        first = json.loads(gzip.decompress(payloads[0]))
        first["service"] = "订单?'\\; SELECT 'fixture'; --"
        first["spans"][0]["name"] = "GET /orders/客户?name='fixture'"
        first["spans"][0]["tags"] = {"z": ["☕", "'; --"], "a": "value"}
        payloads[0] = gzip.compress(json.dumps(first, ensure_ascii=False).encode())

        def worker(worker_id):
            latencies = []
            for i in range(worker_id, args.requests, args.workers):
                began = time.perf_counter()
                assert post("/v1/traces", payloads[i]) == b"ok"
                latencies.append((time.perf_counter() - began) * 1000)
            return latencies

        stop_reads = threading.Event()

        def reader():
            elapsed = []
            while not stop_reads.is_set():
                began = time.perf_counter()
                query_status, _, _ = request(cport, "/api/traces?limit=25")
                assert query_status == 200
                elapsed.append((time.perf_counter() - began) * 1000)
                stop_reads.wait(.1)
            return elapsed

        began = time.perf_counter()
        with ThreadPoolExecutor(args.workers + 1) as pool:
            reads = pool.submit(reader)
            try:
                write_times = sorted(t for worker_times in pool.map(worker, range(args.workers))
                                     for t in worker_times)
                elapsed = time.perf_counter() - began
            finally:
                stop_reads.set()
            read_times = reads.result()
        steady = status()
        assert steady["counts"]["traces"] == args.requests and steady["counts"]["spans"] == args.requests * 8, steady
        trace_batches = steady[batch_counter] - before_load
        assert 0 < trace_batches < args.requests
        trace_id = first["traceId"]
        detail_code, detail, _ = request(cport, "/api/traces/" + trace_id)
        assert detail_code == 200
        root = next(s for s in json.loads(detail)["spans"] if s["spanId"] == first["rootSpanId"])
        assert root["name"] == first["spans"][0]["name"] and root["tags"] == first["spans"][0]["tags"]
        filtered_code, filtered, _ = request(cport, "/api/traces?" + urlencode({"service": first["service"]}))
        assert filtered_code == 200 and [r["traceId"] for r in json.loads(filtered)["traces"]] == [trace_id]
        post("/v1/traces", payloads[0])
        conflict = json.loads(gzip.decompress(payloads[0]))
        conflict["spans"][1]["durationMicros"] += 1
        post("/v1/traces", conflict, expected=503)
        # Insert a new summary in the same trace, then collide on an existing span key.
        # The transaction must roll back the previously inserted summary and any new span.
        conflicting_root = "ffffffffffffffff"
        conflict["rootSpanId"] = conflicting_root
        conflict["spans"][0]["spanId"] = conflicting_root
        for span in conflict["spans"][1:]:
            span["parentId"] = conflicting_root
        post("/v1/traces", conflict, expected=503)
        assert status()["counts"] == steady["counts"]

        now = time.time_ns() // 1_000_000
        snapshot = dict(service=first["service"], instance=first["instance"], timestamp=now,
                        metrics=[dict(name="jvm.heap.used", type="gauge", labels={"note": "'?"}, value=123)])
        post("/v1/metrics", snapshot)
        post("/v1/metrics", snapshot)
        event = dict(service=first["service"], instance=first["instance"], timestamp=now, type="fixture", message="异常?")
        post("/v1/events", event)
        post("/v1/events", event)
        for path in ("/api/events?limit=3", "/api/metrics?" + urlencode({"service": first["service"]}),
                     "/api/topology", "/api/overview", "/api/alerts", "/api/processes"):
            code, payload, _ = request(cport, path)
            assert code == 200, (path, code, payload[:200])

        rule = dict(name="规则 '? ☕", service=first["service"], metric="p95_ms",
                    operator=">", threshold=999, enabled=True)
        rule_id = json.loads(post("/api/alerts/rules", rule))["id"]
        assert json.loads(post("/api/alerts/rules", {**rule, "id": rule_id, "threshold": 888}))["id"] == rule_id
        rule_path = "/api/alerts/rules/" + rule_id
        assert request(cport, rule_path, method="DELETE")[0] == 200
        assert request(cport, rule_path, method="DELETE")[0] == 404

        before = status()
        pending = bench["trace"](args.requests, start, 8)
        if remote:
            stop(server, kill=True)
            assert request(cport, "/api/traces?limit=1")[0] == 503
            post("/v1/traces", pending, expected=503)
            server = quack()
        else:
            stop(collector, kill=True)
            collector = start_collector()
        recovered = wait_for(status, collector)
        assert recovered["counts"]["traces"] == args.requests
        post("/v1/traces", pending)
        post("/v1/traces", payloads[0])
        final = status()
        if remote:
            assert final["quackReadConnections"] > before["quackReadConnections"]
            assert final["quackWriteConnections"] > before["quackWriteConnections"]
        assert final["counts"]["traces"] == args.requests + 1
        assert final["counts"]["spans"] == (args.requests + 1) * 8
        assert final["counts"]["metrics"] == 1 and final["counts"]["events"] == 1
        assert (workdir / "collector" / "mini-apm.duckdb").exists() == (not remote)
        assert dbfile.exists() == remote

        # A single oversized row and a trace crossing the 1,000-row chunk boundary.
        large = json.loads(gzip.decompress(bench["trace"](args.requests + 1, start, 1200)))
        large["spans"][0]["tags"]["wide"] = "数据" * 95000
        encoded = json.dumps(large, ensure_ascii=False, separators=(",", ":")).encode()
        assert len(encoded) < 1024 * 1024
        large_payload = gzip.compress(encoded)
        post("/v1/traces", large_payload)
        post("/v1/traces", large_payload)
        after_large = status()["counts"]
        assert after_large["traces"] == final["counts"]["traces"] + 1
        assert after_large["spans"] == final["counts"]["spans"] + 1200
        print(json.dumps({
            "collector": "rust" if args.collector_bin else "java", "backend": args.backend,
            "requests": args.requests, "workers": args.workers, "tracesPerSecond": round(args.requests / elapsed, 2),
            "loadSeconds": round(elapsed, 2), "writeP95Ms": bench["percentile"](write_times, .95),
            "mixedQueryP95Ms": bench["percentile"](sorted(read_times), .95),
            "traceWriteBatches": trace_batches,
            "rssPeakMiB": {name: round(value / 1024, 2) for name, value in peaks.items()
                           if remote or name == "collector"},
            "rssSamples": sample_count, "collectorPid": collector.pid,
            "newReadSessionsAfterOutage": final["quackReadConnections"] - before["quackReadConnections"] if remote else None,
            "newWriteSessionsAfterOutage": final["quackWriteConnections"] - before["quackWriteConnections"] if remote else None,
            "countsAfterReconnect": final["counts"], "largeTraceBytes": len(encoded),
            "finalCounts": after_large,
            "failover": ("HTTP 503 while stopped, same collector served after storage restart"
                         if remote else "Collector killed and restarted with the same database")
        }, ensure_ascii=False, indent=2))
    except BaseException:
        for file in workdir.glob("*.log"):
            print(file.name, file.read_text(errors="replace")[-2500:])
        raise
    finally:
        end.set()
        thread.join()
        for proc in reversed(running):
            stop(proc)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend", choices=("embedded", "quack"), default="quack")
    parser.add_argument("--extensions", type=Path, help="directory containing signed httpfs and quack extensions")
    parser.add_argument("--collector-bin", type=Path, help="Rust Collector binary, otherwise use the Java Collector")
    parser.add_argument("--requests", type=int, default=2000)
    parser.add_argument("--workers", type=int, default=16)
    args = parser.parse_args()
    if not 1 <= args.workers <= 32 or args.requests < 2 * args.workers:
        parser.error("workers must be 1–32 and requests must be at least twice workers")
    if args.backend == "quack" and not args.extensions:
        parser.error("--extensions is required for Quack")
    if args.extensions:
        args.extensions = args.extensions.resolve()
    if args.collector_bin:
        args.collector_bin = args.collector_bin.resolve()
    os.chdir(Path(__file__).resolve().parent.parent)
    with tempfile.TemporaryDirectory(prefix="mini-apm-quack-") as directory:
        run(args, Path(directory))
