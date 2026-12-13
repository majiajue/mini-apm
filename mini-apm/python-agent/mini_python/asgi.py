"""Opt-in ASGI 3 HTTP middleware. No framework dependency."""
from collections import deque

from . import _entry, _finish_entry, _request, bootstrap


class TraceMiddleware:
    def __init__(self, app):
        self.app = app
        bootstrap()

    async def __call__(self, scope, receive, send):
        current = _request.get()
        if scope["type"] != "http" or (current and current["root"] is not None):
            return await self.app(scope, receive, send)

        bootstrap()  # Also starts the worker's exporter after a preload and fork.
        header = next((v.decode("latin-1") for k, v in scope.get("headers", ())
                       if k.lower() == b"traceparent"), None)
        ctx = _entry(header)
        token = _request.set(ctx)
        status = 0
        trailers = finished = False
        tags = {"http.server.kind": "asgi"}

        async def traced_send(message):
            nonlocal status, trailers, finished
            await send(message)
            kind = message["type"]
            if kind == "http.response.start":
                status = message["status"]
                trailers = message.get("trailers", False)
            elif kind in ("http.response.body", "http.response.zerocopysend"):
                finished = not trailers and not message.get("more_body", False)
            elif kind == "http.response.trailers":
                finished = not message.get("more_trailers", False)
            elif kind == "http.response.pathsend":
                finished = True

        try:
            return await self.app(scope, receive, traced_send)
        except BaseException as exc:
            # Avoid exception text, locals and absolute paths. Keep a bounded
            # stack of frame names and line numbers, even for cancelled tasks.
            tags["error.type"] = type(exc).__name__[:128]
            frames = deque(maxlen=32)
            tb = exc.__traceback__
            while tb is not None:
                frames.append("  at %s:%s" % (tb.tb_frame.f_code.co_name[:96], tb.tb_lineno))
                tb = tb.tb_next
            tags["error.stack"] = "\n".join([tags["error.type"], *frames])
            raise
        finally:
            _request.reset(token)
            if not finished:
                tags["mini_apm.incomplete"] = True
            route = getattr(scope.get("route"), "path", None)
            if isinstance(route, str):
                tags["http.route"] = route[:1024]
            _finish_entry(ctx, scope.get("method", "?")[:64], scope.get("path", "/")[:4096],
                          status, not finished or "error.type" in tags, tags)
