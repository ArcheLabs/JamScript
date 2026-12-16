# Run JamScript artifacts with Jambda

[简体中文](README.zh-CN.md) · [DevNode startup and API](DEVNODE.md)

The probe runs trusted native JAM artifacts with the Jambda interpreter and TinySpec. It executes Refine and Accumulate in memory. The DevNode wraps this probe with a persistent queue, SQLite state, and local receipts.

## Build from source

The pinned Jambda source is private. This path requires read access to
`ArcheLabs/jambda` at `1cc1e841fcdb6eda2a329978cbee943ab07dac6b`. The JamScript
CLI, SDK, and compiler can be built independently. On Linux x86-64, install
Python 3.11+, Rust nightly-2026-05-02 with rust-src, and the pinned guest builder.

```sh
cargo install cargo-jam-build --version 0.2.0 --locked
```

```bash
set -euo pipefail
export RUSTUP_TOOLCHAIN=nightly-2026-05-02
out=$(mktemp -d)
export JAMBDA_DIR="$out/jambda"
git clone git@github.com:ArcheLabs/jambda.git "$JAMBDA_DIR"
git -C "$JAMBDA_DIR" checkout --detach 1cc1e841fcdb6eda2a329978cbee943ab07dac6b
JAM_NATIVE_OUT="$out/counter" scripts/build-jam-native.sh examples/jam-native-counter/service.ts
tools/jambda-probe/run.sh "$out/counter/jam-native-service.jam"
```

## Download the engine manually

`jams dev` downloads and verifies the pinned engine automatically when no local
probe is available. For offline installation, download the archive and `SHA256SUMS` for Linux x86-64 with glibc 2.34 or
newer. Verify the archive before extracting it. The same executable can be
passed to Locus deployment scripts through `ENGINE`.
[DevNode probe 0.1.0](https://github.com/ArcheLabs/JamScript/releases/tag/devnode-probe-0.1.0)

```sh
sha256sum -c SHA256SUMS
tar -xzf jamscript-devnode-probe-0.1.0-linux-x86_64.tar.gz
export ENGINE="$PWD/jamscript-devnode-probe-0.1.0-linux-x86_64/probe"
```

Pass `--engine "$ENGINE"` on each invocation of `jams dev`. This path requires
neither access to the private Jambda repository nor a local Jambda build.

The probe implements a subset of the JAM host calls and uses synthetic work items. Its gas numbers are diagnostic. See the Chinese edition for the original wallet and interpreter acceptance record.
