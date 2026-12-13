#!/usr/bin/env python3
"""Compare two local demo-order JVMs, with and without the Java probe, against the same demo-stock."""
import argparse
from bisect import bisect_left
from contextlib import ExitStack
import json
import os
import re
from pathlib import Path
import shutil
import socket
import statistics
import struct
import subprocess
import time
from urllib.error import HTTPError
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]


def available_port(port=0):
    with socket.socket() as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(("127.0.0.1", port))
        return sock.getsockname()[1]


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def get(port, path):
    with urlopen(f"http://127.0.0.1:{port}/{path}", timeout=12) as response:
        return json.load(response)


def wait(check, description):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except OSError:
            pass
        time.sleep(.6)
    raise TimeoutError(description)


def cpu_ms(processes):
    """Cumulative user + system time. ps precision depends on the host OS."""
    ids = {proc.pid: name for name, proc in processes.items()}
    rows = subprocess.check_output(["ps", "-p", ",".join(map(str, ids)), "-o", "pid=,time="], text=True)
    result = {}
    for row in rows.splitlines():
        pid, cpu = row.split()
        seconds = 0
        for field in cpu.split(":"):
            seconds = seconds * 60 + float(field)
        result[ids[int(pid)]] = round(seconds * 1000)
    if len(result) != len(ids):
        raise RuntimeError("A benchmark process exited early")
    return result


def gc_pauses(log, offset):
    with log.open("rb") as stream:
        stream.seek(offset)
        pauses = [float(ms) for ms in re.findall(rb"Pause .+? ([0-9.]+)ms", stream.read())]
    return dict(count=len(pauses), totalMs=round(sum(pauses), 3), maxMs=max(pauses, default=0))


