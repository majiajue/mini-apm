#!/usr/bin/env python3
"""Exercise the offline snapshot CLI with two isolated tenants over HTTPS."""
import argparse
from contextlib import closing
from http.client import HTTPSConnection
import json
import os
from pathlib import Path
import runpy
import shutil
import socket
import ssl
import subprocess
import sys
import time

here = Path(__file__).resolve().parent
helpers = runpy.run_path(str(here / "check-otlp.py"))


def snapshot(*arguments, failure=None):
    result = subprocess.run([sys.executable, here / "collector-snapshot.py", *arguments],
                            text=True, capture_output=True)
    if failure:
        assert result.returncode and failure in result.stderr, (result, failure)
    else:
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)


def wait_for(test):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        try:
            if test():
                return
        except OSError:
            pass
        time.sleep(.2)
    raise RuntimeError("snapshot test timed out")


def main(args):
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    source = args.output = root / "source"
    cold = root / "cold"
    cold.mkdir()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    args.keep = False
    now = int(time.time() * 1000)
    for key in list(os.environ):
        if key.startswith("MINI_"):
            del os.environ[key]
    os.environ.update(MINI_LOG_HOT_HOURS="2", MINI_LOG_ARCHIVE_ROOT=str(cold),
                      MINI_LOG_TIER_INTERVAL_SECONDS="1")
    backup = ("backup", "--data", source, "--archive-root", cold, "--output")
    with helpers["collector"](args) as (_, _, connect, _, tokens):
        def archived(tenant):
            with closing(connect()) as client:
                data = helpers["http_call"](client, "GET", "/api/system/status?light=true",
                                            tokens[tenant]["query"], 200)
                return json.loads(data)["logTiering"]["movedRows"] == 1

        snapshot(*backup, root / "running", failure="stop the Collector")
        for tenant in tokens:
            rows = [dict(eventId=f"{i+1:064x}", service="orders", instance="one", logger="checkout",
                         level="INFO", message="订单回查 " + tenant, timestamp=now - age)
                    for i, age in enumerate((0, 5*3600000))]
            with closing(connect()) as client:
                helpers["http_call"](client, "POST", "/v1/application-logs", tokens[tenant]["ingest"],
                                     200, json.dumps({"entries":rows}).encode(), "application/json")
        wait_for(lambda: all(archived(tenant) for tenant in tokens))

    saved = root / "backup"
    report = snapshot(*backup, saved)
    assert report["tenants"] == ["default", "tenant-b"] and report["files"] == 6
    bundle = saved / "snapshot"
    assert not any(f.suffix in {".token", ".key", ".jsonl"} for f in bundle.rglob("*"))
    common = ("--snapshot", bundle, "--digest", report["digest"])
    snapshot("verify", *common)
    snapshot("verify", "--snapshot", bundle, "--digest", "0"*64, failure="inventory digest")
    snapshot("restore", *common, "--output", source, failure="File exists")
    restored = root / "restore"
    snapshot("restore", *common, "--output", restored)
    copy = restored / "snapshot"
    env = dict(os.environ, MINI_TENANT_CONFIG=str(source / "tenants.json"),
               MINI_TLS_CERT_FILE=str(source / "tls/server.pem"), MINI_TLS_KEY_FILE=str(source / "tls/server.key"),
               MINI_LOG_ARCHIVE_ROOT=str(copy / "archive"), MINI_DUCKDB_MEMORY_MB="512")
    ca = ssl.create_default_context(cafile=str(source / "tls/ca.pem"))
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    def verify(tenant):
        body = dict(kind="application", fromMs=now-6*3600000, toMs=now+1000, q="订单")
        with closing(HTTPSConnection("127.0.0.1", port, context=ca, timeout=5)) as client:
            data = helpers["http_call"](client, "POST", "/api/logs/search", tokens[tenant]["query"],
                                        200, json.dumps(body).encode(), "application/json")
        rows = json.loads(data)["logs"]
        assert len(rows) == 2 and sum(bool(r["archived"]) for r in rows) == 1
        assert {r["message"] for r in rows} == {"订单回查 " + tenant}
        return True

    with (root / "restored.log").open("w") as log:
        process = subprocess.Popen([args.binary.resolve(), str(port), copy / "data"],
                                   env=env, stdout=log, stderr=log)
        try:
            wait_for(lambda: all(verify(tenant) for tenant in tokens))
        finally:
            process.terminate()
            assert process.wait(timeout=30) == 0
    snapshot("verify", *common)
    # Only corrupt disposable copies.
    damaged = root / "damaged"
    shutil.copytree(bundle, damaged)
    bad = ("--snapshot", damaged, "--digest", report["digest"])
    part = next((damaged / "archive/default").glob("*.parquet"))
    with part.open("r+b") as file:
        file.write(b"FAIL")
    snapshot("restore", *bad, "--output", root / "failed", failure="payload mismatch")
    assert not (root / "failed/snapshot").exists()
    part.rename(root / "missing.parquet")
    snapshot("verify", *bad, failure="No such file")
    part.symlink_to(root / "missing.parquet")
    snapshot("verify", *bad, failure="private regular file")
    (damaged / "data/mini-apm.duckdb.wal").touch()
    snapshot("verify", *bad, failure="recover WAL")
    print("PASS live lock, offline backup, two-tenant hot/cold restore, digest, damage, symlink and WAL")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    if not __debug__:
        parser.error("assertions must be enabled")
    main(parser.parse_args())
