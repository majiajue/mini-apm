#!/usr/bin/env python3
"""Exercise a managed tenant's checkpoint and replay its WAL after an isolated crash."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import runpy
import socket
import time

helpers = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))


def run(args):
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    archive = root / "auto"
    archive.mkdir(mode=0o700)
    for name in list(os.environ):
        if name.startswith("MINI_"):
            del os.environ[name]
    os.environ.update(MINI_LOG_ARCHIVE_ROOT=str(archive), MINI_LOG_HOT_HOURS="24",
                      MINI_LOG_TIER_INTERVAL_SECONDS="3600")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    args.keep = False
    now = time.time_ns() // 1000000

    def status(tenant="default"):
        with closing(connect()) as client:
            return json.loads(helpers["http_call"](
                client, "GET", "/api/system/status", tokens[tenant]["query"], 200))

    def write(offset):
        batch = [dict(eventId=f"{i+1:064x}", level="INFO", service="checkout",
                      logger="checkpoint", instance="one", timestamp=now-i,
                      message=f"row {i} " + "x"*6000) for i in range(offset, offset+96)]
        with closing(connect()) as client:
            helpers["http_call"](client, "POST", "/v1/application-logs",
                                 tokens["default"]["ingest"], 200,
                                 json.dumps({"entries": batch}).encode(), "application/json",
                                 gzip_body=True)

    def wait_for(condition):
        deadline = time.monotonic()+15
        while time.monotonic() < deadline:
            if condition(status()):
                return
            time.sleep(.12)
        raise AssertionError("expected checkpoint state was not reached")

    first = args.output = root / "first"
    with helpers["collector"](args) as (proc, _, connect, _, tokens):
        write(0)
        wait_for(lambda s: s["logTiering"]["lastWalBytes"] > 0)
        count = 96
        previous = status()["walSizeBytes"]
        # Observe a rollover, not an absolute size: stored messages can
        # be shorter than the submitted payload after ingest processing.
        for _ in range(64):
            write(count)
            count += 96
            current = status()["walSizeBytes"]
            if current < previous:
                break
            previous = current
        wait_for(lambda s: s["logTiering"]["checkpointWarmed"])
        for _ in range(192):
            write(count)
            count += 96
            s = status()
            if s["walSizeBytes"] >= 20*1024**2 or s["storageTiming"]["checkpoint"]["count"]:
                break
        wait_for(lambda s: s["storageTiming"]["checkpoint"]["count"]
                 > s["logTiering"]["checkpointFailures"])
        assert not status("tenant-b")["storageTiming"]["checkpoint"]["count"]
        # The final acknowledged batch must be recovered from the WAL.
        write(count)
        assert status()["walSizeBytes"] > 0
        proc.kill()
        proc.wait(timeout=10)
    args.output = root / "recovered"
    with helpers["collector"](args, seed=first) as (_, _, connect, _, tokens):
        assert status()["counts"]["applicationLogs"] == count+96
        write(count)
        assert status()["counts"]["applicationLogs"] == count+96
        assert status("tenant-b")["counts"]["applicationLogs"] == 0
    print("PASS checkpoint, crash, WAL replay, retry and tenant isolation", count+96)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    run(parser.parse_args())
