#!/usr/bin/env bash
# 离线构建 + 组装探针目录（有 Maven 时使用 mvn -o -llr；无 Maven 时自动回退 javac --release 17 + jar）
set -euo pipefail
cd "$(dirname "$0")/.."

resolve_java_home() {
  if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/javac" ]; then
    echo "$JAVA_HOME"
    return
  fi
  if command -v javac >/dev/null 2>&1 && javac -version >/dev/null 2>&1; then
    return
  fi
  if [ -d /Library/Java/JavaVirtualMachines ]; then
    local candidate
    candidate=$(ls -d /Library/Java/JavaVirtualMachines/*/Contents/Home/bin/javac 2>/dev/null | sort -r | head -1)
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

if command -v mvn >/dev/null 2>&1; then
  mvn -o -llr -q -DskipTests package

  mkdir -p dist/agent/lib dist/agent/logs
  cp bootstrap/target/mini-bootstrap.jar dist/agent/
  cp bridge/target/bridge.jar dist/agent/
  cp agent-core/target/agent-core.jar dist/agent/
  if [ -f "$HOME/.m2/repository/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar" ]; then
    cp "$HOME/.m2/repository/org/ow2/asm/asm/9.7.1/asm-9.7.1.jar" dist/agent/lib/
  elif [ ! -f dist/agent/lib/asm-9.7.1.jar ]; then
    echo "(warn) asm jar not found in local repo; M3 转换器需要它"
  fi

  mkdir -p collector/target/lib
  for a in jackson-core jackson-annotations jackson-databind; do
    if [ -f "$HOME/.m2/repository/com/fasterxml/jackson/core/$a/2.18.4/$a-2.18.4.jar" ]; then
      cp "$HOME/.m2/repository/com/fasterxml/jackson/core/$a/2.18.4/$a-2.18.4.jar" collector/target/lib/
    fi
  done
  if [ -f "$HOME/.m2/repository/org/duckdb/duckdb_jdbc/2.0.1.0/duckdb_jdbc-2.0.1.0.jar" ]; then
    cp "$HOME/.m2/repository/org/duckdb/duckdb_jdbc/2.0.1.0/duckdb_jdbc-2.0.1.0.jar" collector/target/lib/
  fi
else
  echo "(info) mvn not found; building core modules with javac --release 17"
  if ! command -v javac >/dev/null 2>&1; then
    echo "javac not found; please install JDK 17+ or set JAVA_HOME" >&2
    exit 1
  fi

  compile_jar() {
    local mod="$1"
    local jar_name="$2"
    local cp="$3"
    local manifest="$4"
    local out_dir="$mod/target/classes"
    rm -rf "$out_dir"
    mkdir -p "$out_dir"
    local sources=()
    while IFS= read -r f; do
      sources+=("$f")
    done < <(find "$mod/src/main/java" -name '*.java' | sort)
    if [ -n "$cp" ]; then
      javac --release 17 -encoding UTF-8 -cp "$cp" -d "$out_dir" "${sources[@]}"
    else
      javac --release 17 -encoding UTF-8 -d "$out_dir" "${sources[@]}"
    fi
    if [ -d "$mod/src/main/resources" ]; then
      cp -R "$mod/src/main/resources/." "$out_dir/"
    fi
    if [ -n "$manifest" ]; then
      local mf="$mod/target/MANIFEST.MF"
      printf "%s\n" "$manifest" > "$mf"
      jar cfm "$mod/target/$jar_name" "$mf" -C "$out_dir" .
    else
      jar cf "$mod/target/$jar_name" -C "$out_dir" .
    fi
  }

  compile_jar "bootstrap" "mini-bootstrap.jar" "" "$(cat <<'MF'
Manifest-Version: 1.0
Premain-Class: mini.apm.bootstrap.AgentEntry
Can-Redefine-Classes: true
Can-Retransform-Classes: true
MF
)"
  compile_jar "bridge" "bridge.jar" "" ""
  compile_jar "agent-core" "agent-core.jar" "bridge/target/bridge.jar${CP_SEP}dist/agent/lib/asm-9.7.1.jar" ""
  compile_jar "collector" "collector.jar" "collector/target/lib/*" "$(cat <<'MF'
Manifest-Version: 1.0
Main-Class: mini.apm.collector.CollectorMain
MF
)"

  mkdir -p dist/agent/lib dist/agent/logs
  cp bootstrap/target/mini-bootstrap.jar dist/agent/
  cp bridge/target/bridge.jar dist/agent/
  cp agent-core/target/agent-core.jar dist/agent/
fi

if [ ! -f dist/agent/agent.conf ]; then
  cat > dist/agent/agent.conf <<'EOF'
# mini-apm java agent 配置（-javaagent 参数里的服务名优先于本文件）
environment=local
collector.url=http://127.0.0.1:7070
sampling.rate=1.0
slow.threshold.ms=800
trace.max.spans=256
metric.interval.ms=5000
flush.interval.ms=5000
batch.size=200
trace.batch.wait.ms=0
queue.capacity=8192
# 0 = automatic heap-based ceiling; positive values can lower the budget
queue.bytes=0
log.level=info
EOF
fi

echo "build ok; agent assembled at dist/agent"
