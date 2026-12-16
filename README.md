<div align="center">

# JamScript

**Build JAM services with a TypeScript-like developer experience.**

[English](README.md) · [简体中文](README.zh-CN.md) · [Documentation](https://docs.minijam.xyz/zh-CN/docs/jamscript)

![Release](https://img.shields.io/github/v/release/ArcheLabs/JamScript?include_prereleases&sort=semver)
![License](https://img.shields.io/github/license/ArcheLabs/JamScript)

</div>

JamScript provides a language, compiler, CLI, and client SDK for building JAM
services. The source tree includes a single-host development workflow
using Jambda to execute the compiled PVM service's Refine and Accumulate
entry points. [Locus](https://locus-preview.minijam.xyz/) uses this DevNode
workflow for its wallet, transfers, faucet, and liquidity pools.

## Development paths

| Path | Use it for | Confirmation |
| --- | --- | --- |
| [Jambda DevNode](tools/jambda-probe/DEVNODE.md) | Run one native service locally with `jams dev` and persist state, queued calls, and receipts in SQLite | Local commit |
| [Published MiniJAM workflow](https://docs.minijam.xyz/zh-CN/docs/jamscript) | Use the release CLI, managed compiler, and backend with a configured MiniJAM profile | Depends on the configured network |

## DevNode with the official installer

On Ubuntu 24.04 x86-64 (glibc 2.39 or newer), a DevNode-enabled release
installs a self-contained runtime and counter example alongside the CLI.
Install with the official installer and run:

```bash
curl -fsSL https://install.minijam.xyz/jamscript | bash
export PATH="$HOME/.local/bin:$PATH"
jams dev --demo
```

On first launch, DevNode downloads the pinned execution engine and verifies
its SHA-256. To run your own native service, provide its compiled directory
with `jams dev --artifact /path/to/artifact --data /path/to/data`.

## Quick start with DevNode

Use Linux x86-64 and build from the JamScript source checkout.
Prepare Python, Rust nightly with `rust-src`, and `cargo-jam-build` using the
[build guide](tools/jambda-probe/README.md). On Linux x86-64 with glibc 2.34 or
newer, `jams dev` downloads and verifies the pinned probe when no local engine
is available.
Run the following from the JamScript root.

```bash
python3 -m venv .venv
source .venv/bin/activate
python3 -m pip install -r tools/jam-native/requirements.txt
cargo build --locked -p jamscript-cli
export PATH="$PWD/target/debug:$PATH"

jams native build examples/jam-native-counter/service.ts --output .jams/dev/counter
jams dev --artifact .jams/dev/counter --data .jams/dev/db --service 1000
```

From another terminal, submit an increment, wait for its receipt, and
read the counter.

```bash
base=http://127.0.0.1:8787/v1
curl -fsS "$base/health"
tx=$(curl -fsS "$base/transactions" \
  --json '{"requestId":"readme-demo-1","action":"increment","args":{"delta":3}}' |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["id"])')
curl -fsSN "$base/transactions/$tx/events"
curl -fsS "$base/query" --json '{"query":"count"}'
```

Restart with `jams dev --data .jams/dev/db` to continue with the same
database. The API listens on loopback by default. Use trusted artifacts
and keep the DevNode API local. Receipts report `confirmation: "local"`
and `finalized: false`.

For signed services, the native client SDK supports Ed25519 and ML-DSA-65,
with opt-in browser-wallet proofs for EVM and Polkadot and Ed25519 signing
for Solana. See the [DevNode API and recovery guide](tools/jambda-probe/DEVNODE.md),
[native compiler and ABI guide](tools/jam-native/README.md), and
[Locus integration](https://github.com/ArcheLabs/locus).

## Published MiniJAM releases

Install the published CLI, managed compiler, and backend on supported
release platforms (Linux x86-64 and macOS Apple Silicon).

```bash
curl -fsSL https://install.minijam.xyz/jamscript | bash
```

For a specific published release, append `-s -- --version <tag>` after
`bash`. The DevNode quick start above uses a source build. For an
existing MiniJAM project with a configured local profile, use the
published workflow below.

```bash
jams build
jams deploy --network local
jams backend start --network local
```

## Development status

JamScript and the native compiler are developer previews. DevNode runs a
single local service and its gas numbers are for diagnostics.
Use a development network for finality testing. Generic JAM mainnet
deployment remains future work.

## License

[Apache-2.0](LICENSE)
