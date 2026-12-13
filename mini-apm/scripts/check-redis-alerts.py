#!/usr/bin/env python3
"""Exercise Redis alert pagination and webhook retries on an isolated TLS collector."""
import argparse
from contextlib import closing
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import runpy
import socket
import ssl
import subprocess
import sys
import threading
import time

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.proto.metrics.v1.metrics_pb2 import AGGREGATION_TEMPORALITY_CUMULATIVE

HERE = Path(__file__).resolve().parent
otlp = runpy.run_path(str(HERE / "check-otlp.py"))
TARGETS = 53


def samples():
    request = ExportMetricsServiceRequest()
    now = time.time_ns()
    for number in range(TARGETS):
        group = request.resource_metrics.add()
        for key, value in [("service.name", "infra.redis"), ("service.instance.id", f"cache-{number:02}")]:
            group.resource.attributes.add(key=key).value.string_value = value
        metrics = group.scope_metrics.add().metrics
        for name, delta in [("keyspace.hits", 25), ("keyspace.misses", 75), ("keys.evicted", 1)]:
            counter = metrics.add(name="redis." + name).sum
            counter.is_monotonic = True
            counter.aggregation_temporality = AGGREGATION_TEMPORALITY_CUMULATIVE
            for timestamp, value in [(now - 5_000_000_000, 10), (now, 10 + delta)]:
                counter.data_points.add(start_time_unix_nano=now - 10_000_000_000,
                                        time_unix_nano=timestamp, as_int=value)
    return request.SerializeToString()


def notifications(output, port, events):
    receipts = []

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            assert "Authorization" not in self.headers
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            receipts.append((self.headers["Idempotency-Key"], payload))
            self.send_response(503 if len(receipts) == 1 else 204)
            self.end_headers()

    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(output / "tls/server.pem", output / "tls/server.key")
    ca = output / "tls/ca.pem"
    endpoint = output / "webhook.url"
    with HTTPServer(("127.0.0.1", 0), Receiver) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        endpoint.write_text(f"https://127.0.0.1:{server.server_port}/events")
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            command = [sys.executable, HERE / "forward-alerts.py", "--once", "--since-ms", "0",
                       "--collector", f"https://127.0.0.1:{port}", "--tenant", "default",
                       "--token-file", output / "default-query.token", "--ca-file", ca,
                       "--webhook-file", endpoint, "--webhook-ca", ca, "--state", output / "receipts.sqlite"]
            for expected in (len(events), 0):
                assert subprocess.check_output(command, timeout=60).decode().strip() == f"delivered={expected}"
        finally:
            server.shutdown()
            worker.join()
    assert len(receipts) == len(events) + 1 and receipts[0] == receipts[1]
    assert len(set(key for key, _ in receipts)) == len(events)
    assert {event["id"] for _, event in receipts} == {event["id"] for event in events}
    assert all(event["tenant"] == "default" and event["status"] == "firing" for _, event in receipts)


def exercise(args, port, api, receiver, credentials):
    def call(path, body=None, tenant="default"):
        with closing(api()) as connection:
            role = "admin" if body is not None else "query"
            return json.loads(otlp["http_call"](connection, "POST" if body is not None else "GET",
                              "/api/alerts" + path, credentials[tenant][role], 200,
                              json.dumps(body).encode() if body is not None else None, "application/json"))

    body = samples()
    with closing(receiver()) as connection:
        for _ in range(2):
            otlp["http_call"](connection, "POST", "/v1/metrics", credentials["default"]["ingest"],
                              200, body, "application/x-protobuf")
    for metric, operator, threshold in [("redis_hit_rate", "<", 85), ("redis_evictions", ">", 0)]:
        call("/rules", dict(service="infra.redis", name=metric, metric=metric,
                            operator=operator, threshold=threshold, windowMinutes=5))
    call("/evaluate", {})
    assert call("/evaluate", {})["triggered"] == 0
    events = []
    query = "?limit=25"
    while True:
        page = call(query)
        events.extend(page["events"])
        if not page["nextCursor"]:
            break
        query = "?limit=25&before=" + page["nextCursor"]
    assert len(events) == 2 * TARGETS
    assert {(e["instance"], e["metric"], e["actualValue"]) for e in events} == {
        (f"cache-{i:02}", metric, value) for i in range(TARGETS)
        for metric, value in [("redis_hit_rate", 25), ("redis_evictions", 1)]}
    assert not call("?view=changes&fromMs=0", tenant="tenant-b")["changes"]
    notifications(args.output, port, events)
    print(f"PASS {len(events)} alerts, replay, pagination, isolation and webhook retry")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="New private test directory")
    options = parser.parse_args()
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        options.otlp_port = reserved.getsockname()[1]
    options.keep = False
    with otlp["collector"](options) as (_, port, api, receiver, credentials):
        exercise(options, port, api, receiver, credentials)
