#!/usr/bin/env python3
"""Local end-to-end Fetch → ASGI → HTTPX / urllib. Requires the application's ASGI stack."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import threading
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
helpers = runpy.run_path(str(HERE / "check-polyglot-buffer.py"))
wait = helpers["wait"]


def lifecycle(stack, sink, env):
    proc = subprocess.Popen([sys.executable, "-S", HERE/"fixtures/asgi_lifecycle.py"],
                            env=dict(env, MINI_SERVICE="lifecycle", PYTHONPATH=str(ROOT/"python-agent")),
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    stack.callback(helpers["stop"], proc)
    def ready():
        assert proc.poll() is None, "ASGI lifecycle fixture exited prematurely"
        return len(sink.traces) >= 6
    wait(ready)
    assert "DONE" in proc.communicate("\n", timeout=5)[0] and proc.returncode == 0
    assert len(sink.traces) == 6 and not sink.errors
    assert "NEVER_COLLECT" not in json.dumps(sink.traces)
    assert len({t["traceId"] for t in sink.traces}) == 6
    for trace, route in zip(sink.traces, ["/before", "/cancel", "/partial", "/trailers", "/background", "/detached"]):
        root, = trace["spans"]
        tags = root["tags"]
        assert tags["http.url"] == route and root["parentId"] is None
        assert root["error"] == (route in ("/before", "/cancel", "/partial"))
        assert root["error"] == bool(tags.get("mini_apm.incomplete"))
        assert tags.get("http.status_code") == (None if route == "/before" else 202)
        assert tags.get("error.type") == {"/before": "ValueError", "/cancel": "CancelledError"}.get(route)
    print("PASS ASGI cancellation, response trailers, incomplete responses, detached task and non-HTTP passthrough")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--requests", type=int, default=256)
    parser.add_argument("--lifecycle-only", action="store_true", help="standard library ASGI checks only")
    args = parser.parse_args()
    if args.requests < 1:
        parser.error("expected positive --requests")
    args.output.mkdir(parents=True, mode=0o700)
    with ExitStack() as stack:
        sink = stack.enter_context(helpers["Sink"]())
        threading.Thread(target=sink.serve_forever, daemon=True).start()
        stack.callback(sink.shutdown)
        env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
        origin = f"http://127.0.0.1:{sink.server_port}"
        env.update(MINI_COLLECTOR=origin, MINI_FLUSH_S=".25", MINI_FLUSH_MS="250")

        lifecycle(stack, sink, env)
        if args.lifecycle_only:
            return
        sink.traces.clear()
        sink.batches = 0

        def start(name, cmd, **extra):
            path = args.output / (name + ".log")
            log = stack.enter_context(path.open("w"))
            proc = subprocess.Popen(cmd, stdout=log, stderr=log, env=dict(env, MINI_SERVICE=name, **extra))
            stack.callback(helpers["stop"], proc)

            def ready():
                if proc.poll() is not None:
                    raise AssertionError(f"{name} exited, see {path}")
                return next((int(s.split()[1]) for s in path.read_text().splitlines() if s.startswith("PORT ")), 0)
            return wait(ready)

        port = start("asgi", [sys.executable, "-u", HERE/"fixtures/asgi_client.py", origin],
                     PYTHONPATH=str(ROOT/"python-agent"))
        node = start("fetch", ["node", "-r", ROOT/"node-agent/mininode.js", HERE/"fixtures/AsyncClient.js",
                               f"http://127.0.0.1:{port}"])

        def call(i):
            path = f"/relay/{i}" if i <= args.requests else ("/fail" if i == args.requests + 1 else "/abort")
            with closing(HTTPConnection("127.0.0.1", node, timeout=10)) as conn:
                conn.request("GET", path, headers={"traceparent": f"00-{i:032x}-{i:016x}-01"})
                with conn.getresponse() as res:
                    assert res.status == (500 if path == "/fail" else 502 if path == "/abort" else 200)
                    body = res.read()
                    if path == "/abort":
                        assert body == b"cancelled"
                    if path.startswith("/relay/"):
                        return json.loads(body)["parents"]

        with ThreadPoolExecutor(16) as pool:
            parents = list(pool.map(call, range(1, args.requests+3)))
        wait(lambda: len(sink.traces) >= args.requests*2+3)
        time.sleep(.5)
        assert not sink.errors, sink.errors
        index = {(t["traceId"], t["service"]): t for t in sink.traces}
        assert len(index) == len(sink.traces) == args.requests*2+3
        assert "NEVER_COLLECT" not in json.dumps(sink.traces)
        for i, downstream in enumerate(parents, 1):
            tid = f"{i:032x}"
            fetch = index[tid, "fetch"]
            node_root, exit_span = fetch["spans"]
            assert node_root["parentId"] == f"{i:016x}" and fetch["rootSpanId"] == node_root["spanId"]
            assert exit_span["parentId"] == node_root["spanId"] and exit_span["kind"] == "EXIT"
            if i == args.requests + 2:
                assert exit_span["error"] and "http.status_code" not in exit_span["tags"]
                assert node_root["tags"]["http.status_code"] == 502
                continue
            asgi = index[tid, "asgi"]
            root, *children = asgi["spans"]
            assert root["kind"] == "ENTRY" and root["spanId"] == asgi["rootSpanId"]
            assert root["parentId"] == exit_span["spanId"]
            for span in fetch["spans"] + asgi["spans"]:
                assert span["traceId"] == tid and span["durationMicros"] > 0
                assert span["error"] == (downstream is None)
                assert span["tags"]["http.status_code"] == (500 if downstream is None else 200)
                assert "mini_apm.incomplete" not in span["tags"]
            if downstream is None:
                assert not children and root["tags"]["error.type"] == "RuntimeError"
                assert "at fail:" in root["tags"]["error.stack"]
                continue
            assert root["tags"]["http.route"] == "/relay/{index}"
            assert root["tags"]["http.method"] == exit_span["tags"]["http.method"] == "POST"
            assert len(children) == len(set(downstream)) == 2
            assert set(downstream) == {f'00-{tid}-{s["spanId"]}-01' for s in children}
            assert all(s["parentId"] == root["spanId"] and s["kind"] == "EXIT" for s in children)
        result = dict(requests=args.requests, concurrency=16, reports=len(index),
                      spans=sum(len(t["spans"]) for t in sink.traces), batches=sink.batches)
        (args.output/"result.json").write_text(json.dumps(result, indent=2))
        print("PASS async propagation, streaming, cancellation, failure and isolation", result)


if __name__ == "__main__":
    main()
