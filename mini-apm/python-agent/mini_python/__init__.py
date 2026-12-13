"""mini-apm Python 探针（零依赖，仅标准库）。

埋点：
  入口 http.server.BaseHTTPRequestHandler，或显式启用 mini_python.asgi.TraceMiddleware
  出口 http.client.HTTPConnection（含 urllib），可选 mini_python.httpx.AsyncHTTPTransport
traceparent 提取/注入，链路按请求组装、后台 gzip 上报，另报进程注册与运行时指标。
"""
from collections import deque
from contextlib import nullcontext
from contextvars import ContextVar
from itertools import islice
import gzip
import math
import random
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import socket
import ssl
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid


def _setting(name, default, minimum, maximum):
    try:
        n = float(os.environ[name])
        if math.isfinite(n):
            return max(minimum, min(n, maximum))
    except (KeyError, ValueError):
        pass
    return default


CONF = {
    "service": os.environ.get("MINI_SERVICE", "python-service"),
    "collector": os.environ.get("MINI_COLLECTOR", "http://127.0.0.1:7070"),
    "flush_s": _setting("MINI_FLUSH_S", 5, .1, 3600),
    "capacity": int(_setting("MINI_QUEUE_CAPACITY", 8192, 8, 65536)),
    "bytes": int(_setting("MINI_QUEUE_BYTES", 2097152, 65536, 8388608)),
    "batch": int(_setting("MINI_BATCH_SIZE", 64, 1, 64)),
    "max_spans": int(_setting("MINI_TRACE_MAX_SPANS", 256, 1, 1024)),
    "rate": _setting("MINI_SAMPLING_RATE", 1, 0, 1),
    "slow_ms": _setting("MINI_SLOW_MS", 800, 1, 3600000),
}

try:
    _host = socket.gethostname()
except Exception:
    _host = "unknown"

INSTANCE = "%s-%d" % (_host, os.getpid())

_sampler = random.Random()
_local = threading.local()
_request = ContextVar("mini_apm_request", default=None)
_in_export = threading.local()

_EPOCH_US_AT_START = int(time.time() * 1_000_000) - time.monotonic_ns() // 1000


def _now_us():
    return _EPOCH_US_AT_START + time.monotonic_ns() // 1000


def _trace_id():
    return uuid.uuid4().hex


def _span_id():
    return uuid.uuid4().hex[:16]


def _parse_traceparent(h):
    if not h:
        return None
    p = str(h).split("-")
    if len(p) == 4 and re.fullmatch("[0-9a-f]{32}", p[1]) and re.fullmatch("[0-9a-f]{16}", p[2]):
        return p[1], p[2]
    return None


# ---- HTTP 入口与出口共用的请求上下文 ----
def _entry(header):
    parent = _parse_traceparent(header)
    root = dict(traceId=parent[0] if parent else _trace_id(), spanId=_span_id(),
                parentId=parent[1] if parent else None, startMicros=_now_us(),
                kind="ENTRY", component="http-server")
    # ContextVar copies in child tasks and asyncio.to_thread share this record.
    return dict(root=root, children=[], dropped=0, lock=threading.Lock())


def _finish_entry(ctx, method, path, status, failed=False, tags=None):
    with ctx["lock"]:
        root = ctx["root"]
        children = ctx["children"]
        ctx["children"] = ctx["root"] = None
    tags = tags or {}
    tags.update({"http.method": method, "http.url": path})
    if status:
        tags["http.status_code"] = status
    root.update(name=method + " " + path, durationMicros=max(1, _now_us() - root["startMicros"]),
                error=failed or status >= 500, tags=tags)
    _complete(root, children, ctx["dropped"])


def _begin_client(method, address):
    ctx = _request.get()
    span = {
        "kind": "EXIT", "component": "http-client",
        "name": "%s %s" % (method[:64], address),
        "startMicros": _now_us(), "durationMicros": 0, "error": False,
        "tags": {"http.method": method[:64], "http.url": address},
    }
    if ctx:
        with ctx["lock"]:
            root = ctx["root"]
            if not root:  # Detached task after the entry finished.
                return None
            if len(ctx["children"]) >= CONF["max_spans"] - 1:
                ctx["dropped"] += 1
                return None
            span.update(traceId=root["traceId"], spanId=_span_id(), parentId=root["spanId"])
            ctx["children"].append(span)
    else:
        span.update(traceId=_trace_id(), spanId=_span_id(), parentId=None)
    return span, ctx


