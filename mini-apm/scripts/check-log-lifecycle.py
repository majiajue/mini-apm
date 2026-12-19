#!/usr/bin/env python3
"""Disposable two-tenant HTTPS checks of online refresh, late replay and expiration."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import time

helpers = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))
HOUR = 3600000


def wait_for(check):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.12)
    raise AssertionError("maintenance did not reach the expected state")


def main(args):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    args.keep = False
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    auto = root / "auto"
    auto.mkdir(mode=0o700)
    for k in list(os.environ):
        if k.startswith("MINI_"):
            del os.environ[k]
    os.environ.update(
        MINI_LOG_ARCHIVE_ROOT=str(auto),
        MINI_LOG_HOT_HOURS="1",
        MINI_LOG_TIER_INTERVAL_SECONDS="1",
        MINI_LOG_HINT_HOURS="12",
    )
    now = int(time.time() * 1000)
    hour = now // HOUR

    def record(n, age):
        return dict(
            eventId=f"{n:064x}",
            service="orders",
            instance="one",
            logger="demo.Job",
            level="INFO",
            message=f"订单处理成功 #{n} token=fixture-secret",
            timestamp=(hour - age) * HOUR + 100 + n,
        )

    def call(path, body=None, tenant="default", role="query"):
        with closing(connect()) as client:
            data = helpers["http_call"](
                client,
                "GET" if body is None else "POST",
                path,
                tokens[tenant][role],
                200,
                json.dumps(body).encode() if body is not None else None,
                "application/json",
            )
            return json.loads(data) if role != "ingest" else None

    def send(*rows):
        call("/v1/application-logs", {"entries": rows}, role="ingest")

    def find(q="订单", tenant="default", **extra):
        return call(
            "/api/logs/search",
            dict(kind="application", fromMs=now - 12 * HOUR, toMs=now + HOUR, q=q, **extra),
            tenant,
        )

    def status():
        return call("/api/system/status")

    if args.split_cleanup:
        # Insert late events after the export snapshot is pinned but before
        # publication. Leave a hot/cold overlap across a forced restart.
        seed = root / "seed"
        seed.mkdir()
        project = Path(__file__).resolve().parent.parent
        subprocess.run([
            "java", "-Xmx192m", "--class-path", str(project / "collector/target/lib/*"),
            str(project / "scripts/fixtures/ApplicationLogSeed.java"),
            str(seed / "mini-apm.duckdb"), str(project / "collector-rust/src/schema.sql"),
            "1", str((hour - 5) * HOUR), "--large-vocabulary",
        ], check=True)
        os.environ["MINI_LOG_TIER_INTERVAL_SECONDS"] = "4"
        first = args.output = root / "moving"
        early, late = record(1, 5), record(2, 5)
        early["message"] = late["message"] = "cleanup-arrival"
        late["timestamp"] += HOUR - 1000
        with helpers["collector"](args, seed=seed) as (proc, _, connect, _, tokens):
            wait_for(lambda: status()["logTiering"]["activeHour"] == hour - 5)
            send(early)
            send(late)
            wait_for(lambda: status()["logTiering"]["movedRows"] > 0)
            state = status()
            tier = state["logTiering"]
            move = tier["lastMove"]
            assert 0 < move["publishStartMs"] <= move["publishEndMs"] <= tier["finishedMs"]
            assert 0 <= move["copyYieldUs"] + move["syncYieldUs"] <= move["exportUs"] - move["syncUs"]
            assert move["deleteCommits"] >= 2 and 0 < move["maxCommitUs"] <= move["commitUs"]
            assert move["deferredRows"] > 0 and move["deferredRows"] + tier["movedRows"] == 1000000
            assert state["counts"]["applicationLogs"] == move["deferredRows"] + 2
            assert not tier["failures"] and len(find("cleanup-arrival")["logs"]) == 2
            assert len(find("order=99999 stage=9")["logs"]) == 1
            proc.kill()
            proc.wait(timeout=10)
        args.output = root / "merged"
        with helpers["collector"](args, seed=first) as (_, _, connect, _, tokens):
            assert len(find("cleanup-arrival")["logs"]) == 2
            assert len(find("order=99999 stage=9")["logs"]) == 1
            wait_for(lambda: status()["logTiering"]["movedRows"] == move["deferredRows"] + 2)
            assert status()["counts"]["applicationLogs"] == 0
            assert call("/api/system/status?storage=true")["logStorage"]["archive"]["rows"] == 1000002
            events = find("cleanup-arrival")["logs"]
            assert {e["eventId"] for e in events} == {early["eventId"], late["eventId"]}
            assert len(events) == 2 and all(e["archived"] for e in events)
            assert not find("cleanup-arrival", tenant="tenant-b")["logs"]
            assert len(find("order=99999 stage=9")["logs"]) == 1
            print("PASS split cleanup, late arrivals, crash, overlap and remerge", move)
        return

    args.output = root / "first"
    with helpers["collector"](args) as (_, _, connect, _, tokens):
        assert not find()["logs"]
        old, hot, late = record(1, 5), record(2, 1), record(3, 5)
        send(old, hot)
        send(old, hot)
        page = find(limit=1)
        assert page["hasMore"] and page["logs"][0]["eventId"] == hot["eventId"]
        wait_for(lambda: status()["logTiering"]["movedRows"] >= 1)
        cold = find(limit=1, cursor=page["nextCursor"])["logs"]
        assert len(cold) == 1 and cold[0]["archived"]
        assert not find("fixture-secret")["logs"] and not find(tenant="tenant-b")["logs"]
        assert not find("中文迟到")["logs"]
        late["message"] += " 中文迟到"
        send(old, late)
        assert len(find("中文迟到")["logs"]) == 1
        wait_for(lambda: status()["logTiering"]["movedRows"] >= 3)
        assert len(find("成功 订单", match="terms")["logs"]) == 3
        combined = find("订单成功", match="zh", level="WARN,INFO", service="orders",
                        instance="one", logger="demo.Job", exclude="#2")
        assert combined["terms"] == ["订单", "成功"]
        assert {r["eventId"] for r in combined["logs"]} == {old["eventId"], late["eventId"]}
        assert len(find("中文迟到 订单", match="any")["logs"]) == 3
        assert not find("订单成功", match="zh", level="ERROR,FATAL")["logs"]
        assert status()["emptyLogRanges"]["summary"]["incrementalRows"] >= 3
        assert not find("成功 订单")["logs"]
        assert len(find()["logs"]) == 3 and sum(r["archived"] for r in find()["logs"]) == 2
        assert len(list((auto / "default").glob("*.parquet"))) == 1
        assert status()["counts"]["applicationLogs"] == 1
        storage = call("/api/system/status?storage=true")
        assert storage["traceReservedReaders"] == 1
        assert storage["logStorage"]["archive"]["rows"] == 2
        timing = storage["logTiering"]["lastMove"]
        assert timing["exportUs"] >= timing["maxSliceUs"] > 0
        assert all(timing[k] > 0 for k in ("deleteUs", "publishUs", "commitUs"))
        assert timing["checkpointMib"] == 0  # Small moves leave the WAL trigger alone.
        assert timing["commitYieldUs"] == timing["syncYieldUs"] == timing["copyYieldUs"] == 0
        assert 0 < timing["publishStartMs"] <= timing["publishEndMs"]
        assert storage["logStorage"]["compression"]["sampleFiles"] == 1
        assert storage["logStorage"]["compression"]["compressedBytes"] > 0
        assert storage["logStorage"]["archive"]["bytes"] > 0
        assert call("/api/system/purge?olderThanHours=1", {}, role="admin")[
            "applicationLogsManaged"
        ]
        assert len(find()["logs"]) == 3
        print("PASS online move, cursor, late merge, replay, isolation, purge guard", flush=True)

    previous = args.output
    args.output = root / "restart"
    os.environ["MINI_LOG_RETENTION_HOURS"] = "3"
    with helpers["collector"](args, seed=previous) as (_, _, connect, _, tokens):
        assert len(find()["logs"]) == 3
        send(hot)
        wait_for(lambda: status()["logTiering"]["expiredRows"] == 2)
        assert len(find()["logs"]) == 1 and not list((auto / "default").glob("*.parquet"))
        send(record(4, 7))
        wait_for(lambda: status()["logTiering"]["expiredRows"] == 3)
        assert status()["counts"]["applicationLogs"] == 1
        assert not status()["logTiering"]["failures"]
        print("PASS restart, explicit expiration of managed files and stale arrivals", flush=True)

    ext = root / "external"
    ext.mkdir()
    os.environ.update(
        MINI_LOG_HOT_HOURS="0", MINI_LOG_RETENTION_HOURS="0", MINI_LOG_ARCHIVE_ROOT=str(ext)
    )
    args.output = root / "external-reader"
    with helpers["collector"](args) as (_, _, connect, _, tokens):
        assert not find()["logs"]
        subprocess.run(
            [
                args.binary,
                "archive-logs",
                previous / "mini-apm.duckdb",
                root / "ready",
                str((hour - 2) * HOUR),
                str((hour + 1) * HOUR),
            ],
            check=True,
        )
        (root / "ready").rename(ext / "default")
        wait_for(lambda: len(find()["logs"]) == 1)
        assert find()["logs"][0]["archived"] and not find(tenant="tenant-b")["logs"]
        file = ext / "default" / "manifest.json"
        original = file.read_bytes()
        file.write_text("[{}]")
        wait_for(lambda: status()["logTiering"]["failures"] >= 1)
        assert len(find()["logs"]) == 1
        file.write_bytes(original)
        wait_for(lambda: status()["logTiering"]["lastOk"])
        file.write_text("[]")
        wait_for(lambda: not find()["logs"])
        assert list(file.parent.glob("*.parquet"))
        print(
            "PASS external refresh, invalid manifest fallback, cache invalidation and read-only detach"
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--split-cleanup", action="store_true",
                        help="Run the million-row managed archive recovery case (needs Java fixtures)")
    main(parser.parse_args())
