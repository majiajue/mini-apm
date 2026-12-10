#!/usr/bin/env python3
"""Run a sustained authenticated mixed workload against a fresh Rust Collector."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
from http.client import HTTPConnection, HTTPException
import json
import os
from pathlib import Path
import runpy
import secrets
import socket
import subprocess
import time

fixture = runpy.run_path(str(Path(__file__).with_name("benchmark-ingest.py")))
make_trace, percentile = fixture["trace"], fixture["percentile"]


def request(conn, method, path, token=None, body=None, headers=None):
    headers = dict(headers or {})
    if token is not None:
        headers["Authorization"] = "Bearer " + token
    conn.request(method, path, body, headers)
    reply = conn.getresponse()
    return reply.status, reply.read(), dict(reply.getheaders())


def run(args):
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    tokens, env = {}, dict(os.environ)
    for role in ("INGEST", "QUERY", "ADMIN"):
        tokens[role] = secrets.token_urlsafe(32)
        path = (args.output / (role.lower() + ".token")).resolve()
        with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
            file.write(tokens[role] + "\n")
        env[f"MINI_{role}_TOKEN_FILE"] = str(path)
    env.update(MINI_AUTH_REQUIRED="1", MINI_AUTH_SECURE_COOKIE="0", MINI_STORAGE_BACKEND="embedded",
               MINI_BIND_ADDRESS="127.0.0.1", MINI_HTTP_WORKERS="24", MINI_DUCKDB_MEMORY_MB="256",
               MINI_DUCKDB_THREADS="2", MINI_WRITE_QUEUE_CAPACITY="512", MINI_WRITE_QUEUE_MIB="32",
               MINI_INGEST_MAX_MIB="8", MINI_WRITE_BATCH_SIZE="500", MINI_WRITE_FLUSH_MS="10",
               MINI_RETENTION_HOURS="0")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    def connection():
        return HTTPConnection("127.0.0.1", port, timeout=15)

    status_path = "/api/system/status"
    with (args.output / "collector.log").open("w") as log:
        proc = subprocess.Popen([args.binary.resolve(), str(port), args.output.resolve()], env=env, stdout=log, stderr=log)
        try:
            collect(args, proc, connection, status_path, tokens, port)
        finally:
            proc.terminate()
            proc.wait(timeout=25)


def collect(args, proc, connection, status_path, tokens, port):
    query, ingest, admin = (tokens[role] for role in ("QUERY", "INGEST", "ADMIN"))
    check = connection()
    for _ in range(100):
        if proc.poll() is not None:
            raise RuntimeError("collector exited; see collector.log")
        try:
            assert request(check, "GET", status_path, query)[0] == 200
            break
        except OSError:
            check.close()
            time.sleep(.1)
    else:
        raise RuntimeError("collector startup timeout")

    login = json.dumps({"token": query})
    content_type = {"Content-Type": "application/json"}
    cases = {
        "anonymous_query": request(check, "GET", status_path)[0],
        "anonymous_ingest": request(check, "POST", "/v1/traces")[0],
        "invalid_token": request(check, "GET", status_path, "x" * 43)[0],
        "ingest_reads": request(check, "GET", status_path, ingest)[0],
        "query_ingests": request(check, "POST", "/v1/traces", query)[0],
        "admin_ingests": request(check, "POST", "/v1/traces", admin)[0],
        "query_manages": request(check, "POST", "/api/alerts/evaluate", query)[0],
        "admin_manages": request(check, "POST", "/api/alerts/evaluate", admin)[0],
        "cross_origin_login": request(check, "POST", "/auth/login", body=login, headers=content_type | {"Origin": "http://example.test"})[0],
    }
    assert list(cases.values()) == [401,401,401,403,403,403,403,200,403], cases
    status, _, headers = request(check, "POST", "/auth/login", body=login, headers=content_type)
    cookie = next(value for key, value in headers.items() if key.lower() == "set-cookie")
    assert status == 204 and "HttpOnly" in cookie and "SameSite=Strict" in cookie
    session = {"Cookie": cookie.split(";")[0]}
    assert request(check, "GET", status_path, headers=session)[0] == 200
    assert request(check, "POST", "/auth/logout", headers=session)[0] == 204
    assert request(check, "GET", status_path, headers=session)[0] == 401
    assert request(check, "GET", "/")[0] == 200
    baseline = json.loads(request(check, "GET", status_path, query)[1])
    print(f"collector pid={proc.pid} port={port}; running {args.seconds}s, {args.writers} writers, {args.readers} readers", flush=True)
    stamp = time.time_ns() // 1000
    begin = time.monotonic()
    end = begin + args.seconds

    def writes(worker):
        conn = connection()
        records = []
        index = worker + 1
        sequence = worker
        try:
            while time.monotonic() < end:
                body = make_trace(index, stamp, 8)
                before = time.perf_counter()
                try:
                    status, response, _ = request(conn, "POST", "/v1/traces", ingest, body,
                        {"Content-Type": "application/json", "Content-Encoding": "gzip"})
                    records.append(("traces", status if response == b"ok" or status != 200 else 598, (time.perf_counter() - before) * 1000))
                    if status == 200 and sequence % 4 == 0:
                        common = {"traceId": f"{index+1:032x}", "spanId": f"{index*8+1:016x}",
                                  "timestamp": time.time_ns() // 1_000_000}
                        logs = (
                            ("requestLogs", "/v1/request-logs",
                             {"method": "GET", "path": "/orders/1", "status": 500}),
                            ("applicationErrors", "/v1/application-errors",
                             {"eventId": hashlib.sha256(str(index).encode()).hexdigest(),
                              "level": "ERROR", "logger": "bench.demo.Order",
                              "message": 'query failed password="fake-benchmark-password" email=bench@example.test'}),
                        )
                        for group, endpoint, entry in logs:
                            body = json.dumps({"entries": [common | entry]})
                            before = time.perf_counter()
                            status, response, _ = request(conn, "POST", endpoint, ingest, body, content_type)
                            recorded_status = status if response == b"ok" or status != 200 else 598
                            records.append((group, recorded_status, (time.perf_counter() - before) * 1000))
                except (OSError, HTTPException):
                    records.append(("transport", 599, (time.perf_counter() - before) * 1000))
                    conn.close()
                index += args.writers
                sequence += 1
        finally:
            conn.close()
        return records

    def reads(_):
        conn = connection()
        records = []
        try:
            while time.monotonic() < end:
                before = time.perf_counter()
                try:
                    status = request(conn, "GET", "/api/traces?limit=50", query)[0]
                except (OSError, HTTPException):
                    status = 599
                    conn.close()
                records.append(("query", status, (time.perf_counter() - before) * 1000))
                time.sleep(.2)
        finally:
            conn.close()
        return records

    def sample():
        rss = []
        while time.monotonic() < end:
            value = subprocess.check_output(["ps", "-o", "rss=", "-p", str(proc.pid)], text=True).strip()
            rss.append(int(value) / 1024)
            time.sleep(.5)
        return rss

    with ThreadPoolExecutor(args.writers + args.readers + 1) as executor:
        writers = [executor.submit(writes, index) for index in range(args.writers)]
        readers = [executor.submit(reads, index) for index in range(args.readers)]
        sampler = executor.submit(sample)
        records = [record for result in writers + readers for record in result.result()]
        rss = sampler.result()
    elapsed = time.monotonic() - begin
    result = {"elapsedSeconds": round(elapsed, 2), "writers": args.writers, "readers": args.readers,
              "collectorRssPeakMiB": max(rss), "rssSamples": len(rss), "authChecks": cases}
    groups = ("traces", "requestLogs", "applicationErrors", "query", "transport")
    for group in groups:
        ok = sorted(value for category, status, value in records if category == group and status == 200)
        errors = {}
        for category, status, _ in records:
            if category == group and status != 200:
                errors[status] = errors.get(status, 0) + 1
        result[group] = {"ok": len(ok), "perSecond": round(len(ok) / elapsed, 2),
                         "p95Ms": percentile(ok, .95) if ok else None, "errors": errors}
    report = json.loads(request(check, "GET", status_path, query)[1])
    result["storage"] = {key: report[key] for key in
        ("counts", "queueDepth", "queueDepthPeak", "queueCapacity", "queueBytes", "queueBytesPeak",
         "queueByteCapacity", "failedWrites", "rejectedWrites", "rolledBackBatches", "ingest")}
    rendered = json.dumps(result, indent=2)
    (args.output / "result.json").write_text(rendered + "\n")
    print(rendered, flush=True)
    check.close()
    for kind, multiplier in (("traces", 1), ("spans", 8), ("requestLogs", 1), ("applicationErrors", 1)):
        accepted = result["traces" if kind == "spans" else kind]["ok"]
        assert report["counts"][kind] - baseline["counts"][kind] == accepted * multiplier, kind
    assert not any(result[kind]["errors"] for kind in groups)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="new disposable data directory")
    parser.add_argument("--seconds", type=int, default=180)
    parser.add_argument("--writers", type=int, default=16)
    parser.add_argument("--readers", type=int, default=4)
    arguments = parser.parse_args()
    if min(arguments.seconds, arguments.writers, arguments.readers) < 1:
        parser.error("duration and concurrency must be positive")
    run(arguments)
