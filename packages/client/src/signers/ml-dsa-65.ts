import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import {
  ML_DSA_65_PUBLIC_KEY_BYTES,
  OWNERSHIP_KIND,
  signingMessageV2,
  type Ownership,
} from "../crypto.js";
import type { JamScriptOwnershipSignRequest, OwnershipSigner } from "../signer.js";

export const ML_DSA_65_SECRET_KEY_BYTES = 4032;
export const ML_DSA_65_SIGNATURE_BYTES = 3309;

const context = new TextEncoder().encode("JAMSCRIPT_OWNERSHIP_ACTION_V1");

export class MlDsa65OwnershipSigner implements OwnershipSigner {
  readonly #publicKey: Uint8Array;
  #secretKey: Uint8Array | undefined;

  private constructor(secretKey: Uint8Array, publicKey: Uint8Array) {
    this.#secretKey = secretKey;
    this.#publicKey = publicKey;
  }

  static generate(): MlDsa65OwnershipSigner {
    const { secretKey, publicKey } = ml_dsa65.keygen();
    return new MlDsa65OwnershipSigner(secretKey, publicKey);
  }

  static fromSeed(seed: Uint8Array): MlDsa65OwnershipSigner {
    if (seed.length !== 32) throw new Error("invalid ML-DSA-65 seed length");
    const { secretKey, publicKey } = ml_dsa65.keygen(seed);
    return new MlDsa65OwnershipSigner(secretKey, publicKey);
  }

  static fromSecretKey(secretKey: Uint8Array): MlDsa65OwnershipSigner {
    if (secretKey.length !== ML_DSA_65_SECRET_KEY_BYTES) {
      throw new Error("invalid ML-DSA-65 secret key length");
    }
    const copy = Uint8Array.from(secretKey);
    try {
      return new MlDsa65OwnershipSigner(copy, ml_dsa65.getPublicKey(copy));
    } catch (error) {
      copy.fill(0);
      throw error;
    }
  }

  async getController(): Promise<Ownership> {
    return { version: 1, kind: OWNERSHIP_KIND.ML_DSA_65, public: this.#publicKey.slice() };
  }

  async signJamScriptAction(request: JamScriptOwnershipSignRequest): Promise<Uint8Array> {
    if (!this.#secretKey) throw new Error("ML-DSA-65 signer is locked");
    const { controller, message } = request;
    if (
      controller.version !== 1 ||
      controller.kind !== OWNERSHIP_KIND.ML_DSA_65 ||
      controller.public.length !== ML_DSA_65_PUBLIC_KEY_BYTES ||
      this.#publicKey.some((byte, index) => byte !== controller.public[index])
    ) {
      throw new Error("ML-DSA-65 signer does not match the requested controller");
    }
    const expected = signingMessageV2(request);
    if (message.length !== expected.length || expected.some((byte, index) => byte !== message[index])) {
      throw new Error("invalid ML-DSA-65 action signing message");
    }
    return ml_dsa65.sign(expected, this.#secretKey, { context });
  }

  lock(): void {
    this.#secretKey?.fill(0);
    this.#secretKey = undefined;
  }
}
