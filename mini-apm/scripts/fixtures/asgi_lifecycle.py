"""Run with -S to check the probe using only Python's standard library."""
import asyncio
import sys

from mini_python.asgi import TraceMiddleware


async def lifecycle():
    release = asyncio.Event()

    async def receive():
        return {"type": "http.request", "body": b"unchanged"}

    async def send(message):
        sent.append(message)

    async def detached():
        await release.wait()
        await wrapped({"type": "http", "path": "/detached"}, receive, send)

    async def app(scope, recv, emit):
        assert recv is receive
        if scope["type"] != "http":
            assert emit is send
            return scope["type"]
        path = scope["path"]
        if path == "/before":
            raise ValueError("NEVER_COLLECT")
        if path == "/background":
            children.append(asyncio.create_task(detached()))
        assert (await recv())["body"] == b"unchanged"
        await emit({"type": "http.response.start", "status": 202, "trailers": path == "/trailers"})
        await emit({"type": "http.response.body", "body": b"a", "more_body": True})
        if path == "/cancel":
            raise asyncio.CancelledError()
        if path == "/partial":
            return
        await emit({"type": "http.response.body", "body": b"b"})
        if path == "/trailers":
            await emit({"type": "http.response.trailers", "headers": []})

    wrapped = TraceMiddleware(TraceMiddleware(app))
    children = []
    for kind in ("lifespan", "websocket"):
        assert await wrapped({"type": kind}, receive, send) == kind
    for route in ("/before", "/cancel", "/partial", "/trailers", "/background"):
        sent = []
        try:
            await wrapped({"type": "http", "path": route}, receive, send)
        except ValueError:
            assert route == "/before" and not sent
        except asyncio.CancelledError:
            assert route == "/cancel" and len(sent) == 2
        else:
            assert route not in ("/before", "/cancel")
            if route == "/trailers":
                assert len(sent) == 4 and sent[-1]["type"] == "http.response.trailers"
    release.set()
    await asyncio.gather(*children)
    assert "httpx" not in sys.modules and "fastapi" not in sys.modules


asyncio.run(lifecycle())
print("DONE", flush=True)
sys.stdin.readline()  # Parent waits for the exported reports before allowing exit.
