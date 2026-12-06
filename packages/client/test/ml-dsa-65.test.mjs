import assert from "node:assert/strict";
import test from "node:test";
import { blake2AsU8a } from "@polkadot/util-crypto";
import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import {
  decodeOwnership,
  decodeSignedActionV2,
  encodeOwnership,
  encodeSignedActionV2,
  MlDsa65OwnershipSigner,
  signingMessageV2,
} from "../dist/index.js";

test("ML-DSA-65 authorizes SignedActionV2 with the protocol context", async () => {
  const signer = MlDsa65OwnershipSigner.generate();
  const controller = await signer.getController();
  assert.equal(controller.kind, 5);
  assert.equal(controller.public.length, 1952);
  const encoded = encodeOwnership(controller);
  assert.deepEqual(encoded.slice(0, 4), Uint8Array.of(1, 5, 160, 7));
  assert.deepEqual(decodeOwnership(encoded), controller);
  assert.throws(() => decodeOwnership(encoded.slice(0, -1)), /invalid Ownership length/);

  const payload = new Uint8Array();
  const action = {
    version: 2,
    networkDomain: new Uint8Array(32),
    serviceKey: new Uint8Array(32),
    actionSelector: new Uint8Array(8),
    controller,
    actAs: null,
    nonce: 0n,
    validUntil: 42n,
    payloadHash: blake2AsU8a(payload, 256),
    payload,
  };
  const message = signingMessageV2(action);
  const authorizationProof = await signer.signJamScriptAction({ ...action, message });
  assert.equal(authorizationProof.length, 3309);
  const signed = { ...action, authorizationProof };
  assert.deepEqual(decodeSignedActionV2(encodeSignedActionV2(signed)), signed);

  const context = new TextEncoder().encode("JAMSCRIPT_OWNERSHIP_ACTION_V1");
  assert.equal(ml_dsa65.verify(authorizationProof, message, controller.public, { context }), true);
  assert.equal(ml_dsa65.verify(authorizationProof, message, controller.public), false);
  const modified = { ...action, nonce: 1n };
  assert.equal(ml_dsa65.verify(authorizationProof, signingMessageV2(modified), controller.public, { context }), false);
  await assert.rejects(signer.signJamScriptAction({ ...modified, message }), /signing message/);

  signer.lock();
  await assert.rejects(signer.signJamScriptAction({ ...action, message }), /locked/);
});
