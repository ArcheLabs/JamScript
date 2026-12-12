import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { hexToU8a, u8aConcat, u8aToHex } from "@polkadot/util";
import { blake2AsU8a, ed25519PairFromSeed, ed25519Sign } from "@polkadot/util-crypto";

const text = (s: string) => new TextEncoder().encode(s);
type Value = bigint | string | boolean;
export interface NativeAbi {
  domain: number[];
  actions: { name: string; auth: string; selector: string | null; fields: string[]; types: string[] }[];
}

function uint(v: Value, size: number) {
  if (typeof v === "string" && /^(0|[1-9][0-9]*)$/.test(v)) v = BigInt(v);
  if (typeof v !== "bigint" || v < 0n || v >= 1n << BigInt(size * 8)) throw Error("invalid unsigned integer");
  return Uint8Array.from({length: size}, (_, i) => Number((v >> BigInt(8*i)) & 255n));
}

function field(type: string, v: Value) {
  if (type === "u64") return uint(v, 8);
  if (type === "address" && typeof v === "string" && /^0x[0-9a-fA-F]{64}$/.test(v)) return hexToU8a(v);
  if (type === "bool" && typeof v === "boolean") return Uint8Array.of(Number(v));
  throw Error("invalid native field");
}

/** Native wallet keys are separate from Ownership SignedActionV2. */
export function nativeWallet(seed: Uint8Array, kind: "ed25519" | "ml-dsa-65", profile: "dual-v1" | "ed25519-v1") {
  if (seed.length !== 32 || !["ed25519", "ml-dsa-65"].includes(kind) ||
      !(profile === "dual-v1" || (profile === "ed25519-v1" && kind === "ed25519"))) throw Error("invalid wallet profile");
  const dual = profile === "dual-v1";
  const pq = kind === "ml-dsa-65";
  const tag = Uint8Array.of(pq ? 5 : 0);
  const pair = pq ? ml_dsa65.keygen(seed) : ed25519PairFromSeed(seed);
  const id = dual ? blake2AsU8a(u8aConcat(text("JAMSCRIPT_NATIVE_ADDRESS_V1"), tag, pair.publicKey), 256) : pair.publicKey;
  if (dual) id[0] = tag[0];
  const address = u8aToHex(id);
  let locked = false;
  return {
    address,
    lock() { locked = true; pair.secretKey.fill(0); },
    sign(abi: NativeAbi, service: number, nonce: bigint, name: string, args: Record<string, Value>) {
      if (locked) throw Error("wallet locked");
      const matches = abi.actions.filter(a => a.name === name);
      const a = matches[0];
      if (!Number.isInteger(service) || matches.length !== 1 || a.auth !== profile ||
          a.fields[0] !== "from" || a.types[0] !== "address" || a.fields.length !== a.types.length ||
          new Set(a.fields).size !== a.fields.length || Object.keys(args).length !== a.fields.length - 1 ||
          !a.fields.slice(1).every(k => Object.hasOwn(args,k)) ||
          abi.domain.length !== 32 || !abi.domain.every(x => Number.isInteger(x) && x >= 0 && x <= 255))
        throw Error("invalid native action or arguments");
      const prefix = abi.actions.length > 1 ? blake2AsU8a(text("jamscript/action/v1:" + name), 256).slice(0,8) : new Uint8Array();
      if (a.selector !== (prefix.length ? u8aToHex(prefix) : null)) throw Error("selector mismatch");
      const body = u8aConcat(uint(nonce,8), prefix, id, ...a.fields.slice(1).map((k,i) => field(a.types[i+1],args[k])));
      const context = dual ? u8aConcat(text("JAMSCRIPT_NATIVE_DUAL_V1"), tag) : text("JAMSCRIPT_NATIVE_ED25519_V1");
      const message = u8aConcat(context, Uint8Array.from(abi.domain), uint(BigInt(service),4), body);
      const sig = pq ? ml_dsa65.sign(message, pair.secretKey, {context:text("JAMSCRIPT_OWNERSHIP_ACTION_V1")})
                     : ed25519Sign(message, pair, true);
      return dual ? u8aConcat(tag, pair.publicKey, sig, body) : u8aConcat(sig, body);
    },
  };
}
