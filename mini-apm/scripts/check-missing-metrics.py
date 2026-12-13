#!/usr/bin/env python3
"""Stop and restart a real Contrib host receiver against a private two-tenant collector."""
import argparse
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import time

HERE = Path(__file__).resolve().parent
CONFIG = HERE.parent / "deploy/infra"
otlp = runpy.run_path(str(HERE / "check-otlp.py"))
TARGET = "watched-host"


@contextmanager
def host(args, token):
    config = args.output / "host.yaml"
    config.write_text((CONFIG / "host.yaml").read_text().replace("30s", "2s"))
    env = dict(os.environ, MINI_INSTANCE=TARGET, MINI_INGEST_TOKEN=token,
               MINI_CA_FILE=str(args.output.resolve() / "tls/ca.pem"),
               MINI_OTLP_ENDPOINT=f"https://127.0.0.1:{args.otlp_port}")
    with (args.output / "host.log").open("ab") as log:
        process = subprocess.Popen([args.contrib, "--config=file:" + str(CONFIG / "base.yaml"),
                                    "--config=file:" + str(config.resolve())],
                                   env=env, stdout=log, stderr=log)
        try:
            yield process
        finally:
            process.terminate()
            process.wait(timeout=15)
    if process.returncode != 0:
        raise RuntimeError("host receiver failed, check host.log")


def wait_for(read, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = read()
        if result:
            return result
        time.sleep(1)
    raise TimeoutError("expected sample or transition did not arrive")


def exercise(args, api, tokens):
    def call(path, body=None, tenant="default", status=200, role=None):
        with closing(api()) as conn:
            credential = tokens[tenant][role or ("admin" if body is not None else "query")]
            data = otlp["http_call"](conn, "POST" if body is not None else "GET", "/api/" + path,
                                     credential, status, json.dumps(body).encode() if body is not None else None,
                                     "application/json")
            if status == 200:
                return json.loads(data)

    def latest():
        rows = call(f"metrics?service=infra.host&instance={TARGET}")["snapshots"]
        return rows[-1]["timestamp"] if rows else None

    rule = dict(name="Lost host metrics", service="infra.host", instance=TARGET,
                metric="infra_missing", operator="<", threshold=1, windowMinutes=1)
    call("alerts/rules", rule, status=403, role="query")
    for invalid in [dict(service="*"), dict(instance=""), dict(operator=">"), dict(windowMinutes=0)]:
        call("alerts/rules", {**rule, **invalid}, status=400)
    with host(args, tokens["default"]["ingest"]):
        wait_for(latest, 30)
        rule["id"] = call("alerts/rules", rule)["id"]
        assert call("alerts/evaluate", {})["triggered"] == 0
    last = latest()
    print("Host receiver stopped. Waiting for background evaluation.", flush=True)
    events = wait_for(lambda: call("alerts?status=firing")["events"], 100)
    assert len(events) == 1
    event = events[0]
    gap = event["triggeredAtMs"] - last
    assert gap > 60_000 and event["ruleId"] == rule["id"] and event["instance"] == TARGET
    assert call("alerts/evaluate", {})["triggered"] == 0
    assert call("alerts?view=badge")["firingCount"] == 1
    assert call("alerts/ack/" + event["id"], {})["acknowledged"]
    assert call("alerts/evaluate", {})["triggered"] == 0
    assert call("alerts")["events"][0]["status"] == "acknowledged"
    with host(args, tokens["default"]["ingest"]):
        wait_for(lambda: latest() > last, 30)
        resolved = wait_for(lambda: call("alerts?status=resolved")["events"], 40)
    assert len(resolved) == 1 and resolved[0]["id"] == event["id"]
    changes = call("alerts?view=changes")["changes"]
    assert [row["status"] for row in changes] == ["firing", "resolved"]
    assert not call("alerts?view=changes", tenant="tenant-b")["changes"]
    assert not call("alerts", tenant="tenant-b")["events"]
    assert call("alerts?view=badge")["firingCount"] == 0
    result = dict(gapMs=gap, lastBeforeStop=last, changes=changes, events=resolved)
    (args.output / "result.json").write_text(json.dumps(result, indent=2))
    print(f"PASS automatic trigger after {gap} ms, suppression, acknowledgement, recovery and isolation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--contrib", required=True, help="Path to otelcol-contrib")
    parser.add_argument("--output", type=Path, required=True, help="New private test directory")
    options = parser.parse_args()
    options.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        options.otlp_port = sock.getsockname()[1]
    with otlp["collector"](options) as (_, _, api, _, tokens):
        exercise(options, api, tokens)
