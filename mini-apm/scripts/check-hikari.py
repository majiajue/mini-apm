#!/usr/bin/env python3
"""Exercise real HikariCP pool contention, timeout alerts and trace links with H2."""
import argparse
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import runpy
import subprocess
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import urlopen

db = runpy.run_path(str(Path(__file__).with_name("check-database-links.py")))
otlp = db["otlp"]


def exercise(args, stack, port, api, tokens):
    def call(path, body=None, tenant="default", role=None, expected=200, **params):
        with closing(api()) as conn:
            token = tokens[tenant][role or ("admin" if body is not None else "query")]
            raw = otlp["http_call"](conn, "POST" if body is not None else "GET", "/api/" + path + "?" +
                                    urlencode(params), token, expected, json.dumps(body).encode() if body is not None
                                    else None, "application/json")
            if expected == 200:
                return json.loads(raw)

    client, cp = db["prepare"](args, port, "metric.interval.ms=150\nhikari.slow.ms=100\n"
                               "error.capture.messages=false\n" + ("" if args.disabled else "pointcut.hikari=true\n"),
                               "PoolClient.java")
    http = db["port"]()
    log = stack.enter_context((args.output / "fixture.log").open("w"))
    fixture = subprocess.Popen(["java", "-Xmx160m", f"-javaagent:{client}/mini-bootstrap.jar=pool-demo",
                                f"-Djavax.net.ssl.trustStore={client}/trust.p12", "-Djavax.net.ssl.trustStorePassword=changeit",
                                "-cp", cp, "fixture.PoolClient", "--server.address=127.0.0.1", f"--server.port={http}"],
                               env=dict(os.environ, MINI_INGEST_TOKEN_FILE=str(args.output / "default-ingest.token")),
                               stdout=log, stderr=log)
    stack.callback(db["stop"], fixture)

    def request(path):
        with urlopen(f"http://127.0.0.1:{http}/" + path, timeout=8) as response:
            return response.read()

    wait = db["wait"]
    wait(lambda: request("ready") == b"ready")
    if args.disabled:
        assert request("wait") == b"1"
        time.sleep(1)
        rows = call("metrics", service="pool-demo")["snapshots"]
        assert rows and not any(m["name"].startswith("hikari.") for s in rows for m in s["metrics"])
        traces = call("traces", service="pool-demo")["traces"]
        assert any(r["spanCount"] == 2 for r in traces)
        assert all(s["component"] != "hikari" for r in traces for s in call("traces/"+r["traceId"])["spans"])
        print("PASS disabled HikariCP, JVM metrics and JDBC spans preserved")
        return
    rule = dict(name="HikariCP timeout", service="pool-demo", metric="hikari_timeouts", operator=">",
                threshold=0, windowMinutes=1, severity="critical", enabled=True)
    call("alerts/rules", rule, role="query", expected=403)
    call("alerts/rules", {**rule, "operator": "<"}, expected=400)
    call("alerts/rules", rule)
    assert request("fast") == b"11" and request("wait") == b"1"
    try:
        request("timeout")
        raise AssertionError("Expected HTTP 500")
    except HTTPError as failure:
        assert failure.code == 500
    assert request("fast") == b"11"

    def metric_snapshots():
        return call("metrics", service="pool-demo")["snapshots"]

    def points(rows, pool, key):
        return [m["value"] for s in rows for m in s["metrics"]
                if m["name"] == "hikari." + key and m["labels"].get("pool") == pool]

    def complete():
        rows = metric_snapshots()
        return rows if sum(points(rows, "orders", "acquire.calls")) >= 6 else None

    rows = wait(complete)
    assert sum(points(rows, "orders", "acquire.calls")) == 6
    assert sum(points(rows, "stock", "acquire.calls")) == 2
    assert sum(points(rows, "orders", "acquire.timeouts")) == 1
    assert sum(points(rows, "orders", "acquire.errors")) == 1
    assert sum(points(rows, "stock", "acquire.timeouts")) == 0
    assert max(points(rows, "orders", "acquire.max_us")) >= 1100000
    assert max(points(rows, "orders", "connections.pending")) == 1
    assert max(points(rows, "stock", "connections.pending")) == 0
    assert points(rows, "orders", "connections.max")[-1] == 1
    assert points(rows, "orders", "connections.idle")[-1] == 1
    assert not call("metrics", tenant="tenant-b", service="pool-demo")["snapshots"]
    call("alerts/evaluate", {})
    event = next(e for e in call("alerts", status="firing")["events"] if e["metric"] == "hikari_timeouts")
    assert event["actualValue"] == 1 and event["instance"] and event["service"] == "pool-demo"
    assert not call("alerts", tenant="tenant-b")["events"]
    params = dict(service=event["service"], instance=event["instance"], pool="orders",
                  fromMs=event["triggeredAtMs"]-60000, toMs=event["triggeredAtMs"], limit=1)
    path = "pools/waits"
    for invalid in (dict(pool=""), dict(pool="x/y"), dict(instance=""), dict(cursor="??"), dict(timeouts="x")):
        call(path, expected=400, **{**params, **invalid})
    call(path, role="ingest", expected=403, **params)
    assert not call(path, tenant="tenant-b", **params)["calls"]
    for other in (dict(pool="stock"), dict(instance="other"), dict(service="other")):
        assert not call(path, **{**params, **other})["calls"]
    page = wait(lambda: (p if (p := call(path, **params))["hasMore"] else None))
    next_page = call(path, cursor=page["nextCursor"], **params)
    assert len(page["calls"]) == len(next_page["calls"]) == 1 and not next_page["hasMore"]
    assert call(path, timeouts="true", **params)["calls"] == page["calls"]
    evidence = []
    for i, span in enumerate(page["calls"] + next_page["calls"]):
        assert span["error"] == span["timeout"] == (i == 0)
        trace = call("traces/" + span["traceId"])
        root = next(s for s in trace["spans"] if s["kind"] == "ENTRY")
        borrow = next(s for s in trace["spans"] if s["spanId"] == span["spanId"])
        assert borrow["component"] == "hikari" and borrow["parentId"] == root["spanId"]
        assert borrow["tags"]["pool.name"] == "orders" and borrow["durationMicros"] >= (1100000 if not i else 300000)
        assert root["tags"]["http.status_code"] == (500 if not i else 200)
        if i == 0:
            assert "SQLTransientConnectionException" in borrow["tags"]["error.stack"]
            assert "Connection is not available" not in borrow["tags"]["error.stack"]
        else:
            sql = next(s for s in trace["spans"] if s["component"] == "jdbc")
            assert sql["parentId"] == root["spanId"] and sql["startMicros"] >= borrow["startMicros"] + borrow["durationMicros"]
        evidence.append(span)
    assert all("Hikari" not in g["sql"] for g in call("overview")["slowSql"])
    assert call("alerts/ack/"+event["id"], {})["acknowledged"]
    assert not call("alerts/evaluate", {})["triggered"]
    assert any(e["id"] == event["id"] for e in call("alerts", status="acknowledged")["events"])
    assert request("burst") == b"ok"
    expected = 2 + 16 * 2000
    wait(lambda: sum(points(metric_snapshots(), "stock", "acquire.calls")) >= expected)
    rows = metric_snapshots()
    assert sum(points(rows, "stock", "acquire.calls")) == expected
    assert sum(points(rows, "stock", "acquire.errors")) == 0
    print("PASS 32,000 concurrent acquisitions counted across 16 workers")
    print("PASS two HikariCP pools, saturation, success, HTTP 500 timeout, instance alert, traces and isolation", flush=True)
    (args.output / "result.json").write_text(json.dumps(dict(event=event, calls=evidence), indent=2))
    if args.recovery:
        deadline = time.monotonic()+85
        while time.monotonic() < deadline:
            time.sleep(2)
            call("alerts/evaluate", {})
            if any(e["id"] == event["id"] for e in call("alerts", status="resolved")["events"]):
                print("PASS live recovery after the 1 minute alert window")
                return
        raise RuntimeError("Alert did not recover")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--recovery", action="store_true")
    mode.add_argument("--disabled", action="store_true")
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.keep = False
    args.otlp_port = db["port"]()
    with otlp["collector"](args) as (_, legacy, api, _, tokens), ExitStack() as stack:
        exercise(args, stack, legacy, api, tokens)
