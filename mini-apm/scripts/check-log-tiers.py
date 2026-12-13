#!/usr/bin/env python3
"""TLS regression for text framing, cold-only and overlapping event identities."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
helpers = runpy.run_path(str(HERE / "check-otlp.py"))
HOUR = 3600000
SEARCH, CONTEXT = "/api/logs/search", "/api/logs/context"


def main(args):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    args.keep = False
    root = args.output.resolve()
    os.environ.pop("MINI_LOG_ARCHIVE_ROOT", None)
    os.environ["MINI_LOG_HINT_HOURS"] = "12"

    def post(path, body, tenant="default", status=200):
        role = "query" if path.startswith("/api") else "ingest"
        with closing(connect()) as client:
            data = helpers["http_call"](
                client,
                "POST",
                path,
                tokens[tenant][role],
                status,
                json.dumps(body).encode(),
                "application/json",
            )
            if status == 200 and role == "query":
                return json.loads(data)

    def ship(path, *extra):
        return [
            sys.executable,
            HERE / "ship-application-logs.py",
            path,
            "--format",
            "text",
            "--service",
            "orders",
            "--instance",
            "one",
            "--collector",
            f"https://127.0.0.1:{port}",
            "--ca-file",
            root / "tls/ca.pem",
            "--token-file",
            root / "default-ingest.token",
            *extra,
        ]

    def until(predicate):
        for _ in range(100):
            if predicate():
                return
            time.sleep(0.1)
        raise AssertionError("event did not arrive")

    with helpers["collector"](args) as (_, port, connect, _, tokens):
        file = root / "plain.log"
        file.write_text(
            "started without a timestamp\nINFO password: secret-marker\n"
            "2023-11-15T05:59:59.800123456Z [thread-1] DEBUG [worker] demo.Job - prepare\n"
            "2023-11-15 13:59:59,900+0800 ERROR 111 --- [worker] demo.Job : failed "
            f"traceId={'a'*32} spanId={'b'*16}\n"
            "java.lang.IllegalStateException: busy\n\tat demo.Job.run(Job.java:12)\n"
            "Caused by: locked password=secret-marker\n"
            "2023-11-15T05:59:59.900Z WARN demo.Job - retry queued\n"
            "2023-11-15T05:59:59.900Z WARN demo.Job - retry queued\n"
        )
        for i in range(2):
            subprocess.run(ship(file, "--checkpoint", root / f"cursor{i}"), check=True)
        latest = post(SEARCH, {"toMs": int(time.time() * 1000) + 1000})["logs"]
        assert len(latest) == 2 and "secret-marker" not in str(latest)
        boundary = 1700028000000
        window = dict(kind="application", fromMs=boundary - 10000, toMs=boundary + 10000)
        rows = post(SEARCH, window)["logs"]
        assert len(rows) == 4 and len({r["eventId"] for r in rows}) == 4
        assert rows[-1]["level"] == "DEBUG" and rows[-1]["timestamp"] == boundary - 200
        err = next(r for r in rows if r["level"] == "ERROR")
        assert err["logger"] == "demo.Job" and err["timestamp"] == boundary - 100
        assert err["traceId"] == "a" * 32 and err["spanId"] == "b" * 16
        assert "secret-marker" not in str(rows) and "locked password=[REDACTED]" in err["message"]
        assert err["message"].count("\n") == 3
        other = root / "custom.log"
        other.write_text("2023-11-15T05:59:59.700Z INFO job beginning\nfirst line\nsecond line")
        subprocess.run(ship(other, "--multiline", "timestamp"), check=True)
        assert len(post(SEARCH, dict(window, q="second line"))["logs"]) == 1

        live = root / "follow.log"
        live.write_text("INFO ready\nERROR tail open\n")
        follower = subprocess.Popen(ship(live, "--follow"))
        try:
            until(lambda: post(SEARCH, {"q": "ready"})["logs"])
            with live.open("a") as fh:
                fh.write("  at partial")
            time.sleep(1.2)
            assert not post(SEARCH, {"q": "tail open"})["logs"]
            with live.open("a") as fh:
                fh.write(" continuation\n")
            until(lambda: post(SEARCH, {"q": "partial continuation"})["logs"])
            live.rename(root / "rotated.log")
            live.write_text("DEBUG rotated successfully\n" + "x" * 140000 + "\nINFO recovered\n")
            until(lambda: post(SEARCH, {"q": "recovered"})["logs"])
            assert post(SEARCH, {"q": "rotated successfully"})["logs"][0]["level"] == "DEBUG"
            assert not post(SEARCH, {"q": "xxxx"})["logs"]
        finally:
            follower.terminate()
            follower.wait(timeout=5)

    archive = root / "archive"
    archive.mkdir()
    subprocess.run(
        [
            args.binary,
            "archive-logs",
            root / "mini-apm.duckdb",
            archive / "default",
            str(boundary - HOUR),
            str(boundary),
        ],
        check=True,
    )
    os.environ["MINI_LOG_ARCHIVE_ROOT"] = str(archive)
    args.output = root / "online"
    with helpers["collector"](args) as (_, port, connect, _, tokens):
        only_cold = post(SEARCH, window)["logs"]
        assert len(only_cold) == 5 and all(r["archived"] for r in only_cold)
        assert len(post(SEARCH, dict(window, q="Job.java:12"))["logs"]) == 1
        assert not post(SEARCH, window, "tenant-b")["logs"]
        overlap = {
            k: rows[-1][k]
            for k in ("eventId", "level", "timestamp", "logger", "message", "service", "instance")
        }
        new = dict(overlap, eventId="c" * 64, message="complete", timestamp=boundary)
        post(
            "/v1/application-logs",
            {"entries": [overlap, new, dict(new, instance="two", eventId="d" * 64)]},
        )
        full = post(SEARCH, dict(window, instance="one"))["logs"]
        assert len(full) == 6 and sum(r["archived"] for r in full) == 4
        paged, cursor = [], ""
        while True:
            data = post(SEARCH, dict(window, instance="one", limit=1, cursor=cursor))
            paged.extend(data["logs"])
            assert len(paged) <= 6
            if not data["hasMore"]:
                break
            cursor = data["nextCursor"]
        assert paged == full
        anchor = {k: err[k] for k in ("timestamp", "eventId", "kind")}
        context = post(CONTEXT, anchor)
        assert [r["eventId"] for r in context["logs"]] == [r["eventId"] for r in full[::-1]]
        selected = context["logs"][context["anchorIndex"]]
        assert selected["eventId"] == err["eventId"] and selected["archived"]
        assert not post(CONTEXT, anchor, "tenant-b")["logs"]
        assert len(post(CONTEXT, dict(anchor, limit=1))["logs"]) == 3
        for change in (
            {"service": "other"},
            {"limit": 51},
            {"kind": "request"},
            {"eventId": "broken"},
        ):
            post(CONTEXT, anchor | change, status=400)
    args.output = root / "restart"
    with helpers["collector"](args, seed=root / "online") as (_, port, connect, _, tokens):
        assert post(CONTEXT, anchor) == context
    print(
        "PASS text replay, redaction, partial writes, rotation, overlap, cold search, context, isolation and restart"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    main(parser.parse_args())
