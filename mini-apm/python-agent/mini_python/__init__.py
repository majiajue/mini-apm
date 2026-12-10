"""mini-apm Python 探针（零依赖，仅标准库）。

埋点：
  入口 http.server.BaseHTTPRequestHandler.handle_one_request + send_response
  出口 http.client.HTTPConnection.request / getresponse（urllib 底层同路）
traceparent 提取/注入，span 5 秒批量 gzip 上报，另报进程注册与运行时指标。
"""
import gzip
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
import urllib.request
import uuid

CONF = {
    "service": os.environ.get("MINI_SERVICE", "python-service"),
    "collector": os.environ.get("MINI_COLLECTOR", "http://127.0.0.1:7070"),
    "flush_s": float(os.environ.get("MINI_FLUSH_S", "5")),
}

try:
    _host = socket.gethostname()
except Exception:
    _host = "unknown"

INSTANCE = "%s-%d" % (_host, os.getpid())

_local = threading.local()
_spans = []
_spans_lock = threading.Lock()
_dropped = 0
_in_export = threading.local()


def _ctx():
    return getattr(_local, "stack", None)


_EPOCH_US_AT_START = int(time.time() * 1_000_000) - time.monotonic_ns() // 1000


def _now_us():
    return _EPOCH_US_AT_START + time.monotonic_ns() // 1000


def _trace_id():
    return uuid.uuid4().hex


def _span_id():
    return uuid.uuid4().hex[:16]


def _record(span):
    global _dropped
    with _spans_lock:
        if len(_spans) < 8192:
            _spans.append(span)
        else:
            _dropped += 1


def _parse_traceparent(h):
    if not h:
        return None
    p = str(h).split("-")
    if len(p) == 4 and len(p[1]) == 32 and len(p[2]) == 16:
        try:
            int(p[1], 16), int(p[2], 16)
            return p[1], p[2]
        except ValueError:
            return None
    return None


# ---- 出口：http.client ----
_orig_request = http.client.HTTPConnection.request
_orig_getresponse = http.client.HTTPConnection.getresponse


def _patched_request(self, method, url, body=None, headers=None, *, encode_chunked=False):
    if getattr(_in_export, "on", False):
        return _orig_request(self, method, url, body, headers, encode_chunked=encode_chunked)
    ctx = _ctx()
    headers = dict(headers or {})
    start = _now_us()
    span = {
        "traceId": ctx[-1][0] if ctx else _trace_id(),
        "spanId": _span_id(),
        "parentId": ctx[-1][1] if ctx else None,
        "kind": "EXIT",
        "component": "http-client",
        "name": "%s %s:%s%s" % (method, self.host, self.port or "", url),
        "startMicros": start,
        "durationMicros": 0,
        "error": False,
        "tags": {"http.method": method, "http.url": "%s:%s%s" % (self.host, self.port or "", url)},
    }
    headers["traceparent"] = "00-%s-%s-01" % (span["traceId"], span["spanId"])
    self._mini_span = span
    try:
        return _orig_request(self, method, url, body, headers, encode_chunked=encode_chunked)
    except Exception as e:
        span["durationMicros"] = max(1, _now_us() - start)
        span["error"] = True
        span["tags"]["error"] = str(e)
        self._mini_span = None
        _record(span)
        raise


def _patched_getresponse(self):
    res = _orig_getresponse(self)
    span = getattr(self, "_mini_span", None)
    if span is not None:
        span["durationMicros"] = max(1, _now_us() - span["startMicros"])
        span["tags"]["http.status_code"] = res.status
        if res.status >= 500:
            span["error"] = True
        self._mini_span = None
        _record(span)
    return res


http.client.HTTPConnection.request = _patched_request
http.client.HTTPConnection.getresponse = _patched_getresponse


# ---- 入口：http.server ----
_orig_handle_one = http.server.BaseHTTPRequestHandler.handle_one_request
_orig_send_response = http.server.BaseHTTPRequestHandler.send_response


def _patched_send_response(self, code, message=None):
    self._mini_status = code
    return _orig_send_response(self, code, message)


def _patched_handle_one(self):
    headers = getattr(self, "headers", None)  # 首个请求在 parse_request 之前没有 headers
    parent = _parse_traceparent(headers.get("traceparent") if headers else None)
    trace_id = parent[0] if parent else _trace_id()
    span_id = _span_id()
    start = _now_us()
    self._mini_status = 0
    if not hasattr(_local, "stack"):
        _local.stack = []
    _local.stack.append((trace_id, span_id))
    try:
        return _orig_handle_one(self)
    finally:
        _local.stack.pop()
        span = {
            "traceId": trace_id,
            "spanId": span_id,
            "parentId": parent[1] if parent else None,
            "kind": "ENTRY",
            "component": "http-server",
            "name": "%s %s" % (getattr(self, "command", "?"), getattr(self, "path", "?")),
            "startMicros": start,
            "durationMicros": max(1, _now_us() - start),
            "error": getattr(self, "_mini_status", 0) >= 500,
            "tags": {
                "http.method": getattr(self, "command", "?"),
                "http.url": getattr(self, "path", "?"),
                "http.status_code": getattr(self, "_mini_status", 0),
            },
        }
        _record(span)


http.server.BaseHTTPRequestHandler.handle_one_request = _patched_handle_one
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


def _post(path, obj):
    if _authorization is False or _open_export is None or getattr(_in_export, "on", False):
        return
    _in_export.on = True
    try:
        data = gzip.compress(json.dumps(obj).encode("utf-8"))
        req = urllib.request.Request(
            CONF["collector"] + path,
            data=data,
            headers={
                "Content-Type": "application/json",
                "Content-Encoding": "gzip",
                "X-Mini-Version": "1",
                "X-Mini-Encoding": "gzip",
            },
            method="POST",
        )
        if _authorization:
            req.add_header("Authorization", _authorization)
        with _open_export(req, timeout=5) as r:
            r.read()
    except Exception:
        pass
    finally:
        _in_export.on = False


def _flush_traces():
    with _spans_lock:
        pending = _spans[:]
        _spans.clear()
    by_trace = {}
    for s in pending:
        by_trace.setdefault(s["traceId"], []).append(s)
    for tid, spans in by_trace.items():
        root = next((s for s in spans if not s.get("parentId")), spans[0])
        _post("/v1/traces", {
            "traceId": tid,
            "service": CONF["service"],
            "instance": INSTANCE,
            "rootSpanId": root["spanId"],
            "spans": spans,
        })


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

        metrics.append({"name": "py.rss.kb", "type": "gauge",
                        "value": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss, "labels": {}})
    except Exception:
        pass  # Windows 无 resource 模块
    _post("/v1/metrics", {
        "service": CONF["service"], "instance": INSTANCE,
        "language": "python", "timestamp": int(now * 1000), "metrics": metrics,
    })


def _loop():
    while True:
        time.sleep(CONF["flush_s"])
        try:
            _flush_traces()
            _metrics()
        except Exception:
            pass


def bootstrap():
    _post("/v1/processes", {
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
    print("[minipy] agent loaded: service=%s instance=%s collector=%s"
          % (CONF["service"], INSTANCE, CONF["collector"]))
