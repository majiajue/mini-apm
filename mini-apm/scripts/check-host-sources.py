#!/usr/bin/env python3
"""Interrupt each of two real OTLP sources sharing one test host identity."""
import argparse
from contextlib import closing, contextmanager
import json
from pathlib import Path
import runpy
import shutil
import socket
import subprocess
import time
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
checks = runpy.run_path(str(HERE / "check-missing-metrics.py"))
otlp, host, wait_for, target = (checks[k] for k in ["otlp", "host", "wait_for", "TARGET"])
HOST, PROCESS, ALL = "infra_host_missing", "infra_process_missing", "infra_missing"


@contextmanager
def sampler(args):
    # The sampler observes its own PID 1. No test query or admin token enters the container.
    root = args.output.resolve() / "client"
    root.mkdir(mode=0o700, exist_ok=True)
    for name in ["_log_shipping.py", "collect-linux-processes.py"]:
        shutil.copyfile(HERE / name, root / name)
    shutil.copyfile(args.output / "tls/ca.pem", root / "ca.pem")
    shutil.copyfile(args.output / "default-ingest.token", root / "ingest.token")
    cid = subprocess.check_output(["docker", "run", "--pull=never", "-d", "--rm", "--network", "bridge",
        "--add-host", "host.docker.internal:host-gateway", "-v", f"{root}:/check:ro",
        args.python_image, "python", "/check/collect-linux-processes.py", "--pid", "1",
        "--interval", "2", "--instance", target, "--endpoint", f"https://host.docker.internal:{args.otlp_port}",
        "--token-file", "/check/ingest.token", "--ca-file", "/check/ca.pem"], text=True).strip()
    try:
        yield
    finally:
        with (args.output / "sampler.log").open("ab") as log:
            subprocess.run(["docker", "logs", cid], stdout=log, stderr=log)
        subprocess.run(["docker", "stop", "-t", "1", cid], capture_output=True, check=True)


def exercise(args, api, tokens):
    def call(path, body=None, tenant="default", role=None, status=200):
        with closing(api()) as conn:
            credential = tokens[tenant][role or ("admin" if body is not None else "query")]
            raw = otlp["http_call"](conn, "POST" if body is not None else "GET", "/api/" + path, credential,
                                    status, json.dumps(body).encode() if body is not None else None, "application/json")
            if status == 200:
                return json.loads(raw)

    view = f"metrics?view=hostSources&instance={target}"

    def latest(source):
        points = [b["lastMs"] for b in call(view)["buckets"] if b["source"] == source]
        return max(points, default=0)

    def watch(metric):
        query = dict(ruleLimit=1, watchService="infra.host", watchInstance=target)
        if metric != ALL:
            query["watchMetric"] = metric
        return call("alerts?" + urlencode(query))["watchRule"]

    def interruption(source, metric, other):
        last = latest(source)
        print(f"Stopped {source}, waiting for the one-minute rule", flush=True)
        events = wait_for(lambda: call("alerts?status=firing")["events"], 105)
        assert len(events) == 1 and events[0]["metric"] == metric, events
        event = events[0]
        assert event["triggeredAtMs"] - last > 60_000
        query = urlencode(dict(fromMs=event["triggeredAtMs"] - 60_000, toMs=event["triggeredAtMs"]))
        evidence = call(view + "&" + query)
        assert {b["source"] for b in evidence["buckets"]} == {other}, evidence
        assert latest(other) > last and not call("alerts/evaluate", {})["triggered"]
        assert call("alerts/ack/" + event["id"], {})["acknowledged"]
        assert not call("alerts/evaluate", {})["triggered"]
        assert call("alerts?status=acknowledged")["events"][0]["id"] == event["id"]
        print(f"{source} fired alone after {event['triggeredAtMs'] - last} ms", flush=True)
        return dict(event=event, gapMs=event["triggeredAtMs"] - last, evidence=evidence)

    def recover(source, check):
        wait_for(lambda: latest(source) > check["event"]["triggeredAtMs"], 35)
        wait_for(lambda: any(e["id"] == check["event"]["id"] for e in call("alerts?status=resolved")["events"]), 42)

    base = dict(name="source", service="infra.host", instance=target, metric=HOST, threshold=1, operator="<", windowMinutes=1)
    call("alerts/rules", base, role="query", status=403)
    for invalid in [dict(service="infra.redis"), dict(instance=""), dict(threshold=2), dict(operator=">"), dict(device="disk0")]:
        call("alerts/rules", {**base, **invalid}, status=400)
    call(view, role="ingest", status=403)
    call("metrics?view=hostSources", status=400)
    call("alerts?ruleLimit=1&watchService=infra.host&watchInstance=x&watchMetric=other", status=400)
    with sampler(args):
        with host(args, tokens["default"]["ingest"]):
            wait_for(lambda: latest("process") and latest("host"), 35)
            for metric in [HOST, PROCESS, ALL]:
                call("alerts/rules", {**base, "metric": metric, "name": metric})
            assert all(watch(m)["metric"] == m for m in (ALL, HOST, PROCESS))
            assert not call("alerts/evaluate", {})["triggered"]
        first = interruption("host", HOST, "process")
    with host(args, tokens["default"]["ingest"]):
        recover("host", first)
        second = interruption("process", PROCESS, "host")
        with sampler(args):
            recover("process", second)
            assert not call("alerts/evaluate", {})["triggered"]
            assert call("alerts?view=badge")["firingCount"] == 0
            assert not call(view, tenant="tenant-b")["buckets"]
            assert not call("alerts", tenant="tenant-b")["events"]
            changes = call("alerts?view=changes")["changes"]
            assert [(e["metric"], e["status"]) for e in changes] == [
                (metric, phase) for metric in (HOST, PROCESS) for phase in ("firing", "resolved")]
            result = dict(host=first, process=second, changes=changes, sources=call(view))
            (args.output / "result.json").write_text(json.dumps(result, indent=2))
            print("PASS host and process source isolation, background firing, ack, recovery, and evidence")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--contrib", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--python-image", default="python:3.12-slim")
    options = parser.parse_args()
    options.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        options.otlp_port = sock.getsockname()[1]
    with otlp["collector"](options, docker_host=True) as (_, _, api, _, tokens):
        exercise(options, api, tokens)
