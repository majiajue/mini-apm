#!/usr/bin/env python3
"""Concurrent HTTPS search on a private copy of an application or legacy log fixture."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import closing, contextmanager, nullcontext
from http.client import HTTPSConnection
import gc
import gzip
import hashlib
import itertools
import json
import math
import multiprocessing
import os
from pathlib import Path
import random
import runpy
import shutil
import socket
import ssl
import subprocess
import threading
import time

helpers = runpy.run_path(str(Path(__file__).with_name("benchmark-tenants.py")))
START = 1700000000000
HOUR = 3600000
SEARCH = "/api/logs/search"


def filters(i, start, end, application=False, unique=False):
    # Shift the upper bound for every request, keeping concurrent windows distinct.
    base = dict(fromMs=str(start), toMs=str(end - i * 45), limit="50")
    if application:
        name, query = [
            ("error", dict(q="Order processing failed", level="ERROR")),
            ("info", dict(level="INFO", q="Order processing step")),
            ("background", dict(q="Background reconciliation")),
            ("warnService", dict(level="WARN", service="orders", q="Stock level")),
            ("recent", {}),
            ("debug", dict(level="DEBUG", q="Cache lookup")),
            ("trace", dict(level="TRACE")),
            ("noMatch", dict(q="no-such-message-" + (str(i) if unique else "XXXX"))),
        ][i % 8]
        return name, base | dict(kind="application") | query
    name, args = [
        ("message", dict(kind="error", q="Order processing failed")),
        ("messageAll", dict(q="Order processing failed")),
        ("path500", dict(kind="request", status="500", q="/api/orders/")),
        ("mixed", {}),
        ("noMatch", dict(q="no-such-message-XXXX")),
    ][i % 5]
    return name, base | args


def han_pair(index):
    # Same two disjoint character ranges as ApplicationLogSeed.
    return chr(19968 + index // 256) + chr(20736 + index % 256)


def summary(values):
    values = sorted(values)
    return (
        dict(
            n=len(values),
            **{
                f"p{n}Ms": round(values[math.ceil(n * len(values) / 100) - 1], 2)
                for n in (50, 95, 99)
            },
        )
        if values
        else {"n": 0}
    )


def stall_windows(stalls, start, logs, spans):
    """Correlate the collector's end timestamps with client schedules on this host."""
    windows = {}
    for stage, events in stalls.items():
        windows[stage] = []
        for event in events:
            end = event["endMs"]
            duration = event["elapsedUs"] / 1000
            entry = dict(endOffsetMs=end-start, elapsedMs=duration)
            if stage == "checkpoint":
                for key, samples in (("logs", logs), ("spans", spans)):
                    inside = [ms for ts, ms in samples if end-duration <= ts < end]
                    entry[key] = summary(inside)
            windows[stage].append(entry)
    return windows


def check_limits(result, write_ms, rss_mib, p99_ms=None, minute_ms=None, archive_ms=None):
    failures = []
    if write_ms is not None:
        during = result["phases"].get("during", {})
        for key in ("write", "spanWrites"):
            timing = during.get(key, {})
            if not timing.get("n"):
                failures.append(f"{key}: no archive samples")
            elif timing["p95Ms"] >= write_ms:
                failures.append(f"{key} archive P95 {timing['p95Ms']} ms >= {write_ms} ms")
    if p99_ms is not None:
        for key in ("concurrentWrites", "spanWrites"):
            timing = result.get(key, {})
            if not timing.get("n"):
                failures.append(f"{key}: no fixed-rate samples")
            elif timing["p99Ms"] >= p99_ms:
                failures.append(f"{key} full P99 {timing['p99Ms']} ms >= {p99_ms} ms")
    if minute_ms is not None:
        seconds = result["fixed"]["seconds"]
        hz = result["fixed"]["batchesPerSecondPerStream"]
        windows = result.get("intervals", [])
        if not windows or [w["startSec"] for w in windows] != list(range(0, seconds, 60)):
            failures.append("missing or duplicate write intervals")
        for window in windows:
            expected = hz * min(60, seconds - window["startSec"])
            for key in ("logs", "spans"):
                series = window.get(key, {})
                label = f"{key} at {window['startSec']}s"
                if series.get("n") != expected:
                    failures.append(f"{label}: expected {expected} scheduled samples")
                elif series["p99Ms"] >= minute_ms:
                    failures.append(f"{label} P99 {series['p99Ms']} ms >= {minute_ms} ms")
    if archive_ms is not None:
        for key in ("write", "spanWrites"):
            series = result["phases"].get("during", {}).get(key, {})
            if not series.get("n"):
                failures.append(f"{key} archive: no samples")
            elif series["p99Ms"] >= archive_ms:
                failures.append(f"{key} archive P99 {series['p99Ms']} ms >= {archive_ms} ms")
        if not result.get("moves"):
            failures.append("no individual archive windows")
        for index, move in enumerate(result.get("moves", []), 1):
            for key in ("logs", "spans"):
                series = move.get("during", {}).get(key, {})
                if not series.get("n"):
                    failures.append(f"{key} archive #{index}: no samples")
                elif series["p99Ms"] >= archive_ms:
                    failures.append(f"{key} archive #{index} P99 {series['p99Ms']} ms >= {archive_ms} ms")
    if rss_mib is not None:
        peak = max(result["startupSampleRssMiB"], result.get("warmupSampleRssMiB", 0),
                   result["peakRssMiB"], result.get("idleSampleRssMiB", 0))
        if peak >= rss_mib:
            failures.append(f"Collector RSS {peak} MiB >= {rss_mib} MiB")
    if failures:
        raise RuntimeError(", ".join(failures))


def writer_clock():
    # An OS-wide epoch even on macOS with Python 3.9, where perf_counter()
    # may use a different origin in each spawned process.
    return time.clock_gettime(time.CLOCK_MONOTONIC)