def _traceparent(pending):
    span, _ = pending
    return "00-%s-%s-01" % (span["traceId"], span["spanId"])


def _finish_client(pending, response=None, error=None):
    span, ctx = pending
    # An asyncio.to_thread exit can race with entry completion. Freeze the
    # child at whichever side wins, before the exporter serializes it.
    with ctx["lock"] if ctx else nullcontext():
        if ctx and not ctx["root"]:
            return
        if error is not None:
            span["error"] = True
            span["tags"]["error"] = type(error).__name__
        else:
            span["tags"]["http.status_code"] = response
            span["error"] = response >= 500
        span["durationMicros"] = max(1, _now_us() - span["startMicros"])
    if not ctx:
        _complete(span, [], 0)


# ---- 出口：http.client ----
_orig_request = http.client.HTTPConnection.request
_orig_getresponse = http.client.HTTPConnection.getresponse


def _end_client(conn, response=None, error=None):
    pending = getattr(conn, "_mini_span", None)
    if pending:
        conn._mini_span = None
        _finish_client(pending, response.status if response is not None else None, error)


def _patched_request(self, method, url, body=None, headers=None, *, encode_chunked=False):
    if getattr(_in_export, "on", False):
        return _orig_request(self, method, url, body, headers or {}, encode_chunked=encode_chunked)
    address = ("%s:%s%s" % (self.host, self.port or "", url[:4096]))[:4096]
    pending = _begin_client(method, address)
    if not pending:
        return _orig_request(self, method, url, body, headers or {}, encode_chunked=encode_chunked)
    headers = {k: v for k, v in (headers or {}).items() if k.lower() not in ("traceparent", b"traceparent")}
    headers["traceparent"] = _traceparent(pending)
    self._mini_span = pending
    try:
        return _orig_request(self, method, url, body, headers, encode_chunked=encode_chunked)
    except Exception as exc:
        _end_client(self, error=exc)
        raise


def _patched_getresponse(self):
    try:
        response = _orig_getresponse(self)
    except Exception as exc:
        _end_client(self, error=exc)
        raise
    _end_client(self, response)
    return response


http.client.HTTPConnection.request = _patched_request
http.client.HTTPConnection.getresponse = _patched_getresponse


# ---- 入口：http.server ----
_orig_handle_one = http.server.BaseHTTPRequestHandler.handle_one_request
_orig_parse_request = http.server.BaseHTTPRequestHandler.parse_request
_orig_send_response = http.server.BaseHTTPRequestHandler.send_response


def _patched_send_response(self, code, message=None):
    self._mini_status = code
    return _orig_send_response(self, code, message)


def _patched_parse_request(self):
    # handle_one_request runs before headers are read, and runs again at EOF.
    # Only start a context after parsing the current request, including keep-alive.
    valid = _orig_parse_request(self)
    if valid and getattr(_local, "handler", None) is self:
        _request.set(_entry(self.headers.get("traceparent")))
    return valid


def _patched_handle_one(self):
    previous = getattr(_local, "handler", None)
    token = _request.set(None)
    _local.handler = self
    self._mini_status = 0
    failed = True
    try:
        result = _orig_handle_one(self)
        failed = False
        return result
    finally:
        ctx = _request.get()
        _request.reset(token)
        _local.handler = previous
        if ctx:
            _finish_entry(ctx, self.command[:64], self.path[:4096], self._mini_status, failed)


http.server.BaseHTTPRequestHandler.handle_one_request = _patched_handle_one
http.server.BaseHTTPRequestHandler.parse_request = _patched_parse_request
http.server.BaseHTTPRequestHandler.send_response = _patched_send_response


# ---- 上报 ----
class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _ingest_authorization():
    location = os.environ.get("MINI_INGEST_TOKEN_FILE")
    if not location:
        return None
    try:
        path = Path(location)
        if path.is_file():
            with path.open("rb") as file:
                raw = file.read(257)
            if len(raw) <= 256 and re.fullmatch(rb"[A-Za-z0-9_-]{32,128}", raw.strip()):
                return "Bearer " + raw.strip().decode("ascii")
    except OSError:
        pass
    print("[mini-python] invalid ingest token file; export disabled", file=sys.stderr)
    return False


_authorization = _ingest_authorization()
_ca_file = os.environ.get("MINI_COLLECTOR_CA_FILE")
try:
    _handlers = [_NoRedirect()]
    if _ca_file:
        _handlers.append(urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=_ca_file)))
    _open_export = urllib.request.build_opener(*_handlers).open
