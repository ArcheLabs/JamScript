# JamScript DevNode

[简体中文](DEVNODE.zh-CN.md) · [Engine setup](README.md)

DevNode runs a single native service on loopback port 8787 by default.
Use trusted development artifacts. Keep the raw DevNode API on loopback.
Install the Python requirements in a virtual environment and prepare an engine
with the [engine setup guide](README.md).

## Initialize and restart

```bash
python3 -m pip install -r tools/jam-native/requirements.txt
cargo build --locked -p jamscript-cli
export PATH="$PWD/target/debug:$PATH"
jams native build examples/jam-native-counter/service.ts --output .jams/dev/counter
jams dev --artifact .jams/dev/counter --data .jams/dev/db --service 1000 --engine "$ENGINE"
```

Set `ENGINE` to the absolute path of a compatible prebuilt or locally compiled
probe. With private source available, set `JAMBDA_DIR` and omit `--engine` to
build the probe at launch. Restart with `jams dev --data .jams/dev/db` and the
same engine settings. A directory binds the service ID, code hash, ABI and state.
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