def tail_overlap(timeline, logs, expected):
    """Same-host HotSpot timenanos and LoadGen.nanoTime. Correlation is not causation."""
    raw = timeline.read_bytes()
    if len(raw) != expected * 16:
        raise ValueError("Missing timed request intervals")
    rows = sorted(struct.iter_unpack(">qq", raw), key=lambda pair: pair[1], reverse=True)
    if rows[-1][1] <= 0:
        raise ValueError("Invalid request duration")
    begin = min(t for t, _ in rows)
    end = max(t + duration for t, duration in rows)
    tail = max(1, (expected + 99) // 100)
    any_pause = set()
    summary = {"tailRequests": tail, "timedRequests": expected}
    # Clock domains must match. The load process exists only for this segment.
    clocks = re.findall(rb"^\[(-?\d+)ns\]", logs["load"].read_bytes(), re.M)
    if not clocks or not 0 <= begin - int(clocks[0]) <= 120_000_000_000:
        raise RuntimeError("LoadGen and HotSpot GC clocks do not match")
    for name, path in logs.items():
        pauses = []
        for stop, milliseconds in re.findall(rb"^\[(-?\d+)ns\].*?Pause .+? ([0-9.]+)ms", path.read_bytes(), re.M):
            right = int(stop)
            left = right - round(float(milliseconds) * 1_000_000)
            if right > begin and left < end:
                pauses.append((left, right))
        # Pause times are rounded and can occasionally overlap.
        starts = []
        ends = []
        for left, right in sorted(pauses):
            starts.append(left)
            ends.append(max(ends[-1], right) if ends else right)
        hit = set()
        for i, (t, duration) in enumerate(rows):
            j = bisect_left(starts, t + duration) - 1
            if j >= 0 and ends[j] > t:
                hit.add(i)
        summary[name] = dict(pauses=len(pauses), affected=len(hit), tailAffected=sum(i < tail for i in hit))
        any_pause.update(hit)
    summary["anyAffected"] = len(any_pause)
    summary["tailAnyAffected"] = sum(i < tail for i in any_pause)
    return summary


def exercise(args, stack):
    # demo-order uses this fixed upstream. Never replace an existing service.
    stock = available_port(8082)
    out = args.output.resolve()
    out.mkdir(mode=0o700, parents=True)
    subprocess.run(["javac", "--release", "17", "-d", out, ROOT/"scripts/LoadGen.java"], check=True)
    environment = {k: v for k, v in os.environ.items() if not k.startswith("MINI_")}

    def launch(name, cmd, **extra):
        log = stack.enter_context((out/f"{name}.log").open("w"))
        proc = subprocess.Popen(cmd, env={**environment, **extra}, stdout=log, stderr=log)
        stack.callback(stop, proc)
        return proc

    storage = available_port()
    collector = launch("collector", [args.binary.resolve(), str(storage), out], MINI_WRITE_FLUSH_MS="0",
           MINI_DUCKDB_MEMORY_MB="256", MINI_DUCKDB_THREADS="2", MINI_BIND_ADDRESS="127.0.0.1")
    wait(lambda: get(storage, "api/system/status"), "collector startup")
    agent = out/"agent"
    agent.mkdir()
    for path in (ROOT/"dist/agent").glob("*.jar"):
        shutil.copy2(path, agent)
    shutil.copytree(ROOT/"dist/agent/lib", agent/"lib")
    (agent/"agent.conf").write_text(f"collector.url=http://127.0.0.1:{storage}\nmetric.interval.ms=1000\n"
                                     f"sampling.rate=0.1\nbatch.size={1 if args.single else 200}\n")

    if args.batch_wait_ms is not None:
        with (agent/"agent.conf").open("a") as config:
            config.write(f"trace.batch.wait.ms={args.batch_wait_ms}\n")

    def demo(label, port):
        name = "demo-stock" if label == "stock" else "demo-order"
        cmd = ["java", "-Dhttp.maxConnections=32", "-XX:ActiveProcessorCount=4", "-Xmx128m", "-XX:+UseG1GC"]
        if args.diagnostics:
            cmd.append(f"-Xlog:gc:file={out}/{label}-gc.log:timenanos:filecount=0")
        if label == "probe":
            cmd.append(f"-javaagent:{agent}/mini-bootstrap.jar=sample-order")
        proc = launch(label, cmd + ["-jar", ROOT/f"demo/{name}/target/{name}.jar",
                                   "--server.address=127.0.0.1", f"--server.port={port}"])
        def ready():
            if proc.poll() is not None:
                raise RuntimeError(f"{label} stopped, check the application log")
            return get(port, "api/health")["ok"]
        wait(ready, f"{label} startup")
        return proc

    upstream = demo("stock", stock)
    ports, apps = {}, {}
    for label in ("plain", "probe"):
        ports[label] = available_port()
        apps[label] = demo(label, ports[label])

    def load(label, total, workers, warmup, segment=None):
        cmd = ["java", "-Xmx64m", "-XX:ActiveProcessorCount=4"]
        if segment:
            cmd.extend([f"-Xlog:gc:file={out}/{segment}-gc.log:timenanos:filecount=0",
                        f"-Dmini.load.timeline={out}/{segment}.bin"])
        stdout = subprocess.check_output(cmd + ["-cp", out, "LoadGen",
                                                f"http://127.0.0.1:{ports[label]}/api/orders/1",
                                                str(total), str(workers), str(warmup)], text=True)
        return json.loads(stdout.splitlines()[-1])

    load("probe", 200, 4, 0)
    for _ in range(5):
        try:
            get(ports["probe"], "api/orders/1?fail=1")
            raise AssertionError("expected HTTP 500")
        except HTTPError as error:
            assert error.code == 500
    for _ in range(3):
        assert get(ports["probe"], "api/orders/1?slow=1")["id"] == 1

    def sampled():
        rows = [r for r in get(storage, "api/traces?service=sample-order&limit=500")["traces"]
                if "api/orders/" in r["rootName"]]
        errors = sum(r["error"] for r in rows)
        slow = sum(not r["error"] and r["durationMicros"] >= 800000 for r in rows)
        if errors == 5 and slow >= 3:
            return dict(normalRetained=len(rows)-slow-errors, errors=errors, slow=slow)

    def drained():
        start = time.monotonic()
        after = int(time.time()*1000)

        def fresh():
            for snapshot in get(storage, "api/metrics?service=sample-order&limit=5")["snapshots"]:
                values = {m["name"]: m["value"] for m in snapshot["metrics"] if m["name"].startswith("agent.export.")}
                if snapshot["timestamp"] > after and values.get("agent.export.pending") == 0:
                    return values
        values = wait(fresh, "fresh metrics with empty export queue")
        assert all(v == 0 for k, v in values.items() if k.startswith("agent.export.dropped")), values
        return dict(observedDrainSeconds=round(time.monotonic()-start, 2), metrics=values)

    report = dict(single=args.single, batchWaitMs=args.batch_wait_ms, diagnostics=args.diagnostics,
                  sample=wait(sampled, "sampled errors and slow traces"), plain=[], probe=[])
    for label in ("plain", "probe"):
        load(label, 15000, 16, 0)
    drained()
    for label in ["plain", "probe", "probe", "plain"]*3:
        if args.diagnostics:
            # Keep ps and status queries outside the timed load. CPU and GC cover
            # the whole LoadGen subprocess, including its 5000-request warmup.
            processes = dict(order=apps[label], stock=upstream, collector=collector)
            logs = {name: out/f"{name}-gc.log" for name in (label, "stock")}
            before = get(storage, "api/system/status")
            offsets = {name: path.stat().st_size for name, path in logs.items()}
            cpu = cpu_ms(processes)
            began = time.monotonic()
        segment = f"{label}-{len(report[label])+1}" if args.diagnostics else None
        row = load(label, 10000, 16, 5000, segment)
        if args.diagnostics:
            row["loadMs"] = round((time.monotonic()-began)*1000)
            row["cpuMs"] = {name: value-cpu[name] for name, value in cpu_ms(processes).items()}
            row["gc"] = {name: gc_pauses(path, offsets[name]) for name, path in logs.items()}
            loaded = get(storage, "api/system/status")
            row["tracesAtLoadEnd"] = loaded["counts"]["traces"]-before["counts"]["traces"]
        if label == "probe":
            row.update(drained())
        if args.diagnostics:
            after = get(storage, "api/system/status")
            row["tracesAfterDrain"] = after["counts"]["traces"]-before["counts"]["traces"]
            row["batchesAfterDrain"] = after["telemetryBatches"]-before["telemetryBatches"]
            row["collectorCpuThroughDrainMs"] = cpu_ms(processes)["collector"]-cpu["collector"]
            row["gcOverlap"] = tail_overlap(out/f"{segment}.bin",
                                            dict(order=logs[label], stock=logs["stock"], load=out/f"{segment}-gc.log"),
                                            row["requests"])
        report[label].append(row)
        print(label, row, flush=True)
    for label, app in apps.items():
        subprocess.run(["jcmd", str(app.pid), "GC.run"], check=True, stdout=subprocess.DEVNULL)
        heap = subprocess.check_output(["jcmd", str(app.pid), "GC.heap_info"], text=True)
        (out/f"{label}-heap.txt").write_text(heap)
        report[label+"P99"] = statistics.median(row["p99Ms"] for row in report[label])
    report["deltaPercent"] = round(100*(report["probeP99"]/report["plainP99"]-1), 2)
    report["p99WithinTarget"] = report["probeP99"] < 1.1 * report["plainP99"]
    (out/"result.json").write_text(json.dumps(report, indent=2))
    print("P99 change (%)", report["deltaPercent"], "within target", report["p99WithinTarget"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT/"collector-rust/target/release/mini-apm-collector")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--batch-wait-ms", type=int, metavar="0-100", choices=range(101),
                        help="override trace.batch.wait.ms in the isolated probe")
    parser.add_argument("--diagnostics", action="store_true", help="also record CPU, GC overlap with the slowest 1%, writes and request intervals")
    parser.add_argument("--single", action="store_true", help="disable trace grouping with batch.size=1")
    with ExitStack() as stack:
        exercise(parser.parse_args(), stack)
