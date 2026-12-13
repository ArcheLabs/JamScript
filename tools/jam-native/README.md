# Experimental native JAM services

The JamScript 0.3 parser returns metadata and a single syntax tree to the native
compiler. It lowers public actions to Rust for jam-pvm-common 0.2.0. Try the
[counter](../../examples/jam-native-counter/service.ts), the two-action
[inventory service](../../examples/jam-native-inventory/service.ts) or the
[reservation example](../../examples/jam-native-limit/service.ts).

## Language and execution

Use named imports from `jam`, scalar `u64` or `bool` states with distinct schemas,
`publicAction()` and `execute(ctx, input)`. Actions support block-scoped
`const` bindings with inferred types, braced `if` and optional braced `else`,
and `state.set(value)`. Shadowing and mutable locals are rejected.

- Read a field with `input.name` or a state with `state.get() ?? fallback`.
  Fallbacks are lazy. Reads see earlier assignments in the same action.
- Use nonnegative bigint literals and checked `+`, `-`, `*`, `/`, `%` for u64.
  Numeric ordering comparisons return bool.
- Use `true`, `false`, `!`, short-circuit `&&` and `||` for booleans.
  Strict equality and inequality require matching operand types.
- Conditions must be bool. Only the selected branch runs. No implicit type
  conversions are supported.

Refine checks the selector and payload length. Accumulate processes successful
outputs in order. It stages the final value of each written key before any
storage write for that item. Arithmetic overflow, underflow and division or
remainder by zero skip that item without an application rejection receipt.
Public actions have no wallet authorization or replay protection.

## Experimental wire format

The build produces jam-native-service.jam and native.abi.json in dist. Verify
codeHash against BLAKE2b-256 of the exact blob before encoding a call. A
single-action service accepts only its fields, preserving the original Counter
payload. Multi-action services prefix the fields with the eight selector bytes
from jamscript_ir::action_selector. Adding a second action changes the wire
format. Serialize fields in ABI order without padding.

- Pure u64 services keep v1 with eight-byte little-endian fields.
- Services using boolean inputs or storage use v2. The action's `types` array
  corresponds to `fields`. A bool input occupies one byte, exactly 0 or 1.
  Refine rejects noncanonical values even when the action ignores that field.
- For scalar v1 and v2, storage keys are schema bytes. Both versions store eight-byte little-endian
  words. In v2, `storageTypes` distinguishes u64 from bool (0 or 1). A missing
  key differs from false. The source controls its fallback.

## Build on Linux x86-64

Install Python dependencies with `python3 -m pip install -r tools/jam-native/requirements.txt` in a virtual environment. From the repository root with the pinned Rust nightly and rust-src installed:

```sh
cargo install cargo-jam-build --version 0.2.0 --locked
cargo test --locked -p jamscript-parser -p jamscript-target-native
python3 -m unittest discover tools/jam-native
scripts/build-jam-native.sh
sha256sum tools/jam-native/dist/jam-native-service.jam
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
# Build and run a second service on the same network.
scripts/build-jam-native.sh examples/jam-native-inventory/service.ts
nsenter -t "$pid" -n python3 tools/jam-native/smoke.py --example inventory
scripts/build-jam-native.sh examples/jam-native-limit/service.ts
nsenter -t "$pid" -n python3 tools/jam-native/smoke.py --example limit
docker stop js-jam-tiny
```

