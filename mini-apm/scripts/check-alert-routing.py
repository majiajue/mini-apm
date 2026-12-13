#!/usr/bin/env python3
"""Verify suppression, isolated delivery and recovery against loopback HTTPS receivers."""
import argparse
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import runpy
import socket
import ssl
import subprocess
import sys
import threading
import time

HERE = Path(__file__).resolve().parent
otlp = runpy.run_path(str(HERE / "check-otlp.py"))


def exercise(output, port, connect, tokens):
    def call(path, body=None, *, tenant="default", role=None, status=200, method=None):
        method = method or ("POST" if body is not None else "GET")
        token = tokens[tenant][role or ("query" if method == "GET" else "admin")]
        with closing(connect()) as conn:
            data = otlp["http_call"](conn, method, "/api/alerts" + path, token, status,
                                     json.dumps(body).encode() if body else None, "application/json")
            if status == 200:
                return json.loads(data)

    def rule(name, service="infra.host", severity="warning"):
        return call("/rules", dict(name=name, service=service, instance=name, severity=severity,
                                   metric="infra_missing", threshold=1, operator="<", windowMinutes=5))["id"]

    observed = []
    outage = threading.Event()
    outage.set()

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            event = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            code = 503 if self.path == "/cache" and outage.is_set() else 204
            observed.append(dict(route=self.path, event=event, code=code, key=self.headers["Idempotency-Key"],
                                 authorization="Authorization" in self.headers))
            self.send_response(code)
            self.end_headers()

    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(output / "tls/server.pem", output / "tls/server.key")
    with ThreadingHTTPServer(("127.0.0.1", 0), Receiver) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        receivers = []
        for name, match in [
            ("cache", {"service": ["infra.redis"], "severity": ["critical"]}),
            ("ops", {"service": ["infra.host"], "metric": ["infra_missing"]}),
            ("pager", {"instance": ["urgent"], "severity": ["critical"]})
        ]:
            file = name + ".url"
            (output / file).write_text(f"https://127.0.0.1:{server.server_port}/{name}")
            receivers.append(dict(name=name, match=match, webhookFile=file))
        config = output / "routes.json"
        command = [sys.executable, HERE / "forward-alerts.py", "--once", "--since-ms", "0",
                   "--collector", f"https://127.0.0.1:{port}", "--tenant", "default",
                   "--token-file", output / "default-query.token", "--ca-file", output / "tls/ca.pem",
                   "--webhook-ca", output / "tls/ca.pem", "--routes-file", config,
                   "--state", output / "delivery.sqlite"]

        def poll(expected=0):
            result = subprocess.run(command, capture_output=True, timeout=40)
            assert result.returncode == expected, (result.returncode, result.stderr[:200])
            assert b"https://" not in result.stderr

        try:
            config.write_text(json.dumps(dict(tenant="tenant-b", receivers=receivers)))
            poll(2)
            config.write_text(json.dumps(dict(tenant="default", receivers=receivers)))
            preset = dict(service="infra.host", minutes=1, reason="password=private-value")
            call("/silences", preset, status=403, role="query")
            call("/silences", status=403, role="ingest")
            for bad in [dict(service="*"), dict(minutes=0), dict(startMs=1), dict(instance="")]:
                call("/silences", {**preset, **bad}, status=400)
            prior = rule("prior")
            assert call("/evaluate", {})["triggered"] == 1
            poll()
            assert len(observed) == 1 and observed[0]["event"]["instance"] == "prior"
            silent = call("/silences", preset)
            call("/silences", {**preset, "instance": "one"}, status=409)
            assert "private-value" not in json.dumps(call("/silences"))
            assert not call("/silences", tenant="tenant-b")["silences"]
            call("/silences/" + silent["id"], method="DELETE", tenant="tenant-b", status=404)
            special = call("/silences", {**preset, "service": "infra.redis", "instance": "hold"})
            rule("urgent", "infra.redis", "critical")
            rule("hold", "infra.redis", "critical")
            rule("ignored", "infra.redis")
            rule("long")
            short = rule("short")
            assert call("/evaluate", {})["triggered"] == 5
            for target in (short, prior):
                call("/rules/" + target, method="DELETE")
            poll(1)
            failures = [r for r in observed if r["code"] == 503]
            assert len(failures) == 4 and len({r["key"] for r in failures}) == 1
            assert next(i for i, r in enumerate(observed) if r["route"] == "/pager") < len(observed) - 1
            history = [sys.executable, HERE / "forward-alerts.py", "--state", output / "delivery.sqlite",
                       "--history", "20", "--tenant"]
            records = [json.loads(row) for row in subprocess.check_output(history + ["default"]).splitlines()]
            assert not subprocess.check_output(history + ["tenant-b"])
            assert [r["attempt"] for r in records if r["httpStatus"] == 503] == [4, 3, 2, 1]
            assert all("https://" not in str(r) and "ruleName" not in r for r in records)
            outage.clear()
            poll()
            assert observed[-1]["route"] == "/cache" and observed[-1]["key"] == failures[0]["key"]
            assert call("/silences/" + special["id"], method="DELETE")["cancelled"]
            poll()
            assert observed[-1]["event"]["instance"] == "hold"
            assert len(observed) == 8
            print("PASS retry and fan-out during outage, cancellation and isolation. Waiting for expiry.", flush=True)
            time.sleep(max(0, (silent["endMs"] + 100) / 1000 - time.time()))
            poll()
            poll()
            delivered = [(r["route"], r["event"]["instance"], r["event"]["status"])
                         for r in observed if r["code"] == 204]
            assert delivered == [("/ops", "prior", "firing"), ("/pager", "urgent", "firing"),
                                 ("/cache", "urgent", "firing"), ("/cache", "hold", "firing"),
                                 ("/ops", "long", "firing"), ("/ops", "prior", "closed")], delivered
            records = [json.loads(row) for row in subprocess.check_output(history + ["default"]).splitlines()]
            assert len(records) == len(observed)
            assert sum(r["httpStatus"] == 204 for r in records) == 6
            assert all(r["event"]["tenant"] == "default" and not r["authorization"] for r in observed)
            assert all(r["event"]["notifyAtMs"] == silent["endMs"] for r in observed[-2:])
            raw = call("?view=changes&fromMs=0")["changes"]
            assert len(raw) == 8 and len([r for r in raw if r["instance"] == "short"]) == 2
            assert not call("/silences")["silences"]
            assert len(call("/silences?history=1")["silences"]) == 2
            audit = [json.loads(line) for line in (output / "audit.jsonl").read_text().splitlines()]
            actions = {(a["method"], a["status"]) for a in audit if "/silences" in a["route"]
                       and a.get("status") and a["category"] == "management"}
            assert {("POST", 200), ("DELETE", 200), ("POST", 403), ("DELETE", 404)} <= actions
            (output / "result.json").write_text(json.dumps(dict(raw=raw, requests=observed), indent=2))
            print("PASS expiry, suppressed short incident, delayed close, replay and audit")
        finally:
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="New private test directory")
    options = parser.parse_args()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        options.otlp_port = sock.getsockname()[1]
    options.keep = False
    with otlp["collector"](options) as (_, port, api, _, tokens):
        exercise(options.output, port, api, tokens)
