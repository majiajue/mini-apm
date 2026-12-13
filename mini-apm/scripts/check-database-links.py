#!/usr/bin/env python3
"""Test real JDBC -> SQL calls -> matching OTLP metrics on isolated loopback ports."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
import json
import os
from pathlib import Path
import runpy
import secrets
import shutil
import socket
import subprocess
import time
from urllib.parse import urlencode
from urllib.request import urlopen
from zipfile import ZipFile

HERE = Path(__file__).resolve().parent
CONFIG = HERE.parent / "deploy/infra"
otlp = runpy.run_path(str(HERE / "check-otlp.py"))


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait(check):
    for _ in range(150):
        try:
            value = check()
            if value:
                return value
        except (ConnectionError, OSError):
            pass
        time.sleep(.3)
    raise RuntimeError("Timed out waiting for " + check.__name__)


def database(stack, mysql, password):
    key, internal, image = (("MYSQL_ROOT_PASSWORD", "3306", "mysql:8.4") if mysql else
                            ("POSTGRES_PASSWORD", "5432", "postgres:16"))
    cid = subprocess.check_output(["docker", "run", "--rm", "--pull=never", "-d", "-e", key,
                                   "-p", "127.0.0.1::" + internal, image],
                                  env=dict(os.environ, **{key: password}), text=True).strip()
    stack.callback(subprocess.run, ["docker", "stop", cid], check=True, stdout=subprocess.DEVNULL)
    endpoint = subprocess.check_output(["docker", "port", cid, internal], text=True).strip()
    assert endpoint.startswith("127.0.0.1:")
    return cid, endpoint


def prepare(args, legacy, config, fixture, drivers=()):
    client = args.output / "client"
    client.mkdir()
    dist = HERE.parent / "dist/agent"
    for name in ("mini-bootstrap.jar", "agent-core.jar", "bridge.jar"):
        shutil.copyfile(dist / name, client / name)
    shutil.copytree(dist / "lib", client / "lib")
    (client / "agent.conf").write_text(
        f"collector.url=https://127.0.0.1:{legacy}\nflush.interval.ms=300\n"
        + config)
    subprocess.run(["keytool", "-importcert", "-noprompt", "-file", args.output / "tls/ca.pem",
                    "-keystore", client / "trust.p12", "-storepass", "changeit"], check=True, capture_output=True)
    lib = client / "app"
    lib.mkdir()
    with ZipFile(HERE.parent / "demo/demo-order/target/demo-order.jar") as jar:
        for entry in jar.namelist():
            if entry.startswith("BOOT-INF/lib/") and entry.endswith(".jar"):
                (lib / Path(entry).name).write_bytes(jar.read(entry))
    cp = os.pathsep.join(map(str, [lib, lib / "*", *drivers]))
    subprocess.run(["javac", "--release", "17", "-proc:none", "-cp", cp, "-d", lib,
                    HERE / "fixtures" / fixture], check=True)
    return client, cp


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def exercise(args, stack, legacy, api, tokens):
    password = secrets.token_hex(20)
    pg, postgres = database(stack, False, password)
    _, mysql = database(stack, True, password)
    routes = {name: "jdbc:postgresql://" + postgres + "/" + name
              for name in ("orders", "archive", "unmapped", "ambiguous")}
    routes["mysql"] = "jdbc:mysql://" + mysql + "/mysql"
    config = ("".join(f"jdbc.target.{name}-db={routes[name]}\n" for name in ("orders", "archive", "mysql"))
        + "".join(f"jdbc.target.conflict-{n}={routes['ambiguous']}\n" for n in (1, 2)))
    client, cp = prepare(args, legacy, config, "DatabaseClient.java", [args.pg_jar, args.mysql_jar])

    def start(name, command, **env):
        log = stack.enter_context((args.output / (name + ".log")).open("w"))
        process = subprocess.Popen(command, env=dict(os.environ, **env), stdout=log, stderr=log)
        stack.callback(stop, process)

    def ready(endpoint):
        with closing(socket.create_connection(("127.0.0.1", int(endpoint.split(":")[1])), timeout=2)) as conn:
            return conn.recv(4)

    wait(lambda: subprocess.run(["docker", "exec", pg, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                                capture_output=True).returncode == 0)
    for name in routes:
        if name != "mysql":
            subprocess.run(["docker", "exec", pg, "createdb", "-U", "postgres", name], check=True)
    wait(lambda: ready(mysql))
    for name in ("orders", "archive", "mysql"):
        engine = "mysql" if name == "mysql" else "postgresql"
        config = args.output / (name + ".yaml")
        profile = (CONFIG / (engine + ".yaml")).read_text().replace("30s", "2s")
        if engine == "postgresql":
            # The disposable loopback container has no TLS. Keep deployment profiles unchanged.
            profile = profile.replace("  postgresql:\n", "  postgresql:\n    tls:\n      insecure: true\n")
        config.write_text(profile)
        start(name, [args.contrib, "--config=file:" + str(CONFIG / "base.yaml"), "--config=file:" + str(config)],
              TARGET_ENDPOINT=mysql if name == "mysql" else postgres, TARGET_DATABASE=name,
              TARGET_USER="root" if name == "mysql" else "postgres", TARGET_PASSWORD=password,
              MINI_INSTANCE=name + "-db", MINI_OTLP_ENDPOINT=f"https://127.0.0.1:{args.otlp_port}",
              MINI_CA_FILE=str(args.output / "tls/ca.pem"), MINI_INGEST_TOKEN=tokens["default"]["ingest"])
    http = port()
    urls = {"URL_" + name: route + ("?allowPublicKeyRetrieval=true&sslMode=DISABLED" if name == "mysql"
                                     else "?ApplicationName=private_url_marker") for name, route in routes.items()}
    start("app", ["java", "-Xmx192m", f"-javaagent:{client}/mini-bootstrap.jar=multi-db",
                  f"-Djavax.net.ssl.trustStore={client}/trust.p12", "-Djavax.net.ssl.trustStorePassword=changeit",
                  "-cp", cp, "fixture.DatabaseClient", "--server.address=127.0.0.1", f"--server.port={http}"],
          MINI_INGEST_TOKEN_FILE=str(args.output / "default-ingest.token"), DB_PASSWORD=password, **urls)

    def request(path, timeout=8):
        with urlopen(f"http://127.0.0.1:{http}/" + path, timeout=8) as response:
            return response.read()

    def get(path, tenant="default", role="query", status=200, **params):
        with closing(api()) as conn:
            data = otlp["http_call"](conn, "GET", "/api/" + path + "?" + urlencode(params),
                                     tokens[tenant][role], status)
            for marker in ["private_bind_marker", "private_url_marker", "jdbc:", password]:
                assert marker.encode() not in data, "unexpected raw JDBC data"
            return json.loads(data) if status == 200 else None

    wait(lambda: request("ready") == b"ready")
    for name in routes:
        assert request("query/" + name) == b"ok"

    def traces():
        rows = get("traces", service="multi-db")["traces"]
        return rows if len([row for row in rows if row["spanCount"] > 1]) >= len(routes) else None

    ids = {}
    for row in wait(traces):
        if row["spanCount"] == 1:
            continue
        spans = get("traces/" + row["traceId"])["spans"]
        root = next(s for s in spans if s["kind"] == "ENTRY")
        name = root["name"].split("/")[-1]
        assert name in routes and name not in ids, name
        ids[name] = row["traceId"]
        target = None if name in ("unmapped", "ambiguous") else name + "-db"
        sql = [s for s in spans if s["component"] == "jdbc"]
        assert len(sql) == len(spans) - 1 == (27 if name == "orders" else 3), (name, len(sql))
        assert all(s["parentId"] == root["spanId"] and s["name"].startswith("SELECT") for s in sql), sql[0]["name"]
        assert all(s["tags"].get("mini_apm.db.instance") == target for s in sql), name
        assert len({s["tags"]["mini.sql.fingerprint"] for s in sql}) == 2
    assert set(ids) == set(routes)
    groups = get("overview", service="multi-db")["slowSql"]
    assert sorted(g["calls"] for g in groups) == [1, 2, 4, 32], groups
    checked = set()
    for group in groups:
        params = dict(service="multi-db", fingerprint=group["fingerprint"], limit=100)
        calls = get("sql/calls", **params)["calls"]
        assert len(calls) == group["calls"] and not get("sql/calls", "tenant-b", **params)["calls"]
        for call in calls:
            name = next(k for k, v in ids.items() if v == call["traceId"])
            if name in ("unmapped", "ambiguous"):
                assert call["dbInstance"] is None
                continue
            assert call["dbInstance"] == name + "-db"
            if call["durationMicros"] < 90000 or name in checked:
                continue
            params = dict(service="infra." + group["system"], instance=call["dbInstance"],
                          fromMs=call["startMicros"] // 1000 - 300000,
                          toMs=(call["startMicros"] + call["durationMicros"] + 999) // 1000 + 300000)
            def series():
                rows = get("metrics", **params)["snapshots"]
                return rows if len(rows) >= 4 else None

            samples = wait(series)
            expected = ({"mysql.threads", "mysql.buffer_pool.limit", "mysql.buffer_pool.usage"} if name == "mysql"
                        else {"postgresql.backends", "postgresql.db_size"})
            assert expected <= {m["name"] for s in samples for m in s["metrics"]}
            assert not get("metrics", "tenant-b", **params)["snapshots"]
            # Follow the same pinned metric window back to SQL. All four PostgreSQL
            # routes share the same fingerprints, but only this database should match.
            scope = dict(dbSystem=group["system"], dbInstance=call["dbInstance"],
                         fromMs=params["fromMs"], toMs=params["toMs"])
            assert not get("sql/groups", "tenant-b", **scope)["slowSql"]
            assert not get("sql/groups", service="other", **scope)["slowSql"]
            assert not get("sql/groups", **{**scope, "dbInstance": name})["slowSql"]
            assert not get("sql/groups", **{**scope, "toMs": params["fromMs"]})["slowSql"]
            get("sql/groups", role="ingest", status=403, **scope)
            first = get("sql/groups", limit=1, **scope)
            assert first["hasMore"] and first["nextCursor"]
            second = get("sql/groups", limit=1, cursor=first["nextCursor"], **scope)
            assert not second["hasMore"] and second["nextCursor"] is None
            ranking = first["slowSql"] + second["slowSql"]
            assert ranking == get("sql/groups", service="multi-db", **scope)["slowSql"]
            assert sorted(r["calls"] for r in ranking) == [1, 26 if name == "orders" else 2]
            for ranked in ranking:
                query = dict(service=ranked["service"], fingerprint=ranked["fingerprint"], **scope)
                assert not get("sql/calls", "tenant-b", **query)["calls"]
                page = get("sql/calls", **query)
                linked = page["calls"]
                if page["hasMore"]:
                    linked += get("sql/calls", cursor=page["nextCursor"], **query)["calls"]
                assert len({c["spanId"] for c in linked}) == len(linked) == ranked["calls"]
                assert {c["traceId"] for c in linked} == {ids[name]} == {ranked["sampleTraceId"]}
                assert linked[0]["spanId"] == ranked["sampleSpanId"]
                assert {c["dbInstance"] for c in linked} == {name + "-db"}
                assert not get("sql/calls", errors="true", **query)["calls"]
            checked.add(name)
    assert checked == {"orders", "archive", "mysql"}
    for invalid in [{"dbSystem": "mysql"}, {"dbInstance": "orders-db"}, {"dbSystem": "postgresql", "dbInstance": ""},
                    {"dbSystem": "other", "dbInstance": "orders-db"}, {"dbSystem": "mysql", "dbInstance": "db/1"},
                    {"dbSystem": "mysql", "dbInstance": "mysql-db", "cursor": "???"}]:
        get("sql/groups", status=400, **invalid)
        get("sql/calls", service="multi-db", fingerprint=groups[0]["fingerprint"], status=400, **invalid)
    (args.output / "result.json").write_text(json.dumps(dict(traces=ids, groups=groups), indent=2))
    print("PASS real PostgreSQL/MySQL, prepared/plain SQL, exact and ambiguous routes, isolation and privacy")

    if args.alerts:
        check_alerts(args, api, tokens, get, request)


def check_alerts(args, api, tokens, get, request):
    def post(path, body=None, role="admin", status=200):
        with closing(api()) as conn:
            data = otlp["http_call"](conn, "POST", "/api/alerts/" + path, tokens["default"][role], status,
                                     json.dumps(body or {}).encode(), "application/json")
            if status == 200:
                return json.loads(data)

    pg = dict(name="Orders connections", metric="db_pg_backends", service="infra.postgresql", instance="orders-db",
              threshold=3, operator=">=", severity="warning", enabled=True, windowMinutes=1)
    mysql = dict(pg, name="MySQL connections", metric="db_mysql_connected", service="infra.mysql", instance="mysql-db")
    rules = [pg, mysql, dict(mysql, name="Running threads", metric="db_mysql_running", threshold=4)]
    post("rules", pg, role="query", status=403)
    for invalid in [dict(instance=""), dict(operator="<"), dict(threshold=0.5), dict(windowMinutes=0),
                    dict(service="infra.mysql"), dict(metric="db_mysql_running"), dict(device="eth0")]:
        post("rules", dict(pg, **invalid), status=400)
    get("alerts", ruleLimit=1, watchService="infra.postgresql", watchInstance="orders-db",
        watchMetric="db_mysql_running", status=400)
    for rule in rules + [dict(pg, name="Archive connections", instance="archive-db")]:
        key = post("rules", rule)["id"]
        query = dict(watchService=rule["service"], watchInstance=rule["instance"], watchMetric=rule["metric"],
                     ruleQ="absent", ruleLimit=1)
        assert get("alerts", **query)["watchRule"]["id"] == key
        assert not get("alerts", "tenant-b", **query)["watchRule"]
    assert get("alerts", view="badge")["databaseAlertsSupported"]

    def events(tenant="default"):
        return [e for e in get("alerts", tenant)["events"] if e["metric"].startswith("db_")]

    post("evaluate")
    assert not events()
    with ThreadPoolExecutor(max_workers=8) as pool:
        tasks = [pool.submit(request, "hold/" + target, 18) for target in ("orders", "mysql") for _ in range(4)]
        for task in tasks:
            assert task.result() == b"ok"

    def triggered():
        post("evaluate")
        rows = events()
        return rows if len(rows) >= 3 else None

    rows = wait(triggered)
    assert len(rows) == 3 and not events("tenant-b")
    for rule in rules:
        event, = [e for e in rows if e["metric"] == rule["metric"]]
        assert event["instance"] == rule["instance"] and event["status"] == "firing"
        window = dict(fromMs=event["triggeredAtMs"]-60000, toMs=event["triggeredAtMs"])
        samples = get("metrics", service=event["service"], instance=event["instance"], **window)["snapshots"]
        kind = rule["metric"].split("_")[-1]
        actual = max(m["value"] for snap in samples for m in snap["metrics"]
                     if (m["name"] == "postgresql.backends" if kind == "backends" else
                         m["name"] == "mysql.threads" and m["labels"].get("kind") == kind))
        assert actual == event["actualValue"] >= rule["threshold"]
        assert get("sql/groups", dbSystem=event["service"][6:], dbInstance=event["instance"], **window)["slowSql"]
        print("PASS", rule["metric"], event["instance"], "peak", actual, flush=True)
    assert post("ack/" + rows[0]["id"])["acknowledged"]
    post("evaluate")
    assert len(events()) == 3 and sum(e["status"] == "acknowledged" for e in events()) == 1
    deadline = time.monotonic() + 85
    while time.monotonic() < deadline:
        time.sleep(2)
        post("evaluate")
        recovered = events()
        if len(recovered) == 3 and all(e["status"] == "resolved" and e["closedAtMs"] for e in recovered):
            (args.output / "alerts.json").write_text(json.dumps(recovered, indent=2))
            print("PASS database alert recovery, duplicate suppression and tenant isolation")
            return
    raise AssertionError("Database alerts did not recover")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "output", "contrib", "pg-jar", "mysql-jar"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--alerts", action="store_true", help="exercise database peak alerts and one-minute recovery")
    args = parser.parse_args()
    args.output = args.output.resolve()
    args.keep = False
    args.otlp_port = port()
    with otlp["collector"](args) as (_, legacy, api, _, tokens), ExitStack() as stack:
        exercise(args, stack, legacy, api, tokens)