except (OSError, ValueError):
    _open_export = None
    print("[mini-python] invalid Collector CA file; export disabled", file=sys.stderr)


_TRACES = "/v1/traces"
_queue = deque()
_ready = threading.Condition()
_stats = {
    "agent.export.pending": 0, "agent.export.bytes": 0, "agent.export.peak.bytes": 0,
    "agent.export.limit.bytes": CONF["bytes"], "agent.export.dropped.capacity": 0,
    "agent.export.dropped.oversize": 0, "agent.export.dropped.send": 0,
    "agent.export.batched.traces": 0, "agent.trace.truncated": 0, "agent.trace.dropped.spans": 0,
}


def _json(obj):
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=False).encode("utf-8", "replace")


def _budget(n, important):
    return n if important else n - n // 8


def _room(important, size=1):
    if _authorization is False or _open_export is None:
        return False
    if (_stats["agent.export.pending"] >= _budget(CONF["capacity"], important)
            or _stats["agent.export.bytes"] + size > _budget(CONF["bytes"], important)):
        _stats["agent.export.dropped.capacity"] += 1
        return False
    return True


def _enqueue(path, data, important=False):
    with _ready:
        if len(data) > min(CONF["bytes"], 1048576):
            _stats["agent.export.dropped.oversize"] += 1
            return
        if not _room(important, len(data)):
            return
        _queue.append((path, data))
        _stats["agent.export.pending"] += 1
        _stats["agent.export.bytes"] += len(data)
        _stats["agent.export.peak.bytes"] = max(_stats["agent.export.peak.bytes"], _stats["agent.export.bytes"])
        if len(_queue) == 1:
            _ready.notify()


def _complete(root, children, dropped):
    important = root["error"] or root["durationMicros"] >= CONF["slow_ms"] * 1000
    if not important and CONF["rate"] < 1 and _sampler.random() >= CONF["rate"]:
        return
    with _ready:
        if not _room(important):
            return
    header = _json(dict(traceId=root["traceId"], service=CONF["service"], instance=INSTANCE,
                        rootSpanId=root["spanId"]))[:-1] + b',"spans":['
    first = _json(root)
    left = min(1048576, _budget(CONF["bytes"], important)) - len(header) - len(first) - 128
    parts = []
    for child in children:
        if not child["durationMicros"]:
            child["durationMicros"] = max(1, _now_us() - child["startMicros"])
            child["tags"]["mini_apm.incomplete"] = True
        encoded = _json(child)
        left -= len(encoded) + 1
        if left < 0:
            break
        parts.append(encoded)
    dropped += len(children) - len(parts)
    if dropped:
        with _ready:
            _stats["agent.trace.truncated"] += 1
            _stats["agent.trace.dropped.spans"] += dropped
        root["tags"]["mini_apm.spans.dropped"] = dropped
        root["tags"]["mini_apm.spans.limit"] = CONF["max_spans"]
        first = _json(root)
    _enqueue(_TRACES, header + b",".join([first, *parts]) + b"]}", important)


def _post(path, obj):
    _enqueue(path, _json(obj))


def _send(path, gz, grouped):
    headers = {"Content-Type": "application/json", "Content-Encoding": "gzip",
               "X-Mini-Version": "1", "X-Mini-Encoding": "gzip"}
    if grouped:
        headers["X-Mini-Trace-Batch"] = "1"
    if _authorization:
        headers["Authorization"] = _authorization
    req = urllib.request.Request(CONF["collector"] + path, data=gz, headers=headers, method="POST")
    try:
        with _open_export(req, timeout=5) as response:
            return response.status, response.headers.get("X-Mini-Trace-Batch") == "1"
    except urllib.error.HTTPError as exc:
        exc.close()
        return exc.code, False
    except (OSError, http.client.HTTPException):
        return 0, False


