#!/usr/bin/env python3
"""Verify TLS, audit and two-tenant isolation, then run a sustained mixed workload."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import gzip
import hashlib
from http.client import HTTPSConnection, HTTPException
import json
import os
from pathlib import Path
import runpy
import secrets
import socket
import ssl
import subprocess
import time

helpers = runpy.run_path(str(Path(__file__).with_name("benchmark-commercial.py")))
request, make_trace, percentile = (helpers[name] for name in ("request", "make_trace", "percentile"))
TENANTS = ("default", "tenant-b")
ROLES = ("ingest", "query", "admin")
STATUS = "/api/system/status"
JSON_HEADERS = {"Content-Type": "application/json"}
GZIP_HEADERS = JSON_HEADERS | {"Content-Encoding": "gzip"}
WRITE_GROUPS = ("traces", "requestLogs", "applicationErrors")


def private_text(path, content):
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
        file.write(content)


def certificates(directory, *, docker_host=False):
    """Create private, disposable credentials with a CA for verified loopback TLS."""
    directory.mkdir(mode=0o700)
    config = directory / "openssl.cnf"
    config.write_text("""[req]
distinguished_name = dn
[dn]
[ca]
basicConstraints = critical,CA:TRUE,pathlen:0
keyUsage = critical,keyCertSign,cRLSign
[server]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost,IP:127.0.0.1""" + (",DNS:host.docker.internal" if docker_host else "") + "\n")
    commands = (
        ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256", "-days", "30",
         "-subj", "/CN=mini-apm loopback validation CA", "-config", "openssl.cnf", "-extensions", "ca",
         "-keyout", "ca.key", "-out", "ca.pem"],
        ["req", "-newkey", "rsa:2048", "-nodes", "-sha256", "-subj", "/CN=localhost",
         "-config", "openssl.cnf", "-keyout", "server.key", "-out", "server.csr"],
        ["x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
         "-days", "30", "-sha256", "-extfile", "openssl.cnf", "-extensions", "server", "-out", "server.pem"],
    )
    for command in commands:
        subprocess.run(["openssl", *command], cwd=directory, capture_output=True, check=True)
    (directory / "server.key").chmod(0o600)
    (directory / "ca.key").chmod(0o600)


def credentials(directory):
    tokens, tenants = {}, []
    for tenant in TENANTS:
        entries = []
        tokens[tenant] = {}
        for role in ROLES:
            token = secrets.token_urlsafe(32)
            filename = f"{tenant}-{role}.token"
            private_text(directory / filename, token + "\n")
            tokens[tenant][role] = token
            entries.append({"id": f"acceptance-{role}", "role": role, "tokenFile": filename})
        tenants.append({"id": tenant, "credentials": entries})
    private_text(directory / "tenants.json", json.dumps({"tenants": tenants}))
    return tokens


def objects(index, begin, label):
    node = json.loads(gzip.decompress(make_trace(index, begin, 8)))
    node["service"] = label
    node["instance"] = "same-instance"
    node["tenantId"] = TENANTS[1] if label == TENANTS[0] else TENANTS[0]
    common = {"traceId": node["traceId"], "spanId": node["rootSpanId"], "timestamp": time.time_ns() // 1_000_000}
    access = common | {"method": "GET", "path": "/" + label, "status": 500}
    # Both tenants can have the same event ID for this Trace/Span pair.
    error = common | {"eventId": hashlib.sha256(node["traceId"].encode()).hexdigest(), "level": "ERROR",
                       "logger": "bench.demo.Order", "message": f'{label} failed password="audit-test-fixture"'}
    return node, access, error


def send_logs(conn, token, access, error):
    for name, endpoint, entry in (("requestLogs", "/v1/request-logs", access),
                                  ("applicationErrors", "/v1/application-errors", error)):
        yield name, endpoint, json.dumps({"entries": [entry]})


def verify(conn, tokens, audit_path, origin):
    marks = {}
    def call(name, tenant, role, method, path, code, payload=None, headers=None):
        token = tokens[tenant][role] if role else None
        status, body, heard = request(conn, method, path, token,
                                      None if payload is None else json.dumps(payload),
                                      (JSON_HEADERS if payload is not None else {}) | (headers or {}))
        assert status == code, (name, status, code)
        audit_id = next((v for k, v in heard.items() if k.lower() == "x-apm-request-id"), None)
        if audit_id:
            marks[name] = (audit_id, status, tenant if role else None, role)
        return body, heard

    a, b = TENANTS
    now = time.time_ns() // 1000
    for ordinal, tenant in enumerate(TENANTS):
        for index in (100000000, 100000001 + ordinal):
            node, access, error = objects(index, now - index * 1000, tenant)
            for _ in range(2):
                call("seed", tenant, "ingest", "POST", "/v1/traces", 200, node,
                     {"X-Tenant-ID": TENANTS[1 - ordinal]})
            for name, endpoint, entry in send_logs(conn, tokens[tenant]["ingest"], access, error):
                status, body, _ = request(conn, "POST", endpoint, tokens[tenant]["ingest"], entry, JSON_HEADERS)
                assert status == 200 and body == b"ok", name
        event = {"service": tenant, "instance": "same-instance", "timestamp": now // 1000,
                 "type": "test-isolation", "message": tenant}
        call("event", tenant, "ingest", "POST", "/v1/events", 200, event)
        call("metric", tenant, "ingest", "POST", "/v1/metrics", 200,
             dict(service=tenant, instance="same-instance", language="java", timestamp=now//1000,
                  metrics=[dict(name="isolation.metric", type="gauge", labels={}, value=ordinal)]))
        call("process", tenant, "ingest", "POST", "/v1/processes", 200,
             dict(service=tenant, instance="same-instance", language="java", startedAt=now//1000))
    shared_node, shared_access, _ = objects(100000000, now - 100000000000, a)
    shared = f'/api/traces/{shared_node["traceId"]}'
    nested = shared + f'/spans/{shared_access["spanId"]}'
    for index, tenant in enumerate(TENANTS):
        peer = TENANTS[1-index]
        unique = f"/api/traces/{100000002 + (1-index):032x}"
        root = json.loads(call("same_trace_" + tenant, tenant, "query", "GET", shared, 200)[0])
        assert {s["service"] for s in root["spans"]} == {tenant}
        assert json.loads(call("same_access_" + tenant, tenant, "query", "GET",
                               nested+"/request-logs", 200)[0])["requestLogs"][0]["path"] == "/" + tenant
        message = json.loads(call("same_error_" + tenant, tenant, "query", "GET",
                                   nested+"/application-errors", 200)[0])["applicationErrors"][0]["message"]
        assert message == f"{tenant} failed password=[REDACTED]"
        q, _ = call("list_" + tenant, tenant, "query", "GET",
                    "/api/traces?limit=50&tenantId="+peer+"&audit_canary=query-secret-fixture", 200,
                    headers={"X-Tenant-ID":peer})
        assert {row["service"] for row in json.loads(q)["traces"]} == {tenant}
        call("peer_trace_" + tenant, tenant, "query", "GET", unique, 404)
        for endpoint, key in (("request-logs","requestLogs"), ("application-errors","applicationErrors")):
            other_span = f"{(100000001 + (1-index))*8+1:016x}"
            data, _ = call("peer_" + key + "_" + tenant, tenant, "query", "GET",
                           unique+f"/spans/{other_span}/"+endpoint, 200)
            assert json.loads(data)[key] == []
        evt, _ = call("events_" + tenant, tenant, "query", "GET", "/api/events", 200)
        assert tenant.encode() in evt and f'"{peer}"'.encode() not in evt
        proc, _ = call("processes_" + tenant, tenant, "query", "GET", "/api/processes", 200)
        assert tenant.encode() in proc and f'"{peer}"'.encode() not in proc
        mt, _ = call("metrics_" + tenant, tenant, "query", "GET", "/api/metrics?service="+peer, 200)
        assert json.loads(mt)["snapshots"] == []
        stats, _ = call("status_" + tenant, tenant, "query", "GET", STATUS, 200)
        assert json.loads(stats)["tenant"] == tenant and json.loads(stats)["counts"]["traces"] == 2

    # A tenant administrator can mutate only rules in its own database.
    rule = {"id":"tenant-audit-rule", "name":"only default can see", "service":"*", "metric":"p99_ms",
            "operator":">", "threshold":9999, "windowMinutes":5, "severity":"warning", "enabled":True}
    saved, _ = call("admin_rule", a, "admin", "POST", "/api/alerts/rules", 200, rule)
    rule_id = json.loads(saved)["id"]
    b_rules, _ = call("peer_rule", b, "query", "GET", "/api/alerts", 200)
    assert rule_id.encode() not in b_rules
    call("peer_admin_delete", b, "admin", "DELETE", "/api/alerts/rules/"+rule_id, 404)
    a_rules, _ = call("own_rule", a, "query", "GET", "/api/alerts", 200)
    assert rule_id.encode() in a_rules
    call("admin_delete", a, "admin", "DELETE", "/api/alerts/rules/"+rule_id, 200)
    call("query_admin_denied", a, "query", "POST", "/api/alerts/evaluate", 403)
    call("anonymous_query", a, None, "GET", STATUS, 401)
    call("anonymous_ingest", a, None, "POST", "/v1/traces", 401)
    for tenant in TENANTS:
        _, headers = call("login_" + tenant, tenant, None, "POST", "/auth/login", 204,
                          {"token":tokens[tenant]["query"]}, {"Origin":origin})
        cookie = next(v for k, v in headers.items() if k.lower()=="set-cookie")
        assert all(option in cookie for option in ("HttpOnly", "SameSite=Strict", "Secure"))
        session={"Cookie":cookie.split(";")[0], "Origin":origin}
        data,_=call("session_" + tenant, tenant, None, "GET", STATUS, 200, headers=session)
        assert json.loads(data)["tenant"] == tenant
        call("logout_" + tenant, tenant, None, "POST", "/auth/logout", 204, headers=session)
        call("stale_" + tenant, tenant, None, "GET", STATUS, 401, headers=session)
    call("bad_login", a, None, "POST", "/auth/login", 401, {"token":"bad-login-fixture"})
    call("cross_origin", a, None, "POST", "/auth/login", 403,
         {"token":tokens[a]["query"]}, {"Origin":"https://example.test"})

    records = [json.loads(row) for row in audit_path.read_text().splitlines()]
    completion = {item["requestId"]:item for item in records if item["phase"] == "complete"}
    assert len(completion) == sum(r["phase"] == "complete" for r in records)
    for name,(audit_id, status, expected_tenant, role) in marks.items():
        item = completion[audit_id]
        assert item["status"] == status, name
        if role:
            assert (item["tenant"],item["actor"],item["role"]) == (expected_tenant,"acceptance-"+role,role), name
    for tenant in TENANTS:
        for name in ("login_", "session_", "logout_"):
            item = completion[marks[name + tenant][0]]
            assert (item["tenant"], item["actor"], item["role"]) == (tenant, "acceptance-query", "query")
    for name in ("admin_rule","peer_admin_delete","admin_delete"):
        assert any(r["requestId"]==marks[name][0] and r["phase"]=="start" for r in records), name
    raw = audit_path.read_text()
    assert all(value not in raw for t in tokens.values() for value in t.values())
    assert all(value not in raw for value in ("bad-login-fixture", "query-secret-fixture", "audit-test-fixture",
                                            shared_node["traceId"], shared_access["spanId"]))
    assert all("?" not in row["route"] for row in records)
    summary = {"matchedAuditRequests":len(marks), "auditRows":len(records),
               "distinctTraceReads":2, "sharedTraceIdVerified":True, "sharedSpanIdAndEventIdVerified":True,
               "tenantScopedRules":True}
    return summary


def storage_diagnostics(status):
    # Older binaries do not expose every timing field.
    return {key: status[key] for key in ("storageTiming", "telemetryTiming", "committedWithoutReceiver", "queryCoalescing", "largeResponses")
            if key in status}


def workload(args, proc, connection, tokens, baseline):
    records = []
    begin = time.monotonic()
    deadline = begin + args.seconds
    stamp = time.time_ns() // 1000

    def run_writer(worker):
        tenant = TENANTS[worker % len(TENANTS)]
        token = tokens[tenant]["ingest"]
        local = []
        index = worker + 1
        sequence = worker
        with closing(connection()) as conn:
            while time.monotonic() < deadline:
                body = make_trace(index, stamp, 8)
                began = time.perf_counter()
                try:
                    status, response, _ = request(conn, "POST", "/v1/traces", token, body, GZIP_HEADERS)
                    local.append((tenant,"traces",status if status != 200 or response == b"ok" else 598,
                                  (time.perf_counter()-began)*1000))
                    if status == 200 and sequence % 4 == 0:
                        _, access, error = objects(index, stamp, tenant)
                        for group, endpoint, row in send_logs(conn, token, access, error):
                            began = time.perf_counter()
                            status, response, _ = request(conn,"POST",endpoint,token,row,JSON_HEADERS)
                            local.append((tenant,group,status if status != 200 or response == b"ok" else 598,
                                          (time.perf_counter()-began)*1000))
                except (OSError, HTTPException):
                    conn.close()
                    local.append((tenant,"transport",599,0))
                index += args.writers
                sequence += 1
        return local

    def run_reader(worker):
        tenant = TENANTS[worker % len(TENANTS)]
        local = []
        with closing(connection()) as conn:
            while time.monotonic() < deadline:
                began = time.perf_counter()
                try:
                    status = request(conn,"GET","/api/traces?limit=50",tokens[tenant]["query"])[0]
                except (OSError, HTTPException):
                    conn.close()
                    status = 599
                local.append((tenant,"query",status,(time.perf_counter()-began)*1000))
                time.sleep(.2)
        return local

    def run_manager():
        local = []
        with closing(connection()) as conn:
            while time.monotonic() < deadline:
                for tenant in TENANTS:
                    began = time.perf_counter()
                    try:
                        status = request(conn,"POST","/api/alerts/evaluate",tokens[tenant]["admin"])[0]
                    except (OSError, HTTPException):
                        conn.close()
                        status=599
                    local.append((tenant,"management",status,(time.perf_counter()-began)*1000))
                time.sleep(min(10, max(0, deadline-time.monotonic())))
        return local

    def sample():
        rss = []
        while time.monotonic() < deadline:
            raw = subprocess.check_output(["ps","-o","rss=","-p",str(proc.pid)],text=True)
            rss.append(int(raw.strip()) / 1024)
            time.sleep(.5)
        return rss

    with ThreadPoolExecutor(args.writers + args.readers + 2) as pool:
        writers = [pool.submit(run_writer, worker) for worker in range(args.writers)]
        readers = [pool.submit(run_reader, worker) for worker in range(args.readers)]
        manager, samples = pool.submit(run_manager), pool.submit(sample)
        for worker in writers + readers + [manager]:
            records.extend(worker.result())
        rss = samples.result()
    elapsed = time.monotonic() - begin
    groups = (*WRITE_GROUPS, "query", "management", "transport")
    result = {"elapsedSeconds":round(elapsed,2), "writers":args.writers, "readers":args.readers,
              "collectorPeakRssMiB":round(max(rss),2), "rssSamples":len(rss)}
    def summarize(rows):
        result = {}
        for key in groups:
            ok = sorted(ms for _, group, status, ms in rows if group==key and status==200)
            errors = Counter(status for _, group, status, _ in rows if group==key and status!=200)
            result[key] = {"ok":len(ok), "perSecond":round(len(ok)/elapsed,2),
                           "p95Ms":percentile(ok,.95) if ok else None, "errors":dict(errors)}
        return result
    result["aggregate"] = summarize(records)
    result["tenants"] = {}
    for tenant in TENANTS:
        with closing(connection()) as conn:
            after = json.loads(request(conn,"GET",STATUS,tokens[tenant]["query"])[1])
        summary = summarize([row for row in records if row[0]==tenant])
        summary["storage"] = {key:after[key] for key in
            ("counts","queueDepth","queueDepthPeak","queueCapacity","queueBytes","queueBytesPeak",
             "queueByteCapacity","failedWrites","rejectedWrites","rolledBackBatches","ingest")}
        summary["storage"].update(storage_diagnostics(after))
        for group in (*WRITE_GROUPS, "spans"):
            multiplier = 8 if group == "spans" else 1
            accepted = summary["traces" if group == "spans" else group]["ok"]
            assert after["counts"][group] - baseline[tenant]["counts"][group] == accepted * multiplier, (tenant, group)
        assert after["queueDepth"] == after["queueBytes"] == 0, tenant
        result["tenants"][tenant] = summary
    return result


def run(args):
    directory = args.output.resolve()
    directory.mkdir(mode=0o700, parents=True)
    certs = directory / "tls"
    certificates(certs)
    tokens = credentials(directory)
    audit = directory / "audit.jsonl"
    env = dict(os.environ, MINI_STORAGE_BACKEND="embedded", MINI_BIND_ADDRESS="127.0.0.1",
               MINI_TENANT_CONFIG=str(directory/"tenants.json"), MINI_TLS_CERT_FILE=str(certs/"server.pem"),
               MINI_TLS_KEY_FILE=str(certs/"server.key"), MINI_AUDIT_LOG=str(audit),
               MINI_HTTP_WORKERS="24", MINI_DUCKDB_MEMORY_MB="512", MINI_DUCKDB_THREADS="4",
               MINI_WRITE_QUEUE_CAPACITY="512", MINI_WRITE_QUEUE_MIB="32", MINI_INGEST_MAX_MIB="8",
               MINI_RETENTION_HOURS="0")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        port = sock.getsockname()[1]
    trust = ssl.create_default_context(cafile=str(certs/"ca.pem"))
    def connection():
        return HTTPSConnection("127.0.0.1", port, context=trust, timeout=15)
    with (directory/"collector.log").open("w") as log:
        proc = subprocess.Popen([args.binary.resolve(),str(port),directory], env=env, stdout=log, stderr=log)
        try:
            with closing(connection()) as conn:
                for _ in range(100):
                    if proc.poll() is not None:
                        raise RuntimeError("collector failed; check collector.log")
                    try:
                        if request(conn,"GET",STATUS,tokens["default"]["query"])[0] == 200:
                            break
                    except OSError:
                        conn.close()
                        time.sleep(.1)
                else:
                    raise RuntimeError("collector startup timeout")
                try:
                    with closing(HTTPSConnection("127.0.0.1",port,timeout=5)) as untrusted:
                        request(untrusted,"GET","/")
                except ssl.SSLCertVerificationError:
                    pass
                else:
                    raise AssertionError("an untrusted client accepted the test certificate")
                isolation = verify(conn, tokens, audit, f"https://127.0.0.1:{port}")
                isolation["untrustedCertificateRejected"] = True
                print(json.dumps(isolation),flush=True)
                baseline = {tenant:json.loads(request(conn,"GET",STATUS,tokens[tenant]["query"])[1])
                            for tenant in TENANTS}
            result = {"isolation":isolation}
            if args.seconds:
                print(f"collector pid={proc.pid} port={port}; HTTPS load for {args.seconds}s",flush=True)
                result.update(workload(args, proc, connection, tokens, baseline))
            rows = [json.loads(line) for line in audit.read_text().splitlines()]
            result["auditCounts"] = dict(Counter(f'{r["category"]}/{r["phase"]}/{r["status"]}' for r in rows))
            result["auditBytes"] = audit.stat().st_size
            if args.seconds:
                assert result["auditCounts"]["query/complete/200"] >= result["aggregate"]["query"]["ok"]
                assert result["auditCounts"]["management/complete/200"] >= result["aggregate"]["management"]["ok"]
            rendered = json.dumps(result, indent=2)
            (directory/"result.json").write_text(rendered + "\n")
            print(rendered,flush=True)
            if args.seconds:
                assert not any(item["errors"] for item in result["aggregate"].values())
        finally:
            proc.terminate()
            proc.wait(timeout=35)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seconds",type=int,default=600,help="0 runs the isolation and audit checks only")
    parser.add_argument("--writers",type=int,default=16)
    parser.add_argument("--readers",type=int,default=4)
    args = parser.parse_args()
    if args.seconds < 0 or min(args.writers,args.readers) < 2:
        parser.error("use at least two writers and two readers and a nonnegative duration")
    run(args)
