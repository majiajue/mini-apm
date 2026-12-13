"""Python 演示服务（8084）：入口在自身，出口调 demo-order（8081）。

运行（探针经 sitecustomize 自动加载）：
  MINI_SERVICE=py-demo PYTHONPATH=python-agent python python-agent/demo/app.py
"""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import urllib.request


class DemoServer(ThreadingHTTPServer):
    request_queue_size = 128


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 10

    def do_GET(self):
        if self.path.startswith("/api/health"):
            self._json(200, {"ok": True})
            return
        if self.path.startswith("/api/py"):
            try:
                with urllib.request.urlopen("http://127.0.0.1:8081/api/orders/2", timeout=5) as r:
                    upstream = json.loads(r.read().decode("utf-8"))
                self._json(200, {"via": "demo-order", "item": upstream.get("item")})
            except Exception as e:
                self._json(502, {"error": str(e)})
            return
        self._json(404, {"error": "not found"})

    def _json(self, code, obj):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        pass  # 静默默认访问日志


if __name__ == "__main__":
    print("[py-demo] listening on http://127.0.0.1:8084/api/py")
    DemoServer(("127.0.0.1", 8084), Handler).serve_forever()
