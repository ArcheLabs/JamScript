#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
revision=1cc1e841fcdb6eda2a329978cbee943ab07dac6b
: "${JAMBDA_DIR:?Set JAMBDA_DIR to a clean Jambda checkout}"
root=$(cd "$JAMBDA_DIR" && pwd -P)
[[ $# -gt 0 ]] || { echo "Usage: $0 counter.jam [dual-wallet-dir ...]" >&2; exit 2; }
[[ $(git -C "$root" rev-parse HEAD) == "$revision" ]] || { echo "Expected Jambda $revision" >&2; exit 1; }
git -C "$root" diff --quiet HEAD -- || { echo "Modified Jambda source" >&2; exit 1; }
export RUSTUP_TOOLCHAIN=nightly-2026-05-02
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$here/target}"
export CARGO_PROFILE_DEV_DEBUG=0
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cp "$here"/{Cargo.lock,main.rs} "$tmp"
python3 - "$here/Cargo.toml.in" "$root" "$tmp/Cargo.toml" <<'PY'
from pathlib import Path
import json, sys
template, root, dest = sys.argv[1:]
Path(dest).write_text(Path(template).read_text().replace('"jambda/', json.dumps(root)[0:-1] + '/'))
PY
cargo build --manifest-path "$tmp/Cargo.toml" --locked
if [[ $1 == --build-only ]]; then exit 0; fi
RAYON_NUM_THREADS=1 python3 -B "$here/verify.py" "$CARGO_TARGET_DIR/debug/probe" "$@"
