#!/usr/bin/env python3
"""Run a bounded two-tenant HTTPS soak with a planned certificate rotation."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime, timedelta
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import runpy
import ssl
import subprocess
import sys
import threading
import time

HERE = Path(__file__).resolve().parent
helper = runpy.run_path(str(HERE / "benchmark-tenants.py"))
TENANTS = helper["TENANTS"]
STATUS = helper["STATUS"]
CONTENT = helper["JSON_HEADERS"]
GZIP = helper["GZIP_HEADERS"]
request, make_trace, verify = (helper[k] for k in ("request", "make_trace", "verify"))


def write_json(path, value):
    temporary = path.with_suffix(".pending")
    temporary.write_text(json.dumps(value, indent=2) + "\n")
    os.replace(temporary, path)


def fingerprint(file):
    der = ssl.PEM_cert_to_DER_cert(file.read_text())
    return hashlib.sha256(der).hexdigest()


def publish(args, paths, generation, leaf, key):
    subprocess.run([sys.executable, str(HERE / "publish-tls-bundle.py"),
                    "--directory", str(paths["bundles"]), "--revision", generation,
                    "--chain", str(leaf), "--key", str(key), "--ca", str(paths["ca"]),
                    "--name", "127.0.0.1", "--openssl", args.openssl],
                   stdout=subprocess.DEVNULL, capture_output=False, check=True, timeout=45)


def signed_replacement(args, pki):
    sec = pki / "replacement.key"
    cert = pki / "replacement.pem"
    req = pki / "replacement.csr"
    commands = [
        ["req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost",
         "-config", "openssl.cnf", "-keyout", str(sec), "-out", str(req)],
        ["x509", "-req", "-in", str(req), "-CA", "ca.pem", "-CAkey", "ca.key",
         "-CAcreateserial", "-sha256", "-days", "30", "-extfile", "openssl.cnf",
         "-extensions", "server", "-out", str(cert)],
    ]
    for command in commands:
        subprocess.run([args.openssl, *command], cwd=pki, capture_output=True, check=True, timeout=30)
    sec.chmod(0o600)
    return cert, sec


class Observations:
    def __init__(self):
        self.lock = threading.Lock()
        self.latency = {}
        self.statuses = Counter()
        self.rotation_statuses = Counter()
        self.peers = Counter()

    def record(self, tenant, stream, code, ms, rotation, peer):
        key = (tenant, stream)
        with self.lock:
            self.statuses[(*key, code)] += 1
            if code == 200:
                self.latency.setdefault(key, Counter())[min(math.ceil(ms), 30_000)] += 1
            if rotation:
                self.rotation_statuses[(*key, code)] += 1
            if peer:
                self.peers[(*key, peer)] += 1

    def result(self):
        with self.lock:
            result = {}
            for tenant, stream, code in self.statuses:
                name = f"{tenant}/{stream}"
                result.setdefault(name, {"responses": {}, "rotationWindow": {}, "p95MsCeiling": None})
                result[name]["responses"][code] = self.statuses[tenant, stream, code]
                if (tenant, stream, code) in self.rotation_statuses:
                    result[name]["rotationWindow"][code] = self.rotation_statuses[tenant, stream, code]
            for (tenant, stream), ms in self.latency.items():
                rank = math.ceil(sum(ms.values()) * .95)
                for bucket, count in sorted(ms.items()):
                    rank -= count
                    if rank <= 0:
                        result[f"{tenant}/{stream}"]["p95MsCeiling"] = bucket
                        break
            return result, {"/".join(key): count for key, count in self.peers.items()}


def soak(args, directory, process, connect, port, tokens, paths, replacement, test_result):
    old_fingerprint = fingerprint(paths["pki"] / "server.pem")
    new_fingerprint = fingerprint(replacement[0])
    observed = Observations()
    start = time.monotonic()
    end = start + args.seconds
    midpoint = start + (args.rotate_after if args.rotate_after is not None else args.seconds / 2)
    started_at = datetime.now().astimezone()
    state = {
        "phase": "running", "mode": "local-ca", "pid": os.getpid(), "collectorPid": process.pid,
        "collectorPort": port, "startedAt": started_at.isoformat(timespec="seconds"),
        "plannedRotationAt": (started_at + timedelta(seconds=midpoint-start)).isoformat(timespec="seconds"),
        "plannedEndAt": (started_at + timedelta(seconds=args.seconds)).isoformat(timespec="seconds"),
        "writersPerTenant": 2, "readersPerTenant": 2, "traceRatePerTenantTarget": args.rate_per_tenant,
        "isolation": test_result, "oldLeafSha256": old_fingerprint, "newLeafSha256": new_fingerprint,
    }
    write_json(directory / "progress.json", state)
    stamp = time.time_ns() // 1000
    halt = threading.Event()
    rss_peak = 0.0
    rss_samples = 0
    peak = {}

    def run_request(conn, tenant, stream, method, endpoint, token, body=None, headers=None, fresh=False):
        before = time.monotonic()
        digest = None
        try:
            if fresh:
                conn.connect()
            if conn.sock:
                digest = hashlib.sha256(conn.sock.getpeercert(binary_form=True)).hexdigest()
            code, reply, _ = request(conn, method, endpoint, token, body, headers)
            if code == 200 and method == "POST" and endpoint.startswith("/v1/") and reply != b"ok":
                code = 598
        except (OSError, http.client.HTTPException):
            conn.close()
            code = 599
        observed.record(tenant, stream, code, (time.monotonic() - before) * 1000,
                        abs(before-midpoint) <= 30, digest)
        return code

    def writer(tenant, shard):
        token = tokens[tenant]["ingest"]
        pause = 2 / args.rate_per_tenant
        index = 1 + shard
        tick = start + shard * pause / 2
        with closing(connect()) as conn:
            while time.monotonic() < end and not halt.is_set():
                halt.wait(max(0, tick-time.monotonic()))
                if halt.is_set() or time.monotonic() >= end:
                    break
                data = make_trace(index, time.time_ns()//1000 - index*1000, 8)
                code = run_request(conn, tenant, "ingest", "POST", "/v1/traces", token, data, GZIP)
                if code == 200 and index % 8 < 2:
                    _, access, error = helper["objects"](index, time.time_ns()//1000-index*1000, tenant)
                    for group, endpoint, row in helper["send_logs"](conn, token, access, error):
                        run_request(conn, tenant, group, "POST", endpoint, token, row, CONTENT)
                index += 2
                tick = max(tick + pause, time.monotonic())

    def reader(tenant, fresh):
        with closing(connect()) as conn:
            while time.monotonic() < end and not halt.is_set():
                run_request(conn, tenant, "query-fresh" if fresh else "query-keepalive",
                            "GET", "/api/traces?limit=50", tokens[tenant]["query"], fresh=fresh)
                if fresh:
                    conn.close()
                halt.wait(.5)

    with ThreadPoolExecutor(8) as workers:
        futures = [workers.submit(action, tenant, option) for tenant in TENANTS
                   for action, options in ((writer, (0, 1)), (reader, (False, True))) for option in options]
        try:
            sample_next = start
            while time.monotonic() < end:
                if process.poll() is not None:
                    raise RuntimeError("Collector exited during soak")
                if any(f.done() for f in futures) and time.monotonic() < end - 1:
                    for f in futures:
                        if f.done():
                            f.result()
                    raise RuntimeError("a load worker ended early")
                now = time.monotonic()
                if now >= midpoint and "rotationPublishedAt" not in state:
                    before = datetime.now().astimezone()
                    publish(args, paths, "midpoint", *replacement)
                    state["rotationPublishedAt"] = before.isoformat(timespec="seconds")
                    write_json(directory / "progress.json", state)
                if now >= sample_next:
                    rss = subprocess.check_output(["ps","-o","rss=","-p",str(process.pid)],text=True)
                    rss_peak = max(rss_peak, int(rss.strip())/1024)
                    rss_samples += 1
                    for tenant in TENANTS:
                        with closing(connect()) as conn:
                            response, raw, _ = request(conn, "GET", STATUS, tokens[tenant]["query"])
                        if response != 200:
                            raise RuntimeError("status sample rejected during soak")
                        queue = json.loads(raw)
                        peak[tenant] = {key:queue[key] for key in
                            ("queueDepthPeak","queueBytesPeak","queueCapacity","queueByteCapacity",
                             "queueDepth","queueBytes","failedWrites","rejectedWrites","rolledBackBatches")}
                    state.update(elapsedSeconds=round(now-start,2), peakRssMiB=rss_peak,
                                 rssSamples=rss_samples, queues=peak)
                    state["streams"], state["tlsPeers"] = observed.result()
                    write_json(directory / "progress.json", state)
                    sample_next = now + args.sample_seconds
                time.sleep(min(.2, max(0,end-time.monotonic())))
        finally:
            halt.set()
        for work in futures:
            work.result()
    state["streams"], state["tlsPeers"] = observed.result()
    for tenant in TENANTS:
        with closing(connect()) as conn:
            conn.connect()
            result = hashlib.sha256(conn.sock.getpeercert(binary_form=True)).hexdigest()
        if result != new_fingerprint:
            raise RuntimeError("new certificate not active on a fresh connection after rotation")
        assert state["tlsPeers"].get(f"{tenant}/query-fresh/{new_fingerprint}",0)
        with closing(connect()) as conn:
            response, raw, _ = request(conn,"GET",STATUS,tokens[tenant]["query"])
        assert response==200
        counts=json.loads(raw)
        assert counts["tenant"]==tenant
        assert counts["counts"]["traces"] == 2 + state["streams"][f"{tenant}/ingest"]["responses"].get(200,0)
        assert counts["counts"]["spans"] == 8 * counts["counts"]["traces"]
        for group in ("requestLogs","applicationErrors"):
            stream=state["streams"].get(f"{tenant}/{group}",{})
            assert counts["counts"][group] == 2 + stream.get("responses",{}).get(200,0)
        peak[tenant]={key:counts[key] for key in peak[tenant]}
    state.update(phase="load-finished", elapsedSeconds=round(time.monotonic()-start,2),
                 endedAt=datetime.now().astimezone().isoformat(timespec="seconds"), queues=peak)
    state["loadPassed"] = all(set(row["responses"]) == {200} for row in state["streams"].values()) and all(
        not any(table[x] for x in ("queueDepth","queueBytes","failedWrites","rejectedWrites","rolledBackBatches"))
        for table in peak.values())
    write_json(directory / "progress.json", state)
    return state


def run(args):
    directory = args.output.resolve()
    directory.mkdir(mode=0o700, parents=True)
    pki = directory / "pki"
    helper["certificates"](pki)
    replacement = signed_replacement(args, pki)
    paths = {"pki":pki,"bundles":directory/"tls-bundles","ca":pki/"ca.pem"}
    publish(args, paths, "initial", pki/"server.pem", pki/"server.key")
    tokens = helper["credentials"](directory)
    audit = directory / "audit.jsonl"
    env = {k:v for k,v in os.environ.items() if k not in ("MINI_TLS_CERT_FILE","MINI_TLS_KEY_FILE")}
    env.update(MINI_TENANT_CONFIG=str(directory/"tenants.json"), MINI_TLS_BUNDLE_DIR=str(paths["bundles"]),
               MINI_AUDIT_LOG=str(audit), MINI_STORAGE_BACKEND="embedded", MINI_BIND_ADDRESS="127.0.0.1",
               MINI_HTTP_WORKERS="24", MINI_DUCKDB_MEMORY_MB="512", MINI_DUCKDB_THREADS="4",
               MINI_WRITE_QUEUE_CAPACITY="512", MINI_WRITE_QUEUE_MIB="32", MINI_RETENTION_HOURS="0")
    with helper["socket"].socket() as sock:
        sock.bind(("127.0.0.1",0))
        port=sock.getsockname()[1]
    trust=ssl.create_default_context(cafile=str(paths["ca"]))
    def connect():
        return http.client.HTTPSConnection("127.0.0.1",port,timeout=10,context=trust)
    with (directory/"collector.log").open("ab") as log:
        process=subprocess.Popen([args.binary.resolve(),str(port),directory],env=env,stdout=log,stderr=log)
        try:
            with closing(connect()) as conn:
                for _ in range(80):
                    if process.poll() is not None:
                        raise RuntimeError("Collector startup failed")
                    try:
                        assert request(conn,"GET",STATUS,tokens["default"]["query"])[0]==200
                        break
                    except OSError:
                        conn.close()
                        time.sleep(.1)
                else:
                    raise RuntimeError("Collector startup timeout")
                isolation=verify(conn,tokens,audit,f"https://127.0.0.1:{port}")
            state=soak(args,directory,process,connect,port,tokens,paths,replacement,isolation)
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=35)
    if args.completion_script:
        with (directory/"real-500.log").open("wb") as log:
            receipt=subprocess.run([sys.executable,str(args.completion_script.resolve())],
                                   stdout=log,stderr=log,timeout=120)
        state["real500ExitCode"]=receipt.returncode
    state["phase"]="finished"
    write_json(directory/"result.json",state)
    return state["loadPassed"] and not state.get("real500ExitCode",0)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    parser.add_argument("--seconds",type=int,default=86400)
    parser.add_argument("--rate-per-tenant",type=float,default=12)
    parser.add_argument("--rotate-after",type=int)
    parser.add_argument("--sample-seconds",type=int,default=10)
    parser.add_argument("--openssl",default="openssl")
    parser.add_argument("--completion-script",type=Path)
    args=parser.parse_args()
    if (args.seconds<12 or not 1<=args.rate_per_tenant<=100 or args.sample_seconds<1
            or (args.rotate_after is not None and not 2<=args.rotate_after<=args.seconds-6)):
        parser.error("invalid duration, trace rate, rotation time or sample interval")
    raise SystemExit(0 if run(args) else 1)
