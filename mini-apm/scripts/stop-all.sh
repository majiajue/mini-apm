#!/usr/bin/env bash
# 停掉本地演示的全部进程（按端口找 PID，兼容 Windows Git Bash / macOS / Linux）
set -uo pipefail
cd "$(dirname "$0")/.."

is_win=0
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) is_win=1 ;;
esac

for port in 7070 8081 8082 8083 8084; do
  if [ "$is_win" = "1" ]; then
    pid=$(netstat -ano 2>/dev/null | grep ":$port" | grep -i LISTENING | awk '{print $5}' | head -1)
    if [ -n "$pid" ] && [ "$pid" != "0" ]; then
      taskkill //F //PID "$pid" >/dev/null 2>&1 && echo "killed :$port (pid $pid)" || echo "failed :$port (pid $pid)"
    fi
  else
    pids=$(lsof -tiTCP:"$port" -sTCP:LISTEN 2>/dev/null || true)
    for pid in $pids; do
      kill "$pid" >/dev/null 2>&1 && echo "killed :$port (pid $pid)" || echo "failed :$port (pid $pid)"
    done
  fi
done
