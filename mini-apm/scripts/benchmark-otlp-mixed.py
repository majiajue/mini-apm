#!/usr/bin/env python3
"""Load the authenticated OTLP/HTTP endpoints with interleaved, correlated binary batches."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import gzip
from http.client import HTTPException
import json
import math
from pathlib import Path
import runpy
import subprocess
import threading
import time

from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import ExportLogsServiceRequest
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest
from opentelemetry.proto.trace.v1.trace_pb2 import Span

otlp = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))
SIGNALS = ("traces", "logs", "metrics")


def text_attribute(container, key, value):
    container.add(key=key).value.string_value = value


def packets(worker, first, batch):
    stamp = time.time_ns()
    traces = ExportTraceServiceRequest()
    logs = ExportLogsServiceRequest()
    metrics = ExportMetricsServiceRequest()
    rs = traces.resource_spans.add()
    rl = logs.resource_logs.add()
    rm = metrics.resource_metrics.add()
    for group in (rs, rl, rm):
        text_attribute(group.resource.attributes, "service.name", "mixed-demo")
        text_attribute(group.resource.attributes, "service.instance.id", f"mixed-{worker}")
    spans = rs.scope_spans.add().spans
    records = rl.scope_logs.add().log_records
    gauge = rm.scope_metrics.add().metrics.add(name="jvm.memory.used", unit="By").gauge
    for n in range(batch):
        trace_id = (worker * 1_000_000_000 + first + n + 1).to_bytes(16, "big")
        span_id = (n + 1).to_bytes(8, "big")
        span = spans.add(trace_id=trace_id, span_id=span_id, name="GET /orders/{id}",
                         kind=Span.SPAN_KIND_SERVER, start_time_unix_nano=stamp+n*1000,
                         end_time_unix_nano=stamp+n*1000+100_000_000)
        text_attribute(span.attributes, "http.request.method", "GET")
        text_attribute(span.attributes, "url.path", "/orders/42")
        span.attributes.add(key="http.response.status_code").value.int_value = 500
        log = records.add(trace_id=trace_id, span_id=span_id, time_unix_nano=stamp+n*1000,
                          severity_number=17)
        log.body.string_value = "benchmark application error"
        point = gauge.data_points.add(time_unix_nano=stamp+n*1000, as_int=20_000_000+n)
        text_attribute(point.attributes, "jvm.memory.type", "heap")
    duration = rm.scope_metrics[0].metrics.add(name="http.server.request.duration", unit="s").histogram
    duration.aggregation_temporality = 1
    point = duration.data_points.add(time_unix_nano=stamp, start_time_unix_nano=stamp-1_000_000_000,
                                    count=batch, sum=batch*.1)
    point.explicit_bounds.append(.1)
    point.bucket_counts.extend((batch, 0))
    return [gzip.compress(signal.SerializeToString(), compresslevel=1) for signal in (traces, logs, metrics)]


def percentile(values):
    values = sorted(values)
    return round(values[math.ceil(len(values)*.95)-1], 2) if values else None


def run(args):
    with otlp["collector"](args) as (process, legacy_port, legacy, receiver, tokens):
        start = time.monotonic()
        deadline = start + args.seconds
        sample = {}
        stop = threading.Event()

        def summarize(tenant, conn):
            state = json.loads(otlp["http_call"](conn, "GET", "/api/system/status", tokens[tenant]["query"], 200))
            keys = ("counts", "decode", "queueDepth", "queueDepthPeak", "queueBytes", "queueBytesPeak",
                    "queueCapacity", "queueByteCapacity", "failedWrites", "rejectedWrites", "rolledBackBatches", "ingest")
            return {key: state[key] for key in keys}

        def observe():
            with closing(legacy()) as conn:
                while True:
                    sample["tenants"] = {t: summarize(t, conn) for t in tokens}
                    rss = int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(process.pid)]).strip())
                    sample["collectorRSSPeakMiB"] = round(max(sample.get("collectorRSSPeakMiB", 0), rss / 1024), 2)
                    if stop.wait(2):
                        break

        def worker(index):
            tenant = list(tokens)[index % len(tokens)]
            durations = {signal: [] for signal in SIGNALS}
            errors = {signal: {} for signal in SIGNALS}
            first = 0
            reconnects = 0
            with closing(receiver()) as conn:
                conn.connect()
                while time.monotonic() < deadline:
                    batch = packets(index, first, args.batch)
                    for offset in range(len(SIGNALS)):
                        i = (index + offset) % len(SIGNALS)
                        signal = SIGNALS[i]
                        sent = time.perf_counter()
                        status, body, retry_after = None, b"", None
                        for attempt in range(2):
                            try:
                                conn.request("POST", "/v1/"+signal, batch[i], {
                                    "Authorization": "Bearer "+tokens[tenant]["ingest"],
                                    "Content-Type": "application/x-protobuf", "Content-Encoding": "gzip",
                                })
                                with conn.getresponse() as response:
                                    body = response.read()
                                    status = response.status
                                    retry_after = response.getheader("Retry-After")
                                break
                            except (OSError, HTTPException):
                                conn.close()
                                if attempt == 0:
                                    reconnects += 1
                        if status == 200 and not body:
                            durations[signal].append((time.perf_counter()-sent)*1000)
                        else:
                            label = "transport" if status is None else str(status) if status != 200 else "partial"
                            errors[signal][label] = errors[signal].get(label, 0)+1
                            if retry_after and retry_after.isdigit():
                                time.sleep(max(0, min(int(retry_after), deadline-time.monotonic())))
                    first += args.batch
            return tenant, durations, errors, reconnects

        with ThreadPoolExecutor(max_workers=args.concurrency+1) as pool:
            monitor = pool.submit(observe)
            try:
                results = list(pool.map(worker, range(args.concurrency)))
                elapsed = time.monotonic()-start
            finally:
                stop.set()
            monitor.result()

        with closing(legacy()) as conn:
            sample["tenants"] = {t: summarize(t, conn) for t in tokens}
        reports = {}
        expected = {}
        for signal in SIGNALS:
            times = []
            errors = {}
            points = args.batch + (signal == "metrics")
            for tenant, worker_times, worker_errors, _ in results:
                times.extend(worker_times[signal])
                counts = expected.setdefault(tenant, {})
                counts[signal] = counts.get(signal, 0) + len(worker_times[signal])*points
                for status, count in worker_errors[signal].items():
                    errors[status] = errors.get(status, 0) + count
            reports[signal] = {"requests": len(times), "records": len(times)*points,
                               "recordsPerSecond": round(len(times)*points/elapsed, 2),
                               "p95Ms": percentile(times), "errors": errors}
        per_tenant_ok = {}
        for tenant, summary in sample["tenants"].items():
            actual = summary["counts"]
            same = expected[tenant] == {"traces": actual["spans"], "logs": actual["applicationErrors"], "metrics": actual["metrics"]}
            idle = summary["queueDepth"] == summary["queueBytes"] == 0
            per_tenant_ok[tenant] = same and idle
        result = {"seconds": round(elapsed, 3), "concurrency": args.concurrency, "batchSize": args.batch, "httpWorkers": args.http_workers,
                  "totalRecordsPerSecond": round(sum(r["records"] for r in reports.values())/elapsed, 2),
                  "signals": reports, "countsAndDrainVerified": per_tenant_ok,
                  "transportReconnects": sum(r[3] for r in results), **sample}
        result["p95Ms"] = percentile([ms for _, times, _, _ in results for signal in SIGNALS for ms in times[signal]])
        rendered = json.dumps(result, indent=2)
        (args.output/"mixed.json").write_text(rendered+"\n")
        print(rendered, flush=True)
        assert all(per_tenant_ok.values()) and not any(r["errors"] for r in reports.values()), result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--otlp-port", type=int, default=14319)
    parser.add_argument("--seconds", type=int, default=120)
    parser.add_argument("--concurrency", type=int, default=16)
    parser.add_argument("--http-workers", type=int, default=16)
    parser.add_argument("--batch", type=int, default=16)
    parser.set_defaults(keep=False)
    args = parser.parse_args()
    if args.seconds < 1 or not 2 <= args.concurrency <= 64 or not 1 <= args.batch <= 128 or not 2 <= args.http_workers <= 256:
        parser.error("use at least 1 second, 2–64 clients, 2–256 HTTP workers and 1–128 records per batch")
    run(args)
