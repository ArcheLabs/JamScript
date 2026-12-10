# JamScript PQC implementation audit

Baseline: ArcheLabs/JamScript main at e6174083fd4ffd801498bc096306d466cb31c1c7.

| Area | Entry point | Work required |
| --- | --- | --- |
| Ownership | `packages/client/src/crypto.ts`, `crates/ownership-core/src/lib.rs` | Add kind 5 and exact public-key length on both sides. Retain the canonical encoding and existing key and nonce derivation. |
| Client | `packages/client/src/signer.ts`, `packages/client/src/client.ts` | Implement the existing signer interface and reuse preparation, submission, nonce reconciliation and finality tracking. |
| PVM | `toolchains/polkavm-guest-runtime/src/lib.rs`, `crates/jamscript-runtime-core/src/lib.rs`, `crates/jamscript-crypto/src/lib.rs` | Route kind 5 to a deterministic verifier using the pure FIPS 204 context API. Build the guest and measure verification gas inside PVM. |
| ScriptC | `crates/jamscript-backend-scriptc/src/lib.rs`, `toolchains/polkavm-guest-runtime` | Use the existing guest authorization path for normal actions. Verify the linked guest and test the normal-action path. |
| Locus | `sdk/src/ownership.ts`, `web/src/session/actionAuthorization.ts`, `web/src/network/config.ts` | Integrate the signer and encrypted wallet, use service-local controller grants, and gate PQC actions using capability data tied to the deployed code hash. |
| Finality | `packages/client/tests/minijam-transaction-closure.e2e.mjs` | Reuse matching action hash and receipt checks. Verify finalized asset state and controller revocation on TestNet. |

The preview branch implements the TypeScript signer and routes kind 5 through guest-linked Rust verification using only the ML-DSA-65 feature of the pinned `fips204` crate. PVM gas measurements, Locus capability negotiation and TestNet acceptance are pending. The deployed service should only advertise support after verification on the target guest and deployment.
