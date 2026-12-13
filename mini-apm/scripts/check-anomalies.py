#!/usr/bin/env python3
"""Replay labelled service minutes against a disposable, authenticated Rust collector."""
import argparse
import gzip
import json
import math
from contextlib import closing
from pathlib import Path
import random
import runpy
import socket
import time
from urllib.parse import urlencode

helpers = runpy.run_path(str(Path(__file__).with_name("check-otlp.py")))
MINUTE = 60000
SERVICES = ("checkout", "inventory", "catalog", "billing")
METRICS = ("adaptive_p95_ms", "adaptive_error_rate")


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def call(client, token, path, data=None, status=200):
    headers = {"Authorization": "Bearer " + token} if token else {}
    body = None
    if data is not None:
        body = json.dumps(data).encode()
        headers["Content-Type"] = "application/json"
        if path.startswith("/v1/"):
            headers["Content-Encoding"] = "gzip"
            body = gzip.compress(body, compresslevel=1)
        if isinstance(data, list):
            headers["X-Mini-Trace-Batch"] = "1"
    client.request("GET" if data is None else "POST", path, body, headers)
    with client.getresponse() as r:
        raw = r.read()
        assert r.status == status, (path, r.status, status)
        return json.loads(raw) if raw and raw[:1] in (b"{", b"[") else raw


def rule(service, metric):
    return dict(name=service + " " + metric, service=service, metric=metric, windowMinutes=1,
                operator=">", threshold=0, severity="warning", enabled=True)


def traces(service, minute, seq, n, delay, errors, rng, mild=False):
    spike_ms, error_probability = (25, 0.10) if mild else (85, 0.25)
    batch = []
    for i in range(n):
        key = seq * 100 + i + 1
        tid, sid = f"{key:032x}", f"{key:016x}"
        bad = rng.random() < (error_probability if errors else 0.012)
        ms = 40 + n * 0.5 + rng.gauss(0, 9) + (spike_ms if delay else 0)
        stamp = (minute + 500 * (i + 1)) * 1000
        root = dict(spanId=sid, kind="ENTRY", component="http-server", name="GET /orders",
                    startMicros=stamp, durationMicros=int(ms*1000), error=bad,
                    tags={"http.status_code": "500" if bad else "200"})
        sql = dict(spanId=f"{key+10000000:016x}", parentId=sid, kind="EXIT", component="jdbc",
                   name="SELECT price FROM products WHERE id=123", tags={"db.system": "postgresql"},
                   startMicros=stamp+1000, durationMicros=int(ms*700), error=bad)
        batch.append(dict(service=service, instance="app-1", traceId=tid, rootSpanId=sid, spans=[root, sql]))
    return batch


def seed(client, token, end, seed_value, mild):
    rng = random.Random(seed_value)
    labels, count = {}, 0
    for k, service in enumerate(SERVICES):
        for i in range(240):
            minute = end + (i-240)*MINUTE
            n = int(49+9*math.sin(i*0.21+k)+rng.randint(-5, 5))
            a = i in (78, 79, 80, 134, 135, 136, 237, 238, 239)
            b = i in (93, 94, 95, 170, 171, 172, 237, 238, 239)
            batch = traces(service, minute, 240*k+i, n, a, b, rng, mild)
            call(client, token, "/v1/traces", batch)
            count += n
            if i >= 60:
                labels[service, minute] = (a, b)
    return labels, count