def run_fixed_writer(channel, acknowledged, port, ca, token, end, seconds, hz):
    """Own the eight write connections and their timers outside the search GIL."""
    context = ssl.create_default_context(cafile=str(ca))
    lanes = 4
    stop = threading.Event()
    pauses = []
    gc_started = None

    def record_gc(event, info):
        nonlocal gc_started
        now = writer_clock()
        if event == "start":
            gc_started = now
        elif gc_started is not None and now - gc_started >= 0.010:
            pauses.append((gc_started, now, info["generation"]))

    def ready():
        nonlocal origin
        channel.send("ready")
        if not channel.poll(60):
            raise TimeoutError("query start signal missing")
        origin = channel.recv()

    origin = None
    gate = threading.Barrier(2 * lanes, action=ready, timeout=45)

    def stream(lane, trace):
        timed = []
        with closing(HTTPSConnection("127.0.0.1", port, context=context, timeout=30)) as client:
            client.connect()
            gate.wait()
            for batch in range(lane, seconds * hz, lanes):
                due = origin + batch / hz
                if stop.wait(max(0, due - writer_clock())):
                    break
                awake = writer_clock()
                offset = batch * 1000 // hz
                ts = end + offset
                if trace:
                    items = [gzip.decompress(helpers["make_trace"](i, (ts - i) * 1000, 8))
                             for i in range(batch * 4, batch * 4 + 4)]
                    body = gzip.compress(b"[" + b",".join(items) + b"]", compresslevel=1)
                    path = "/v1/traces"
                    headers = helpers["GZIP_HEADERS"] | {"x-mini-trace-batch": "1"}
                else:
                    entries = [
                        dict(eventId=f"{i+1:064x}", timestamp=ts, service="orders",
                             instance="app-1", logger="demo.orders.Worker", level="INFO",
                             message=f"订单处理步骤 batch={batch} row={i}")
                        for i in range(batch * 32, batch * 32 + 32)
                    ]
                    path = "/v1/application-logs"
                    headers = {"Content-Type": "application/json"}
                    body = json.dumps({"entries": entries}).encode()
                sending = writer_clock()
                status, reply, _ = helpers["request"](client, "POST", path, token, body, headers)
                if status != 200 or reply != b"ok":
                    raise RuntimeError(f"{path} batch {batch} failed: HTTP {status}")
                if not trace:
                    with acknowledged.get_lock():
                        acknowledged.value = max(ts, acknowledged.value)
                received = writer_clock()
                timed.append(((received - due) * 1000, offset, due, awake, sending, received))
        return timed

    gc.callbacks.append(record_gc)
    try:
        with ThreadPoolExecutor(max_workers=2 * lanes) as pool:
            streams = {pool.submit(stream, lane, name == "spans"): name
                       for name in ("logs", "spans") for lane in range(lanes)}
            try:
                for job in as_completed(streams):
                    channel.send((streams[job], job.result()))
            finally:
                stop.set()
                gate.abort()
    finally:
        gc.callbacks.remove(record_gc)
    channel.send((origin, pauses))
    channel.close()


@contextmanager
def fixed_writer(port, ca, token, end, seconds, hz):
    # Never fork the Collector sampler or inherit its open TLS connections.
    ctx = multiprocessing.get_context("spawn")
    acknowledged = ctx.Value("q", 0)
    parent, child = ctx.Pipe()
    process = ctx.Process(target=run_fixed_writer,
                          args=(child, acknowledged, port, ca, token, end, seconds, hz))
    process.start()
    child.close()
    try:
        if not parent.poll(60) or parent.recv() != "ready":
            raise RuntimeError("write process did not initialize")
        yield parent, process, acknowledged
    finally:
        parent.close()
        if process.is_alive():
            process.terminate()
        process.join(5)
        if process.is_alive():
            process.kill()
            process.join()


def receive_writes(pipe, process, timeout):
    stages = {"logs": [], "spans": []}
    deadline = time.monotonic() + timeout
    while True:
        if not pipe.poll(max(0, deadline - time.monotonic())):
            raise TimeoutError("write process timed out")
        try:
            key, data = pipe.recv()
        except EOFError as error:
            raise RuntimeError("write process exited without complete results") from error
        if key in stages:
            stages[key].extend(data)
        else:
            process.join(5)
            if process.exitcode != 0:
                raise RuntimeError(f"write process exit code {process.exitcode}")
            return stages, key, data


def stage_summary(timed):
    return dict(wakeDelay=summary([(r[3] - r[2]) * 1000 for r in timed]),
                prepare=summary([(r[4] - r[3]) * 1000 for r in timed]),
                request=summary([(r[5] - r[4]) * 1000 for r in timed]))


