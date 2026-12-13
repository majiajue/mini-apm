#!/usr/bin/env python3
"""Check real-time escalation, acknowledgement and durable recovery against local TLS endpoints."""
import argparse
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import runpy
import socket
import sqlite3
import ssl
import subprocess
import sys
import threading
import time

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest

HERE = Path(__file__).resolve().parent
otlp = runpy.run_path(str(HERE / "check-otlp.py"))


def exercise(output, port, connect, ingest, tokens):
    view = "?view=escalations&minutes=1"

    def call(path, body=None, *, method=None, status=200, tenant="default", role=None):
        method = method or ("GET" if body is None else "POST")
        token = tokens[tenant][role or ("query" if method == "GET" else "admin")]
        with closing(connect()) as conn:
            data = otlp["http_call"](conn, method, "/api/alerts" + path, token, status,
                                     None if body is None else json.dumps(body).encode(), "application/json")
        if status == 200:
            return json.loads(data)

    def restore():
        request = ExportMetricsServiceRequest()
        group = request.resource_metrics.add()
        for key, value in [("service.name", "infra.host"), ("service.instance.id", "restore")]:
            group.resource.attributes.add(key=key).value.string_value = value
        group.scope_metrics.add().metrics.add(name="system.cpu.utilization").gauge.data_points.add(
            time_unix_nano=time.time_ns(), as_double=0.5)
        with closing(ingest()) as conn:
            otlp["http_call"](conn, "POST", "/v1/metrics", tokens["default"]["ingest"], 200,
                              request.SerializeToString(), "application/x-protobuf")
        call("/evaluate", {})

    observed = []
    retried = threading.Event()
    completed = threading.Event()

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            code = 204
            if self.path == "/backup" and payload["status"] == "escalated":
                if payload["instance"] == "ack-retry":
                    assert call("/ack/" + payload["id"], {})["acknowledged"]
                    code = 503
                if payload["instance"] == "restart" and not retried.is_set():
                    code = 503
                    retried.set()
            observed.append(dict(path=self.path, code=code, event=payload, key=self.headers["Idempotency-Key"],
                                 atMs=time.time_ns() // 1_000_000, auth="Authorization" in self.headers))
            self.send_response(code)
            self.end_headers()
            if len([r for r in observed if r["path"] == "/backup"]) >= 4:
                completed.set()

    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(output / "tls/server.pem", output / "tls/server.key")
    with ThreadingHTTPServer(("127.0.0.1", 0), Receiver) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        config = output / "routes.json"
        state = output / "delivery.sqlite"
        receivers = []
        for name, minutes in [("primary", 0), ("backup", 1), ("lead", 3)]:
            endpoint = output / (name + ".url")
            endpoint.write_text(f"https://127.0.0.1:{server.server_port}/{name}")
            route = dict(name=name, webhookFile=endpoint.name, match={"severity": ["critical"]})
            if minutes:
                route["escalateAfterMinutes"] = minutes
            receivers.append(route)
        command = [sys.executable, HERE / "forward-alerts.py", "--since-ms", "0",
                   "--collector", f"https://127.0.0.1:{port}", "--tenant", "default",
                   "--token-file", output / "default-query.token", "--ca-file", output / "tls/ca.pem",
                   "--webhook-ca", output / "tls/ca.pem", "--routes-file", config, "--state", state]

        def poll(expected=0):
            result = subprocess.run(command + ["--once"], capture_output=True, timeout=30)
            assert result.returncode == expected, result.stderr[:240]
            assert b"https://" not in result.stderr

        def backup():
            return [r for r in observed if r["path"] == "/backup"]

        try:
            for bad in [True, 0, 1.5, 10081, "1", None]:
                invalid = dict(receivers[1], escalateAfterMinutes=bad)
                config.write_text(json.dumps(dict(tenant="default", receivers=[invalid])))
                poll(2)
            config.write_text(json.dumps(dict(tenant="default", receivers=receivers)))
            call(view, role="ingest", status=403)
            for bad in ["?view=escalations", "?view=escalations&minutes=0", "?view=escalations&minutes=10081",
                        view + "&ids=a,,b", view + "&ids=a&after=b", view + "&ids=" + ",".join(["a"] * 101)]:
                call(bad, status=400)
            rules = {}
            for name in ["early", "close", "ack-retry", "restart", "restore", "quiet", "unmatched"]:
                rule = dict(name=name, instance=name, service="infra.host", metric="infra_missing",
                            severity="warning" if name == "unmatched" else "critical",
                            threshold=1, operator="<", windowMinutes=5)
                rules[name] = call("/rules", rule)["id"]
            assert call("/evaluate", {})["triggered"] == len(rules)
            ids = {e["instance"]: e["id"] for e in call("")["events"]}
            poll()
            assert len(observed) == 6 and all(r["path"] == "/primary" for r in observed)
            assert not call(view)["events"]
            call("/ack/" + ids["early"], {})
            call("/rules/" + rules["close"], method="DELETE")
            silence = dict(service="infra.host", instance="quiet", minutes=5, reason="Deploy")
            quiet = call("/silences", silence)
            print("Waiting for the running forwarder to escalate at one minute", flush=True)
            with (output / "forwarder.log").open("w") as log:
                agent = subprocess.Popen(command, stdout=log, stderr=log)
                try:
                    assert completed.wait(95), "escalation timeout"
                    time.sleep(2)
                    assert agent.poll() is None
                finally:
                    agent.terminate()
                    agent.wait(timeout=20)
            calls = backup()
            assert len(calls) == 4, calls
            assert sorted((r["event"]["instance"], r["code"]) for r in calls) == [
                ("ack-retry", 503), ("restart", 204), ("restart", 503), ("restore", 204)]
            assert len({r["key"] for r in calls if r["event"]["instance"] == "restart"}) == 1
            for row in calls:
                e = row["event"]
                assert e["status"] == "escalated" and e["escalateAfterMinutes"] == 1
                assert row["atMs"] >= e["notifyAtMs"] == e["triggeredAtMs"] + 60_000
            assert not call(view, tenant="tenant-b")["events"]
            assert not call(view + "&ids=" + ids["restart"], tenant="tenant-b")["events"]
            cursor = ""
            found = []
            while True:
                page = call(view + "&limit=1&after=" + cursor)
                found.extend(e["instance"] for e in page["events"])
                cursor = page["nextCursor"]
                if not cursor:
                    break
            assert sorted(found) == ["restart", "restore", "unmatched"]
            poll()
            assert len(backup()) == 4
            call("/silences/" + quiet["id"], method="DELETE")
            poll()
            assert len(backup()) == 5 and backup()[-1]["event"]["instance"] == "quiet"
            assert backup()[-1]["event"]["notifyAtMs"] > backup()[-1]["event"]["changedAtMs"]
            call("/ack/" + ids["restart"], {})
            held = call("/silences", dict(silence, instance="restart"))
            for name in ("restart", "quiet", "ack-retry", "early"):
                call("/rules/" + rules[name], method="DELETE")
            restore()
            poll()
            assert len(backup()) == 7
            call("/silences/" + held["id"], method="DELETE")
            poll()
            poll()
            assert len(backup()) == 8
            assert sorted((r["event"]["instance"], r["event"]["status"]) for r in backup()[5:]) == [
                ("quiet", "closed"), ("restart", "closed"), ("restore", "resolved")]
            assert not any(r["auth"] or r["path"] == "/lead" for r in observed)
            assert all(r["event"]["tenant"] == "default" for r in observed)
            assert len({r["key"] for r in observed if r["code"] == 204}) == len(observed) - 2
            with closing(sqlite3.connect(state)) as db:
                assert db.execute("SELECT count(*) FROM escalated").fetchone()[0] == 0
                assert db.execute("SELECT count(*) FROM attempts").fetchone()[0] == len(observed)
            assert all(e["status"] != "escalated" for e in call("?view=changes&fromMs=0")["changes"])
            (output / "result.json").write_text(json.dumps(observed, indent=2))
            print("PASS escalation, acknowledgement during retry, restart, silence, routing and recovery")
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="New private test directory")
    options = parser.parse_args()
    options.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        options.otlp_port = sock.getsockname()[1]
    with otlp["collector"](options) as (_, port, api, ingest, tokens):
        exercise(options.output, port, api, ingest, tokens)