def score(client, token, end, labels):
    stats = {name: dict(tp=0, fp=0, tn=0, fn=0, skipped=0) for name in METRICS}
    seen = set()
    signals = {metric: {} for metric in METRICS}
    for service in SERVICES:
        for offset in range(0, 180, 30):
            anchor = end-offset*MINUTE
            report = call(client, token, "/api/anomalies?"+urlencode(dict(service=service, endMs=anchor)))
            assert len(report["points"]) == 30 and report["endMs"] == anchor
            for row in report["points"]:
                key = service, row["startMs"]
                assert key not in seen
                seen.add(key)
                for metric, field, label in zip(METRICS, ("latencyHigh", "errorsHigh"), labels[key]):
                    flag = row[field]
                    action = row["latencyAction" if field == "latencyHigh" else "errorAction"]
                    assert action in {"hold", "fire", "clear"}
                    assert action != "fire" or flag is True
                    signals[metric][key] = (label, action)
                    bucket = "skipped" if flag is None else ("t" if flag == label else "f")+("p" if flag else "n")
                    stats[metric][bucket] += 1
    assert seen == labels.keys()
    # Separate classification from notification eligibility. Count each
    # contiguous injected incident once if any minute reached the fire gate.
    for metric, s in stats.items():
        s["falseFireMinutes"] = 0
        s["detectedIncidents"] = 0
        for service in SERVICES:
            detected = False
            for minute in range(end-180*MINUTE, end, MINUTE):
                label, action = signals[metric][service, minute]
                if not label:
                    s["falseFireMinutes"] += int(action == "fire")
                    detected = False
                elif action == "fire" and not detected:
                    s["detectedIncidents"] += 1
                    detected = True
        assert s["skipped"] == 0 and s["tp"]+s["fn"] == 36
        s["falsePositivePct"] = round(100*s["fp"]/(s["tn"]+s["fp"]), 3)
        s["recallPct"] = round(100*s["tp"]/(s["tp"]+s["fn"]), 3)
    return stats


