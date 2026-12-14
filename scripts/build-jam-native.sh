#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(cargo jam-build --version) == "cargo jam-build 0.2.0" ]] || { echo "Install cargo-jam-build 0.2.0" >&2; exit 1; }
source_file=${1:-examples/jam-native-counter/service.ts}
guest=tools/jam-native
exec 9>"$guest/.native-build.lock"
flock 9
stage=$(mktemp -d "$PWD/$guest/.build.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
cargo run --locked --quiet -p jamscript-target-native -- "$source_file" "$stage/abi.json" >"$stage/program.rs"
cd "$guest"
mv "$stage/program.rs" src/program.rs
features=()
if [[ ${JAM_WALLET_PROFILE:-} == dual-v1 ]]; then features+=(--features dual); fi
if [[ ${JAM_NATIVE_RECEIPTS:-} == 1 ]]; then
  [[ ${JAM_WALLET_PROFILE:-} == dual-v1 ]] || exit 1
  features=(--features receipts)
fi
if [[ ${JAM_NATIVE_BROWSER_WALLETS:-} == 1 ]]; then
  [[ ${JAM_WALLET_PROFILE:-} == dual-v1 ]] || exit 1
  features+=(--features browser-wallets)
fi
cargo jam-build --profile production --out-dir "$stage" -- --locked "${features[@]}"
python3 - "$stage" <<'PY'
from pathlib import Path
import hashlib
import json
import os
import sys

stage = Path(sys.argv[1])
code = (stage / "jam-native-service.jam").read_bytes()
abi = json.loads((stage / "abi.json").read_text())
if os.environ.get("JAM_NATIVE_RECEIPTS") == "1":
    abi["receiptFormat"] = "packet-v1"
if os.environ.get("JAM_NATIVE_BROWSER_WALLETS") == "1":
    abi["browserWallets"] = "native-v1"
abi["codeHash"] = "0x" + hashlib.blake2b(code, digest_size=32).hexdigest()
(stage / "native.abi.json").write_text(json.dumps(abi, indent=2) + "\n")
PY
out=${JAM_NATIVE_OUT:-dist}
mkdir -p "$out"
mv "$stage/jam-native-service.jam" "$stage/native.abi.json" "$out/"
