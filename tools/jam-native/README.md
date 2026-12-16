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

Query a locally installed counter or address map through the [DevNode API](../jambda-probe/DEVNODE.md). Missing records return null. Keep the ABI with the artifact used to initialize the database.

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

Build the CLI and client from source. Use [DevNode](../jambda-probe/DEVNODE.md) to run a native artifact locally.

```bash
cargo build --locked -p jamscript-cli
npm --prefix packages/client ci
npm --prefix packages/client run build
export PATH="$PWD/target/debug:$PATH"
work=$(mktemp -d)
jams native build examples/jam-native-wallet/service.ts --profile dual-v1 --receipts --output "$work/art"
jams native keygen "$work/alice.key" --kind ml-dsa-65
```

Keep the test key and artifact directory private. Signed builds choose a fresh domain unless `--domain` is supplied. Match the client deployment ABI and code hash to the running service.

### Submit signed calls to DevNode

Start the built dual-v1 artifact with [DevNode](../jambda-probe/DEVNODE.md).
The app supplies the trusted ABI, service ID and code hash from that deployment.
Use the returned portfolio nonce at signing time. A missing record on a new
deployment starts at nonce zero. Only the signed packet and public call
arguments are sent to the API.

```ts
import { nativeGateway, nativeWallet } from "@jamscript/client/native";

const gateway = nativeGateway("http://127.0.0.1:8787", serviceId, codeHash, true);
const wallet = nativeWallet(seed, "ml-dsa-65", "dual-v1");
const { rows } = await gateway.query("getAccount", [wallet.address]);
const args = { amount: 100n };
const packet = wallet.sign(abi, serviceId, BigInt(rows[0].nonce), "issue", args);
const { id } = await gateway.submit("issue", args, packet);
const unsubscribe = gateway.subscribe(id, console.log, console.error);
```

The gateway uses the hash of the exact packet as the transaction ID.
Check `wroteState` on the resulting commit and read back the balance. Keep
the DevNode API on loopback, and keep wallet seeds in the signer.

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

Read the outcome through [DevNode transaction status](../jambda-probe/DEVNODE.md).
The response includes `wroteState` for a committed signed call. Check the
existing packet ID and current state before retrying a submission.
