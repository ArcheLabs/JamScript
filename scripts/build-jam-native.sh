#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(cargo jam-build --version) == "cargo jam-build 0.2.0" ]] || { echo "Install cargo-jam-build 0.2.0" >&2; exit 1; }
source_file=${1:-examples/jam-native-counter/service.ts}
key=$(cargo run --locked --quiet -p jamscript-target-native -- "$source_file")
cd tools/jam-native
exec 9>.native-build.lock
flock 9
printf '%s\n' "$key" >src/key.rs
cargo jam-build --profile production --out-dir dist -- --locked
