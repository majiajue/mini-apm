#!/usr/bin/env python3
"""Verify host I/O with a private collector, temporary writes and a loopback TCP burst."""
import argparse
from contextlib import closing
import json
import math
import os
from pathlib import Path
import runpy
import socket
import tempfile
import time
from urllib.parse import urlencode

fixture = runpy.run_path(str(Path(__file__).with_name("check-missing-metrics.py")))
otlp, target = fixture["otlp"], fixture["TARGET"]
wait_for = fixture["wait_for"]
THRESHOLD_MIB = 24


def burst():
    block = os.urandom(1024 * 1024)
    with tempfile.TemporaryFile() as disk, socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        with socket.create_connection(listener.getsockname(), timeout=5) as sender, listener.accept()[0] as reader:
            reader.settimeout(5)
            packet = block[:8192]
            for _ in range(32):
                disk.write(block)
                for _ in range(512):
                    sender.sendall(packet)
                    assert reader.recv(len(packet), socket.MSG_WAITALL) == packet
            disk.flush()
            os.fsync(disk.fileno())


def verify(raw, detail, kind, direction):
    counters = {}
    for snapshot in raw:
        for metric in snapshot["metrics"]:
            labels = metric["labels"]
            if labels.get("device") != detail["device"] or labels.get("direction") != direction:
                continue
            prefix = "system." + kind + "."
            if metric["name"].startswith(prefix):
                point = counters.setdefault(snapshot["timestamp"], {})
                point[metric["name"][len(prefix):]] = metric["value"]
                point["ts"] = int(metric["otlp"]["timeUnixNano"])
    previous = None
    rates = []
    for point in detail["points"]:
        current = counters[point["timestamp"]]
        row = next(value for value in point["values"] if value["direction"] == direction)
        if previous:
            seconds = (current["ts"] - previous["ts"]) / 1e9
            diff = {k: v - previous[k] for k, v in current.items() if k in previous}
            assert math.isclose(row["bytesPerSec"], diff["io"] / seconds, rel_tol=1e-8)
            rates.append(row["bytesPerSec"])
            if kind == "disk":
                assert math.isclose(row["iops"], diff["operations"] / seconds, rel_tol=1e-8)
                if diff["operations"]:
                    assert math.isclose(row["latencyMs"], 1000 * diff["operation_time"] / diff["operations"],
                                        rel_tol=1e-8, abs_tol=1e-9)
                else:
                    assert row["latencyMs"] is None
            else:
                for name, field in [("errors", "errorsPerSec"), ("dropped", "dropsPerSec")]:
                    if name in diff:
                        assert math.isclose(row[field], diff[name] / seconds, rel_tol=1e-8)
        previous = current
    return max(rates)


def exercise(args, api, tokens):
    def call(path, body=None, tenant="default", status=200, role=None):
        with closing(api()) as conn:
            credential = tokens[tenant][role or ("admin" if body is not None else "query")]
            data = otlp["http_call"](conn, "POST" if body is not None else "GET", "/api/" + path,
                                     credential, status, json.dumps(body).encode() if body is not None else None,
                                     "application/json")
            if status == 200:
                return json.loads(data)

    base = f"metrics?view=hostIO&instance={target}&kind="
    call(base + "other", status=400)
    call(base + "disk", status=403, role="ingest")
    call(base + "disk&q=test&device=sda", status=400)
    with fixture["host"](args, tokens["default"]["ingest"]):
        devices = wait_for(lambda: call(base + "network&limit=100")["devices"], 30)
        loop = next(row["device"] for row in devices if row["device"] in ("lo", "lo0"))
        network = base + "network&" + urlencode({"device": loop})
        wait_for(lambda: len(call(network)["points"]) >= 2, 20)
        burst()
        wait_for(lambda: any((v["bytesPerSec"] or 0) > THRESHOLD_MIB * 1024**2 for p in call(network)["points"]
                             for v in p["values"] if v["direction"] == "receive"), 20)
        rule = dict(name="Loopback burst", service="infra.host", instance=target, device=loop,
                    metric="host_net_receive_mib_s", operator=">", threshold=THRESHOLD_MIB, windowMinutes=1)
        call("alerts/rules", rule, status=403, role="query")
        for invalid in [dict(device=""), dict(service="*"), dict(operator="<"), dict(instance="")]:
            call("alerts/rules", {**rule, **invalid}, status=400)
        rule["id"] = call("alerts/rules", rule)["id"]
        call("alerts/evaluate", {})
        events = call("alerts?status=firing")["events"]
        assert len(events) == 1 and events[0]["device"] == loop
        assert call("alerts/ack/" + events[0]["id"], {})["acknowledged"]
        assert call("alerts/evaluate", {})["triggered"] == 0
        assert not call(base + "network", tenant="tenant-b")["devices"]
        assert not call("alerts", tenant="tenant-b")["events"]
        time.sleep(4)
        cutoff = int(time.time() * 1000)
        raw_url = f"metrics?service=infra.host&instance={target}&limit=20000&toMs={cutoff}"
        raw = call(raw_url)["snapshots"]
        overview = call(raw_url + "&view=hostOverview")["snapshots"]
        assert overview and all(m["name"] in {"system.cpu.utilization", "system.memory.usage",
                                             "system.filesystem.usage"} for s in overview for m in s["metrics"])
        net = call(network + f"&toMs={cutoff}")
        receive = verify(raw, net, "network", "receive")
        transmit = verify(raw, net, "network", "transmit")
        disks = [call(base + "disk&" + urlencode({"device": row["device"], "toMs": cutoff}))
                 for row in call(base + "disk&limit=100")["devices"]]
        writes = {disk["device"]: verify(raw, disk, "disk", "write") for disk in disks}
        reads = {disk["device"]: verify(raw, disk, "disk", "read") for disk in disks}
        assert max(writes.values()) > 0 and min(receive, transmit) > THRESHOLD_MIB * 1024**2
        observed = [v["bytesPerSec"] for p in net["points"] if p["timestamp"] <= events[0]["triggeredAtMs"]
                    for v in p["values"] if v["direction"] == "receive" and v["bytesPerSec"] is not None]
        assert math.isclose(events[0]["actualValue"], max(observed) / 1024**2, rel_tol=1e-6)
        print("PASS raw OTLP rate comparison. Waiting for the peak to leave the 1-minute window", flush=True)
        resolved = wait_for(lambda: call("alerts?status=resolved")["events"], 105)
        assert len(resolved) == 1 and resolved[0]["id"] == events[0]["id"]
        changes = call("alerts?view=changes&delivery=1")["changes"]
        assert [e["status"] for e in changes] == ["firing", "resolved"] and all(e["device"] == loop for e in changes)
        result = dict(receive=receive, transmit=transmit, writes=writes, reads=reads, network=net,
                      disks=disks, events=resolved)
        (args.output / "result.json").write_text(json.dumps(result, indent=2))
        print("PASS device alert, acknowledgement, recovery and isolation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--contrib", required=True)
    parser.add_argument("--output", type=Path, required=True)
    options = parser.parse_args()
    options.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        options.otlp_port = sock.getsockname()[1]
    with otlp["collector"](options) as (_, _, api, _, tokens):
        exercise(options, api, tokens)