The JIP-2 test encodes a single work item with no imports, extrinsics or
prerequisites. See the [Jamixir SDK](https://github.com/jamixir/jamixir-sdk)
for the Bootstrap and work package formats. On timeout inspect the logged
package hash and validator logs before running again.

The inventory test expects 12 units received, 5 sold, an oversell of 8
without state changes, then 2 more sold. Each check waits for a newer
finalized service accumulation slot. Run one writer per service.
The reservation test starts at 6 units, rejects disabled and over-limit
requests, and then accepts the last 4 units. The denied flag belongs to this
example and only records the most recent decision.

Set JAMIXIR_CACHE to an absolute directory containing node.tgz and polka.tgz
to reuse both verified release downloads. Both checksums remain mandatory.
The ordinary jams CLI, MiniJAM deployments and Locus remain unchanged.

## Address maps and finalized queries

The [accounts example](../../examples/jam-native-accounts/service.ts) declares
a flat record and an address-keyed stateMap. Read with
`const old = accounts.get(input.owner) ?? { balance: 0n, changes: 0n }`,
write with `accounts.set(input.owner, { balance: old.balance + 1n, changes: old.changes + 1n })`,
and expose a read with `export const getAccount = query(accounts)`.
The example allows anyone to issue or debit any address. Only use isolated test data.

The map ABI uses `jamscript-native-map-v1`. Keys concatenate 0x01, the schema
byte length (little-endian u16), the schema bytes and a 32-byte address.
Record fields follow declaration order, with 8 bytes for u64 (little endian),
1 for bool and 32 for address. Later reads see staged writes to the same key.

Run before stopping the tiny network, using the service ID printed by smoke.

```sh
scripts/build-jam-native.sh examples/jam-native-accounts/service.ts
nsenter -t "$pid" -n python3 tools/jam-native/smoke.py --example accounts
read -r service_id
nsenter -t "$pid" -n python3 tools/jam-native/query.py "$service_id" getAccount \
  "$(printf '01%.0s' {1..32})" "$(printf '02%.0s' {1..32})"
```

The client checks the ABI code hash against the service and reads all keys
at one finalized block. Missing records return null. Expect balances 75 and
25 with change counts 3 and 2. Preserve the matching ABI with the blob and
pass it via --abi if another build has replaced dist.

## Signed wallet maps

The [wallet example](../../examples/jam-native-wallet/service.ts) uses
`wallet()` on every action. The first input must be `from: address`, the
32-byte Ed25519 verification key. Use this authenticated address for the debit.
The compiler cannot infer which state entries an application should protect.
Each signer can issue unlimited test units to itself. The two smoke keys are
public test fixtures and must never receive real assets.

Choose a fresh public signing domain per network and service version. Save
the domain with the ABI for reproducible builds. Reusing the same domain
and service ID across networks permits cross-network replay. Public services
must omit JAM_SIGNING_DOMAIN. Mixed public and wallet actions are rejected.

```sh
JAM_SIGNING_DOMAIN=$(openssl rand -hex 32) scripts/build-jam-native.sh examples/jam-native-wallet/service.ts
cargo test --locked --manifest-path tools/jam-native/Cargo.toml --test auth
pid=$(docker inspect -f '{{.State.Pid}}' js-jam-tiny)
nsenter -t "$pid" -n python3 tools/jam-native/smoke.py --example wallet
```

The ABI marks signed actions as `ed25519-v1`. Sign the concatenation of
ASCII `JAMSCRIPT_NATIVE_ED25519_V1`, the 32 domain bytes, the service ID
(u32 LE), nonce (u64 LE), and the ordinary encoded action including its
selector when present. Submit the 64 signature bytes followed by nonce and
action. Use native_client.sign_action with a trusted deployment ABI.
The domain is a build parameter and is not inferred from the chain.

Refine verifies the signature strictly and emits an empty output on failure.
Accumulate checks the next nonce in execution order. The key is a zero byte,
ASCII `nonce/v1` and the signer bytes. Missing means zero. An invalid signature,
unexpected nonce or arithmetic failure consumes no nonce. An authenticated
action that returns normally consumes one even when its business condition
skips all writes. There is no per-action rejection receipt. Query the same
finalized block for both records and next nonces with query.py --nonces.

## Opt-in Ed25519 and ML-DSA-65 wallet profile

Use the same wallet source to build a separate dual-v1 service. Each call
has one signer. The profile does not require two signatures. It uses new
addresses for both algorithms and performs no balance migration. Keep the
original ed25519-v1 profile for calls to existing wallet services.

```sh
JAM_SIGNING_DOMAIN=$(openssl rand -hex 32) JAM_WALLET_PROFILE=dual-v1 \
  scripts/build-jam-native.sh examples/jam-native-wallet/service.ts
cargo build --locked --manifest-path tools/jam-native/Cargo.toml --features dual --example pqc_fixture
cargo test --locked --manifest-path tools/jam-native/Cargo.toml --features dual --test auth
python3 -m unittest discover tools/jam-native
pid=$(docker inspect -f '{{.State.Pid}}' js-jam-tiny)
nsenter -t "$pid" -n python3 tools/jam-native/smoke.py --example dual
```

The example signer is deterministic and uses a public test seed. The Python
helper sign_dual accepts a signing callback so applications can keep keys
outside the client. For ML-DSA-65 use the FIPS 204 context
`JAMSCRIPT_OWNERSHIP_ACTION_V1` (without a terminating zero).

| Algorithm | Tag byte | Public key bytes | Signature bytes |
| --- | --- | --- | --- |
| Ed25519 | 0 | 32 | 64 |
| ML-DSA-65 | 5 | 1952 | 3309 |

1. Compute BLAKE2b-256 over ASCII `JAMSCRIPT_NATIVE_ADDRESS_V1`, tag and public
   key. Replace the first digest byte with the tag to form the 32-byte address.
2. Form the body from nonce (u64 LE) and the action bytes including the
   selector when present. The first field must match the derived address.
3. Sign ASCII `JAMSCRIPT_NATIVE_DUAL_V1`, tag, 32-byte signing domain,
   service ID (u32 LE) and body, concatenated in that order.
4. Submit tag, public key, signature and body. No length prefixes are used
   inside this envelope. Unknown tags are rejected.

The example records the difference between two refine gas readings around
authentication, including decoding, address derivation and signature checking.
The storage key is a zero byte followed by ASCII `last-auth-gas/v1`.
It holds the most recently accepted sample across the whole service. Use a
single writer. Rejected packets leave this reading unchanged. This excludes
the rest of refine, accumulation and work package overhead.

## Using jams native from a checkout

The experimental commands use the original source checkout, Python 3.11+,
Node 24 and the Rust toolchain above. Run the network script in a separate
terminal first. The CLI uses loopback JIP-2 port 19800 in the container
network namespace. It does not start validators or expose ports. Existing
top-level build and deploy commands retain their original behavior.

```bash
cargo build --locked -p jamscript-cli
(cd packages/client && npm ci && npm run build)
export PATH="$PWD/target/debug:$PATH"
work=$(mktemp -d)
jams native build examples/jam-native-wallet/service.ts --profile dual-v1 --output "$work/art"
jams native keygen "$work/alice.key" --kind ml-dsa-65 >"$work/alice.json"
jams native keygen "$work/bob.key" --kind ed25519 >"$work/bob.json"
alice=$(node -p "require('$work/alice.json').address")
bob=$(node -p "require('$work/bob.json').address")
pid=$(docker inspect -f '{{.State.Pid}}' js-jam-tiny)
native_tiny() { nsenter -t "$pid" -n "$PWD/target/debug/jams" native "$@"; }
native_tiny deploy "$work/art" >"$work/deploy.json"
sid=$(node -p "require('$work/deploy.json').service")
native_tiny call "$work/art" "$sid" issue --args '{"amount":100}' --key "$work/alice.key"
native_tiny call "$work/art" "$sid" transfer --args "{\"to\":\"$bob\",\"amount\":30}" --key "$work/alice.key"
native_tiny call "$work/art" "$sid" transfer --args "{\"to\":\"$alice\",\"amount\":5}" --key "$work/bob.key"
native_tiny query "$sid" getAccount "$alice" "$bob" --abi "$work/art/native.abi.json" --nonces
```

Expect 75 and 25 with next nonces 2 and 1. Keep the working directory private.
Key files contain plaintext test seeds and are created exclusively with mode
0600. Never use production keys. The CLI rejects links and group/world-readable
key files. Build writes to a new directory. Signed builds choose a fresh domain
unless --domain is supplied. Use only a trusted local ABI and matching code.

JSON goes to stdout. Save stderr too, since it contains the package hash and
anchor before submission. Use one writer per service. A call checks final
work package readiness and service accumulation, plus the nonce for signed
calls. Read business state separately. A valid no-op can consume a nonce.
After timeout check the logged package and finalized state before retrying.

### Browser signature handoff

Bundle the SDK with a browser bundler. The application supplies the trusted
native ABI, service ID and the next nonce read at a finalized block. For the
first issue of a fresh disposable wallet, the nonce is zero.

```ts
import { nativeWallet } from "@jamscript/client/native";

const seed = crypto.getRandomValues(new Uint8Array(32));
const wallet = nativeWallet(seed, "ml-dsa-65", "dual-v1");
seed.fill(0);
const packet = wallet.sign(abi, serviceId, 0n, "issue", { amount: 17n });
wallet.lock();
```

Save just the Uint8Array bytes as issue.bin. This example intentionally
discards the wallet. Locking disables further signatures on that instance.
The CLI checks the action bytes, signer address and current nonce. The on-chain
service verifies the signature. Never send the seed to the relay.

```bash
native_tiny call "$work/art" "$sid" issue --args '{"amount":17}' --packet issue.bin
```

## Native Gateway for local browser development

Use the signed dual-v1 artifact and deploy receipt from the checkout example.
Run the following in that shell with the isolated network still running.
The gateway requires aiohttp and binds to 127.0.0.1 inside the network namespace.
Use a trusted development machine. Anyone with access to that loopback can
send requests. The origin filter controls browser access only. Do not publish
this endpoint or use real keys.

```bash
python3 -m pip install -r tools/jam-native/requirements.txt
native_tiny gateway "$work/art" "$sid" --origin http://127.0.0.1:5173
```

The host must match 127.0.0.1 and the selected port (default 8787).
The server accepts one additional exact origin via --origin. It does not
provide raw RPC, deployment or key management endpoints. Service startup
and finalized reads verify the code hash. Keep the ABI and deployment
receipt locally trusted. Only the service verifies signatures on chain.

| Route | Result |
| --- | --- |
| GET /v1/service | Service ID, ABI and finalized block |
| POST /v1/query | One finalized snapshot for 1–16 addresses, including next nonces |
| POST /v1/transactions | Accept an action name, args without from and hex packet without 0x |
| GET /v1/transactions/{id} | Latest observed status |
| GET /v1/transactions/{id}/events | Server-sent events from the beginning of the cached history |

Send application/json and use decimal strings for u64 values. The SDK converts
bigints before sending. Address inputs include 0x. The ID is BLAKE2b-256 of
the signed packet, hex without 0x. A repeated identical packet returns its
existing job. Re-signing can produce a different packet. Allow one active
submission per service, with no other writers. A competing job gets HTTP 409.
The in-memory history holds up to 256 jobs and is lost on restart.
After a disconnect, call status or subscribe again. Reconnects replay earlier
events. For unknown status, check the work package and finalized state
before retrying. The server never automatically resubmits.

A finalized event requires a ready work package, service accumulation and
a single nonce advance. Always read the business state afterward. A rejected
event indicates a local nonce check failed. An unknown event can also mean
a signature failed in the service or a node call failed. No application
receipt is inferred from these signals.

```ts
import { nativeGateway } from "@jamscript/client/native";

const gateway = nativeGateway("http://127.0.0.1:8787", receipt.service, receipt.codeHash);
const { rows } = await gateway.query("getAccount", [wallet.address]);
const args = { amount: 100n };
const packet = wallet.sign(abi, receipt.service, BigInt(rows[0].nonce), "issue", args);
const { id } = await gateway.submit("issue", args, packet);
const unsubscribe = gateway.subscribe(id, console.log, console.error);
```

### Chromium smoke test

Use another shell with the same absolute work path and a Chromium binary.
The test serves an empty local page on 127.0.0.1:5173, injects the browser
SDK, creates two disposable keys, issues 100 units and transfers 30 then 5.
It checks duplicate submission, reconnect, status and finalized balances.
Both the test page and Chromium run inside the isolated namespace.

```bash
pid=$(docker inspect -f '{{.State.Pid}}' js-jam-tiny)
npm install --prefix "$work" --no-save esbuild@0.28.2 playwright-core@1.65.2
"$work/node_modules/.bin/esbuild" packages/client/dist/native.js --bundle \
  --platform=browser --global-name=JamNative --outfile="$work/sdk.js"
cp tools/jam-native/browser-gateway.mjs "$work/"
(cd "$work" && CHROMIUM=/usr/bin/chromium nsenter -t "$pid" -n node browser-gateway.mjs)
```

Stop the gateway with Ctrl+C before stopping js-jam-tiny.

## Optional packet receipts for signed asset services

Pass `--profile dual-v1 --receipts` to `jams native build` to emit
`receiptFormat: "packet-v1"`. This changes the code hash. Existing builds
retain their original storage behavior. Address expressions also accept
quoted 0x literals with exactly 64 hexadecimal digits. They can bind an
issuer or a fixed asset identifier at compile time.

Refine hashes the exact signed packet with BLAKE2b-256. For a valid nonce and
a normally returned action, accumulate stores a receipt under a zero byte,
ASCII `receipt/v1` and the 32-byte packet hash. The 45-byte value contains
signer (32), used nonce (8 LE), accumulation slot (4 LE) and a 0/1 flag for
whether the application issued any storage write. A no-op can consume a nonce.
The flag does not compare old and new values. Invalid signatures, stale
nonces and arithmetic errors do not create a new receipt. Each accepted
packet adds permanent storage cost. Use only with bounded test traffic.

GET /v1/transactions/{id} falls back to finalized service storage on a cache
miss or uncertain result. The recovered record includes wroteState, signer,
nonce and accumulatedSlot. The finalizedHeader then identifies the read
snapshot. Transport details like the original work package hash and
intermediate events still require the gateway's live cache or saved logs.
An absent receipt alone does not establish that resubmission is safe.

### Persistent local development

For a new isolated deployment set JAMIXIR_HOME to an absolute private
directory with an empty db/ subdirectory. The launcher creates runtime/
once and starts the detached locus-jam-dev container with restart policy
unless-stopped. Use docker start on subsequent boots. The pinned 0.8.1
tiny release defaults to storage_persist=false. The persistent profile
changes this setting after archive verification and assigns a different
HOME under /state to each validator. Passing --db here makes the SQL file
and the RocksDB directory collide. Both stores must survive a restart.
The six bundled validator identities are public test fixtures. Keep
network mode none. Do not expose the node RPC or reuse these identities.

Stop the container before copying db/ consistently. Keep runtime/, spec,
the deployment receipt, issuer material and artifacts with the backup.
Verify the previous finalized header and state root, finalized service
code and receipts after restarting. A fresh genesis alone cannot prove
continuity. Logs rotate at three files of 10 MiB. Monitor disk use and
stop writes if finality stalls.
