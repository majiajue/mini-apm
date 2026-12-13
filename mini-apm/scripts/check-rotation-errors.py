#!/usr/bin/env python3
"""Verified HTTPS soak: simulate losing one response AFTER a successful commit."""
import argparse
import json
import os
from pathlib import Path
import runpy
import threading

test = runpy.run_path(str(Path(__file__).with_name("benchmark-rotation-soak.py")))
inspect = runpy.run_path(str(Path(__file__).with_name("inspect-rotation-soak.py")))["inspect"]


def check_receipts(directory):
    directory.mkdir()
    progress = directory / "progress.json"
    state = dict(phase="running", pid=os.getpid(), collectorPid=os.getpid())
    progress.write_text(json.dumps(state))
    assert inspect(directory)[1] == 2
    os.utime(progress, (1, 1))
    assert inspect(directory)[0]["status"] == "stale"
    progress.write_text(json.dumps(dict(state, collectorPid=0)))
    assert inspect(directory)[0]["status"] == "interrupted"
    state = dict(phase="finished", countsPassed=True, loadPassed=True, statusPassed=True,
                 completionRequested=True)
    progress.write_text(json.dumps(state))
    assert inspect(directory)[0]["status"] == "incomplete"
    receipt = directory / "result.json"
    receipt.write_text(json.dumps(state))
    assert inspect(directory)[1] == 1
    receipt.write_text(json.dumps(dict(state, real500ExitCode=0)))
    assert inspect(directory)[1] == 0
    print("PASS pending, stale, interrupted, missing and complete receipts")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--openssl", default="openssl")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, parents=True)
    check_receipts(args.output / "receipts")
    fixture = args.output/"complete.py"
    fixture.write_text('print("completion ran")\n')
    args.completion_script = fixture
    args.seconds, args.rotate_after = 16, 8
    args.rate_per_tenant, args.sample_seconds = 12, 1
    scope = test["soak"].__globals__
    normal = scope["request"]
    lock = threading.Lock()
    injected = set()

    def fault(conn, method, path, *params):
        outcome = normal(conn, method, path, *params)
        with lock:
            if path == "/v1/traces" and outcome[0] == 200 and "write" not in injected:
                injected.add("write")
                raise TimeoutError("NEVER_LOG_THIS")
            if path == "/api/traces?limit=50" and "read" not in injected:
                injected.add("read")
                raise ConnectionResetError("NEVER_LOG_THIS")
        return outcome

    scope["request"] = fault
    args.output = args.output/"fault"
    assert not test["run_with_receipt"](args)
    result = json.loads((args.output/"result.json").read_text())
    assert inspect(args.output)[0]["status"] == "failed"
    errors = (args.output/"request-errors.jsonl").read_text()
    assert "NEVER_LOG_THIS" not in errors + json.dumps(result)
    rows = [json.loads(row) for row in errors.splitlines()]
    assert len(rows) == 2 and {row["reason"] for row in rows} == {"TimeoutError", "ConnectionResetError"}
    assert all(row["code"] == 599 and row["rotationWindow"] for row in rows)
    write = next(row for row in rows if row["stream"] == "ingest")
    assert write["traceIndex"] > 0 and result["streams"][write["tenant"]+"/ingest"]["lastError"] == write
    assert not result["countsPassed"] and not result["loadPassed"] and result["statusPassed"]
    assert result["phase"] == "finished" and result["real500ExitCode"] == 0
    assert (args.output/"real-500.log").read_text().strip() == "completion ran"
    assert set(result["finalCounts"]) == {"default", "tenant-b"}
    for tenant, delta in result["countDeltas"].items():
        queue = result["queues"][tenant]
        # The exception is injected after receiving HTTP 200, so the internal
        # writer acknowledgement was still delivered to the HTTP handler.
        assert queue["committedWithoutReceiver"] == 0
        phases = queue["storageTiming"]
        for name in ("writeRows", "commit", "queryWait", "queryRun", "auditWait", "auditWrite"):
            timing = phases[name]
            assert timing["count"] > 0 and timing["maxAtMs"] > 0
            assert timing["maxUs"] >= timing["lastUs"]
        assert phases["writeRows"]["count"] >= phases["commit"]["count"]
        n = int(tenant == write["tenant"])
        assert delta == dict(traces=n, spans=n*8, requestLogs=0, applicationErrors=0)
    print("PASS lost acknowledgement, query reset, count mismatch, rotation and completion", result["countDeltas"])

    log = test["Observations"](args.output.parent)
    for rotation in (False, True):
        for i in range(100):
            log.record("default", "ingest", 599, 1, rotation, None, reason="TimeoutError", index=i)
    assert len((args.output.parent/"request-errors.jsonl").read_text().splitlines()) == 16
    stream = log.result()[0]["default/ingest"]
    assert stream["responses"][599] == 200 and stream["lastError"]["traceIndex"] == 99
    print("PASS bounded records and exact counters")


if __name__ == "__main__":
    main()
