#!/usr/bin/env python3
"""Run isolated HTTPS capacity and recovery checks without filling a disk."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import runpy
import socket
import time

helpers = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))
READY = "/api/system/ready"
STATUS = "/api/system/status?light=true"


def wait_for(condition):
    deadline = time.monotonic() + 16
    while not condition():
        if time.monotonic() > deadline:
            raise RuntimeError("timed out waiting for disk sample or archive")
        time.sleep(0.2)


def exercise(args, root, scenario, seed=None):
    args.output = root / scenario
    cold = root / (scenario + "-cold")
    cold.mkdir(mode=0o700)
    os.environ.update(
        MINI_LOG_HOT_HOURS="1",
        MINI_LOG_TIER_INTERVAL_SECONDS="4",
        MINI_LOG_ARCHIVE_ROOT=str(cold),
        MINI_DATA_MIN_FREE_MIB="1073741824" if scenario == "data" else "1",
        MINI_ARCHIVE_MIN_FREE_MIB="1073741824" if scenario == "cold" else "1",
    )
    row = dict(eventId="f"*64, service="orders", instance="north", logger="jobs",
               level="INFO", message="库存核验", timestamp=args.timestamp)
    payload = json.dumps(dict(entries=[row])).encode()
    with helpers["collector"](args, seed=seed) as (_, _, connect, otlp, tokens):
        def get(path=STATUS, tenant="default", role="query", status=200):
            with closing(connect()) as client:
                body = helpers["http_call"](client, "GET", path, tokens[tenant].get(role), status)
                return json.loads(body) if status in (200, 503) else None

        def reject(client_factory, path, body, mime):
            with closing(client_factory()) as client:
                client.request("POST", path, body, {"Content-Type": mime,
                               "Authorization": "Bearer " + tokens["default"]["ingest"]})
                with client.getresponse() as response:
                    assert response.status == 503 and response.getheader("Retry-After") == "1"
                    assert response.read() and response.getheader("Content-Type").startswith(
                        mime if client_factory is otlp else "text/plain")

        def send():
            with closing(connect()) as client:
                helpers["http_call"](client, "POST", "/v1/application-logs",
                                     tokens["default"]["ingest"], 200, payload, "application/json")

        get(READY, role="unknown", status=401)
        get(READY, role="ingest", status=403)
        assert get(READY, status=503 if scenario == "data" else 200) == {"ready":scenario != "data"}
        assert get()["diskGuard"]["writerRunning"]
        if scenario == "data":
            assert get()["diskGuard"]["data"]["reason"] == "low"
            reject(connect, "/v1/application-logs", payload, "application/json")
            for signal in ("logs", "metrics", "traces"):
                for mime, body in (("application/json", b"{}"), ("application/x-protobuf", b"")):
                    reject(otlp, "/v1/" + signal, body, mime)
            state = get()
            assert state["diskGuard"]["rejectedRequests"] == state["ingest"]["storageUnavailable"] == 7
            assert not any(state[k] for k in ("queueDepthPeak", "totalWrites", "failedWrites"))
            assert not get("/api/system/status")["counts"]["applicationLogs"]
            assert not get(tenant="tenant-b")["diskGuard"]["rejectedRequests"]
        elif scenario == "cold":
            assert get()["diskGuard"]["archive"]["reason"] == "low"
            send()
            send()
            wait_for(lambda: get()["diskGuard"]["deferredTierTicks"] > 0)
            assert not get()["logTiering"]["movedRows"]
            assert get("/api/system/status")["counts"]["applicationLogs"] == 1
            assert not get("/api/system/status", tenant="tenant-b")["counts"]["applicationLogs"]
        else:
            # Keep the original directory intact. A replacement on the same
            # filesystem must not silently receive the tenant's archives.
            live = cold / "default"
            offline = cold / "offline"
            live.rename(offline)
            live.mkdir()
            try:
                wait_for(lambda: get()["diskGuard"]["archive"]["reason"] == "unavailable")
                assert get(tenant="tenant-b")["diskGuard"]["archive"]["reason"] is None
                assert get(READY)["ready"]
                send()
                wait_for(lambda: get()["diskGuard"]["deferredTierTicks"] > 0)
                assert not list(live.iterdir()) and not get()["logTiering"]["movedRows"]
            finally:
                live.rename(cold / "replacement")
                offline.rename(live)
            wait_for(lambda: get()["logTiering"]["movedRows"] == 1)
            assert not get()["logTiering"]["failures"]
            assert get()["diskGuard"]["archive"]["reason"] is None
            with closing(connect()) as client:
                result = helpers["http_call"](client, "POST", "/api/logs/search",
                    tokens["default"]["query"], 200, json.dumps(dict(kind="application",
                    fromMs=args.timestamp - 1, toMs=args.timestamp + 1, q="库存")).encode(), "application/json")
                logs = json.loads(result)["logs"]
                assert len(logs) == 1 and logs[0]["archived"] and logs[0]["eventId"] == row["eventId"]
    with (args.output / "audit.jsonl").open() as audit:
        codes = {event["status"] for event in map(json.loads, audit) if event["route"] == READY}
        assert {401, 403, 503 if scenario == "data" else 200} <= codes
    print("PASS", scenario, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("assertions must be enabled")
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    for key in list(os.environ):
        if key.startswith("MINI_"):
            del os.environ[key]
    args.keep = False
    args.timestamp = int(time.time() * 1000) - 4 * 3600000
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    exercise(args, root, "data")
    exercise(args, root, "cold", root / "data")
    exercise(args, root, "recovery", root / "cold")
