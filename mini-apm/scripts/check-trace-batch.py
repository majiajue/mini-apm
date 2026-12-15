#!/usr/bin/env python3
"""Verify the embedded collector's trace batch handshake, limits and transaction semantics."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
import gzip
from http.client import HTTPSConnection
import json
import os
from pathlib import Path
import runpy
import socket
import ssl
import subprocess
import time
from threading import Barrier


def check(port, keys, context):
    trace = runpy.run_path(str(Path(__file__).with_name("benchmark-ingest.py")))["trace"]
    start = time.time_ns()//1000 - 100000
    rows = [json.loads(gzip.decompress(trace(n, start, 8))) for n in range(67)]
    with closing(HTTPSConnection("127.0.0.1", port, context=context, timeout=10)) as conn:
        def get(path, tenant="default"):
            conn.request("GET", "/api/" + path, headers={"Authorization": "Bearer " + keys[tenant]["query"]})
            with conn.getresponse() as response:
                assert response.status == 200, response.status
                return json.load(response)

        def send(body, expected, version="1", endpoint="traces", role="ingest"):
            headers = {"Content-Encoding": "gzip", "Content-Type": "application/json"}
            headers["Authorization"] = "Bearer " + keys["default"][role]
            if version:
                headers["X-Mini-Trace-Batch"] = version
            raw = json.dumps(body, separators=(",", ":")).encode()
            conn.request("POST", "/v1/" + endpoint, gzip.compress(raw), headers)
            with conn.getresponse() as response:
                reply = response.read()
                assert response.status == expected, (response.status, reply)
                if expected == 200:
                    assert response.getheader("X-Mini-Trace-Batch") == "1" and reply == b"ok"
                if expected == 503:
                    assert response.getheader("Retry-After") == "1"
                if expected == 403:
                    assert response.getheader("Connection") == "close"

        def count(n):
            status = get("system/status")
            assert status["counts"]["traces"] == n and status["counts"]["spans"] == n*8, status
            assert not status["queueBytes"] and not status["queueDepth"]

        for _ in range(100):
            try:
                count(0)
                break
            except OSError:
                conn.close()
                time.sleep(.1)
        else:
            raise RuntimeError("collector not ready")
        for tenant in ("default", "tenant-b"):
            light = get("system/status?light=true", tenant)
            assert light["tenant"] == tenant and light["queueDepth"] == 0
            assert not {"counts", "fileSizeBytes", "walSizeBytes"}.intersection(light)
        for auth, expected in (({}, 401), ({"Authorization": "Bearer "+keys["default"]["ingest"]}, 403)):
            conn.request("GET", "/api/system/status?light=true", headers=auth)
            with conn.getresponse() as response:
                response.read()
                assert response.status == expected, response.status
        send(rows[:2], 403, role="query")
        count(0)
        send(rows[0], 200, None)
        send(rows[:2], 400, None)
        send(rows[:2], 400, "2")
        send(rows[:2], 400, endpoint="metrics")
        send(rows[0], 400)
        for bad in [[], rows[:1], rows[:65], [rows[1], {}]]:
            send(bad, 400)
        wide = deepcopy(rows[:2])
        wide[1]["spans"][1]["name"] = "X" * 262144
        send(wide, 413)
        count(1)
        for row in rows:
            row["tenantId"] = "tenant-b"
        send(rows[:64], 200)
        send(rows[:64], 200)
        count(64)
        sql = get("traces/" + rows[63]["traceId"])["spans"][1]
        assert sql["component"] == "jdbc" and sql["tags"]["mini.sql.fingerprint"]
        conflict = deepcopy(rows[0])
        conflict["spans"][1]["durationMicros"] += 1
        send([rows[64], conflict], 503)
        count(64)
        # A fresh trace header can still collide on an existing span. The
        # preceding header append and unrelated trace must both roll back.
        collision = deepcopy(rows[0])
        collision["rootSpanId"] = collision["spans"][0]["spanId"] = "f" * 16
        for child in collision["spans"][1:]:
            child["parentId"] = collision["rootSpanId"]
        send([rows[64], collision], 503)
        count(64)
        assert len(get("traces/"+rows[0]["traceId"])["spans"]) == 8
        send(rows[64:], 200)
        count(67)
        status = get("system/status")
        light = get("system/status?light=true")
        for key in ("traceAppendBatches", "traceFallbackBatches", "rolledBackBatches", "queueBytes"):
            assert light[key] == status[key]
        assert get("system/status?light=true", "tenant-b")["traceAppendBatches"] == 0
        assert status["rolledBackBatches"] == 2, status
        assert status["traceAppendBatches"] == 2 and status["traceFallbackBatches"] == 4, status
        assert get("system/status", "tenant-b")["counts"]["traces"] == 0
        print("PASS authenticated TLS, tenant isolation, batch validation, 64 traces, SQL normalization, duplicate retry, rollback and recovery")


def check_shared_reads(port, keys, context, audit):
    # The preceding batch check left 67 traces in default and none in tenant-b.
    tenants = ("default", "tenant-b")
    for index, tenant in enumerate(tenants):
        with closing(HTTPSConnection("127.0.0.1", port, context=context, timeout=10)) as conn:
            sample = dict(service="same", instance="test", timestamp=1000,
                          metrics=[dict(name="test.value", type="gauge", labels={}, value=index)])
            conn.request("POST", "/v1/metrics", json.dumps(sample), headers={
                "Authorization": "Bearer " + keys[tenant]["ingest"], "Content-Type": "application/json"})
            with conn.getresponse() as response:
                assert response.status == 200, response.read()

    barrier = Barrier(16, timeout=15)

    def worker(i):
        tenant = tenants[i % 2]
        headers = {"Authorization": "Bearer " + keys[tenant]["query"]}
        ids = []
        with closing(HTTPSConnection("127.0.0.1", port, context=context, timeout=10)) as conn:
            conn.connect()
            for iteration in range(8):
                barrier.wait()
                trace = iteration % 2 == 0
                path = "/api/traces?limit=100" if trace else "/api/metrics?service=same"
                conn.request("GET", path, headers=headers)
                with conn.getresponse() as response:
                    assert response.status == 200, response.status
                    assert response.getheader("Content-Type") == "application/json"
                    ids.append((response.getheader("X-APM-Request-ID"), tenant, path.split("?")[0]))
                    data = json.load(response)
                if trace:
                    assert len(data["traces"]) == (67 if tenant == "default" else 0)
                else:
                    assert data["snapshots"][0]["metrics"][0]["value"] == i % 2
        return ids

    with ThreadPoolExecutor(max_workers=16) as pool:
        ids = [item for group in pool.map(worker, range(16)) for item in group]
    assert len({item[0] for item in ids}) == 128
    records = [json.loads(line) for line in audit.read_text().splitlines()]
    heard = {row["requestId"]: row for row in records if row["phase"] == "complete"}
    for request_id, tenant, path in ids:
        row = heard[request_id]
        assert row["tenant"] == tenant and row["route"] == path and row["status"] == 200
    for tenant in tenants:
        with closing(HTTPSConnection("127.0.0.1", port, context=context, timeout=10)) as conn:
            conn.request("GET", "/api/system/status?light=true",
                         headers={"Authorization": "Bearer " + keys[tenant]["query"]})
            with conn.getresponse() as response:
                counters = json.load(response)["queryCoalescing"]
                for stats in counters.values():
                    assert stats["pendingGroups"] == 0
                    assert stats["joined"] + stats["executions"] == 32
                print("PASS", tenant, "isolated query results and per-request audit", counters)


def check_detail_cache(port, keys, context, audit):
    trace = runpy.run_path(str(Path(__file__).with_name("benchmark-ingest.py")))["trace"]
    old = time.time_ns() // 1000 - 3 * 3600 * 1000000
    root = json.loads(gzip.decompress(trace(700, old, 2)))
    path = "/api/traces/" + root["traceId"]
    detail_requests = []
    with closing(HTTPSConnection("127.0.0.1", port, context=context, timeout=10)) as conn:
        def request(url, body=None, tenant="default", role="query", expected=200):
            conn.request("GET" if body is None else "POST", url,
                         None if body is None else json.dumps(body),
                         headers={"Authorization": "Bearer " + keys[tenant][role],
                                  "Content-Type": "application/json"})
            with conn.getresponse() as response:
                data = response.read()
                assert response.status == expected, (url, response.status)
                if url == path and expected == 200:
                    detail_requests.append((response.getheader("X-APM-Request-ID"), tenant))
                if expected == 200 and role == "query":
                    assert response.getheader("Content-Type") == "application/json"
                    return json.loads(data)

        def counters():
            return request("/api/system/status?light=true")["traceDetailCache"]

        for tenant in ("default", "tenant-b"):
            blocks = request("/api/system/status?blocks=true", tenant=tenant)
            assert blocks["blockSize"] > 0 and blocks["fileBytes"] > 0
            assert blocks["usedBlocks"] + blocks["freeBlocks"] == blocks["totalBlocks"]
            assert "counts" not in blocks and "path" not in blocks
        request("/api/system/status?blocks=true", role="ingest", expected=403)
        request(path, expected=404)
        request("/v1/traces", root, role="ingest")
        first = request(path)
        before = counters()
        assert request(path) == first and counters()["hits"] == before["hits"] + 1
        request(path, role="ingest", expected=403)
        request(path, tenant="tenant-b", expected=404)
        peer = dict(root, service="other-tenant")
        request("/v1/traces", peer, tenant="tenant-b", role="ingest")
        assert request(path, tenant="tenant-b")["service"] == "other-tenant"
        child = json.loads(gzip.decompress(trace(701, old, 2)))
        child.update(traceId=root["traceId"], service="downstream")
        child["spans"][0]["parentId"] = root["spans"][1]["spanId"]
        request("/v1/traces", child, role="ingest")
        assert len(request(path)["spans"]) == 4
        request("/v1/processes", dict(service=root["service"], instance=root["instance"],
                                      language="java"), role="ingest")
        assert any(s["language"] == "java" for s in request(path)["services"])
        request("/api/system/purge?olderThanHours=1", {}, role="admin")
        request(path, expected=404)
        assert request(path, tenant="tenant-b")["service"] == "other-tenant"
    records = [json.loads(row) for row in audit.read_text().splitlines()]
    completed = {r["requestId"]: r for r in records if r["phase"] == "complete"}
    assert len(set(detail_requests)) == len(detail_requests) == 6
    for request_id, tenant in detail_requests:
        row = completed[request_id]
        assert row["status"] == 200 and row["tenant"] == tenant
    print("PASS trace detail hit, isolation, late spans, language refresh, purge and audit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, parents=True)
    directory = args.output.resolve()
    helpers = runpy.run_path(str(Path(__file__).with_name("benchmark-tenants.py")))
    tls = directory/"tls"
    helpers["certificates"](tls)
    context = ssl.create_default_context(cafile=str(tls/"ca.pem"))
    keys = helpers["credentials"](directory)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    env.update(MINI_BIND_ADDRESS="127.0.0.1", MINI_DUCKDB_MEMORY_MB="256", MINI_DUCKDB_THREADS="4",
               MINI_HTTP_WORKERS="16", MINI_QUERY_CONNECTIONS="1",
               MINI_TENANT_CONFIG=str(directory/"tenants.json"), MINI_TLS_CERT_FILE=str(tls/"server.pem"),
               MINI_TLS_KEY_FILE=str(tls/"server.key"), MINI_AUDIT_LOG=str(directory/"audit.jsonl"))
    with (args.output/"collector.log").open("w") as log:
        proc = subprocess.Popen([args.binary.resolve(), str(port), args.output.resolve()],
                                env=env, stdout=log, stderr=log)
        try:
            check(port, keys, context)
            check_shared_reads(port, keys, context, directory/"audit.jsonl")
            check_detail_cache(port, keys, context, directory/"audit.jsonl")
        finally:
            proc.terminate()
            proc.wait(timeout=30)


if __name__ == "__main__":
    main()
