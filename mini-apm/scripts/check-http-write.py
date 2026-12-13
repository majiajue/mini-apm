#!/usr/bin/env python3
"""Check traceparent over real JDK HTTP request bodies and a loopback Spring Boot service."""
import argparse
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import runpy
import subprocess
from urllib.request import urlopen

db = runpy.run_path(str(Path(__file__).with_name("check-database-links.py")))
otlp = db["otlp"]
wait = db["wait"]


def exercise(args, stack, port, api, tokens):
    def get(path):
        with closing(api()) as conn:
            return json.loads(otlp["http_call"](conn, "GET", "/api/" + path, tokens["default"]["query"], 200))

    config = "metric.interval.ms=300\ntrace.max.spans=3\n"
    client, cp = db["prepare"](args, port, config, "HttpWriteClient.java")
    http = db["port"]()
    log = stack.enter_context((args.output / "fixture.log").open("w"))
    fixture = subprocess.Popen(["java", "-Xmx96m", "-XX:ActiveProcessorCount=4",
                                f"-javaagent:{client}/mini-bootstrap.jar=write-demo",
                                f"-Djavax.net.ssl.trustStore={client}/trust.p12",
                                "-Djavax.net.ssl.trustStorePassword=changeit", f"-Dfixture.port={http}",
                                "-cp", cp, "fixture.HttpWriteClient", "--server.address=127.0.0.1",
                                f"--server.port={http}"],
                               env=dict(os.environ, MINI_INGEST_TOKEN_FILE=str(args.output/"default-ingest.token")),
                               stdout=log, stderr=log)
    stack.callback(db["stop"], fixture)

    def request(path):
        with urlopen(f"http://127.0.0.1:{http}/" + path, timeout=15) as response:
            return response.read()

    wait(lambda: request("ready") == b"ready")
    results = {}
    for mode in ("fixed", "chunked", "implicit", "buffered", "put", "error", "reverse", "reads", "abandon", "denied", "over"):
        path = "send/" + mode
        received = list(reversed(json.loads(request(path))))
        count = 2 if mode in ("reverse", "reads", "over") else 1
        expected = 2 if mode in ("abandon", "denied") else 1 + count * 2
        def find():
            return next((r for r in get("traces?service=write-demo")["traces"]
                         if r["rootName"].endswith("/"+path)), None)
        row = wait(find)
        tid = row["traceId"]
        def fetch():
            spans = get("traces/"+tid)["spans"]
            return spans if len(spans) >= expected else None
        print(mode, "HTTP traceparent", received, "initial span count", row["spanCount"], flush=True)
        assert "missing" not in received[:count], "downstream did not receive traceparent"
        spans = wait(fetch)
        assert len({s["spanId"] for s in spans}) == len(spans) == expected
        assert "NEVER_CAPTURE" not in json.dumps(spans)
        root = next(s for s in spans if s["spanId"] == row["rootSpanId"])
        assert root["tags"]["http.status_code"] == 200 and not root["error"]
        exits = sorted((s for s in spans if s["kind"] == "EXIT"), key=lambda s: s["name"])
        assert len(exits) == count
        for i, child in enumerate(exits):
            assert child["parentId"] == root["spanId"] and child["durationMicros"] > 0
            assert child["tags"]["http.method"] == {"put": "PUT", "reads": "GET", "denied": "GET"}.get(mode, "POST")
            if mode == "denied":
                assert child["error"] and "ProtocolException" in child["tags"]["error.type"]
                assert "http.status_code" not in child["tags"]
                continue
            if mode == "abandon":
                assert child["tags"]["mini_apm.incomplete"] and not child["tags"].get("http.status_code")
                continue
            assert received[i] == f'00-{tid}-{child["spanId"]}-01'
            entry = next(s for s in spans if s["parentId"] == child["spanId"])
            assert entry["name"].endswith(f"/echo/{mode}/{i}") and entry["kind"] == "ENTRY"
            for s in (child, entry):
                assert s["tags"]["http.status_code"] == (500 if mode == "error" else 201)
                assert s["error"] == (mode == "error") and "mini_apm.incomplete" not in s["tags"]
        if mode == "over":
            assert received[-1] == "missing" and root["tags"]["mini_apm.spans.dropped"] == 1
        else:
            assert "mini_apm.spans.dropped" not in root["tags"]
        results[mode] = dict(traceId=tid, spans=spans)
        (args.output/"result.json").write_text(json.dumps(results, indent=2))
        print("PASS", mode, tid, expected, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.keep = False
    args.otlp_port = db["port"]()
    with otlp["collector"](args) as (_, legacy, api, _, tokens), ExitStack() as stack:
        exercise(args, stack, legacy, api, tokens)
