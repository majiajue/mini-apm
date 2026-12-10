#!/usr/bin/env bash
# 启动全部本地进程：collector + 两个 Java demo（带探针）+ node demo + python demo
set -euo pipefail
cd "$(dirname "$0")/.."

resolve_java_home() {
  if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/java" ]; then
    echo "$JAVA_HOME"
    return
  fi
  if command -v java >/dev/null 2>&1 && java -version >/dev/null 2>&1; then
    return
  fi
  if [ -d /Library/Java/JavaVirtualMachines ]; then
    local candidate
    candidate=$(ls -d /Library/Java/JavaVirtualMachines/*/Contents/Home/bin/java 2>/dev/null | sort -r | head -1)
    if [ -n "$candidate" ]; then
      dirname "$(dirname "$candidate")"
    fi
  fi
}

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) CP_SEP=";" ;;
  *) CP_SEP=":" ;;
esac

DETECTED_JAVA_HOME="$(resolve_java_home || true)"
if [ -n "$DETECTED_JAVA_HOME" ]; then
  export JAVA_HOME="$DETECTED_JAVA_HOME"
  export PATH="$JAVA_HOME/bin:$PATH"
fi

mkdir -p logs

java -cp "collector/target/collector.jar${CP_SEP}collector/target/lib/*" mini.apm.collector.CollectorMain 7070 data > logs/collector.log 2>&1 &
echo "collector pid=$! -> logs/collector.log"

collector_ready=0
for i in $(seq 1 60); do
  if curl -fsS --max-time 2 http://127.0.0.1:7070/api/processes > /dev/null 2>&1; then
    collector_ready=1
    break
  fi
  sleep 1
done
if [ "$collector_ready" != "1" ]; then
  echo "collector did not become ready; demo processes were not started" >&2
  exit 1
fi

java -javaagent:dist/agent/mini-bootstrap.jar=demo-stock -jar demo/demo-stock/target/demo-stock.jar > logs/demo-stock.log 2>&1 &
echo "demo-stock pid=$! -> logs/demo-stock.log"

java -javaagent:dist/agent/mini-bootstrap.jar=demo-order -jar demo/demo-order/target/demo-order.jar > logs/demo-order.log 2>&1 &
echo "demo-order pid=$! -> logs/demo-order.log"

if command -v node >/dev/null 2>&1; then
  MINI_SERVICE=node-demo MINI_COLLECTOR=http://127.0.0.1:7070 node node-agent/demo/app.js > logs/node-demo.log 2>&1 &
  echo "node-demo pid=$! -> logs/node-demo.log"
fi

PY_BIN=""
if command -v python3 >/dev/null 2>&1; then
  PY_BIN="python3"
elif command -v python >/dev/null 2>&1; then
  PY_BIN="python"
fi
if [ -n "$PY_BIN" ]; then
  MINI_SERVICE=py-demo MINI_COLLECTOR=http://127.0.0.1:7070 PYTHONPATH="$(pwd)/python-agent" "$PY_BIN" python-agent/demo/app.py > logs/py-demo.log 2>&1 &
  echo "py-demo pid=$! -> logs/py-demo.log"
fi

echo "waiting for services..."
for i in $(seq 1 30); do
  ok=1
  for u in http://127.0.0.1:7070/api/processes http://127.0.0.1:8081/api/health http://127.0.0.1:8082/api/health; do
    curl -s -o /dev/null --max-time 2 "$u" || ok=0
  done
  [ "$ok" = "1" ] && break
  sleep 1
done
echo "console:  http://127.0.0.1:7070/"
echo "order:    http://127.0.0.1:8081/api/orders/1   (?fail=1 / ?slow=1)"
echo "check:    http://127.0.0.1:8081/agent/check"
