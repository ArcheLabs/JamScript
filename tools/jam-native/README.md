# Experimental native JAM counter

This target exercises the JamScript 0.3 parser and checks the complete TypeScript
AST against a single public scalar addition. It specializes a Rust service with
the declared storage schema. Only the form in
[service.ts](../../examples/jam-native-counter/service.ts) is supported.
The payload and stored total are one little-endian u64 each. Refine checks the
payload length. Accumulate adds successful results in order, starting at zero.
Overflow traps. This public example has no replay protection or wallet protocol.
Never use it for assets.

## Build on Linux x86-64

From the repository root with the pinned Rust nightly and rust-src installed:

```sh
cargo install cargo-jam-build --version 0.2.0 --locked
cargo test --locked -p jamscript-target-native
scripts/build-jam-native.sh
sha256sum tools/jam-native/dist/jam-native-counter.jam
```

The guest has its own lockfile. The host parser still uses the existing workspace.
The normal jams build and MiniJAM deployment paths are unchanged.

## Run a disposable network

On Ubuntu 24.04 install Docker, OpenSSL, libatomic1, libnuma1 and libsnappy1v5.
Run scripts/run-jamixir-tiny.sh in a separate terminal. It verifies the release
archive, then generates a dev chain spec with PolkaJam nightly-2026-12-12
and checks its canonical JSON digest. Jamixir 0.8.1 ships a spec with
Bootstrap 0.1.29 which exhausted gas during writes on this machine. The
generated spec uses Bootstrap 0.2.0. Only Jamixir runs as a validator.
The script runs six bundled development keys on container
loopback only. No persistent volume or host ports are used. Stopping the
container deletes this test chain.

On small Linux x86-64 hosts where PVM fails with ENOMEM at memory.rs:37,
use the following optional invocation with GCC installed.

```sh
JAMIXIR_SPARSE_MEMORY=1 scripts/run-jamixir-tiny.sh
```

This loads a container-only mmap wrapper for 4 GiB anonymous shared mappings.
MAP_NORESERVE defers backing allocation. Writes can still fail under memory
pressure. The 850 MiB container limit remains in effect. Do not use this
workaround on production validators.

After node 0 starts serving RPC, run as a user permitted to enter its network
namespace. This creates one new service per invocation, submits the code
preimage and waits for finalized totals 3 and 8. The test checks tiny parameters
and the bootstrap code hash, which do not uniquely identify a network.
Use only this disposable container.

```sh
docker exec js-jam-tiny tail /tmp/node0.log
pid=$(docker inspect -f '{{.State.Pid}}' js-jam-tiny) &&
  nsenter -t "$pid" -n python3 tools/jam-native/smoke.py
docker stop js-jam-tiny
```

The JIP-2 test encodes a single work item with no imports, extrinsics or
prerequisites. See the [Jamixir SDK](https://github.com/jamixir/jamixir-sdk)
for the Bootstrap and work package formats. On timeout inspect the logged
package hash and validator logs before running again.

## Scope of the first test

The runtime uses jam-pvm-common 0.2.0. Only the host compiler uses the existing
JamScript parser. The compiler checks the source against a parameterized AST
pattern and emits a schema constant for a fixed guest implementation. Changing
the action body to unsupported operations must produce a compile error.
General expression lowering, signed actions, a stable multi-action payload ABI,
PolkaJam validator execution and Locus migration remain open.
