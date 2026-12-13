#!/usr/bin/env python3
"""Exercise OTLP/HTTP against a disposable Collector using the Python OpenTelemetry SDK."""
import argparse
from contextlib import closing, contextmanager
import gzip
from http.client import HTTPConnection, HTTPSConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import runpy
import socket
import ssl
import subprocess
import threading
import time
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
fixtures = runpy.run_path(str(HERE / "benchmark-tenants.py"))


def http_call(connection, method, path, token, status, body=None, mime=None, gzip_body=False):
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    if mime:
        headers["Content-Type"] = mime
    if gzip_body:
        headers["Content-Encoding"] = "gzip"
        body = gzip.compress(body)
    connection.request(method, path, body, headers)
    with connection.getresponse() as response:
        data = response.read()
        assert response.status == status, (method, path, status, response.status)
    return data


def exercise(legacy, receiver, tokens, ca, legacy_port, otlp_port):
    from opentelemetry._logs import SeverityNumber
    from opentelemetry.exporter.otlp.proto.http import Compression
    from opentelemetry.exporter.otlp.proto.http._log_exporter import OTLPLogExporter
    from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
    from opentelemetry.sdk._logs import LoggerProvider
    from opentelemetry.sdk._logs.export import SimpleLogRecordProcessor
    from opentelemetry.sdk.resources import Resource
    from opentelemetry.sdk.trace import TracerProvider
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.trace import SpanKind, Status, StatusCode

    t = tokens["default"]
    other = tokens["tenant-b"]
    json_mime = "application/json"
    proto_mime = "application/x-protobuf"

    def get(path, token=t["query"], status=200):
        with closing(legacy()) as conn:
            data = http_call(conn, "GET", path, token, status)
        return json.loads(data) if status == 200 else None

    with closing(receiver()) as conn:
        http_call(conn, "POST", "/v1/traces", None, 401, b"", proto_mime)
        http_call(conn, "POST", "/v1/logs", t["query"], 403, b"", proto_mime)
        http_call(conn, "POST", "/v1/metrics", t["ingest"], 200, b"", proto_mime)
        http_call(conn, "POST", "/v1/traces", t["ingest"], 415, b"{}", "text/plain")
    # 415 can be returned before consuming the body. The server may close that connection.
    with closing(receiver()) as conn:
        http_call(conn, "POST", "/v1/traces", t["ingest"], 400, b"\xff", proto_mime)
        assert http_call(conn, "POST", "/v1/traces", t["ingest"], 200, b"", proto_mime) == b""

        stamp = time.time_ns()
        trace = "1234567890abcdef1122334455667788"
        parent = "1234567890abcdea"
        child = "1234567890abcdeb"

        def envelope(sid, pid=""):
            span = {"traceId": trace, "spanId": sid, "name": "fragment", "kind": 1 if pid else 2,
                    "startTimeUnixNano": str(stamp), "endTimeUnixNano": str(stamp + 1000000)}
            if pid:
                span["parentSpanId"] = pid
            return {"resourceSpans":[{"resource":{"attributes":[
                {"key":"service.name","value":{"stringValue":"otlp-fragments"}}]},
                "scopeSpans":[{"spans":[span]}]}]}

        for node in (envelope(child, parent), envelope(parent), envelope(child, parent)):
            http_call(conn, "POST", "/v1/traces", t["ingest"], 200, json.dumps(node).encode(), json_mime)
        bad = envelope("0"*16)
        result = json.loads(http_call(conn, "POST", "/v1/traces", t["ingest"], 200,
                                      json.dumps(bad).encode(), json_mime))
        assert int(result["partialSuccess"]["rejectedSpans"]) == 1
        missing = {"resourceLogs":[{"scopeLogs":[{"logRecords":[{"severityNumber":9,
                   "body":{"stringValue":"uncorrelated"},"timeUnixNano":str(stamp)}]}]}]}
        response = json.loads(http_call(conn,"POST","/v1/logs",t["ingest"],200,json.dumps(missing).encode(),json_mime))
        assert "partialSuccess" not in response or not int(response["partialSuccess"].get("rejectedLogRecords",0))
        missing["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].pop("timeUnixNano")
        response = json.loads(http_call(conn,"POST","/v1/logs",t["ingest"],200,json.dumps(missing).encode(),json_mime))
        assert int(response["partialSuccess"]["rejectedLogRecords"]) == 1
        oversized = b"0" * (1024*1024+1)
        http_call(conn,"POST","/v1/traces",t["ingest"],413,oversized,json_mime,gzip_body=True)

    fragments = get("/api/traces/" + trace)
    assert {span["spanId"] for span in fragments["spans"]} == {parent,child}
    assert next(span for span in fragments["spans"] if span["spanId"] == child)["parentId"] == parent
    assert get("/api/traces?traceId="+trace)["traces"][0]["rootSpanId"] == parent
    get("/api/traces/"+trace, other["query"], 404)
    before=get("/api/system/status")["counts"]
    assert (before["traces"],before["spans"]) == (1,2)
    assert get("/api/overview?service=otlp-fragments")["kpi"]["requests"] == 1

    def actual_500():
        sdk_endpoint = f"https://127.0.0.1:{otlp_port}/v1"
        options = {"certificate_file":str(ca), "headers":{"Authorization":"Bearer "+t["ingest"]},
                   "compression":Compression.Gzip, "timeout":5}
        resource = Resource.create({"service.name":"otel-order","service.instance.id":"otel-order-1"})
        tracer_provider = TracerProvider(resource=resource, shutdown_on_exit=False)
        tracer_provider.add_span_processor(SimpleSpanProcessor(OTLPSpanExporter(endpoint=sdk_endpoint+"/traces", **options)))
        logger_provider = LoggerProvider(resource=resource, shutdown_on_exit=False)
        logger_provider.add_log_record_processor(SimpleLogRecordProcessor(OTLPLogExporter(endpoint=sdk_endpoint+"/logs", **options)))
        tracer = tracer_provider.get_tracer("mini-apm-otlp-test")
        logger = logger_provider.get_logger("demo.order")
        received = {}

        class Order(BaseHTTPRequestHandler):
            def do_GET(self):
                with tracer.start_as_current_span("GET /orders/42",kind=SpanKind.SERVER) as entry:
                    entry.set_attribute("http.request.method","GET")
                    entry.set_attribute("url.path","/orders/42")
                    with tracer.start_as_current_span("validate order",kind=SpanKind.INTERNAL):
                        pass
                    try:
                        raise RuntimeError("order declined password=fake-otel-fixture")
                    except RuntimeError as error:
                        entry.record_exception(error)
                        entry.set_status(Status(StatusCode.ERROR,"order declined"))
                        entry.set_attribute("http.response.status_code",500)
                        timestamp=time.time_ns()
                        logger.emit(timestamp=timestamp,severity_number=SeverityNumber.ERROR,
                                    severity_text="ERROR",body={"message":"Order processing failed",
                                    "account":{"password":"mock-only-structured-value"}})
                        logger.emit(timestamp=timestamp,severity_number=SeverityNumber.INFO,
                                    body="access",attributes={"http.request.method":"GET",
                                    "url.path":"/orders/42","http.response.status_code":500})
                    ctx=entry.get_span_context()
                    received.update(trace=f"{ctx.trace_id:032x}", span=f"{ctx.span_id:016x}")
                self.send_response(500)
                self.end_headers()

            def log_message(self, *args):
                pass

        try:
            with HTTPServer(("127.0.0.1",0),Order) as service:
                worker=threading.Thread(target=service.handle_request)
                worker.start()
                with closing(HTTPConnection("127.0.0.1",service.server_port,timeout=15)) as conn:
                    conn.request("GET","/orders/42")
                    with conn.getresponse() as response:
                        assert response.status==500
                worker.join(15)
                assert not worker.is_alive() and received
        finally:
            tracer_provider.shutdown()
            logger_provider.shutdown()
        return received

    received = actual_500()
    trace, span_id = received["trace"], received["span"]
    path = "/api/traces/" + trace
    detail=get(path)
    assert len(detail["spans"])==2
    entry=next(s for s in detail["spans"] if s["spanId"]==span_id)
    assert entry["error"] and entry["tags"]["http.status_code"]==500
    assert "RuntimeError" in entry["tags"]["error.type"]
    stack = entry["tags"]["error.stack"]
    assert "RuntimeError:" in stack and "fake-otel-fixture" not in stack
    logs=path+f"/spans/{span_id}"
    access=get(logs+"/request-logs")["requestLogs"]
    errors=get(logs+"/application-errors")["applicationErrors"]
    assert len(access)==len(errors)==1
    assert access[0]["status"]==500 and access[0]["path"]=="/orders/42"
    assert all(row["traceId"]==trace and row["spanId"]==span_id for row in access+errors)
    saved=json.loads(errors[0]["message"])
    assert saved["message"]=="Order processing failed" and saved["account"]["password"]=="[REDACTED]"
    get(path,other["query"],404)
    assert get(logs+"/request-logs",other["query"])["requestLogs"] == []
    assert get(logs+"/application-errors",other["query"])["applicationErrors"] == []
    assert get("/api/overview?service=otel-order")["kpi"]["requests"] == 1

    with closing(legacy()) as conn:
        fixture=fixtures["make_trace"](200,time.time_ns()//1000,8)
        http_call(conn,"POST","/v1/traces",t["ingest"],200,gzip.decompress(fixture),json_mime,gzip_body=True)
    legacy_status=get("/api/system/status")["counts"]
    assert (legacy_status["traces"],legacy_status["spans"]) == (3,12), legacy_status
    assert get("/api/system/status", other["query"])["counts"]["traces"]==0
    url=f"https://127.0.0.1:{legacy_port}/#trace?"+urlencode(
        {"id":trace,"tab":"error","span":"|".join((entry["service"],entry["instance"],span_id))})
    return {"realHttpStatus":500,"traceId":trace,"spanId":span_id,"detailUrl":url,"requestLog":access[0],
            "applicationError":errors[0],"exceptionType":entry["tags"]["error.type"],"storedCounts":legacy_status}


@contextmanager
def collector(args, *, memory_mb=512, threads=4, query_connections=None, docker_host=False, seed=None):
    output=args.output.resolve()
    output.mkdir(mode=0o700,parents=True)
    if seed is not None:
        import shutil
        for name in ("mini-apm.duckdb", "mini-apm.duckdb.wal"):
            if (seed/name).exists():
                shutil.copyfile(seed/name,output/name)
    certs=output/"tls"
    fixtures["certificates"](certs, docker_host=docker_host)
    tokens=fixtures["credentials"](output)
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1",0))
        legacy_port=reserved.getsockname()[1]
    env=dict(os.environ,MINI_TENANT_CONFIG=str(output/"tenants.json"),
             MINI_TLS_CERT_FILE=str(certs/"server.pem"),MINI_TLS_KEY_FILE=str(certs/"server.key"),
             MINI_STORAGE_BACKEND="embedded",MINI_BIND_ADDRESS="127.0.0.1",
             MINI_OTLP_PORT=str(args.otlp_port),MINI_INGEST_MAX_MIB="1",MINI_DUCKDB_MEMORY_MB=str(memory_mb),
             MINI_DUCKDB_THREADS=str(threads),MINI_RETENTION_HOURS="0")
    if query_connections is not None:
        env["MINI_QUERY_CONNECTIONS"] = str(query_connections)
    if workers := getattr(args, "http_workers", None):
        env["MINI_HTTP_WORKERS"] = str(workers)
    env.pop("MINI_TLS_BUNDLE_DIR",None)
    env.pop("MINI_AUDIT_LOG",None)
    with (output/"collector.log").open("w") as log:
        process=subprocess.Popen([args.binary.resolve(),str(legacy_port),output],env=env,
                                 stdout=log,stderr=log,start_new_session=True)
    context=ssl.create_default_context(cafile=str(certs/"ca.pem"))
    def connect(port):
        return HTTPSConnection("127.0.0.1",port,context=context,timeout=5)
    keep=False
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise RuntimeError("Collector exited, see collector.log")
            try:
                with closing(connect(legacy_port)) as conn:
                    http_call(conn,"GET","/api/system/status",tokens["default"]["query"],200)
                break
            except OSError:
                time.sleep(.1)
        else:
            raise RuntimeError("Collector readiness timeout")
        yield process, legacy_port, lambda: connect(legacy_port), lambda: connect(args.otlp_port), tokens
        keep=args.keep
    finally:
        if not keep and process.poll() is None:
            process.terminate()
            process.wait(timeout=30)


def run(args):
    with collector(args) as (process, legacy_port, legacy, receiver, tokens):
        result=exercise(legacy,receiver,tokens,args.output.resolve()/"tls/ca.pem",legacy_port,args.otlp_port)
        result.update(collectorPid=process.pid,legacyPort=legacy_port,otlpPort=args.otlp_port)
        rendered=json.dumps(result,indent=2)
        (args.output/"result.json").write_text(rendered+"\n")
        print(rendered,flush=True)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    parser.add_argument("--otlp-port",type=int,default=4318)
    parser.add_argument("--keep",action="store_true",help="keep the standalone fixture running for inspection")
    run(parser.parse_args())
