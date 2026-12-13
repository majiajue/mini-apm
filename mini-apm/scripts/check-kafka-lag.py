#!/usr/bin/env python3
"""Check lag against a disposable local Kafka broker and two isolated HTTPS tenants."""
import argparse
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import time

HERE = Path(__file__).resolve().parent
CONFIG = HERE.parent / "deploy/infra"
otlp = runpy.run_path(str(HERE / "check-otlp.py"))
route = runpy.run_path(str(HERE / "forward-alerts.py"))["Route"]
TARGET = "kafka-check"
BASE = "metrics?view=kafka&instance=" + TARGET


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def broker():
    port = free_port()
    env = dict(NODE_ID="1", PROCESS_ROLES="broker,controller", CONTROLLER_QUORUM_VOTERS="1@127.0.0.1:9093",
               CONTROLLER_LISTENER_NAMES="CONTROLLER", INTER_BROKER_LISTENER_NAME="INTERNAL",
               LISTENER_SECURITY_PROTOCOL_MAP="CONTROLLER:PLAINTEXT,INTERNAL:PLAINTEXT,EXTERNAL:PLAINTEXT",
               LISTENERS="INTERNAL://0.0.0.0:9092,CONTROLLER://0.0.0.0:9093,EXTERNAL://0.0.0.0:9094",
               ADVERTISED_LISTENERS=f"INTERNAL://127.0.0.1:9092,EXTERNAL://127.0.0.1:{port}",
               OFFSETS_TOPIC_REPLICATION_FACTOR="1", OFFSETS_TOPIC_NUM_PARTITIONS="1",
               GROUP_INITIAL_REBALANCE_DELAY_MS="0", HEAP_OPTS="-Xms128m -Xmx256m")
    run = ["docker", "run", "-d", "--rm", "--pull=never", "-p", f"127.0.0.1:{port}:9094"]
    for key, value in env.items():
        run.extend(["-e", f"KAFKA_{key}={value}"])
    cid = subprocess.check_output([*run, "apache/kafka:3.9.1"], text=True).strip()

    def cli(name, *args, stdin=None):
        return subprocess.check_output(["docker", "exec", "-i", cid, f"/opt/kafka/bin/kafka-{name}.sh",
                                        "--bootstrap-server", "127.0.0.1:9092", *args],
                                       input=stdin, text=True, timeout=60)

    try:
        cli("topics", "--create", "--topic", "orders", "--partitions", "2", "--replication-factor", "1")
        for group, topic in [("order-workers", "orders"), ("partial", "orders:0")]:
            cli("consumer-groups", "--group", group, "--topic", topic, "--reset-offsets", "--to-earliest", "--execute")
        cli("console-producer", "--topic", "orders", stdin="order\n" * 100)
        yield f"127.0.0.1:{port}", cli
    finally:
        subprocess.run(["docker", "stop", cid], check=True, stdout=subprocess.DEVNULL)


@contextmanager
def scrape(args, endpoint, token):
    config = args.output / "kafka.yaml"
    config.write_text((CONFIG / "kafka.yaml").read_text().replace("30s", "2s"))
    env = dict(os.environ, MINI_INSTANCE=TARGET, TARGET_ENDPOINT=endpoint, MINI_INGEST_TOKEN=token,
               MINI_CA_FILE=str(args.output.resolve() / "tls/ca.pem"),
               MINI_OTLP_ENDPOINT=f"https://127.0.0.1:{args.otlp_port}")
    base = "--config=file:" + str(CONFIG / "base.yaml")
    subprocess.run([args.contrib, "validate", base, "--config=file:" + str(CONFIG / "kafka.yaml")],
                   env=env, check=True)
    with (args.output / "receiver.log").open("w") as log:
        process = subprocess.Popen([args.contrib, base, "--config=file:" + str(config.resolve())],
                                   env=env, stdout=log, stderr=log)
        try:
            yield
        finally:
            process.terminate()
            process.wait(timeout=15)


