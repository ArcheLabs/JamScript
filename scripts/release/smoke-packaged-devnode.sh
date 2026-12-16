#!/usr/bin/env bash
# The installed CLI is executed from a fresh directory without a source checkout.
set -euo pipefail

cli="$(realpath "${1:?packaged CLI required}")"
work="$(mktemp -d)"
node_pid=''
stop_node() {
  if [[ -n "$node_pid" ]]; then
    kill "$node_pid" 2>/dev/null || true
    wait "$node_pid" 2>/dev/null || true
    node_pid=''
  fi
}
cleanup() {
  stop_node
  rm -rf -- "$work"
}
trap cleanup EXIT
unset JAMBDA_DIR SSH_AUTH_SOCK
export CARGO_TARGET_DIR="$work/no-local-probe"
export XDG_CACHE_HOME="$work/cache"
cd "$work"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
base="http://127.0.0.1:$port/v1"
start_node() {
  "$cli" dev --data "$work/state" --port "$port" "$@" >"$work/node.log" 2>&1 &
  node_pid=$!
  for _ in {1..45}; do
    if curl -fsS "$base/health" 2>/dev/null; then
      return
    fi
    if ! kill -0 "$node_pid" 2>/dev/null; then
      cat "$work/node.log" >&2
      return 1
    fi
    sleep 1
  done
  cat "$work/node.log" >&2
  return 1
}
count() {
  curl -fsS "$base/query" --json '{"query":"count"}' |
    python3 -c 'import json,sys; r=json.load(sys.stdin); assert (r["value"], r["height"], r["finalized"]) == ("3", 1, False)'
}
start_node --demo
grep -F 'Downloading JamScript DevNode engine' "$work/node.log"
tx="$(curl -fsS "$base/transactions" \
  --json '{"requestId":"packaged-demo","action":"increment","args":{"delta":3}}' |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')"
curl --max-time 30 -fsSN "$base/transactions/$tx/events"
count
stop_node
start_node
count
if grep -Fq 'Downloading JamScript DevNode engine' "$work/node.log"; then
  echo 'restart did not reuse the engine cache' >&2
  exit 1
fi
echo 'PACKAGED_DEVNODE_SMOKE=PASS'
