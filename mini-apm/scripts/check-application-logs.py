#!/usr/bin/env python3
"""Offline regression for application messages, late writes, replay and OTLP/HTTP JSON."""
import argparse
from contextlib import closing
import datetime
import json
from pathlib import Path
import runpy
import socket
import subprocess
import sys
import time

HERE = Path(__file__).parent
helpers = runpy.run_path(str(HERE / "check-otlp.py"))


def run(args):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    args.keep = False
    with helpers["collector"](args) as (_, port, connect, receiver, tokens):

        def post(path, body, tenant="default", status=200):
            role = "query" if path.startswith("/api") else "ingest"
            with closing((receiver if path == "/v1/logs" else connect)()) as client:
                return helpers["http_call"](
                    client,
                    "POST",
                    path,
                    tokens[tenant][role],
                    status,
                    json.dumps(body).encode(),
                    "application/json",
                    gzip_body=role == "ingest",
                )

        now = time.time_ns() // 1000000

        def search(tenant="default", **filters):
            q = {
                "fromMs": now - 3600000,
                "toMs": now + 1000,
                "kind": "application",
                **filters,
            }
            return json.loads(post("/api/logs/search", q, tenant))["logs"]

        assert not search(q="worker ready")
        stamp = datetime.datetime.fromtimestamp(
            (now - 500) / 1000, datetime.timezone.utc
        ).isoformat()
        source = args.output / "worker.jsonl"
        records = [
            {
                "@timestamp": stamp,
                "level": level,
                "logger_name": "shop.Worker",
                "message": "worker ready password=private-fixture",
            }
            for level in ("TRACE", "DEBUG", "INFO", "INFO", "WARN", "ERROR", "FATAL")
        ]
        source.write_text("".join(json.dumps(row) + "\n" for row in records))
        for attempt in range(2):
            subprocess.run(
                [
                    sys.executable,
                    HERE / "ship-application-logs.py",
                    source,
                    "--service",
                    "shop",
                    "--instance",
                    "worker-01",
                    "--collector",
                    f"https://127.0.0.1:{port}",
                    "--ca-file",
                    args.output / "tls/ca.pem",
                    "--token-file",
                    args.output / "default-ingest.token",
                    "--checkpoint",
                    args.output / f"cursor-{attempt}.json",
                ],
                check=True,
            )
            rows = search(q="worker ready", service="shop", instance="worker-01")
            assert len(rows) == 7 and all(
                r["link"] == "unlinked" and "[REDACTED]" in r["message"] for r in rows
            )
        assert len(search(q="worker ready")) == 7
        assert len(search(level="INFO")) == 2 and len(search(kind="error")) == 2
        assert not search(q="private-fixture") and not search("tenant-b")
        post("/api/logs/search", {"level": "INVALID"}, status=400)
        post("/api/logs/search", {"level": "INFO", "status": 500}, status=400)
        post(
            "/v1/application-logs",
            {
                "entries": [
                    dict(
                        timestamp=now,
                        service="shop",
                        instance="a",
                        level="INFO",
                        traceId="e" * 32,
                        logger="worker",
                        message="missing span",
                        eventId="a" * 64,
                    )
                ]
            },
            status=400,
        )
        def page_hits():
            with closing(connect()) as client:
                status = helpers["http_call"](
                    client, "GET", "/api/system/status?light=true", tokens["default"]["query"], 200
                )
                return json.loads(status)["emptyLogRanges"]["pageCache"]["hits"]

        def send_span(tid, instance):
            post("/v1/traces", dict(
                traceId=tid, service="shop", instance=instance, rootSpanId="b" * 16,
                spans=[dict(spanId="b" * 16, name="checkout", component="http-server",
                            kind="ENTRY", startMicros=now * 1000, durationMicros=50,
                            error=False, tags={})],
            ))

        linked = dict(timestamp=now, service="shop", instance="a", level="INFO",
                      eventId="a" * 64, traceId="e" * 32, spanId="b" * 16,
                      logger="worker", message="late checkout")
        post("/v1/application-logs", {"entries": [linked]})
        def link():
            return search(q="late checkout")[0]["link"]
        assert link() == "missing"
        hits = page_hits()
        send_span("f" * 32, "other")
        assert link() == "missing" and page_hits() == hits + 1
        send_span(linked["traceId"], "a")
        assert link() == "matched" and link() == "matched"
        send_span(linked["traceId"], "b")
        assert link() == "ambiguous" and not search("tenant-b", q="late checkout")
        # An initially empty legacy table may acquire a row during this process.
        # A previously invisible service match must invalidate the cached miss.
        legacy = dict(q="legacy timeout", service="shop", level="ERROR")
        assert not search(**legacy)
        post("/v1/application-errors", {"entries": [dict(
            eventId="c" * 64, traceId="d" * 32, spanId="b" * 16, timestamp=now,
            logger="worker", level="ERROR", message="legacy timeout"
        )]})
        assert not search(**legacy)
        send_span("d" * 32, "a")
        assert search(**legacy)[0]["link"] == "matched"
        print("PASS unrelated spans preserve hits, late and ambiguous links invalidate")

        # Exercise a rolling query in the presence of historical legacy
        # records. Use acknowledged writes and explicit millisecond edges.
        def moving(end):
            return search(fromMs=end - 60000, toMs=end, level="WARN,ERROR", q="worker ready")
        assert len(moving(now + 2000)) == 2
        hits = page_hits()
        change = dict(service="shop", instance="a", logger="worker", message="worker ready",
                      timestamp=now + 3000, level="INFO", eventId="4" * 64)
        post("/v1/application-logs", {"entries": [change]})
        assert len(moving(now + 4000)) == 2 and page_hits() == hits + 1
        future = dict(change, level="WARN", timestamp=now + 6000, eventId="5" * 64)
        post("/v1/application-logs", {"entries": [future]})
        assert len(moving(now + 5999)) == 2
        assert moving(now + 6000)[0]["eventId"] == future["eventId"]
        late = dict(change, level="ERROR", eventId="6" * 64)
        post("/v1/application-logs", {"entries": [late, future]})
        assert [e["eventId"] for e in moving(now + 7000)[:2]] == [future["eventId"], late["eventId"]]
        print("PASS rolling bounds, unrelated level, future batch, late replay")

        record = {
            "timeUnixNano": str(now * 1000000),
            "severityNumber": 9,
            "body": {"stringValue": "schedule started token=private-fixture"},
        }
        resource = {
            "attributes": [
                {"key": "service.name", "value": {"stringValue": "scheduler"}}
            ]
        }
        body = {
            "resourceLogs": [
                {
                    "resource": resource,
                    "scopeLogs": [
                        {"logRecords": [record, dict(record, timeUnixNano="0")]}
                    ],
                }
            ]
        }
        for _ in range(2):
            result = json.loads(post("/v1/logs", body))
            assert int(result["partialSuccess"]["rejectedLogRecords"]) == 1
        rows = search(service="scheduler", level="INFO")
        assert (
            len(rows) == 1 and rows[0]["message"] == "schedule started token=[REDACTED]"
        )
        assert not search("tenant-b")
        print(
            "PASS six severities, equal lines, replay, redaction, invalidation, isolation and OTLP partial success"
        )

    # Reopen the checkpointed tenant file in another private, authenticated
    # collector. The second test has its own credentials and audit log.
    previous = args.output
    args.output = previous / "restart"
    with helpers["collector"](args, seed=previous) as (
        _,
        port,
        connect,
        receiver,
        tokens,
    ):
        assert len(search(q="worker ready", toMs=now + 7000)) == 10
        assert len(search(service="scheduler")) == 1
        assert search(**legacy)[0]["link"] == "matched"
        assert not search("tenant-b")
        print("PASS restart, application log counts and isolation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    run(parser.parse_args())
