#!/usr/bin/env python3
"""Exercise host device queries and mixed writes on a disposable two-tenant TLS collector."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import hashlib
import json
from pathlib import Path
import runpy
import socket
import subprocess
import threading
import time

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest

mixed = runpy.run_path(str(Path(__file__).with_name("benchmark-otlp-mixed.py")))
otlp = mixed["otlp"]
attribute = mixed["text_attribute"]
p95 = mixed["percentile"]
START = 1780000000000
STEP = 30_000
DEVICES = 28
TICKS = 3001
POINTS = DEVICES * TICKS * 6


def seed_packet(kind, first, count):
    request = ExportMetricsServiceRequest()
    resource = request.resource_metrics.add()
    attribute(resource.resource.attributes, "service.name", "infra.host")
    attribute(resource.resource.attributes, "service.instance.id", "volume")
    scope = resource.scope_metrics.add()
    scope.scope.name = "host-benchmark"
    disk = kind == "disk"
    fields = [("io", "By", 30 * 1048576)]
    fields += ([("operations", "{operations}", 300), ("operation_time", "s", 3)] if disk
               else [("errors", "{errors}", 30), ("dropped", "{packets}", 60)])
    for name, unit, increment in fields:
        counter = scope.metrics.add(name=f"system.{kind}.{name}", unit=unit).sum
        counter.is_monotonic = True
        counter.aggregation_temporality = 2
        for tick in range(first, first + count):
            for index in range(DEVICES):
                for direction in (("read", "write") if disk else ("receive", "transmit")):
                    point = counter.data_points.add(start_time_unix_nano=START * 1000000,
                                                    time_unix_nano=(START + tick * STEP) * 1000000,
                                                    as_int=tick * increment * (index + 1))
                    attribute(point.attributes, "direction", direction)
                    attribute(point.attributes, "device", f"dev{index}")
    return request.SerializeToString()


def check(kind, index, body):
    data = json.loads(body)
    if index is None:
        assert data["hasMore"] and len(data["devices"]) == 25
        assert [d["device"] for d in data["devices"]] == sorted(f"dev{i}" for i in range(DEVICES))[:25]
        return
    assert data["device"] == f"dev{index}" and data["truncated"] and len(data["points"]) == 3000
    for n, point in enumerate(data["points"], 1):
        assert point["timestamp"] == START + n * STEP
        values = point["values"]
        directions = ["read", "write"] if kind == "disk" else ["receive", "transmit"]
        assert [v["direction"] for v in values] == directions
        for row in values:
            assert row["bytesPerSec"] == (index + 1) * 1048576
            if kind == "disk":
                assert row["iops"] == (index + 1) * 10 and abs(row["latencyMs"] - 10) < 1e-9
            else:
                assert row["errorsPerSec"] == index + 1 and row["dropsPerSec"] == 2 * (index + 1)


def exercise(args, process, api, receiver, tokens):
    tenant = tokens["default"]
    path = (f"/api/metrics?view=hostIO&instance=volume&kind={args.kind}"
            f"&fromMs={START}&toMs={START + (TICKS - 1) * STEP}")

    def get(conn, url, key="default"):
        return otlp["http_call"](conn, "GET", url, tokens[key]["query"], 200)

    with closing(receiver()) as conn:
        for first in range(0, TICKS, 24):
            packet = seed_packet(args.kind, first, min(24, TICKS - first))
            response = otlp["http_call"](conn, "POST", "/v1/metrics", tenant["ingest"], 200,
                                         packet, "application/x-protobuf", gzip_body=True)
            assert not response, "Partial OTLP acceptance"
    print(f"Seeded {POINTS} {args.kind} points", flush=True)
    urls = {None: path, **{i: path + f"&device=dev{i}" for i in range(DEVICES)}}
    reference = {}
    with closing(api()) as conn:
        assert json.loads(get(conn, "/api/system/status"))["counts"]["metrics"] == POINTS
        assert not json.loads(get(conn, path, "tenant-b"))["devices"]
        for index, url in urls.items():
            raw = get(conn, url)
            check(args.kind, index, raw)
            reference[index] = hashlib.sha256(raw).digest()
    done = threading.Event()

    def writer():
        elapsed = []
        with closing(receiver()) as conn:
            while not done.is_set():
                for signal, body in zip(mixed["SIGNALS"], mixed["packets"](0, len(elapsed) // 3 * 16, 16)):
                    start = time.perf_counter()
                    conn.request("POST", "/v1/" + signal, body, {
                        "Authorization": "Bearer " + tenant["ingest"],
                        "Content-Type": "application/x-protobuf", "Content-Encoding": "gzip",
                    })
                    with conn.getresponse() as response:
                        data = response.read()
                        assert response.status == 200 and not data, (signal, response.status)
                    elapsed.append(1000 * (time.perf_counter() - start))
        return elapsed

    def reader(worker):
        samples = []
        with closing(api()) as conn:
            for n in range(worker, args.requests, args.clients):
                index = n % DEVICES if n % 3 else None
                start = time.perf_counter()
                raw = get(conn, urls[index])
                samples.append(1000 * (time.perf_counter() - start))
                assert hashlib.sha256(raw).digest() == reference[index], index
        return samples

    def memory():
        peak = 0
        while True:
            rss = subprocess.check_output(["ps", "-o", "rss=", "-p", str(process.pid)])
            peak = max(peak, int(rss))
            if done.wait(.1):
                return round(peak / 1024, 2)

    with ThreadPoolExecutor(max_workers=args.clients + 2) as pool:
        monitor = pool.submit(memory)
        writes = pool.submit(writer)
        start = time.perf_counter()
        try:
            queries = [ms for client in pool.map(reader, range(args.clients)) for ms in client]
            seconds = time.perf_counter() - start
        finally:
            done.set()
        write_ms, peak = writes.result(), monitor.result()
    with closing(api()) as conn:
        state = json.loads(get(conn, "/api/system/status"))
        assert not json.loads(get(conn, path, "tenant-b"))["devices"]
    rounds = len(write_ms) // 3
    expected = {"spans": rounds * 16, "applicationErrors": rounds * 16, "metrics": POINTS + rounds * 17}
    assert rounds and all(state["counts"][k] == value for k, value in expected.items())
    queue = {k: state[k] for k in ("queueDepth", "queueBytes", "failedWrites", "rejectedWrites", "rolledBackBatches")}
    assert not any(queue.values()), queue
    return dict(kind=args.kind, memoryMBPerTenant=args.memory_mb, threadsPerTenant=args.threads,
                connectionsPerTenant=args.connections, clients=args.clients, seedPoints=POINTS,
                queries=len(queries), seconds=round(seconds, 3), queryP95Ms=p95(queries),
                queriesPerSecond=round(len(queries) / seconds, 2), writeRequests=len(write_ms),
                writeP95Ms=p95(write_ms), peakRssMiB=peak, counts=expected, queue=queue,
                queueDepthPeak=state["queueDepthPeak"], queueBytesPeak=state["queueBytesPeak"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--kind", choices=("disk", "network"), default="network")
    parser.add_argument("--memory-mb", type=int, default=192, help="DuckDB budget per tenant")
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument("--connections", type=int, default=2)
    parser.add_argument("--clients", type=int, default=4)
    parser.add_argument("--requests", type=int, default=480)
    parser.set_defaults(keep=False, http_workers=32)
    args = parser.parse_args()
    if not (1 <= args.clients <= 64 and args.requests >= args.clients and args.memory_mb >= 64
            and 1 <= args.threads <= 64 and 1 <= args.connections <= 8):
        parser.error("invalid clients, requests or per-tenant budget")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    with otlp["collector"](args, memory_mb=args.memory_mb * 2, threads=args.threads * 2,
                           query_connections=args.connections) as (proc, _, api, receiver, tokens):
        result = exercise(args, proc, api, receiver, tokens)
        rendered = json.dumps(result, indent=2)
        (args.output / "result.json").write_text(rendered + "\n")
        print(rendered)
