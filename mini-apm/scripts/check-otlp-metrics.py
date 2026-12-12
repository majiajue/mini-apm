#!/usr/bin/env python3
"""Verify OTLP metrics using a real JVM with the official OpenTelemetry Java agent."""
import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import runpy
import subprocess
import time
from urllib.parse import urlencode

otlp = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))
JAVA_SERVER = """
import com.sun.net.httpserver.HttpServer;
import java.net.InetSocketAddress;
import java.nio.file.Files;
import java.nio.file.Path;

class MetricsDemo {
    public static void main(String[] args) throws Exception {
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/orders", exchange -> {
            int delay = Integer.parseInt(exchange.getRequestURI().getRawQuery());
            try { Thread.sleep(delay); } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            int status = delay >= 90 ? 500 : 200;
            try (exchange) { exchange.sendResponseHeaders(status, -1); }
        });
        server.start();
        Files.writeString(Path.of(args[0]), Integer.toString(server.getAddress().getPort()));
    }
}
"""


def query(legacy, token, path):
    with closing(legacy()) as conn:
        return json.loads(otlp["http_call"](conn, "GET", path, token, 200))


def wire_checks(legacy, receiver, tokens):
    a, b = tokens["default"], tokens["tenant-b"]
    time_ns = time.time_ns()
    scope = {"scope":{"name":"fixture"}, "metrics":[
        {"name":"jvm.memory.used", "unit":"By", "gauge":{"dataPoints":[
            {"timeUnixNano":str(time_ns+i),"asInt": str(268435456+i),
             "attributes":[{"key":"jvm.memory.type","value":{"stringValue":"heap"}},
                           {"key":"api.token","value":{"stringValue":"fixture-secret"}}]}
            for i in range(2)]}},
        {"name":"http.server.request.duration", "unit":"s", "histogram":{"aggregationTemporality":1,
            "dataPoints":[{"timeUnixNano":str(time_ns+1),"startTimeUnixNano":str(time_ns-1_000_000_000),
                           "count":"20","sum":.5,"explicitBounds":[.01,.05],"bucketCounts":["1","19","0"]}]}},
        {"name":"unsupported", "summary":{"dataPoints":[{"timeUnixNano":str(time_ns),"count":"1","sum":1}]}},
    ]}
    payload = {"resourceMetrics":[{"resource":{"attributes":[{"key":"service.name",
               "value":{"stringValue":"metric-fixture"}}]}, "scopeMetrics":[scope]}]}
    path = "/api/metrics?service=metric-fixture"
    encoded = json.dumps(payload).encode()
    call = otlp["http_call"]
    with closing(receiver()) as conn:
        call(conn,"POST","/v1/metrics",None,401,encoded,"application/json")
        call(conn,"POST","/v1/metrics",a["query"],403,encoded,"application/json")
        call(conn,"POST","/v1/metrics",a["ingest"],413,b"0"*(1024*1024+1),"application/json",gzip_body=True)
        for _ in range(2):
            response = call(conn,"POST","/v1/metrics",a["ingest"],200,encoded,"application/json",gzip_body=True)
            assert int(json.loads(response)["partialSuccess"]["rejectedDataPoints"]) == 1
    a_data = query(legacy,a["query"],path)
    flat = [m for snap in a_data["snapshots"] for m in snap["metrics"]]
    assert len(flat) == 3 and "fixture-secret" not in json.dumps(a_data), a_data
    numbers = [m for m in flat if m["type"]=="gauge"]
    assert {m["otlp"]["timeUnixNano"] for m in numbers} == {str(time_ns), str(time_ns+1)}
    histogram = next(m["otlp"]["histogram"] for m in flat if m["type"]=="histogram")
    assert histogram["count"] == "20" and histogram["bucketCounts"] == ["1","19","0"]
    assert query(legacy,b["query"],path)["snapshots"] == []
    with closing(receiver()) as conn:
        clone = json.loads(encoded)
        clone["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0]["gauge"]["dataPoints"][0]["asInt"] = "99"
        call(conn,"POST","/v1/metrics",b["ingest"],200,json.dumps(clone).encode(),"application/json")
    b_data = query(legacy,b["query"],path)
    assert query(legacy,a["query"],path) == a_data
    assert 99 in [m["value"] for s in b_data["snapshots"] for m in s["metrics"]]
    return {"service":"metric-fixture","pointsAfterRetry":len(flat),"tenantsIsolated":True}


def java_metrics(args, legacy, tenant):
    out = args.output.resolve()
    ready = out/"java-port.txt"
    java = out/"MetricsDemo.java"
    java.write_text(JAVA_SERVER)
    subprocess.run(["javac", str(java)], check=True)
    env = dict(os.environ, OTEL_SERVICE_NAME="otel-jvm-demo",
               OTEL_RESOURCE_ATTRIBUTES="service.instance.id=jvm-demo-1",
               OTEL_METRIC_EXPORT_INTERVAL="1500", OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf",
               OTEL_EXPORTER_OTLP_METRICS_ENDPOINT=f"https://127.0.0.1:{args.otlp_port}/v1/metrics",
               OTEL_EXPORTER_OTLP_CERTIFICATE=str(out/"tls/ca.pem"),
               OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer%20"+tenant["ingest"],
               OTEL_EXPORTER_OTLP_COMPRESSION="gzip", OTEL_SEMCONV_STABILITY_OPT_IN="http",
               OTEL_TRACES_EXPORTER="none", OTEL_LOGS_EXPORTER="none", OTEL_METRICS_EXPORTER="otlp")
    with (out/"java.log").open("w") as log:
        demo = subprocess.Popen(["java","-javaagent:"+str(args.java_agent.resolve()),"-Xmx256m",
                                "-cp",str(out),"MetricsDemo",str(ready)], env=env, stdout=log, stderr=log)
    path = "/api/metrics?service=otel-jvm-demo&instance=jvm-demo-1&limit=200"
    def samples():
        return query(legacy,tenant["query"],path)["snapshots"]
    http_codes = []
    try:
        for _ in range(120):
            if ready.exists() and ready.read_text().strip():
                break
            if demo.poll() is not None:
                raise RuntimeError("Java demo exited, see java.log")
            time.sleep(.1)
        else:
            raise RuntimeError("Java demo timed out")
        with closing(HTTPConnection("127.0.0.1",int(ready.read_text()),timeout=4)) as conn:
            for period in ([25,35,95], [45,60,120,140], [15,25,95], [50,80,100]):
                for delay in period:
                    conn.request("GET","/orders?"+str(delay))
                    with conn.getresponse() as response:
                        assert response.status == (500 if delay>=90 else 200)
                        http_codes.append(response.status)
                        response.read()
                time.sleep(2)
        snapshots = samples()
        assert len(snapshots) >= 3
        heap = next(m for s in reversed(snapshots) for m in s["metrics"] if
                    m["name"]=="jvm.memory.used" and m["labels"].get("jvm.memory.type")=="heap" and m["value"]>0)
        http = {}
        for s in snapshots:
            for m in s["metrics"]:
                if m["name"] == "http.server.request.duration":
                    hist = m["otlp"]["histogram"]
                    assert m["otlp"]["unit"] == "s" and m["otlp"]["aggregationTemporality"] == "cumulative"
                    assert sum(map(int,hist["bucketCounts"])) == int(hist["count"])
                    http[json.dumps(m["labels"],sort_keys=True)] = hist
        matching = {code:sum(int(h["count"]) for k,h in http.items()
                            if json.loads(k).get("http.response.status_code")==code) for code in set(http_codes)}
        assert matching == {code:http_codes.count(code) for code in matching}, (matching,http_codes,http)
        assert any(m["name"]=="jvm.thread.count" for s in snapshots for m in s["metrics"])
    finally:
        demo.terminate()
        demo.wait(timeout=20)
    return {"service":"otel-jvm-demo","instance":"jvm-demo-1","heap":heap,
            "httpCounts":matching,"latestHistograms":http,"snapshots":len(snapshots),
            "firstMs":snapshots[0]["timestamp"],"lastMs":snapshots[-1]["timestamp"]}


def run(args):
    with otlp["collector"](args) as (process, legacy_port, legacy, receiver, tokens):
        wire = wire_checks(legacy, receiver, tokens)
        java = java_metrics(args, legacy, tokens["default"])
        rest = otlp["exercise"](legacy, receiver, tokens, args.output.resolve()/"tls/ca.pem", legacy_port, args.otlp_port)
        params = {"service":java["service"],"instance":java["instance"]}
        result = {"collectorPid":process.pid,"otlpPort":args.otlp_port,"queryPort":legacy_port,
                  "metricsUrl":f"https://127.0.0.1:{legacy_port}/#metrics?"+urlencode(params),
                  "wire":wire,"java":java,"traceAndLogRegression":rest}
        rendered = json.dumps(result,indent=2)
        (args.output/"metrics-result.json").write_text(rendered+"\n")
        print(rendered,flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--output",type=Path,required=True)
    parser.add_argument("--java-agent",type=Path,required=True,help="official OpenTelemetry Java agent JAR")
    parser.add_argument("--otlp-port",type=int,default=14318)
    parser.add_argument("--keep",action="store_true")
    run(parser.parse_args())
