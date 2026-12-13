#!/usr/bin/env python3
"""Exercise duty changes, overrides and sticky incident ownership on loopback HTTPS only."""
import argparse
from contextlib import closing
from datetime import datetime, timedelta, timezone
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
from _on_call import Schedule, instant

HERE = Path(__file__).resolve().parent
otlp = runpy.run_path(str(HERE / "check-otlp.py"))


def exercise(output, port, connect, ingest, tokens):
    def call(path, body=None, method=None):
        method = method or ("POST" if body is not None else "GET")
        role = "query" if method == "GET" else "admin"
        with closing(connect()) as conn:
            data = otlp["http_call"](conn, method, "/api/alerts" + path, tokens["default"][role], 200,
                                     json.dumps(body).encode() if body is not None else None, "application/json")
            return json.loads(data)

    def rule(name):
        return call("/rules", dict(name=name, service="infra.host", instance=name,
                                   metric="infra_missing", threshold=1, operator="<", windowMinutes=5))["id"]

    def restore(name):
        request = ExportMetricsServiceRequest()
        group = request.resource_metrics.add()
        for key, value in [("service.name", "infra.host"), ("service.instance.id", name)]:
            group.resource.attributes.add(key=key).value.string_value = value
        group.scope_metrics.add().metrics.add(name="system.cpu.utilization").gauge.data_points.add(
            time_unix_nano=time.time_ns(), as_double=0.5)
        with closing(ingest()) as conn:
            otlp["http_call"](conn, "POST", "/v1/metrics", tokens["default"]["ingest"], 200,
                              request.SerializeToString(), "application/x-protobuf")
        call("/evaluate", {})

    observed = []
    outage = threading.Event()
    outage.set()

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            event = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            status = 400 if event["instance"] == "outage" and outage.is_set() else 204
            observed.append(dict(path=self.path, event=event, code=status, key=self.headers["Idempotency-Key"],
                                 auth="Authorization" in self.headers))
            self.send_response(status)
            self.end_headers()

    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(output / "tls/server.pem", output / "tls/server.key")
    with ThreadingHTTPServer(("127.0.0.1", 0), Receiver) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        path, state = output / "routes.json", output / "delivery.sqlite"
        routes = []
        for name in ("ops", "backup"):
            members = []
            for person in ("a", "b"):
                file = output / f"{name}-{person}.url"
                file.write_text(f"https://127.0.0.1:{server.server_port}/{name}/{person}")
                members.append(dict(name=person, webhookFile=file.name))
            rotation = dict(timeZone="Asia/Shanghai", members=members,
                            shifts=[dict(days=[1], at="09:00", member="a")])
            route = dict(name=name, rotation=rotation, match={"service": ["infra.host"]})
            if name == "backup":
                route["escalateAfterMinutes"] = 1
            routes.append(route)
        base = [sys.executable, HERE / "forward-alerts.py", "--tenant", "default"]
        preview = base + ["--routes-file", path, "--preview-at"]
        command = base + ["--once", "--since-ms", "0", "--collector", f"https://127.0.0.1:{port}",
                          "--token-file", output / "default-query.token", "--ca-file", output / "tls/ca.pem",
                          "--webhook-ca", output / "tls/ca.pem", "--routes-file", path, "--state", state]

        def config(entries):
            path.write_text(json.dumps(dict(tenant="default", receivers=entries)))

        def run(args, expected=0):
            result = subprocess.run(args, capture_output=True, timeout=30)
            assert result.returncode == expected, (result.returncode, result.stderr[:160])
            assert b"https://" not in result.stdout + result.stderr and b"Traceback" not in result.stderr
            return result.stdout

        def success():
            return sorted((row["path"], row["event"]["instance"], row["event"]["status"])
                          for row in observed if row["code"] == 204)

        try:
            roster = routes[0]["rotation"]
            week = [dict(days=[1, 2, 3, 4, 5], at="09:00", member="a"),
                    dict(days=[1, 2, 3, 4, 5], at="18:00", member="b")]
            replacement = dict(start="2026-12-14T11:00:00+08:00", end="2026-12-14T12:00:00+08:00", member="b")
            config([dict(routes[0], rotation=dict(roster, shifts=week, overrides=[replacement]))])
            for stamp, owner in [("00:59:59.999", "b"), ("01:00", "a"), ("03:00", "b"),
                                 ("04:00", "a"), ("10:00", "b")]:
                data = json.loads(run(preview + [f"2026-12-14T{stamp}Z"]))
                assert data["rotations"][0]["member"] == owner
            run(preview + ["2026-12-14T09:00"], 2)
            ny = Schedule(dict(timeZone="America/New_York", shifts=week), {"a", "b"})
            assert ny.at(instant("2026-07-06T13:00Z")) == "a"
            assert ny.at(instant("2026-12-14T13:00Z")) == "b"
            for bad in [dict(timeZone="No/Such"), dict(shifts=week * 2), dict(shifts=[]),
                        dict(shifts=[dict(week[0], days=[True])]), dict(shifts=[dict(week[0], at="25:00")]),
                        dict(shifts=[dict(week[0], member="x")]), dict(overrides=[replacement] * 2),
                        dict(members=roster["members"] * 2), dict(overrides=[dict(replacement, end=replacement["start"])])]:
                config([dict(routes[0], rotation=dict(roster, **bad))])
                run(command, 2)
            config([dict(routes[0], webhookFile="ops-a.url")])
            run(command, 2)
            assert not state.exists() and not observed

            config(routes)
            early = rule("before")
            call("/evaluate", {})
            run(command)
            assert success() == [("/ops/a", "before", "firing")]
            quiet = call("/silences", dict(service="infra.host", instance="hold", minutes=3, reason="Deploy"))
            rule("hold")
            failed = rule("outage")
            call("/evaluate", {})
            run(command, 1)
            assert observed[-1]["code"] == 400
            start = datetime.now(timezone.utc)
            for item in routes:
                item["rotation"]["overrides"] = [dict(start=start.isoformat(timespec="milliseconds"),
                    end=(start + timedelta(minutes=5)).isoformat(timespec="milliseconds"), member="b")]
            config(routes)
            assert all(r["member"] == "b" for r in json.loads(run(preview + ["now"]))["rotations"])
            call("/silences/" + quiet["id"], method="DELETE")
            later = rule("after")
            call("/evaluate", {})
            call("/rules/" + early, method="DELETE")
            run(command, 1)
            assert ("/ops/b", "after", "firing") in success() and ("/ops/b", "hold", "firing") in success()
            outage.clear()
            run(command)
            run(command)
            assert len(success()) == 5 and ("/ops/a", "before", "closed") in success()
            retry = [r for r in observed if r["event"]["instance"] == "outage"]
            assert [r["code"] for r in retry] == [400, 400, 204]
            assert {r["path"] for r in retry} == {"/ops/a"} and len({r["key"] for r in retry}) == 1
            held = next(r["event"] for r in observed if r["event"]["instance"] == "hold")
            assert held["changedAtMs"] < instant(routes[0]["rotation"]["overrides"][0]["start"]) <= held["notifyAtMs"]
            call("/rules/" + failed, method="DELETE")
            call("/rules/" + later, method="DELETE")
            run(command)
            print("PASS schedule, handoff, silence and isolated retries. Waiting for escalation.", flush=True)
            time.sleep(max(0, (held["notifyAtMs"] + 60100) / 1000 - time.time()))
            run(command)
            run(command)
            assert ("/backup/b", "hold", "escalated") in success() and len(success()) == 8
            restore("hold")
            for item in routes:
                item["rotation"].pop("overrides")
            # Removing an owner must block its recovery rather than send it to the new shift.
            config([dict(r, rotation=dict(r["rotation"], members=r["rotation"]["members"][:1])) for r in routes])
            run(command, 1)
            assert len(success()) == 8
            config(routes)
            run(command)
            run(command)
            assert len(success()) == 10
            assert all((f"/{team}/b", "hold", "resolved") in success() for team in ("ops", "backup"))
            assert all(not r["auth"] and r["event"]["tenant"] == "default" for r in observed)
            assert all(r["path"] == "/{rotation}/{member}".format(**r["event"]["onCall"]) for r in observed)
            history = [sys.executable, HERE / "forward-alerts.py", "--history", "100", "--state", state, "--tenant"]
            rows = [json.loads(line) for line in run(history + ["default"]).splitlines()]
            assert not run(history + ["tenant-b"])
            assert sorted(r["receiver"] for r in rows) == sorted(r["path"][1:] for r in observed)
            with closing(sqlite3.connect(state)) as db:
                assert db.execute("SELECT count(*) FROM assigned").fetchone()[0] == 0
                assert db.execute("SELECT count(*) FROM escalated").fetchone()[0] == 0
            assert b"https://" not in state.read_bytes()
            (output / "result.json").write_text(json.dumps(dict(observed=observed, history=rows), indent=2))
            print("PASS escalation, original owner recovery, restart, history and cleanup")
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    with otlp["collector"](args) as (_, port, api, ingest, tokens):
        exercise(args.output, port, api, ingest, tokens)