def _deliver(negotiated):
    # Keep the queue head charged until acknowledged or permanently dropped.
    with _ready:
        path, data = _queue[0]
        parts = [data]
        size = len(data)
        if path == _TRACES and negotiated:
            for next_path, body in islice(_queue, 1, CONF["batch"]):
                if next_path != path or size + len(body) + len(parts) + 2 > 262144:
                    break
                parts.append(body)
                size += len(body)
    grouped = len(parts) > 1
    ok = False
    try:
        payload = b"[" + b",".join(parts) + b"]" if grouped else data
        gz = gzip.compress(payload, compresslevel=1)
        for attempt in range(3):
            if attempt:
                time.sleep(0.1 * 2**attempt)
            status, batch = _send(path, gz, grouped)
            ok = 200 <= status < 300
            if path == _TRACES:
                negotiated = ok and batch
            if ok:
                break
            if grouped and status in (400, 404, 413, 415, 422):
                return False  # Leave the head charged and retry it as a single.
            if status and status < 500 and status != 429:
                break
    except Exception:
        negotiated = False
    with _ready:
        for _ in parts:
            _queue.popleft()
        _stats["agent.export.pending"] -= len(parts)
        _stats["agent.export.bytes"] -= size
        if not ok:
            _stats["agent.export.dropped.send"] += len(parts)
        elif grouped:
            _stats["agent.export.batched.traces"] += len(parts)
    if not ok:
        time.sleep(0.6)
    return negotiated


_last_proc_time = time.process_time()
_last_wall = time.time()


def _metrics():
    global _last_proc_time, _last_wall
    now = time.time()
    cpu_delta = time.process_time() - _last_proc_time
    wall = max(1e-6, now - _last_wall)
    _last_proc_time = time.process_time()
    _last_wall = now
    metrics = [
        {"name": "py.threads", "type": "gauge", "value": threading.active_count(), "labels": {}},
        {"name": "proc.cpu.percent", "type": "gauge",
         "value": round(cpu_delta / wall * 100, 1), "labels": {}},
    ]
    try:
        import resource

        peak_kib = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        if sys.platform == "darwin":
            peak_kib //= 1024
        metrics.append({"name": "py.rss.kb", "type": "gauge", "value": peak_kib, "labels": {}})
    except Exception:
        pass  # Windows 无 resource 模块
    with _ready:
        metrics.extend(dict(name=k, type="gauge", value=v, labels={}) for k, v in _stats.items())
    _post("/v1/metrics", {
        "service": CONF["service"], "instance": INSTANCE,
        "language": "python", "timestamp": int(now * 1000), "metrics": metrics,
    })


def _loop():
    _in_export.on = True
    negotiated = False
    next_metrics = time.monotonic() + CONF["flush_s"]
    while True:
        if time.monotonic() >= next_metrics:
            _metrics()
            next_metrics = time.monotonic() + CONF["flush_s"]
        with _ready:
            if not _queue:
                _ready.wait(max(0, next_metrics - time.monotonic()))
                continue
        negotiated = _deliver(negotiated)


def _linux_identity():
    if not sys.platform.startswith("linux"):
        return {}
    try:
        import hashlib
        ticks = Path("/proc/self/stat").read_bytes().rsplit(b")", 1)[1].split()[19].decode("ascii")
        boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
        value = f"{boot}:{os.readlink('/proc/self/ns/pid')}:{os.getpid()}:{ticks}"
        return {"linuxProcessId": hashlib.sha256(value.encode("ascii")).hexdigest()}
    except (OSError, IndexError, ValueError):
        return {}


_started_pid = None


def bootstrap():
    global _started_pid, INSTANCE, _ready, _last_proc_time, _last_wall
    pid = os.getpid()
    if _started_pid == pid:
        return
    if _started_pid is not None:
        # A preloaded ASGI worker has no exporter thread after fork. Do not
        # acquire the parent's lock or resend its pending telemetry.
        INSTANCE = "%s-%d" % (_host, pid)
        _ready = threading.Condition()
        _queue.clear()
        for key in _stats:
            if key != "agent.export.limit.bytes":
                _stats[key] = 0
        _last_proc_time, _last_wall = time.process_time(), time.time()
    _started_pid = pid
    _post("/v1/processes", {
        **_linux_identity(),
        "service": CONF["service"], "instance": INSTANCE, "language": "python",
        "pid": os.getpid(), "host": _host,
        "user": os.environ.get("USERNAME") or os.environ.get("USER") or "",
        "runtime": "python " + __import__("platform").python_version(),
        "agentVersion": "0.1.0", "startedAt": int(time.time() * 1000),
        "environment": os.environ.get("MINI_ENV", "local"), "vmOptions": None,
    })
    _post("/v1/events", {
        "service": CONF["service"], "instance": INSTANCE, "language": "python",
        "timestamp": int(time.time() * 1000), "type": "agent-start",
        "message": "python agent loaded",
    })
    t = threading.Thread(target=_loop, name="minipy-flush", daemon=True)
    t.start()
    print("[minipy] agent loaded: service=%s instance=%s" % (CONF["service"], INSTANCE))
