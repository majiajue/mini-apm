#!/usr/bin/env python3
"""Exercise Java span and UTF-8 budgets with real H2 calls on one reused Tomcat thread."""
import argparse
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import runpy
import subprocess
from urllib.error import HTTPError
from urllib.request import urlopen

db = runpy.run_path(str(Path(__file__).with_name("check-database-links.py")))
otlp = db["otlp"]
wait = db["wait"]


def exercise(args, stack, port, api, tokens):
    def get(path):
        with closing(api()) as conn:
            return json.loads(otlp["http_call"](conn, "GET", "/api/" + path, tokens["default"]["query"], 200))

    limit = 256 if args.limit is None else max(1, min(1024, args.limit))
    budget = max(65536, limit * 512)
    config = f"metric.interval.ms=300\nqueue.bytes={budget}\n"
    if args.limit is not None:
        config += f"trace.max.spans={args.limit}\n"
    client, cp = db["prepare"](args, port, config, "SpanLimitClient.java")
    http = db["port"]()
    log = stack.enter_context((args.output / "fixture.log").open("w"))
    fixture = subprocess.Popen(["java", "-Xmx96m", "-XX:ActiveProcessorCount=4",
                                f"-javaagent:{client}/mini-bootstrap.jar=span-demo",
                                f"-Djavax.net.ssl.trustStore={client}/trust.p12",
                                "-Djavax.net.ssl.trustStorePassword=changeit", "-cp", cp, "fixture.SpanLimitClient",
                                "--server.address=127.0.0.1", f"--server.port={http}",
                                "--server.tomcat.threads.min-spare=1", "--server.tomcat.threads.max=1"],
                               env=dict(os.environ, MINI_INGEST_TOKEN_FILE=str(args.output / "default-ingest.token")),
                               stdout=log, stderr=log)
    stack.callback(db["stop"], fixture)

    def request(path):
        with urlopen(f"http://127.0.0.1:{http}/" + path, timeout=15) as response:
            return response.read()

    wait(lambda: request("ready") == b"ready")
    results = {}
    cases = [("exact", limit-1), ("over", limit), ("fail", 10000), ("wide", limit-1), ("next", min(1, limit-1))]
    for mode, count in cases:
        path = f"{mode}/{count}"
        try:
            total = int(request(path))
            assert mode != "fail" and total == count
        except HTTPError as exc:
            assert mode == "fail" and exc.code == 500

        def find():
            return next((r for r in get("traces?service=span-demo")["traces"] if r["rootName"].endswith("/"+path)), None)

        row = wait(find)
        spans = get("traces/"+row["traceId"])["spans"]
        root = next(s for s in spans if s["spanId"] == row["rootSpanId"])
        tags = root["tags"]
        assert root["kind"] == "ENTRY" and tags["http.status_code"] == (500 if mode == "fail" else 200)
        if mode == "fail":
            assert root["error"] and "IllegalStateException: completed=10000" in tags["error.stack"]
        assert len({s["spanId"] for s in spans}) == len(spans) == row["spanCount"]
        assert all(s["component"] == "jdbc" and s["parentId"] == root["spanId"] for s in spans if s != root)
        if mode == "wide" and limit >= 256:
            assert 1 < len(spans) < limit
            # Rust removes SQL comments after ingestion. The byte cap applies before normalization.
            assert all("测🚀" not in s["name"] for s in spans)
        elif mode != "wide":
            assert len(spans) == min(limit, count+1)
        omitted = count + 1 - len(spans)
        if omitted:
            assert tags["mini_apm.spans.dropped"] == omitted and tags["mini_apm.spans.limit"] == limit
        else:
            assert "mini_apm.spans.dropped" not in tags and "mini_apm.spans.limit" not in tags
        results[mode] = dict(kept=len(spans), dropped=omitted, traceId=row["traceId"])
        print("PASS", mode, results[mode], flush=True)

    def counters():
        rows = get("metrics?service=span-demo")["snapshots"]
        for snapshot in rows:
            m = {p["name"]: p["value"] for p in snapshot["metrics"]}
            if m.get("agent.trace.dropped.spans") == sum(r["dropped"] for r in results.values()):
                return m

    values = wait(counters)
    assert values["agent.trace.truncated"] == sum(r["dropped"] > 0 for r in results.values())
    assert values["agent.export.peak.bytes"] <= values["agent.export.limit.bytes"] == budget
    assert all(values["agent.export.dropped."+k] == 0 for k in ("oversize", "send", "capacity"))
    (args.output / "result.json").write_text(json.dumps(dict(cases=results, metrics=values), indent=2))
    print("PASS truncation counters and export budget", budget)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--limit", type=int)
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.keep = False
    args.otlp_port = db["port"]()
    with otlp["collector"](args) as (_, legacy, api, _, tokens), ExitStack() as stack:
        exercise(args, stack, legacy, api, tokens)
