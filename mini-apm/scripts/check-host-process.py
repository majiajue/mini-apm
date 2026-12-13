#!/usr/bin/env python3
"""Test Linux probes and a separate sampler in private Docker Desktop PID namespaces."""
import argparse
from contextlib import closing, ExitStack
import json
from pathlib import Path
import runpy
import shutil
import socket
import subprocess
import time
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
otlp = runpy.run_path(str(HERE / "check-otlp.py"))


def prepare(output, port):
    root = output / "client"
    root.mkdir(mode=0o700)
    shutil.copyfile(output / "tls/ca.pem", root / "ca.pem")
    shutil.copyfile(output / "default-ingest.token", root / "ingest.token")
    for file in ["collect-linux-processes.py", "_log_shipping.py"]:
        shutil.copyfile(HERE / file, root / file)
    shutil.copytree(HERE.parent / "python-agent", root / "python", ignore=shutil.ignore_patterns("__pycache__"))
    shutil.copyfile(HERE.parent / "node-agent/mininode.js", root / "mininode.js")
    dist = HERE.parent / "dist/agent"
    for file in ["mini-bootstrap.jar", "agent-core.jar", "bridge.jar"]:
        shutil.copyfile(dist / file, root / file)
    shutil.copytree(dist / "lib", root / "lib")
    (root / "agent.conf").write_text(f"collector.url=https://host.docker.internal:{port}\nmetric.interval.ms=2000\n")
    (root / "Worker.java").write_text("class Worker { public static void main(String[] args) throws Exception { Thread.sleep(180000); } }")
    subprocess.run(["javac", "--release", "17", root / "Worker.java"], check=True)
    subprocess.run(["keytool", "-importcert", "-noprompt", "-file", root / "ca.pem", "-keystore",
                    root / "trust.p12", "-storepass", "changeit"], check=True, capture_output=True)
    return root


def exercise(args, port, api, tokens):
    root = prepare(args.output.resolve(), port)

    def get(params, tenant="default", status=200, role="query"):
        with closing(api()) as conn:
            data = otlp["http_call"](conn, "GET", "/api/metrics?" + urlencode(params), tokens[tenant][role], status)
            if status == 200:
                return json.loads(data)

    def start(stack, image, command, extra):
        cid = subprocess.check_output(["docker", "run", "--pull=never", "-d", "--rm",
            "--add-host", "host.docker.internal:host-gateway", "--user", "0:0", "-v", f"{root}:/check:ro", "--entrypoint", command[0],
            *extra, image, *command[1:]], text=True).strip()
        stack.callback(subprocess.run, ["docker", "stop", "-t", "1", cid], capture_output=True)
        return cid

    base = dict(view="hostProcesses", instance="linux-check")
    get({**base, "processId": "1"}, status=400)
    get(base, status=403, role="ingest")
    images = [
        ("py", args.python_image, ["python", "-c", "import time; time.sleep(180)"], ["-e", "PYTHONPATH=/check/python"]),
        ("node", args.node_image, ["node", "-r", "/check/mininode.js", "-e", "setTimeout(()=>{},180000)"],
         ["-e", "NODE_EXTRA_CA_CERTS=/check/ca.pem"]),
        ("java", args.java_image, ["java", "-Xmx64m", "-Djavax.net.ssl.trustStore=/check/trust.p12",
         "-Djavax.net.ssl.trustStorePassword=changeit", "-javaagent:/check/mini-bootstrap.jar=linux-java",
         "-cp", "/check", "Worker"], []),
    ]
    with ExitStack() as stack:
        for name, image, command, extra in images:
            env = ["-e", f"MINI_SERVICE=linux-{name}", "-e", "MINI_INGEST_TOKEN_FILE=/check/ingest.token",
                   "-e", "MINI_COLLECTOR_CA_FILE=/check/ca.pem", "-e", f"MINI_COLLECTOR=https://host.docker.internal:{port}"]
            cid = start(stack, image, command, extra + env)
            start(stack, args.python_image, ["python", "/check/collect-linux-processes.py",
                "--interval", "1", "--instance", "linux-check", "--pid", "1",
                "--endpoint", f"https://host.docker.internal:{args.otlp_port}",
                "--token-file", "/check/ingest.token", "--ca-file", "/check/ca.pem"],
                ["--pid", f"container:{cid}"])
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            apps = get(base)["processes"]
            if len(apps) == 3 and all(len(get({**base, "processId": app["processId"]})["points"]) >= 4 for app in apps):
                break
            time.sleep(1)
        assert {a["service"] for a in apps} == {"linux-" + name for name, *_ in images}, apps
        assert len({a["processId"] for a in apps}) == 3 and {a["pid"] for a in apps} == {1}
        assert not get(base, "tenant-b")["processes"]
        assert len(get({**base, "q": "LiNUx-JaVa"})["processes"]) == 1
        assert not get({**base, "q": "%"})["processes"]
        first = get({**base, "limit": 2})
        assert first["hasMore"] and len(first["processes"]) == 2
        last = get({**base, "limit": 2, "after": first["processes"][-1]["processId"]})
        assert not last["hasMore"] and last["processes"][0]["processId"] == apps[-1]["processId"]
        results = []
        for app in apps:
            reverse = dict(view="processHost", service=app["service"], instance=app["instance"])
            target = get(reverse)["target"]
            assert target["hostInstance"] == base["instance"] and target["processId"] == app["processId"]
            assert get(reverse, "tenant-b")["status"] == "no_match"
            detail = get({**base, "processId": target["processId"]})
            assert detail["app"]["service"] == app["service"]
            points = detail["points"]
            assert len(points) >= 4 and points[0]["cpu"] is None
            assert all(p["rss"] > 0 and p["threads"] >= 1 and p["fds"] >= 1 and p["cpu"] >= 0 for p in points[1:])
            results.append(detail)
        (args.output / "result.json").write_text(json.dumps(results, indent=2))
        print("PASS Linux Python, Java and Node at PID 1, host lookup, pagination, CPU, RSS, threads, descriptors and isolation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--python-image", default="python:3.12-slim")
    parser.add_argument("--node-image", default="node:18-alpine")
    parser.add_argument("--java-image", default="apache/kafka:3.9.1", help="Local image with Java 17+")
    args = parser.parse_args()
    args.keep = False
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        args.otlp_port = sock.getsockname()[1]
    with otlp["collector"](args, docker_host=True) as (_, port, api, _, tokens):
        exercise(args, port, api, tokens)