def check_group_watch(call, cli):
    def wait_for(read, timeout=40):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            result = read()
            if result:
                return result
            time.sleep(1)
        raise TimeoutError("expected Kafka sample or transition")

    def latest(group):
        return call(BASE + "&group=" + group + "&topic=orders")["points"][-1]

    watch = dict(name="Missing order lag", service="infra.kafka", instance=TARGET, consumerGroup="order-workers",
                 topic="orders", metric="kafka_missing", operator="<", threshold=1, windowMinutes=1)
    call("alerts/rules", dict(watch, consumerGroup=""), expected=400)
    call("alerts/rules", dict(watch, topic=""), expected=400)
    watch["id"] = call("alerts/rules", watch)["id"]
    call("alerts/rules", dict(name="Cluster offline", service="infra.kafka", instance=TARGET,
                             metric="infra_missing", operator="<", threshold=1, windowMinutes=1))
    assert call("alerts/evaluate", {})["triggered"] == 0
    lookup = f"alerts?ruleLimit=1&watchService=infra.kafka&watchInstance={TARGET}"
    assert call(lookup)["watchRule"]["metric"] == "infra_missing"
    assert call(lookup + "&watchGroup=order-workers&watchTopic=orders")["watchRule"]["id"] == watch["id"]
    assert not call(lookup + "&watchGroup=partial&watchTopic=orders")["watchRule"]
    call(lookup + "&watchGroup=partial", expected=400)

    # Only the group in this test's disposable container is removed. Another
    # group continues to export lag from the same topic throughout the gap.
    cli("consumer-groups", "--delete", "--group", "order-workers")
    print("Waiting for the 1 min group window and automatic evaluation", flush=True)
    events = wait_for(lambda: call("alerts?status=firing")["events"], 110)
    assert len(events) == 1 and events[0]["ruleId"] == watch["id"]
    event = events[0]
    last = latest("order-workers")["timestamp"]
    other = latest("partial")["timestamp"]
    gap = event["triggeredAtMs"] - last
    assert gap > 60_000 and other > last + 50_000
    assert call("alerts/ack/" + event["id"], {})["acknowledged"]
    assert call("alerts/evaluate", {})["triggered"] == 0

    cli("consumer-groups", "--group", "order-workers", "--topic", "orders:0", "--reset-offsets",
        "--to-latest", "--execute")
    wait_for(lambda: latest("order-workers")["timestamp"] > event["triggeredAtMs"])
    assert latest("order-workers")["lag"] is None
    call("alerts/evaluate", {})
    assert call("alerts?status=acknowledged")["events"][0]["id"] == event["id"]
    cli("consumer-groups", "--group", "order-workers", "--topic", "orders", "--reset-offsets",
        "--to-latest", "--execute")
    wait_for(lambda: latest("order-workers")["lag"] == 0)
    wait_for(lambda: any(e["id"] == event["id"] for e in call("alerts?status=resolved")["events"]))
    assert not call("alerts?view=changes&delivery=1", tenant="tenant-b")["changes"]
    changes = [e for e in call("alerts?view=changes&delivery=1")["changes"] if e["metric"] == "kafka_missing"]
    assert [e["status"] for e in changes] == ["firing", "resolved"]
    assert all(e["id"] == event["id"] and e["consumerGroup"] == "order-workers"
               and e["topic"] == "orders" and e["instance"] == TARGET for e in changes)
    print(f"PASS group gap {gap} ms, other group active, partial hold and automatic recovery")
    return dict(lastCompleteMs=last, otherGroupMs=other, gapMs=gap, changes=changes)


def exercise(api, tokens, cli, output, watch):
    def call(path, body=None, tenant="default", expected=200):
        with closing(api()) as conn:
            role = "query" if body is None else "admin"
            data = otlp["http_call"](conn, "GET" if body is None else "POST", "/api/" + path,
                                     tokens[tenant][role], expected,
                                     None if body is None else json.dumps(body).encode(), "application/json")
            if expected == 200:
                return json.loads(data)

    def check_lag(expected):
        report = cli("consumer-groups", "--describe", "--group", "order-workers")
        offsets = [line.split() for line in report.splitlines() if line.startswith("order-workers ")]
        assert len(offsets) == 2 and sum(int(row[5]) for row in offsets) == expected, report
        for _ in range(30):
            rows = call(BASE)["groups"]
            if len(rows) == 2 and rows[0]["lag"] == expected:
                assert rows[0]["group"] == "order-workers" and rows[0]["partitions"] == 2
                assert rows[1]["group"] == "partial" and rows[1]["lag"] is None and rows[1]["measured"] == 1
                return rows
            time.sleep(1)
        raise TimeoutError(f"expected lag {expected}, got {rows}")

    initial = check_lag(100)
    assert not call(BASE, tenant="tenant-b")["groups"]
    call(BASE + "&group=partial", expected=400)
    rule = dict(name="Order workers", service="infra.kafka", metric="kafka_lag",
                operator=">", threshold=50, windowMinutes=5)
    call("alerts/rules", dict(rule, operator="<"), expected=400)
    call("alerts/rules", rule)
    call("alerts/evaluate", {})
    events = call("alerts")["events"]
    assert len(events) == 1 and events[0]["actualValue"] == 100
    assert call("alerts/ack/" + events[0]["id"], {})["acknowledged"]
    assert call("alerts/evaluate", {})["triggered"] == 0
    messages = cli("console-consumer", "--topic", "orders", "--group", "order-workers",
                   "--max-messages", "100", "--timeout-ms", "10000", "--consumer-property", "enable.auto.commit=true",
                   "--consumer-property", "auto.commit.interval.ms=300")
    assert len(messages.splitlines()) == 100
    final = check_lag(0)
    call("alerts/evaluate", {})
    changes = call("alerts?view=changes&delivery=1")["changes"]
    assert [e["status"] for e in changes] == ["firing", "resolved"]
    match = route("orders", "", None, {"consumerGroup": ["order-workers"], "topic": ["orders"]})
    assert all(match.accepts(e) and e["id"] == events[0]["id"] for e in changes)
    assert not match.accepts(dict(changes[0], topic="other"))
    assert not call("alerts", tenant="tenant-b")["events"]
    points = call(BASE + "&group=order-workers&topic=orders")["points"]
    assert points[-1]["lag"] == 0 and any(p["lag"] == 100 for p in points)
    result = dict(initial=initial, final=final, changes=changes, points=points)
    if watch:
        result["groupWatch"] = check_group_watch(call, cli)
    (output / "result.json").write_text(json.dumps(result, indent=2))
    print("PASS Kafka lag 100 -> 0, incomplete offsets, isolation, acknowledgement and recovery")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--contrib", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--group-watch", action="store_true", help="Also test a real 1-minute group outage")
    options = parser.parse_args()
    options.keep = False
    options.otlp_port = free_port()
    with otlp["collector"](options) as (_, _, api, _, tokens), broker() as (endpoint, cli):
        with scrape(options, endpoint, tokens["default"]["ingest"]):
            exercise(api, tokens, cli, options.output, options.group_watch)
