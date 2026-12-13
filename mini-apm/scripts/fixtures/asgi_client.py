"""Optional integration fixture for applications using FastAPI and HTTPX."""
import asyncio
from contextlib import asynccontextmanager
import json
import socket
import sys
from urllib.request import Request as StdRequest, urlopen

from fastapi import FastAPI, Request
from fastapi.responses import StreamingResponse
import httpx
import uvicorn

from mini_python.asgi import TraceMiddleware
from mini_python.httpx import AsyncHTTPTransport

origin = sys.argv[1]


@asynccontextmanager
async def lifespan(app):
    async with httpx.AsyncClient(transport=AsyncHTTPTransport(), timeout=6) as client:
        app.state.client = client
        yield


app = FastAPI(lifespan=lifespan)


def sync_call():
    with urlopen(StdRequest(origin + "/echo", headers={"X-Fixture": "present"}), timeout=6) as r:
        return r.read().decode()


@app.post("/relay/{index}")
async def relay(index: int, request: Request):
    assert request.headers["x-fixture"] == "present"
    assert await request.body() == f"payload-/relay/{index}".encode()
    await asyncio.sleep(.001 * (index % 7))
    client = app.state.client
    outbound = client.build_request("GET", origin + "/echo?key=NEVER_COLLECT",
                                    headers={"X-Fixture": "present", "Traceparent": "replace-me"})
    reply, other = await asyncio.gather(client.send(outbound), asyncio.to_thread(sync_call))
    assert outbound.headers["traceparent"] == "replace-me"

    async def chunks():
        yield b'{"parents":'
        await asyncio.sleep(.002)
        yield json.dumps([reply.text, other]).encode() + b"}"

    return StreamingResponse(chunks(), media_type="application/json")


@app.get("/fail")
async def fail():
    raise RuntimeError("NEVER_COLLECT")


@app.get("/order")
async def order():
    response = await app.state.client.get(origin + "/api/orders/1")
    return response.json()


if __name__ == "__main__":
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        sock.listen(128)
        print("PORT", sock.getsockname()[1], flush=True)
        # Double wrapping must not generate duplicate entries.
        config = uvicorn.Config(TraceMiddleware(TraceMiddleware(app)), log_level="error",
                                loop="asyncio", http="h11", access_log=False)
        uvicorn.Server(config).run(sockets=[sock])
