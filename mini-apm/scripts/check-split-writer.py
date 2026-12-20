#!/usr/bin/env python3
"""Check fixed-rate scheduling, fresh reads and writer loss against an isolated HTTPS collector."""
import argparse
from contextlib import closing
import importlib
import json
import os
from pathlib import Path
import runpy
import socket
import time

bench = importlib.import_module("benchmark-log-search")
helpers = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))


def run(args):
    for key in list(os.environ):
        if key.startswith("MINI_"):
            del os.environ[key]
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    args.keep = False
    ca = args.output.resolve() / "tls/ca.pem"
    with helpers["collector"](args) as (collector, port, connect, _, tokens):
        token = tokens["default"]["ingest"]
        start_ms = int(time.time() * 1000)
        with bench.fixed_writer(port, ca, token, start_ms, 2, 10) as (pipe, proc, latest):
            assert len({collector.pid, os.getpid(), proc.pid}) == 3
            assert latest.value == 0
            start = bench.writer_clock()
            pipe.send(start)
            deadline = time.monotonic() + 5
            while not latest.value and time.monotonic() < deadline:
                time.sleep(.01)
            floor = latest.value
            assert floor >= start_ms
            query = dict(kind="application", fromMs=start_ms, toMs=start_ms + 2000,
                         service="orders", level="INFO", limit=1)
            with closing(connect()) as client:
                data = helpers["http_call"](client, "POST", "/api/logs/search", tokens["default"]["query"],
                                            200, json.dumps(query).encode(), "application/json")
            assert json.loads(data)["logs"][0]["timestamp"] >= floor
            stages, origin, _ = bench.receive_writes(pipe, proc, 10)
            assert origin == start and latest.value == start_ms + 1900 and proc.exitcode == 0
            for stream in ("logs", "spans"):
                timed = stages[stream]
                assert sorted(row[1] for row in timed) == list(range(0, 2000, 100))
                for elapsed, offset, due, awake, sending, receipt in timed:
                    assert due == start + offset / 1000 and due <= awake <= sending <= receipt
                    assert elapsed == (receipt - due) * 1000
        with closing(connect()) as client:
            data = helpers["http_call"](client, "GET", "/api/system/status", tokens["default"]["query"], 200)
        state = json.loads(data)
        counts = state["counts"]
        assert (counts["applicationLogs"], counts["traces"], counts["spans"]) == (640, 80, 640)
        assert not any(state[k] for k in ("queueDepth", "failedWrites", "rolledBackBatches", "rejectedWrites"))
        print("PASS distinct processes, visibility, complete schedules, 640 logs and 80 eight-span traces")

        # An interrupted worker must never produce a partial successful report.
        with bench.fixed_writer(port, ca, token, start_ms, 5, 10) as (pipe, proc, _):
            pipe.send(bench.writer_clock())
            proc.kill()
            proc.join(5)
            try:
                bench.receive_writes(pipe, proc, 5)
            except RuntimeError as error:
                assert "without complete results" in str(error)
            else:
                raise AssertionError("lost writer was accepted")
        assert proc.exitcode != 0 and not proc.is_alive()
        print("PASS interrupted writer fails closed and is reaped")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    if not __debug__:
        parser.error("assertions must be enabled")
    run(parser.parse_args())
