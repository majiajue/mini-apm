"""Optional transport for applications already using httpx.AsyncClient."""
import httpx

from . import _begin_client, _finish_client, _traceparent


class AsyncHTTPTransport(httpx.AsyncHTTPTransport):
    async def handle_async_request(self, request):
        url = request.url
        host = "[" + url.host + "]" if ":" in url.host else url.host
        address = host + (":" + str(url.port) if url.port else "") + url.path
        pending = _begin_client(request.method, address[:4096])
        if not pending:
            return await super().handle_async_request(request)
        try:
            # A retry or redirect can reuse the caller's request. Only the
            # wire copy gets this exit ID. Pass through the original stream.
            headers = request.headers.copy()
            headers["traceparent"] = _traceparent(pending)
            wire = httpx.Request(request.method, url, headers=headers, stream=request.stream,
                                 extensions=request.extensions)
            response = await super().handle_async_request(wire)
        except BaseException as exc:
            _finish_client(pending, error=exc)
            raise
        _finish_client(pending, response.status_code)
        return response