def exercise(args, proc, connect, tokens, out, sampler, warmed, port):
    tier = args.tier_start_ms
    end = (tier or START) + args.hours * HOUR
    samples, trace_samples, write_samples, search_samples, moves = [], [], [], [], []
    checkpoints = []
    block_samples, seed_times = [], []
    cn = {
        "info": "订单处理步骤",
        "error": "订单处理失败",
        "background": "后台对账",
        "warnService": "库存不足",
        "debug": "缓存查询",
        "trace": "加载订单上下文",
    }
    start_ms = end - args.window * HOUR

    def call(conn, path, data=None, role="query", tenant="default", expected=200):
        token = tokens[tenant][role] if role else None
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        conn.request(
            "POST" if data is not None else "GET",
            path,
            json.dumps(data).encode() if data is not None else None,
            headers,
        )
        with conn.getresponse() as response:
            raw = response.read()
            if expected is not None:
                assert response.status == expected, (path, response.status, expected)
            return response.status, raw, response.getheader("X-APM-Request-ID")

    def sample_blocks(client, phase, health):
        if not args.sample_blocks:
            return
        data = json.loads(call(client, "/api/system/status?blocks=true")[1])
        total, used, free = (data[k] for k in ("totalBlocks", "usedBlocks", "freeBlocks"))
        assert data["blockSize"] > 0 and used + free == total and min(used, free) >= 0
        data.update(phase=phase, observedMs=time.time_ns()//1000000,
                    movedRows=health["logTiering"]["movedRows"],
                    checkpoints=health["storageTiming"]["checkpoint"]["count"],
                    deferred=health["logTiering"]["deferredMergeCycles"],
                    checkpointUs=health["storageTiming"]["checkpoint"]["lastUs"],
                    freePercent=round(100 * free / max(total, 1), 2))
        block_samples.append(data)

    def rss_kib():
        return int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(proc.pid)]))

    def sample(stop, poll_status=False):
        peak = 0
        next_sample = time.perf_counter() + 30
        with closing(connect()) as client:
            while not stop.is_set():
                rss = rss_kib()
                peak = max(peak, rss)
                if tier and poll_status:
                    samples.append((time.time_ns() // 1000000, rss / 1024))
                    health = json.loads(call(client, "/api/system/status?light=true")[1])
                    info = health["logTiering"]
                    cp = health["storageTiming"].get("checkpoint", {})
                    if cp.get("count") and (not checkpoints or checkpoints[-1]["count"] != cp["count"]):
                        checkpoints.append(dict(count=cp["count"], lastUs=cp["lastUs"],
                                                inputWalBytes=info.get("checkpointInputWalBytes"),
                                                observedMs=samples[-1][0], failures=info["checkpointFailures"]))
                    if args.fixed_seconds and time.perf_counter() >= next_sample:
                        next_sample += 30
                        sample_blocks(client, "load", health)
                        print("progress", json.dumps(dict(
                            searches=len(search_samples), writtenBatches=health["telemetryBatches"],
                            failed=health["failedWrites"], cache=health["emptyLogRanges"]["pageCache"],
                            rssMiB=round(rss / 1024, 2), moved=info["movedRows"],
                            archiveFailures=info["failures"], queue=health["queueDepth"])), flush=True)
                    if not info["running"] and info["movedRows"] > (
                        moves[-1]["movedRows"] if moves else 0
                    ):
                        moves.append(info)
                stop.wait(0.1)
        return round(peak / 1024, 2)

    # A TLS handshake can wait for the entire summary build. Sample independently.
    started = time.perf_counter()
    ready = threading.Event()
    with closing(connect()) as client:
        startup = sampler.submit(sample, ready)
        try:
            for _ in range(1800):
                try:
                    state = json.loads(call(client, "/api/system/status")[1])
                    break
                except OSError:
                    client.close()
                    if proc.poll() is not None:
                        raise RuntimeError("collector exited")
                    time.sleep(0.1)
            else:
                raise RuntimeError("collector not ready")
        finally:
            ready.set()
        ready_ms = (time.perf_counter() - started) * 1000
        startup_peak = startup.result()
        # Keep sampling RSS while validating fixtures and seeding AIOps.
        # Do not poll DuckDB or charge these samples to the timed phase.
        warmup = sampler.submit(sample, warmed)
        sample_blocks(client, "ready", state)
        counts = state["counts"]
        archived = state["emptyLogRanges"]["archive"]["rows"] if args.archive_root else 0
        hot = 1000000 * args.hours - archived
        if args.archive_root:
            assert 0 < archived < 1000000 * args.hours
        if args.application:
            assert (
                counts["applicationLogs"],
                counts["spans"],
                counts["applicationErrors"],
                counts["requestLogs"],
            ) == (hot, 100000 * args.hours, 0, 0)
        else:
            assert (
                counts["requestLogs"],
                counts["applicationErrors"],
                counts["spans"],
            ) == (800000 * args.hours, 200000 * args.hours, 800000 * args.hours)
        params = filters(0, start_ms, end, args.application)[1]
        call(client, SEARCH, params, role=None, expected=401)
        call(client, SEARCH, params, role="ingest", expected=403)
        call(client, SEARCH, params | {"limit": "101"}, expected=400)
        call(client, SEARCH, params | {"cursor": "bad"}, expected=400)
        assert not json.loads(call(client, SEARCH, params, tenant="tenant-b")[1])["logs"]
        _, data, audit_id = call(client, SEARCH, params)
        page = json.loads(data)
        assert len(page["logs"]) == 50 and page["hasMore"]
        second = json.loads(call(client, SEARCH, params | {"cursor": page["nextCursor"]})[1])
        assert len({x["traceId"] for x in page["logs"] + second["logs"]}) == 100
        row = page["logs"][0]
        pair = dict(traceId=row["traceId"], spanId=row["spanId"], kind="all", q="", level="")
        records = json.loads(call(client, SEARCH, params | pair)[1])["logs"]
        if args.application:
            assert len(records) == 8 and {r["level"] for r in records} == {
                "TRACE",
                "DEBUG",
                "INFO",
                "WARN",
                "ERROR",
            }
        else:
            assert len(records) == 2 and {r["kind"] for r in records} == {
                "request",
                "error",
            }
        assert not json.loads(call(client, SEARCH, params | pair, tenant="tenant-b")[1])[
            "logs"
        ]
        assert all(r["service"] == row["service"] for r in records)
        if args.boundary:
            boundary = args.boundary
            assert start_ms + HOUR <= boundary < end
            both = dict(
                kind="application", fromMs=boundary - 30000, toMs=boundary + 90, limit=50
            )
            near = json.loads(call(client, SEARCH, both)[1])
            earlier = json.loads(
                call(client, SEARCH, both | dict(cursor=near["nextCursor"]))[1]
            )
            assert len({x["eventId"] for x in near["logs"] + earlier["logs"]}) == 100
            assert {r["archived"] for r in near["logs"]} == {True, False}
            assert all(r["archived"] for r in earlier["logs"])
            assert not json.loads(call(client, SEARCH, both, tenant="tenant-b")[1])["logs"]
            anchor = {k: near["logs"][0][k] for k in ("kind", "eventId", "timestamp")}
            path = "/api/logs/context"
            call(client, path, anchor, role="ingest", expected=403)
            assert not json.loads(call(client, path, anchor, tenant="tenant-b")[1])["logs"]
            ctx = json.loads(call(client, path, anchor)[1])
            assert len(ctx["logs"]) == 21 and ctx["anchorIndex"] == 10
            assert ctx["logs"][10]["eventId"] == anchor["eventId"]
            assert {r["archived"] for r in ctx["logs"]} == {True, False}
            assert len({(r["service"], r["instance"]) for r in ctx["logs"]}) == 1
            assert [r["timestamp"] for r in ctx["logs"]] == sorted(
                r["timestamp"] for r in ctx["logs"]
            )
            # Stay far enough from the last fixture timestamp for ten successors.
            warm = json.loads(call(client, SEARCH, params | {"toMs": end - 60000})[1])
            anchors = [
                {k: r[k] for k in ("kind", "eventId", "timestamp")}
                for r in near["logs"] + warm["logs"]
            ]
            print("PASS cross-tier search, cursor, context and isolation", flush=True)
        events = args.audit_file.read_text()
        assert params["q"] not in events
        event = next(
            e for e in map(json.loads, events.splitlines()) if e["requestId"] == audit_id
        )
        assert (
            event["tenant"] == "default"
            and event["route"] == SEARCH
            and event["phase"] == "complete"
        )
        print("PASS TLS, auth, audit, isolation, cursor and log pair", flush=True)

    # Measure the same 50 trace IDs without log searches, also over a warm TLS socket.
    ids = [row["traceId"] for row in page["logs"]]

    trace_groups = {"repeat": [], "distinct": []}

    def trace_time(client, i, mixed=False):
        group = "repeat"
        if mixed and i % 2:
            # ApplicationLogSeed hashes "trace-N". Walk the million source
            # traces in a reproducible permutation rather than sampling a page.
            index = (i // 2 * 7919 + 12345) % 1000000
            tid = hashlib.md5(f"trace-{index}".encode(), usedforsecurity=False).hexdigest()
            group = "distinct"
        else:
            tid = ids[(i // 2 if mixed else i) % len(ids)]
        stamp = time.time_ns() // 1000000
        start = time.perf_counter()
        detail = call(client, "/api/traces/" + tid)[1]
        ms = (time.perf_counter() - start) * 1000
        assert json.loads(detail)["traceId"] == tid
        if tier:
            trace_samples.append((stamp, ms))
            if mixed:
                trace_groups[group].append((stamp, ms))
        return ms

    with closing(connect()) as client:
        client.connect()
        idle = [trace_time(client, i) for i in range(50)]
        if args.span_writes:
            call_status = call(client, "/api/system/status?light=true")[1]

    # Optional, isolated AIOps traffic. Give the evaluator real completed
    # minutes even though the large log fixture has a fixed historical clock.
    extra_traces = 0
    ai_times = {"report": [], "evidence": [], "evaluate": []}
    if args.aiops:
        suite = runpy.run_path(str(Path(__file__).with_name("check-anomalies.py")))
        start_minute = int(time.time() // 60)
        seeded_until = start_minute
        rng = random.Random(8931)

        def populate(client, lo, hi):
            nonlocal extra_traces
            for offset in range(lo, hi, 2):
                batch = []
                for minute in range(offset, min(hi, offset + 2)):
                    batch.extend(suite["traces"]("checkout", minute * 60000, minute,
                                                 32, False, False, rng))
                sent = time.perf_counter()
                suite["call"](client, tokens["default"]["ingest"], "/v1/traces", batch)
                if not warmed.is_set():
                    seed_times.append((time.perf_counter() - sent) * 1000)
                extra_traces += len(batch)

        with closing(connect()) as client:
            for day in (3, 2, 1, 0):
                anchor = start_minute - 1440 * day
                populate(client, anchor - 45, anchor + (0 if day == 0 else args.fixed_seconds//60 + 3))
            for metric in suite["METRICS"]:
                call(client, "/api/alerts/rules", suite["rule"]("checkout", metric), role="admin")

    def monitor_aiops():
        nonlocal seeded_until
        with closing(connect()) as client:
            client.connect()
            gate.wait()
            for tick in range(0, fixed, 2):
                if done.wait(max(0, starts[0] + tick - time.perf_counter())):
                    break
                now = int(time.time() // 60)
                populate(client, seeded_until, now)
                seeded_until = now
                for kind, interval in (("report", 2), ("evidence", 10), ("evaluate", 10)):
                    if tick % interval:
                        continue
                    start = time.perf_counter()
                    if kind == "evaluate":
                        call(client, "/api/alerts/evaluate", {}, role="admin")
                    else:
                        path = f"/api/anomalies?service=checkout&endMs={now*60000}"
                        data = json.loads(call(client, path + "&view=" + kind)[1])
                        if kind == "report":
                            assert data["points"][-1]["upperMs"] is not None
                        else:
                            assert data["slowSql"] and data["traces"]
                    ai_times[kind].append((time.perf_counter() - start) * 1000)

    if args.fixed_seconds:
        with closing(connect()) as client:
            initial_status = json.loads(call(client, "/api/system/status?light=true")[1])
            prior = initial_status["storageTiming"]
            sample_blocks(client, "seeded", initial_status)
    trace_samples.clear()
    done = threading.Event()
    starts, completions = [], []
    fixed = args.fixed_seconds
    sequence = itertools.count()
    wall = []

    def begin():
        warmed.set()
        wall.append(time.time_ns() // 1000000)
        starts.append(time.perf_counter())
        if fixed:
            pipe.send(writer_clock())

    gate = threading.Barrier(args.clients + 1 + int(args.aiops), action=begin, timeout=45)

    span_samples = []
    initial_cache = json.loads(call_status)["emptyLogRanges"]["pageCache"] if args.span_writes else None

    def write_spans():
        with closing(connect()) as client:
            while not done.is_set():
                body = helpers["make_trace"](len(span_samples), end * 1000, 8)
                stamp = time.time_ns() // 1000000
                tick = time.perf_counter()
                status, reply, _ = helpers["request"](
                    client, "POST", "/v1/traces", tokens["default"]["ingest"],
                    body, helpers["GZIP_HEADERS"],
                )
                assert status == 200 and reply == b"ok", status
                span_samples.append((stamp, (time.perf_counter() - tick) * 1000))
                done.wait(0.02)

    def write():
        elapsed = []
        with closing(connect()) as client:
            while not done.is_set():
                row = dict(
                    traceId=f"{len(elapsed)+1:032x}",
                    spanId="0000000000000001",
                    method="GET",
                    path="/load",
                    status=200,
                    timestamp=end + len(elapsed) + 1,
                )
                endpoint = "/v1/request-logs"
                if args.application:
                    row = dict(
                        eventId=f"{len(elapsed)+1:064x}",
                        timestamp=row["timestamp"],
                        service="orders",
                        instance="app-1",
                        logger="demo.orders.Worker",
                        level="INFO",
                        message="Background processing",
                    )
                    endpoint = "/v1/application-logs"
                start = time.perf_counter()
                stamp = time.time_ns() // 1000000
                call(client, endpoint, {"entries": [row]}, role="ingest")
                elapsed.append((time.perf_counter() - start) * 1000)
                if tier:
                    write_samples.append((stamp, elapsed[-1]))
                done.wait(0.05)
        return elapsed

    def trace_reads():
        elapsed = []
        with closing(connect()) as client:
            while not done.is_set():
                elapsed.append(trace_time(client, len(elapsed), args.mixed_trace_ids))
                done.wait(0.05 if tier else 0.25)
        return elapsed

    def worker(index):
        times = []
        with closing(connect()) as client:
            client.connect()
            gate.wait()
            for step in (itertools.count() if fixed else range(args.rounds)):
                elapsed = time.perf_counter() - starts[0]
                if fixed and (elapsed >= fixed or done.is_set()):
                    break
                i = next(sequence) if fixed else index + step * args.clients
                name, query = filters(
                    i,
                    start_ms,
                    end,
                    args.application,
                    args.unique_misses,
                )
                origin = "hot"
                group = (i // 8) % 4
                if args.boundary and group < 2:
                    # Guarantee actual cold I/O and mixed result pages, even
                    # when Top-N would otherwise be satisfied by the last minute.
                    if group == 0:
                        origin = "cold"
                        query["toMs"] = str(args.boundary - 1 - i * 45)
                    else:
                        origin = "both"
                        query["toMs"] = str(args.boundary + 110 + i % 53)
                    if name != "noMatch":
                        name = origin + "-" + name
                if tier:
                    if name in cn:
                        query["q"] = cn[name]
                    elif name == "noMatch":
                        query["q"] = "未匹配物流批号" + str(i)
                    if args.segmented:
                        if name == "error":
                            query.update(q="订单失败", match="zh", level="ERROR,FATAL",
                                         service="orders", logger="demo.orders.OrderService",
                                         exclude="region=1 ")
                        elif name == "info":
                            query.update(q="订单步骤", match="zh", level="INFO,DEBUG")
                        elif name == "warnService":
                            query.update(q="库存不足 订单失败", match="any", level="WARN,ERROR")
                        elif name == "background":
                            query.update(q="对账 后台", match="terms", exclude="stage=9 ")
                        elif name == "debug":
                            query.update(q="查询 缓存", match="terms")
                        elif name == "trace":
                            query.update(q="加载上下文", match="zh")
                    if group == 0:
                        query["toMs"] = str(tier + HOUR - 1 - i * 45)
                    elif group == 1:
                        query["toMs"] = str(tier + 3 * HOUR + 85 + i % 60)
                if fixed:
                    delta = int(elapsed * 1000)
                    query.update(fromMs=str(start_ms + delta), toMs=str(end + delta))
                    # A first page must include at least the latest batch known
                    # to be committed at the start of this window.
                    floor = acknowledged.value
                if args.large_vocabulary and i % 64 == 22:
                    # One rare, changing key per 64 requests. The first occurrence
                    # is in the cold or hot tier, the last one is always hot.
                    key = (9173 * (i // 64) + 10321) % 65536
                    name = "hanPair"
                    query = dict(kind="application", fromMs=tier, toMs=end,
                                 limit=50, q=han_pair(key))
                if args.context:
                    name = "context"
                    query = anchors[i % len(anchors)]
                stamp = time.time_ns() // 1000000
                start = time.perf_counter()
                code, raw, _ = call(
                    client,
                    "/api/logs/context" if args.context else SEARCH,
                    query,
                    expected=None,
                )
                times.append((name, code, (time.perf_counter() - start) * 1000))
                if tier:
                    search_samples.append((stamp, times[-1][-1], code))
                    completions.append((time.perf_counter(), times[-1][-1], code))
                if code != 200:
                    continue
                response = json.loads(raw)
                logs = response["logs"]
                if query.get("match") == "zh":
                    assert response["terms"] == {
                        "error": ["订单", "失败"], "info": ["订单", "步骤"],
                        "trace": ["加载", "上下文"],
                    }[name]
                if args.context:
                    assert response["anchorIndex"] == 10 and len(logs) == 21
                    assert logs[10]["eventId"] == query["eventId"]
                    assert len({(r["service"], r["instance"]) for r in logs}) == 1
                    assert len({r["eventId"] for r in logs}) == 21
                    assert [r["timestamp"] for r in logs] == sorted(
                        r["timestamp"] for r in logs
                    )
                    continue
                assert len(logs) == (0 if name == "noMatch" else 50)
                assert response["hasMore"] == bool(logs)
                if name == "hanPair":
                    last = key + 65536 if key < 34464 else key
                    expected_start = tier + last * 360
                    assert [r["timestamp"] for r in logs] == [
                        expected_start + i // 10 * 36 + i % 10 * 3 for i in range(99, 49, -1)
                    ]
                if fixed and name in ("recent", "info") and 0 < floor <= int(query["toMs"]):
                    assert logs[0]["timestamp"] >= floor, (name, floor, logs[0]["timestamp"])
                if tier and logs:
                    assert len({r["eventId"] for r in logs}) == len(logs)
                if args.boundary and logs:
                    assert {r["archived"] for r in logs} == (
                        {"hot": {False}, "cold": {True}, "both": {True, False}}[origin]
                    )
                for row in logs:
                    assert int(query["fromMs"]) <= row["timestamp"] <= int(query["toMs"])
                    if args.application:
                        assert row["kind"] == "application"
                        message = row["message"]
                        words = response.get("terms") or (
                            query["q"].split() if "match" in query else [query.get("q", "")]
                        )
                        test = any if query.get("match") == "any" else all
                        assert test(word in message for word in words)
                        if "exclude" in query:
                            assert query["exclude"] not in message
                        if "logger" in query:
                            assert query["logger"] == row["logger"]
                        assert row["link"] == ("matched" if row["traceId"] else "unlinked")
                        if "level" in query:
                            assert row["level"] in query["level"].split(",")
                        if "service" in query:
                            assert query["service"] == row["service"]
                        if name == "background":
                            assert not row["traceId"]
                        continue
                    assert row["link"] == "matched"
                    if name in ("message", "messageAll"):
                        assert row["kind"] == "error" and query["q"] in row["message"]
                    if name == "path500":
                        assert row["status"] == 500 and query["q"] in row["path"]
        return times

    fixed_run = (fixed_writer(port, out / "tls/ca.pem", tokens["default"]["ingest"],
                              end, fixed, args.batch_hz) if fixed else nullcontext())
    with fixed_run as child, ThreadPoolExecutor(max_workers=args.clients + 4) as pool:
        rss = pool.submit(sample, done, True)
        tracer = pool.submit(trace_reads)
        if args.aiops:
            monitor = pool.submit(monitor_aiops)
        if fixed:
            pipe, process, acknowledged = child
        else:
            writer = pool.submit(write)
            if args.span_writes:
                span_writer = pool.submit(write_spans)
        try:
            work = [pool.submit(worker, i) for i in range(args.clients)]
            gate.wait()
            if fixed:
                stages, writer_start, pauses = receive_writes(pipe, process, fixed + 60)
            rows = [row for job in work for row in job.result()]
            seconds = time.perf_counter() - starts[0]
        finally:
            done.set()
        if fixed:
            delays = []
            for name, samples_out in (("logs", write_samples), ("spans", span_samples)):
                timed = sorted(stages[name], key=lambda row: row[1])
                if len(timed) != fixed * args.batch_hz or any(
                    row[1] != i * 1000 // args.batch_hz for i, row in enumerate(timed)
                ):
                    raise RuntimeError(f"{name}: missing or duplicate scheduled batches")
                samples_out.extend((wall[0] + offset, elapsed) for elapsed, offset, *_ in timed)
                delays.extend((row[4] - row[2]) * 1000 for row in timed)
            writes = [ms for _, ms in write_samples]
        else:
            if args.span_writes:
                span_writer.result()
            writes = writer.result()
        if args.aiops:
            monitor.result()
        traces = tracer.result()
        peak = rss.result()
    with closing(connect()) as client:
        state = json.loads(call(client, "/api/system/status")[1])
        sample_blocks(client, "end", state)
        if args.sample_blocks:
            # Observe ordinary idle maintenance without forcing a checkpoint.
            # Keep this cost out of search QPS and the timed write distribution.
            stop_idle = threading.Event()
            idle_rss = sampler.submit(sample, stop_idle)
            try:
                until = time.monotonic() + 15
                quiet = state
                while (quiet["logTiering"]["deferredMergeCycles"] and block_samples[-1]["walBytes"]
                       and time.monotonic() < until):
                    time.sleep(0.25)
                    quiet = json.loads(call(client, "/api/system/status?light=true")[1])
                sample_blocks(client, "idle", quiet)
            finally:
                stop_idle.set()
        if tier:
            lifecycle = state["logTiering"]
            print("Tier state", lifecycle, flush=True)
            probe = dict(kind="application", fromMs=tier, toMs=end, q="小时切换核验", limit=50)
            events = json.loads(call(client, SEARCH, probe)[1])["logs"]
            assert (
                len(events) == args.hours and len({r["eventId"] for r in events}) == args.hours
            )
            assert not json.loads(call(client, SEARCH, probe, tenant="tenant-b")[1])["logs"]
            assert sum(r["archived"] for r in events) == lifecycle["movedRows"] // 1000000
            # Sparse substring present in every hour. Compare separately after
            # the 32-client phase, without mixing these timings into throughput.
            sparse = []
            expected_ids = {r["eventId"] for r in events}
            # Use an increasing end time so no previous first page covers this probe.
            for i in range(15):
                sparse_query = dict(probe, toMs=end + 1 + i)
                tick = time.perf_counter()
                hits = json.loads(call(client, SEARCH, sparse_query)[1])["logs"]
                sparse.append((time.perf_counter() - tick) * 1000)
                assert len(hits) == 10 and {r["eventId"] for r in hits} == expected_ids
            if args.large_vocabulary:
                # Uncached, disjoint keys beyond the original 8192 term cap.
                pair_ms = []
                for key in range(40000, 60000, 1000):
                    tick = time.perf_counter()
                    hits = json.loads(call(client, SEARCH, dict(
                        probe, q=han_pair(key), limit=100
                    ))[1])
                    pair_ms.append((time.perf_counter() - tick) * 1000)
                    assert not hits["hasMore"]
                    assert [r["timestamp"] for r in hits["logs"]] == [
                        tier + key * 360 + i // 10 * 36 + i % 10 * 3 for i in range(99, -1, -1)
                    ]
            diagnostics = json.loads(call(client, "/api/system/status?storage=true")[1])
            archived = state["emptyLogRanges"]["archive"]["rows"]
            hot -= archived
    success = [ms for _, code, ms in rows if code == 200]
    result = dict(
        clients=args.clients,
        profile=args.profile,
        duckdbMemoryMB=args.duckdb_mb,
        duckdbThreads=args.duckdb_threads,
        application=args.application,
        uniqueMisses=args.unique_misses,
        writerWarmup=state.get("writerWarmup"),
        emptyRanges=state.get("emptyLogRanges"),
        fixtureLogs=1000000 * args.hours,
        archiveRows=archived,
        boundaryMs=args.boundary,
        windowHours=args.window,
        elapsedSeconds=round(seconds, 3),
        idleTraceReads=summary(idle),
        startupSampleRssMiB=startup_peak,
        warmupSampleRssMiB=warmup.result(),
        readyMs=round(ready_ms, 2),
        total=len(rows),
        ok=len(success),
        codes={code: sum(c == code for _, c, _ in rows) for code in {x[1] for x in rows}},
        qps=round(len(success) / seconds, 2),
        latency=summary(success),
        byKind={
            name: summary([ms for k, c, ms in rows if k == name and c == 200])
            for name in sorted({r[0] for r in rows})
        },
        peakRssMiB=peak,
        concurrentWrites=summary(writes),
        concurrentTraceReads=summary(traces),
        logAdmission=state["logSearchAdmission"],
        finalCounts=state["counts"],
        queue={
            k: state[k]
            for k in (
                "queueDepth",
                "queueDepthPeak",
                "failedWrites",
                "rejectedWrites",
                "rolledBackBatches",
            )
        },
        admission=state["queryAdmission"],
    )
    if tier:
        if args.large_vocabulary:
            result["highCardinalityChinese"] = summary(pair_ms)
        if args.span_writes:
            n = len(span_samples) * (4 if fixed else 1)
            if fixed:
                result["fixed"] = dict(seconds=fixed, batchesPerSecondPerStream=args.batch_hz,
                    collectorPid=proc.pid, queryPid=os.getpid(), writerPid=process.pid,
                    writerExitCode=process.exitcode,
                    writeStages={name: stage_summary(timed) for name, timed in stages.items()},
                    logsPerBatch=32, spansPerBatch=32, startDelay=summary(delays),
                    logsPerSecond=round(len(writes)*32/seconds, 2),
                    telemetryBatches=state["telemetryBatches"], timing=state["telemetryTiming"],
                    rollingHits=state["emptyLogRanges"]["pageCache"].get("rollingHits", 0)
                        - initial_cache.get("rollingHits", 0),
                    storageTiming=state["storageTiming"])
                # Process-lifetime maxima can come from initialization. Record
                # counts separately for the concurrent read/write interval.
                result["fixed"]["auditSeparateDevice"] = args.audit_file.stat().st_dev != out.stat().st_dev
                result["fixed"]["warmupMs"] = round((starts[0]-started)*1000-ready_ms, 2)
                if seed_times:
                    result["fixed"]["seedWrites"] = dict(summary(seed_times), maxMs=round(max(seed_times), 2))
                if block_samples:
                    result["idleSampleRssMiB"] = idle_rss.result()
                    for block in block_samples:
                        block["offsetMs"] = block.pop("observedMs")-wall[0]
                    result["fixed"]["blockSamples"] = block_samples
                result["fixed"]["beforeLoad"] = {k: prior[k] for k in
                    ("checkpoint", "writeRows", "commit") if k in prior}
                seed_cp = initial_status.get("writerWarmup", {}).get("indexCheckpoint")
                final_cp = state.get("writerWarmup", {}).get("indexCheckpoint")
                if seed_cp and final_cp:
                    result["fixed"]["beforeLoad"]["indexCheckpoint"] = seed_cp
                    result["fixed"]["loadIndexCheckpoints"] = final_cp["count"] - seed_cp["count"]
                result["fixed"]["writeStalls"] = stall_windows(
                    state.get("writeStalls", {}), wall[0], write_samples, span_samples)
                result["fixed"]["checkpointSamples"] = [
                    dict(item, observedMs=item["observedMs"]-wall[0]) for item in checkpoints
                    if item["count"] > prior.get("checkpoint", {}).get("count", 0)]
                result["fixed"]["phaseTiming"] = {
                    k: {field: sample[field]-prior[k][field] for field in ("count", "totalUs", "over20ms")
                        if field in sample}
                    for k, sample in state["storageTiming"].items() if isinstance(sample, dict)
                }
                result["intervals"] = []
                for sec in range(0, fixed, 60):
                    lo = wall[0] + sec * 1000
                    hi = lo + min(60, fixed - sec) * 1000
                    result["intervals"].append(dict(
                        startSec=sec,
                        searches=summary([ms for ts, ms, c in search_samples if lo <= ts < hi and c == 200]),
                        logs=summary([ms for ts, ms in write_samples if lo <= ts < hi]),
                        spans=summary([ms for ts, ms in span_samples if lo <= ts < hi]),
                        peakMiB=round(max((v for ts, v in samples if lo <= ts < hi), default=0), 2)))
            assert n and state["counts"]["spans"] == 1000000 + n * 8 + extra_traces * 2
            assert state["counts"]["traces"] == 1000000 + n + extra_traces
            result["spanWrites"] = summary([ms for _, ms in span_samples])
            result["spansPerSecond"] = round(n * 8 / seconds, 2)
            page = state["emptyLogRanges"]["pageCache"]
            hits, misses = (page[k] - initial_cache[k] for k in ("hits", "misses"))
            result["pageReuse"] = dict(hits=hits, misses=misses,
                                       percent=round(100 * hits / max(1, hits + misses), 2))
        result["segmented"] = args.segmented
        if len(completions) >= 3200:
            first = sorted(completions)[:3200]
            timings = [ms for _, ms, code in first if code == 200]
            result["first3200"] = dict(
                qps=round(len(timings) / (first[-1][0] - starts[0]), 2),
                latency=summary(timings),
            )
        result["sparseChinese"] = summary(sparse)
        result["storage"] = diagnostics.get("logStorage")
        result["index"] = diagnostics["emptyLogRanges"]["summary"]
        result["moves"] = moves
        result["tiering"] = lifecycle
        result["phases"] = {}
        if moves:

            def phase(ts):
                if ts < moves[0]["startedMs"]:
                    return "before"
                if ts >= moves[-1]["finishedMs"]:
                    return "after"
                if any(m["startedMs"] <= ts < m["finishedMs"] for m in moves):
                    return "during"
                return "between"

            for tag in ("before", "during", "between", "after"):
                result["phases"][tag] = dict(
                    searches=summary(
                        [ms for ts, ms, c in search_samples if phase(ts) == tag and c == 200]
                    ),
                    errors=sum(c != 200 for ts, ms, c in search_samples if phase(ts) == tag),
                    trace=summary([ms for ts, ms in trace_samples if phase(ts) == tag]),
                    spanWrites=summary([ms for ts, ms in span_samples if phase(ts) == tag]),
                    write=summary([ms for ts, ms in write_samples if phase(ts) == tag]),
                    peakMiB=round(
                        max((v for ts, v in samples if phase(ts) == tag), default=0), 2
                    ),
                )
            if fixed:
                if args.mixed_trace_ids:
                    result["traceGroups"] = {
                        name: dict(full=summary([ms for _, ms in samples]),
                                   during=summary([ms for ts, ms in samples if phase(ts) == "during"]))
                        for name, samples in trace_groups.items()
                    }
                if "traceDetailCache" in state:
                    cache = state["traceDetailCache"].copy()
                    for key in ("hits", "misses"):
                        cache[key] -= initial_status["traceDetailCache"][key]
                    result["traceDetailCache"] = cache
                # Keep the full wall-clock phases above. Also expose any
                # backlog after publication and the worst individual hour.
                def window(lo, hi):
                    return dict(
                        logs=summary([ms for ts, ms in write_samples if lo <= ts < hi]),
                        spans=summary([ms for ts, ms in span_samples if lo <= ts < hi]),
                        trace=summary([ms for ts, ms in trace_samples if lo <= ts < hi]),
                    )

                for move in moves:
                    lo, hi = move["startedMs"], move["finishedMs"]
                    move["during"] = window(lo, hi)
                    move["writeStages"] = {
                        name: stage_summary([r for r in timed if lo <= wall[0] + r[1] < hi])
                        for name, timed in stages.items()
                    }
                    move["after5s"] = window(hi, hi + 5000)
                    # Keep the original gate on the whole archive. Classify
                    # requests by start time to localize stalls within it.
                    timing = move.get("lastMove", {})
                    start = timing.get("publishStartMs", 0)
                    end = timing.get("publishEndMs", 0)
                    if lo <= start <= end <= hi:
                        move["stages"] = {
                            "beforePublish": window(lo, start),
                            "publish": window(start, end),
                            "afterPublish": window(end, hi),
                        }
                result["archiveAndRecovery"] = {
                    label: summary([ms for ts, ms in data if any(
                        m["startedMs"] <= ts < m["finishedMs"] + 5000 for m in moves
                    )])
                    for label, data in (("logs", write_samples), ("spans", span_samples))
                }
                # Identify the slowest scheduled request, even when its receipt
                # fell outside the corresponding archive or checkpoint window.
                result["worstBatch"] = {}
                for label, data in (("logs", write_samples), ("spans", span_samples)):
                    ts, ms = max(data, key=lambda item: item[1])
                    result["worstBatch"][label] = dict(
                        startOffsetMs=ts-wall[0], receiptOffsetMs=round(ts-wall[0]+ms, 2),
                        phase=phase(ts), elapsedMs=round(ms, 2))
                # Bound the report, keeping at least the slowest batch in each
                # stream even if all scheduled requests met the latency target.
                result["fixed"]["slowBatches"] = {}
                for name, timed in stages.items():
                    detail = []
                    for elapsed, offset, due, awake, sending, received in sorted(timed, reverse=True)[:32]:
                        if detail and elapsed < 100:
                            break
                        gc_ms = sum(max(0, min(received, stop) - max(due, begin)) * 1000
                                    for begin, stop, _ in pauses)
                        detail.append(dict(startOffsetMs=offset, phase=phase(wall[0] + offset),
                            elapsedMs=round(elapsed, 3), wakeDelayMs=round((awake-due)*1000, 3),
                            prepareMs=round((sending-awake)*1000, 3),
                            requestMs=round((received-sending)*1000, 3), clientGcOverlapMs=round(gc_ms, 3)))
                    result["fixed"]["slowBatches"][name] = dict(
                        atLeast100Ms=sum(t[0] >= 100 for t in timed), samples=detail)
                result["fixed"]["clientGcPauses"] = [
                    dict(startOffsetMs=round((begin-writer_start)*1000, 3),
                         elapsedMs=round((stop-begin)*1000, 3), generation=generation)
                    for begin, stop, generation in pauses]
                result["worstScheduledMs"] = {
                    label: round(max(ms for _, ms in data), 2)
                    for label, data in (("logs", write_samples), ("spans", span_samples))
                }
    if args.aiops:
        result["aiops"] = {kind: summary(values) for kind, values in ai_times.items()}
        result["aiops"]["seedTraces"] = extra_traces
    result["diskGuard"] = state.get("diskGuard")
    (out / "result.json").write_text(json.dumps(result, indent=2))
    print(json.dumps(result), flush=True)
    if tier:
        assert lifecycle["failures"] == 0 and lifecycle["movedRows"] == archived == 3000000
        assert len(moves) == 3 and result["phases"]["after"]["searches"]["n"] > 0
    assert (
        traces
        and writes
        and state["counts"]["applicationLogs" if args.application else "requestLogs"]
        == (hot if args.application else 800000 * args.hours) + len(writes) * (32 if fixed else 1)
    )
    assert len(success) == len(rows) and not any(
        v for k, v in result["queue"].items() if k != "queueDepthPeak"
    )
    check_limits(result, args.max_archive_write_p95_ms, args.max_rss_mib, args.max_write_p99_ms,
                 args.max_minute_write_p99_ms, args.max_archive_write_p99_ms)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    if not __debug__:
        parser.error("benchmark checks require assertions")
    for name in ("binary", "fixture", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--profile", choices=("demo", "expanded"), default="demo")
    parser.add_argument(
        "--duckdb-mb", type=int, help="Shared DuckDB budget in MB for both tenants"
    )
    parser.add_argument("--duckdb-threads", type=int, help="Shared DuckDB threads for two tenants")
    parser.add_argument("--clients", type=int, default=32)
    parser.add_argument("--rounds", type=int, default=10)
    parser.add_argument(
        "--hours", type=int, default=1, help="hours in seed, one million logs per hour"
    )
    parser.add_argument("--window", type=int, help="query last N hours (default: whole seed)")
    parser.add_argument(
        "--application",
        action="store_true",
        help="use ApplicationLogSeed fixture and only application logs",
    )
    parser.add_argument(
        "--unique-misses",
        action="store_true",
        help="vary the absent keyword on each application query",
    )
    parser.add_argument(
        "--cache-kib", type=int, help="Per-tenant log page cache in KiB, 0 disables"
    )
    parser.add_argument(
        "--segmented", action="store_true", help="Exercise Chinese and combined tier queries"
    )
    parser.add_argument("--hint-hours", type=int, choices=range(25), default=0)
    parser.add_argument(
        "--archive-root", type=Path, help="disjoint UTC partitions under ROOT/default"
    )
    parser.add_argument(
        "--boundary", type=int, help="first hot ms, force 1/4 cold and 1/4 mixed pages"
    )
    parser.add_argument(
        "--context",
        action="store_true",
        help="measure context requests instead of search (requires --boundary)",
    )
    parser.add_argument(
        "--tier-start-ms",
        type=int,
        help="10h bilingual auto-tier fixture, UTC-aligned epoch ms",
    )
    parser.add_argument("--span-writes", action="store_true",
                        help="Continuously write 8-span gzip traces alongside log ingestion")
    parser.add_argument("--large-vocabulary", action="store_true",
                        help="Use ApplicationLogSeed --large-vocabulary Chinese queries")
    parser.add_argument("--sample-blocks", action="store_true",
                        help="Sample embedded DuckDB block allocation at startup, every 30s, at end and after up to 15s idle")
    parser.add_argument("--fixed-seconds", type=int, default=0,
                        help="Roll a ten-hour window and issue paired batches on a fixed clock")
    parser.add_argument("--batch-hz", type=int, default=10, help="Fixed batches/s per stream")
    parser.add_argument("--tier-interval", type=int, default=7, help="Seconds between tier checks")
    parser.add_argument("--max-archive-write-p95-ms", type=int,
                        help="Require both fixed-rate streams' aggregate archive P95 below this value")
    parser.add_argument("--max-write-p99-ms", type=int,
                        help="Require each full fixed-rate stream P99 below this value")
    parser.add_argument("--max-minute-write-p99-ms", type=int,
                        help="Check both streams in every minute, including a partial final minute")
    parser.add_argument("--max-archive-write-p99-ms", type=int,
                        help="Check both streams in each archive window and across all windows combined")
    parser.add_argument("--max-rss-mib", type=int,
                        help="Require sampled Collector RSS at startup and under load below this value")
    parser.add_argument("--mixed-trace-ids", action="store_true",
                        help="Alternate repeated trace IDs with distinct ApplicationLogSeed traces")
    parser.add_argument("--trace-cache-kib", type=int, default=1024,
                        help="Embedded trace detail cache per tenant, 0 disables")
    parser.add_argument("--aiops", action="store_true",
                        help="add daily history, two adaptive rules, report and evidence queries")
    parser.add_argument("--audit-dir", type=Path, help="New private directory for isolated audit I/O")
    args = parser.parse_args()
    if args.mixed_trace_ids and not (args.fixed_seconds and args.application and args.hours == 10):
        parser.error("--mixed-trace-ids needs a fixed run with a ten-hour application fixture")
    if not 0 <= args.trace_cache_kib <= 4096:
        parser.error("--trace-cache-kib must be between 0 and 4096")
    if args.sample_blocks and not args.fixed_seconds:
        parser.error("--sample-blocks needs --fixed-seconds")
    if args.aiops and not args.fixed_seconds:
        parser.error("--aiops needs --fixed-seconds")
    if args.max_archive_write_p95_ms is not None and (
        not args.fixed_seconds or args.max_archive_write_p95_ms <= 0
    ):
        parser.error("--max-archive-write-p95-ms needs a positive limit and --fixed-seconds")
    for option in ("max_write_p99_ms", "max_minute_write_p99_ms", "max_archive_write_p99_ms"):
        limit = getattr(args, option)
        if limit is not None and (not args.fixed_seconds or limit <= 0):
            parser.error(f"--{option.replace('_', '-')} needs a positive limit and --fixed-seconds")
    if args.max_rss_mib is not None and args.max_rss_mib <= 0:
        parser.error("--max-rss-mib must be positive")
    if args.fixed_seconds and (not args.span_writes or not 1 <= args.fixed_seconds <= 3600
                               or not 1 <= args.batch_hz <= 100):
        parser.error("fixed load needs --span-writes, 1..3600 seconds and 1..100 batches/s")
    if not 1 <= args.tier_interval <= 86400:
        parser.error("invalid tier interval")
    if (args.span_writes or args.large_vocabulary) and not args.tier_start_ms:
        parser.error("mixed span writes and large vocabulary require --tier-start-ms")
    if args.duckdb_threads is None:
        args.duckdb_threads = 8 if args.profile == "expanded" else 4
    if not 2 <= args.duckdb_threads <= 128:
        parser.error("--duckdb-threads must be in 2..128")
    if args.duckdb_mb is None:
        args.duckdb_mb = 1024 if args.profile == "expanded" else 512
    if not 128 <= args.duckdb_mb <= 1048576:
        parser.error("--duckdb-mb must be in 128..1048576")
    if args.cache_kib is not None and not 0 <= args.cache_kib <= 16384:
        parser.error("--cache-kib must be in 0..16384")
    if args.segmented and not args.tier_start_ms:
        parser.error("--segmented requires --tier-start-ms")
    if args.tier_start_ms and (
        not args.application
        or args.archive_root
        or args.hours != 10
        or args.window not in (10, None)
        or args.tier_start_ms % HOUR
    ):
        parser.error(
            "--tier-start-ms needs 10 full UTC hours, --application and no preloaded archive"
        )
    if args.context and not args.boundary:
        parser.error("context load requires --boundary")
    if (args.archive_root and not args.application) or (
        args.boundary and not args.archive_root
    ):
        parser.error("archive needs --application and boundary needs --archive-root")
    if args.window is None:
        args.window = args.hours
    if not 1 <= args.window <= args.hours <= 10:
        parser.error("expected 1 <= window <= hours <= 10")
    if not (
        1 <= args.clients <= 128
        and 1 <= args.rounds
        and (args.clients + 1) * args.rounds < 79000
    ):
        parser.error("invalid clients or rounds")
    out = args.output.resolve()
    out.mkdir(mode=0o700)
    if args.audit_dir:
        args.audit_dir.mkdir(mode=0o700)
    args.audit_file = (args.audit_dir or out).resolve() / "audit.jsonl"
    if Path(str(args.fixture) + ".wal").exists():
        raise RuntimeError("fixture writer must be closed")
    target = out / "mini-apm.duckdb"
    # APFS copy-on-write avoids writing multi-GB test copies to the same SSD.
    if (
        os.uname().sysname != "Darwin"
        or subprocess.run(
            ["cp", "-c", args.fixture.resolve(), target], stderr=subprocess.DEVNULL
        ).returncode
    ):
        shutil.copyfile(args.fixture, target)
    tls = out / "tls"
    helpers["certificates"](tls)
    tokens = helpers["credentials"](out)
    trust = ssl.create_default_context(cafile=str(tls / "ca.pem"))
    env = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}
    # Demo uses the same shared budgets as the local two-tenant collector.
    expanded = args.profile == "expanded"
    env.update(
        MINI_TENANT_CONFIG=str(out / "tenants.json"),
        MINI_TLS_CERT_FILE=str(tls / "server.pem"),
        MINI_TLS_KEY_FILE=str(tls / "server.key"),
        MINI_AUDIT_LOG=str(args.audit_file),
        MINI_BIND_ADDRESS="127.0.0.1",
        MINI_HTTP_WORKERS=str(2 * args.clients) if expanded else "16",
        MINI_DUCKDB_MEMORY_MB=str(args.duckdb_mb),
        MINI_DUCKDB_THREADS=str(args.duckdb_threads),
        MINI_QUERY_CONNECTIONS="2",
        MINI_LOG_HINT_HOURS=str(args.hint_hours),
        MINI_TRACE_CACHE_KIB=str(args.trace_cache_kib),
        MINI_RETENTION_HOURS="0",
    )
    if args.cache_kib is not None:
        env["MINI_LOG_PAGE_CACHE_KIB"] = str(args.cache_kib)
    if args.tier_start_ms:
        root = out / "auto"
        root.mkdir(mode=0o700)
        hot_hours = int(time.time() // 3600) - args.tier_start_ms // HOUR - 3
        assert hot_hours >= 7
        env.update(
            MINI_LOG_HOT_HOURS=str(hot_hours),
            MINI_LOG_ARCHIVE_ROOT=str(root),
            MINI_LOG_TIER_INTERVAL_SECONDS=str(args.tier_interval),
        )
    if args.archive_root:
        env["MINI_LOG_ARCHIVE_ROOT"] = str(args.archive_root.resolve())
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    def connect():
        return HTTPSConnection("127.0.0.1", port, context=trust, timeout=30)

    with (out / "collector.log").open("wb") as log:
        proc = subprocess.Popen(
            [args.binary.resolve(), str(port), out], env=env, stdout=log, stderr=log
        )
        try:
            warmed = threading.Event()
            with ThreadPoolExecutor(max_workers=1) as sampler:
                try:
                    exercise(args, proc, connect, tokens, out, sampler, warmed, port)
                finally:
                    warmed.set()
        finally:
            proc.terminate()
            proc.wait(timeout=30)


if __name__ == "__main__":
    main()
