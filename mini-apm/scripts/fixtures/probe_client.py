"""Local HTTP fixture for check-polyglot-buffer.py. Inject the probe via PYTHONPATH."""
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import sys
import time
from urllib.parse import urlsplit

upstream = urlsplit(sys.argv[1])


class Server(ThreadingHTTPServer):
    request_queue_size = 128


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        route = self.path.partition("?")[0]
        body = b"ok"
        if route == "/slow":
            time.sleep(.3)
        if route in ("/relay", "/many", "/wide"):
            conn = http.client.HTTPConnection(upstream.hostname, upstream.port, timeout=5)
            try:
                count = 1 if route == "/relay" else 100
                for i in range(count):
                    path = "/echo?" + ("x"*1600 if route == "/wide" else str(i))
                    conn.request("GET", path, headers={"X-Fixture": "present"})
                    body = conn.getresponse().read()
                if count > 1:
                    body = str(count).encode()
            finally:
                conn.close()
        self.send_response(500 if route == "/error" else 200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        pass


with Server(("127.0.0.1", 0), Handler) as server:
    print("PORT", server.server_port, flush=True)
    server.serve_forever()
