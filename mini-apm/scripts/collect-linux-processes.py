#!/usr/bin/env python3
"""Sample explicitly selected Linux processes and send bounded OTLP/HTTP JSON batches."""
import argparse
import gzip
import hashlib
from http.client import HTTPException
import json
import os
from pathlib import Path
import ssl
import stat
import sys
import time
from urllib.parse import urlsplit
from urllib.request import build_opener, HTTPSHandler, Request

from _log_shipping import NoRedirect, ingest_headers


def sample(pid, previous, proc=Path("/proc")):
    root = proc / str(pid)
    # Opening the PID directory once prevents reading files from a reused PID.
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        stat_fd = os.open("stat", os.O_RDONLY, dir_fd=fd)
        with os.fdopen(stat_fd, "rb") as info:
            fields = info.read(4096).rsplit(b")", 1)[1].split()
        if fields[0] in (b"Z", b"X"):
            raise ValueError("process exited")
        start = fields[19].decode("ascii")
        boot = (proc / "sys/kernel/random/boot_id").read_text().strip()
        namespace = os.readlink("ns/pid", dir_fd=fd)
        key = hashlib.sha256(f"{boot}:{namespace}:{pid}:{start}".encode("ascii")).hexdigest()
        clock = time.monotonic()
        ticks = int(fields[11]) + int(fields[12])
        values = {"process.memory.usage": ("By", int(fields[21]) * os.sysconf("SC_PAGE_SIZE")),
                  "process.thread.count": ("{thread}", int(fields[17]))}
        if key in previous:
            at, last = previous[key]
            if 0 < clock - at <= 90 and ticks >= last:
                values["mini.process.cpu.cores"] = ("{cpu}", (ticks - last) / os.sysconf("SC_CLK_TCK") / (clock - at))
        try:
            descriptors = os.open("fd", os.O_RDONLY | os.O_DIRECTORY, dir_fd=fd)
            try:
                with os.scandir(descriptors) as entries:
                    count = 0
                    for _ in entries:
                        count += 1
                        if count > 65536:
                            break
                    if count <= 65536:
                        values["process.unix.file_descriptor.count"] = ("{file}", count)
            finally:
                os.close(descriptors)
        except OSError:
            pass
        return key, (clock, ticks), values
    finally:
        os.close(fd)


def attr(key, value):
    return {"key": key, "value": {"stringValue": str(value)}}


def packet(args, previous):
    stamp = str(time.time_ns())
    current, metrics = {}, {}
    pids = set(args.pid)
    skipped = 0
    for file in args.pid_file:
        try:
            with os.fdopen(os.open(file, os.O_RDONLY | os.O_NONBLOCK), "rb") as stream:
                if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                    raise ValueError("expected regular pid file")
                raw = stream.read(32)
            value = raw.strip()
            if len(raw) == 32 or not value.isdigit() or len(value) > 10 or int(value) <= 0:
                raise ValueError("invalid pid")
            pids.add(int(value))
        except (OSError, ValueError):
            skipped += 1
    for pid in sorted(pids):
        try:
            key, baseline, values = sample(pid, previous)
        except (OSError, IndexError, ValueError):
            skipped += 1
            continue
        current[key] = baseline
        labels = [attr("process.pid", pid), attr("mini.process.id", key)]
        for name, (unit, value) in values.items():
            metric = metrics.setdefault(name, {"name": name, "unit": unit, "gauge": {"dataPoints": []}})
            metric["gauge"]["dataPoints"].append({"attributes": labels, "timeUnixNano": stamp, "asDouble": float(value)})
    if skipped:
        print(f"process samples unavailable={skipped}", file=sys.stderr, flush=True)
    identity = [attr("service.name", "infra.host"), attr("service.instance.id", args.instance)]
    batch = {"resourceMetrics": [{"resource": {"attributes": identity},
             "scopeMetrics": [{"scope": {"name": "mini-apm.linux"}, "metrics": list(metrics.values())}]}]}
    return current, batch


def run(args):
    client = build_opener(NoRedirect(), HTTPSHandler(context=ssl.create_default_context(cafile=args.ca_file)))
    previous = {}
    while True:
        previous, batch = packet(args, previous)
        try:
            if not previous:
                raise ValueError("no active targets")
            headers = ingest_headers(args.token_file)
            headers["Content-Encoding"] = "gzip"
            request = Request(args.endpoint.rstrip("/") + "/v1/metrics",
                              gzip.compress(json.dumps(batch).encode(), compresslevel=1), headers)
            with client.open(request, timeout=10) as reply:
                result = json.loads(reply.read(4096))
                if reply.status != 200 or not isinstance(result, dict) or result.get("partialSuccess"):
                    raise ValueError("partial acceptance")
            if args.once:
                return 0
        except (HTTPException, OSError, ValueError) as error:
            print("process batch unavailable", type(error).__name__, getattr(error, "code", ""),
                  file=sys.stderr, flush=True)
            if args.once:
                return 1
        time.sleep(args.interval)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoint", required=True, help="Collector OTLP HTTPS origin")
    parser.add_argument("--token-file", type=Path, required=True)
    parser.add_argument("--ca-file", type=Path)
    parser.add_argument("--instance", required=True, help="Same instance identifier as the host profile")
    parser.add_argument("--pid", type=int, action="append", default=[])
    parser.add_argument("--pid-file", type=Path, action="append", default=[])
    parser.add_argument("--interval", type=int, default=30)
    parser.add_argument("--once", action="store_true")
    args = parser.parse_args()
    url = urlsplit(args.endpoint)
    if (url.scheme != "https" or not url.hostname or url.username is not None or url.query or url.fragment
            or url.path not in ("", "/")):
        parser.error("provide the HTTPS OTLP origin without a path or credentials")
    if (not sys.platform.startswith("linux") or not 1 <= len(args.pid) + len(args.pid_file) <= 64
            or any(pid <= 0 for pid in args.pid) or not 1 <= args.interval <= 60
            or not args.instance.strip() or len(args.instance) > 128):
        parser.error("requires Linux, a host instance, 1–64 positive PIDs or PID files and a 1–60 s interval")
    sys.exit(run(args))
