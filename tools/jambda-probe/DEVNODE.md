# JamScript DevNode

[简体中文](DEVNODE.zh-CN.md) · [Engine setup](README.md)

DevNode runs a single native service on loopback port 8787 by default.
Use trusted development artifacts. Keep the raw DevNode API on loopback.
Install the Python requirements in a virtual environment and prepare the guest
compiler using the [build guide](README.md).

## Initialize and restart

```bash
python3 -m pip install -r tools/jam-native/requirements.txt
cargo build --locked -p jamscript-cli
export PATH="$PWD/target/debug:$PATH"
jams native build examples/jam-native-counter/service.ts --output .jams/dev/counter
jams dev --artifact .jams/dev/counter --data .jams/dev/db --service 1000
```

An explicit `--engine` path takes precedence over a locally built probe.
Without either, DevNode downloads the pinned Linux x86-64 release, verifies the
archive and executable with embedded SHA-256 hashes, and caches the executable
under `$XDG_CACHE_HOME/jamscript/engines` (default `~/.cache/jamscript/engines`).
Restart with `jams dev --data .jams/dev/db`. Once cached, the engine works offline.
Use a fresh directory to install a different service.

## Submit and read

```bash
base=http://127.0.0.1:8787/v1
curl -fsS "$base/health"
curl -fsS "$base/service"
tx=$(curl -fsS "$base/transactions" --json '{"requestId":"demo-1","action":"increment","args":{"delta":3}}' |
  python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])')
curl -fsSN "$base/transactions/$tx/events"
curl -fsS "$base/transactions/$tx"
curl -fsS "$base/query" --json '{"query":"count"}'
```

Public calls deduplicate using `requestId`. Retrying the same ID with different
input returns HTTP 409. Signed calls submit `action`, `args`, and `packet`. The
signed packet hash identifies the transaction. HTTP 202 means queued.
The queue limit is 32 and returns HTTP 429 when full. A local commit reports
`confirmation: "local"` and `finalized: false`. Signed packet receipts with
`wroteState: false` can still consume a nonce.

SQLite commits state, receipt, and height together. Recovery resumes previously
queued work from the committed state. Back up the complete data directory while
stopped, including any WAL files. For the historical end-to-end results and
failure-injection test procedure, see the Chinese edition.
