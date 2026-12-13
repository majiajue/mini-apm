#!/usr/bin/env python3
"""Disposable HTTPS SQL fingerprint test using the OTel SDK, SQLite and legacy JDBC fragments."""
import argparse
from contextlib import closing
import json
from pathlib import Path
import runpy
import socket
import sqlite3
import time
from urllib.parse import urlencode

from opentelemetry.exporter.otlp.proto.http import Compression
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.trace import SpanKind

otlp = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))
SECRET = "private_sql_marker_577"


def exercise(args, api, tokens):
    def get(path, params=None, tenant="default", role="query", status=200):
        with closing(api()) as conn:
            data = otlp["http_call"](conn, "GET", "/api/" + path + "?" + urlencode(params or {}),
                                     tokens[tenant][role], status)
            assert SECRET.encode() not in data
            if status == 200:
                return json.loads(data)

    provider = TracerProvider(resource=Resource.create({"service.name": "checkout", "service.instance.id": "app-1"}),
                              shutdown_on_exit=False)
    provider.add_span_processor(SimpleSpanProcessor(OTLPSpanExporter(
        endpoint=f"https://127.0.0.1:{args.otlp_port}/v1/traces", compression=Compression.Gzip,
        certificate_file=str(args.output / "tls/ca.pem"), headers={"Authorization": "Bearer " + tokens["default"]["ingest"]})))
    tracer = provider.get_tracer("sql-test")
    try:
        with closing(sqlite3.connect(":memory:")) as db, tracer.start_as_current_span("checkout", kind=SpanKind.SERVER):
            db.create_function("delay", 1, lambda ms: time.sleep(ms / 1000))
            for i, delay in enumerate([1, 125]):
                sql = f"select delay({delay}), '{SECRET}-{i}'"
                attrs = ({"db.system": "sqlite", "db.statement": sql} if not i else
                         {"db.system.name": "sqlite", "db.query.text": sql})
                with tracer.start_as_current_span(sql, kind=SpanKind.CLIENT, attributes=attrs) as span:
                    db.execute(sql).fetchall()
                    slow = f"{span.get_span_context().span_id:016x}"
            with tracer.start_as_current_span("GET", kind=SpanKind.CLIENT, attributes={"db.system": "redis"}):
                pass
        with tracer.start_as_current_span("database links", kind=SpanKind.SERVER) as root_span:
            target_trace = f"{root_span.get_span_context().trace_id:032x}"
            for target in ("orders-db", "user:password@host", ""):
                with tracer.start_as_current_span("SELECT", kind=SpanKind.CLIENT, attributes={
                    "db.system.name": "postgresql", "db.query.text": "SELECT 1",
                    "mini_apm.db.instance": target,
                }):
                    pass
    finally:
        provider.shutdown()
    stamp = time.time_ns() // 1000 - 2000000
    trace = "f" * 32
    root = "f" * 16
    payload = dict(service="billing", instance="billing-1", traceId=trace, rootSpanId=root, spans=[
        dict(spanId=root, kind="ENTRY", component="http-server", name="GET /invoice",
             startMicros=stamp, durationMicros=1200000, tags={})])
    for n in range(1, 32):
        payload["spans"].append(dict(spanId=f"{n:016x}", parentId=root, kind="EXIT", component="jdbc",
            name=f"SELECT * from invoices where id={n} AND token='{SECRET}' /* {n} */",
            startMicros=stamp+1000, durationMicros=(100000 if n <= 29 else 500000), error=n in [7, 31],
            tags={"db.url": f"jdbc:postgresql://localhost/db?password={SECRET}", "db.rows": 1,
                  "db.statement": SECRET, "error.stack": SECRET, "error": SECRET}))
    for _ in range(2):
        with closing(api()) as conn:
            otlp["http_call"](conn, "POST", "/v1/traces", tokens["default"]["ingest"], 200,
                              json.dumps(payload).encode(), "application/json", gzip_body=True)

    overview = get("overview")
    target_spans = get("traces/" + target_trace)["spans"]
    assert len(target_spans) == 4
    assert [s["tags"]["mini_apm.db.instance"] for s in target_spans if "mini_apm.db.instance" in s["tags"]] == ["orders-db"]
    linked = next(g for g in overview["slowSql"] if g["sampleTraceId"] == target_trace)
    listed = get("sql/calls", dict(service="checkout", fingerprint=linked["fingerprint"]))["calls"]
    assert len(listed) == 3 and [c["dbInstance"] for c in listed if c["dbInstance"] is not None] == ["orders-db"]
    target = dict(dbSystem="postgresql", dbInstance="orders-db")
    scoped = get("sql/groups", target)["slowSql"]
    assert len(scoped) == 1 and scoped[0]["calls"] == 1 and scoped[0]["sampleTraceId"] == target_trace
    assert not get("sql/groups", {**target, "dbSystem": "mysql"})["slowSql"]
    assert get("sql/calls", dict(service="checkout", fingerprint=linked["fingerprint"], **target))["calls"] == [
        c for c in listed if c["dbInstance"] == "orders-db"]
    groups = {row["system"]: row for row in overview["slowSql"] if row != linked}
    assert len(overview["slowSql"]) == 3 and set(groups) == {"sqlite", "postgresql"}, groups
    assert groups["sqlite"]["calls"] == 2 and groups["sqlite"]["sampleSpanId"] == slow
    assert groups["sqlite"]["maxMs"] >= 120
    db_spans = get("traces/" + groups["sqlite"]["sampleTraceId"])["spans"]
    assert sum(s["tags"].get("mini.sql.fingerprint") == groups["sqlite"]["fingerprint"] for s in db_spans) == 2
    pg = groups["postgresql"]
    assert pg["sampleSpanId"] == f"{31:016x}" and pg["calls"] == 31 and pg["p95Ms"] == 300 and pg["errors"] == 2, pg
    assert len(get("traces/" + trace)["spans"]) == 32
    assert get("overview", dict(service="billing"))["slowSql"] == [pg]
    assert {e.get("system") for e in get("topology")["edges"]} == {"sqlite", "postgresql"}
    params = dict(service="billing", fingerprint=pg["fingerprint"], limit=7)
    path = "sql/calls"
    assert not get(path, params, tenant="tenant-b")["calls"]
    get(path, params, role="ingest", status=403)
    for invalid in [dict(fingerprint="x"), dict(minMs=-1), dict(errors="X"), dict(cursor="???")]:
        get(path, {**params, **invalid}, status=400)
    for subset in [dict(service="checkout"), dict(minMs=501), dict(toMs=stamp//1000)]:
        assert not get(path, {**params, **subset})["calls"]
    assert len(get(path, {**params, "errors": "true"})["calls"]) == 2
    assert len(get(path, {**params, "minMs": 500})["calls"]) == 2
    ids = []
    while True:
        page = get(path, params)
        ids.extend(int(c["spanId"], 16) for c in page["calls"])
        if not page["hasMore"]:
            break
        assert len(ids) < 32 and page["nextCursor"]
        params["cursor"] = page["nextCursor"]
    assert ids == list(range(31, 0, -1)), ids
    (args.output / "result.json").write_text(json.dumps(groups, indent=2))
    print("PASS real SQLite, OTel SQL, JDBC replay, P95, pagination, errors, privacy and isolation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    with otlp["collector"](args) as (_, _, api, _, tokens):
        exercise(args, api, tokens)