def periodic(client, tokens, end):
    """A scheduled ten-minute peak, with one three-minute regression inside it."""
    rng = random.Random(42)
    seq = 10000
    for day in (3, 2, 1, 0):
        for i in (range(65, 85) if day else range(90)):
            peak = 70 <= i < 80
            incident = day == 0 and 73 <= i < 76
            minute = end + (i-90-day*1440)*MINUTE
            batch = traces("nightly", minute, seq, 40, False, False, rng)
            seq += 1
            for j, item in enumerate(batch):
                bad = j < (12 if incident else 4 if peak else 0)
                root, sql = item["spans"]
                root.update(durationMicros=145000 if incident else 100000 if peak else 45000,
                            error=bad, tags={"http.status_code": "500" if bad else "200"})
                sql.update(durationMicros=root["durationMicros"]//2, error=bad)
            call(client, tokens["ingest"], "/v1/traces", batch)
    points = call(client, tokens["query"], f"/api/anomalies?service=nightly&endMs={end}")["points"]
    assert len(points) == 30
    result = {}
    for field in ("latencyHigh", "errorsHigh"):
        assert all(row[field] is not None for row in points)
        incident = sum(row[field] for row in points[13:16])
        result[field] = dict(tp=incident, fp=sum(row[field] for row in points)-incident,
                             positives=3, negatives=27)
    result["dailyMinutes"] = sum(row.get("baseline") == "daily" for row in points)
    return result


def cross_service(client, tokens, end):
    """Three real service fragments per trace plus an unrelated simultaneous slow service."""
    read, ingest = (tokens["default"][role] for role in ("query", "ingest"))
    services = ("gateway", "checkout", "inventory")
    # Four fragments per request, 16 requests per batch. Span IDs intentionally
    # repeat on other traces to exercise the full (trace ID, parent ID) join.
    for m in range(15):
        for part in range(2):
            batch = []
            for i in range(part*16, (part+1)*16):
                tid = f"{1+m*32+i:032x}"
                stamp = (end-(15-m)*MINUTE+i*1000)*1000
                bad = m == 14 and i < 8
                for j, service in enumerate((*services, "unrelated")):
                    root = f"{2*j+1:016x}"
                    duration = (140000 if m == 14 else 40000) - 6000*j + i
                    entry = dict(spanId=root, kind="ENTRY", component="http-server",
                                 name="GET /stock", startMicros=stamp+2000*j,
                                 durationMicros=duration, error=bad, tags={})
                    if j:
                        entry["parentId"] = f"{2*j:016x}" if j < 3 else "0000000000000002"
                    spans = [entry]
                    if j < 2:
                        spans.append(dict(spanId=f"{2*j+2:016x}", parentId=root, kind="EXIT",
                                          component="http-client", name="GET /stock",
                                          startMicros=entry["startMicros"]+1000,
                                          durationMicros=duration-3000, error=bad, tags={}))
                    batch.append(dict(service=service, instance=service+"-1", rootSpanId=root,
                                      traceId=tid if j < 3 else "f"+tid[1:], spans=spans))
            call(client, ingest, "/v1/traces", batch)
    # A retry must not double the sample count.
    call(client, ingest, "/v1/traces", batch)
    for j, service in enumerate(services):
        path = f"/api/anomalies?service={service}&view=evidence&endMs={end}"
        evidence = call(client, read, path)
        other = call(client, tokens["tenant-b"]["query"], path)
        assert not other["causes"] and not other["impact"]["sampledTraces"]
        impact = evidence["impact"]
        assert impact["linkedTraces"] == impact["sampledTraces"] == 8
        assert impact["services"] == impact["instances"] == 3
        assert not impact["truncated"] and impact["edgeCount"] == 2
        assert {(e["caller"], e["callee"]) for e in impact["edges"]} == set(zip(services, services[1:]))
        for edge in impact["edges"]:
            assert edge["traces"] == 8
            sample = edge["sample"]
            trace = call(client, read, "/api/traces/"+sample["traceId"])["spans"]
            assert any(s["spanId"] == sample["spanId"] and s["service"] == sample["service"]
                       and s["kind"] == "ENTRY" and s["error"] for s in trace)
        children = [c for c in evidence["causes"] if c["kind"] == "downstream"]
        assert [c["label"] for c in children] == list(services[j+1:j+2])
        if not children:
            continue
        cause = children[0]
        assert cause["samples"] == 32 and cause["history"] == 320
        assert cause["errorRate"] == 25 and cause["previousRate"] == 0
        assert abs(cause["meanMs"]-cause["previousMs"]-100) < 1e-6
        sample = cause["sample"]
        tid, sid = sample["traceId"], sample["spanId"]
        trace = call(client, read, "/api/traces/"+tid)["spans"]
        assert len(trace) == 5
        child = next(s for s in trace if s["spanId"] == sid)
        assert child["service"] == services[j+1] and child["kind"] == "ENTRY"
        assert any(s["spanId"] == child["parentId"] and s["service"] == service
                   and s["kind"] == "EXIT" for s in trace)
        row = dict(eventId=f"{j+1:064x}", traceId=tid, spanId=sid, level="ERROR",
                   service=sample["service"], instance=sample["instance"], logger="test.stock",
                   timestamp=end-50000, message="Stock lookup timeout")
        call(client, ingest, "/v1/application-logs", {"entries": [row]})
        logs = call(client, read, "/api/logs/search", dict(kind="application", service=sample["service"],
                    traceId=tid, fromMs=end-MINUTE, toMs=end-1))
        assert [r["spanId"] for r in logs["logs"]] == [sid]
    return dict(anchorMs=end, services=services, traces=480)


def exercise(args):
    args.otlp_port = port()
    with helpers["collector"](args) as (proc, https, connect, _, tokens), closing(connect()) as c:
        user = tokens["default"]
        read, admin, ingest = (user[k] for k in ("query", "admin", "ingest"))
        end = int(time.time()//60)*MINUTE
        if args.cross_service:
            result = cross_service(c, tokens, end)
            (args.output/"cross.json").write_text(json.dumps(result, indent=2))
            print("PASS cross-service edges, isolation, retries and application logs", result)
            return
        if args.periodic:
            result = periodic(c, user, end)
            print("scheduled peak", result, flush=True)
            (args.output/"periodic.json").write_text(json.dumps(result, indent=2))
            return
        labels, count = seed(c, ingest, end, args.seed, args.mild)
        stats = score(c, read, end, labels)
        print("labelled replay", count, stats, flush=True)
        if args.mild:
            # Do not condition the held-out sensitivity score on firing the final two alerts.
            result = dict(seed=args.seed, endMs=end, seedTraces=count, metrics=stats)
            (args.output/"mild.json").write_text(json.dumps(result, indent=2))
            return
        path = "/api/anomalies?service=checkout"
        call(c, None, path, status=401)
        call(c, read, "/api/anomalies?service=*", status=400)
        call(c, read, path+"&endMs=9223372036854775807", status=400)
        assert all(p["latencyHigh"] is None for p in call(c, tokens["tenant-b"]["query"], path)["points"])
        call(c, read, "/api/alerts/rules", rule("checkout", METRICS[0]), 403)
        call(c, admin, "/api/alerts/rules", rule("*", METRICS[0]), 400)
        # Align the last complete minute even if ingestion crossed a UTC boundary.
        now = int(time.time()//60)*MINUTE
        if time.time()%60 > 55:
            time.sleep(61-time.time()%60)
            now = int(time.time()//60)*MINUTE
        for i in range((now-end)//MINUTE):
            batch = traces("checkout", end+i*MINUTE, 3000+i, 52, True, True, random.Random(i))
            call(c, ingest, "/v1/traces", batch)
        report = call(c, read, path)
        point = report["points"][-1]
        assert point["latencyHigh"] and point["errorsHigh"], point
        evidence = call(c, read, path+"&view=evidence")
        assert evidence["slowSql"] and evidence["traces"]
        assert {r["kind"] for r in evidence["causes"]} == {"sql", "instance"}
        assert "id=123" not in json.dumps(evidence)
        for r in evidence["causes"]:
            assert r["meanMs"] > r["previousMs"] and r["samples"] == point["samples"]
            sample = r["sample"]
            record = call(c, read, "/api/traces/"+sample["traceId"])
            assert any(x["spanId"] == sample["spanId"] for x in record["spans"])
        assert not call(c, tokens["tenant-b"]["query"], path+"&view=evidence")["causes"]
        t = evidence["traces"][0]
        trace = call(c, read, "/api/traces/"+t["traceId"])
        assert len(trace["spans"]) == 2
        entry = dict(eventId="a"*64, traceId=t["traceId"], spanId=t["spanId"], level="ERROR",
                     service="checkout", instance="app-1", logger="test.orders", timestamp=now-30000,
                     message="Checkout latency incident")
        call(c, ingest, "/v1/application-logs", {"entries": [entry]})
        logs = call(c, read, "/api/logs/search", dict(kind="application", service="checkout",
                    traceId=t["traceId"], fromMs=now-MINUTE, toMs=now-1))
        assert logs["logs"][0]["eventId"] == entry["eventId"]
        for metric in METRICS:
            call(c, admin, "/api/alerts/rules", rule("checkout", metric))
        call(c, admin, "/api/alerts/evaluate", {})
        def dynamic_events():
            return [e for e in call(c, read, "/api/alerts")["events"] if e["metric"] in METRICS]
        events = dynamic_events()
        assert {e["metric"] for e in events} == set(METRICS) and len(events) == 2
        for e in events:
            assert e["actualValue"] > e["threshold"] > 0
        call(c, admin, "/api/alerts/ack/"+events[0]["id"], {})
        call(c, admin, "/api/alerts/evaluate", {})
        assert sorted(e["status"] for e in dynamic_events()) == ["acknowledged", "firing"]
        assert not call(c, tokens["tenant-b"]["query"], "/api/alerts")["events"]
        result = dict(seed=args.seed, endMs=end, anchorMs=now, seedTraces=count, metrics=stats, port=https, pid=proc.pid)
        (args.output/"replay.json").write_text(json.dumps(result, indent=2))
        print("PASS isolation, evidence, dynamic limits, ack and deduplication", result, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--seed", type=int, default=713)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--cross-service", action="store_true",
                      help="verify downstream ranking, sample traces and application logs")
    mode.add_argument("--periodic", action="store_true",
                      help="score a recurring daily peak with an injected three-minute incident")
    mode.add_argument("--mild", action="store_true",
                        help="score +25 ms and 10%% error probability only, skip alert fixtures")
    parser.set_defaults(keep=False)
    exercise(parser.parse_args())
