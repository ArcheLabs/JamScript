import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { hexToU8a, u8aConcat, u8aToHex } from "@polkadot/util";
import { blake2AsU8a, ed25519PairFromSeed, ed25519Sign } from "@polkadot/util-crypto";

const text = (s: string) => new TextEncoder().encode(s);
type Value = bigint | string | boolean;
export interface NativeAbi {
  browserWallets?: "native-v1";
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

function nativeBody(abi: NativeAbi, service: number, nonce: bigint, name: string, args: Record<string, Value>,
                    profile: string, id: Uint8Array) {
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
  return u8aConcat(uint(nonce,8), prefix, id, ...a.fields.slice(1).map((k,i) => field(a.types[i+1],args[k])));
}

/** Host receives a signing payload only. No external secret key enters the SDK. */
export function nativeBrowserWallet(kind: "polkadot" | "evm" | "solana", publicKey: Uint8Array,
    authorize: (payload: Uint8Array, domain: Uint8Array) => Promise<Uint8Array>) {
  const tag = kind === "evm" ? 3 : kind === "polkadot" ? 4 : kind === "solana" ? 0 : -1;
  const pk = Uint8Array.from(publicKey);
  if (tag < 0 || pk.length !== (tag === 3 ? 20 : 32) || !pk.some(Boolean)) throw Error("invalid external account");
  const header = Uint8Array.of(tag);
  const id = blake2AsU8a(u8aConcat(text("JAMSCRIPT_NATIVE_ADDRESS_V1"),header,pk),256);
  id[0] = tag;
  let locked = false;
  return {
    address: u8aToHex(id),
    lock() { locked = true; },
    async sign(abi: NativeAbi, service: number, nonce: bigint, name: string, args: Record<string, Value>) {
      if (locked || (tag !== 0 && abi.browserWallets !== "native-v1")) throw Error("wallet unavailable");
      const body = nativeBody(abi,service,nonce,name,args,"dual-v1",id);
      const domain = Uint8Array.from(abi.domain);
      const message = u8aConcat(text("JAMSCRIPT_NATIVE_DUAL_V1"),header,domain,uint(BigInt(service),4),body);
      const sig = await authorize(tag === 0 ? message : blake2AsU8a(message,256),domain);
      const length = tag === 0 ? 64 : tag === 3 ? 65 : [65,65,66][sig[0]];
      if (locked || sig.length !== length) throw Error("invalid external signature");
      return u8aConcat(header,pk,sig,body);
    },
  };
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
      const body = nativeBody(abi,service,nonce,name,args,profile,id);
      const context = dual ? u8aConcat(text("JAMSCRIPT_NATIVE_DUAL_V1"), tag) : text("JAMSCRIPT_NATIVE_ED25519_V1");
      const message = u8aConcat(context, Uint8Array.from(abi.domain), uint(BigInt(service),4), body);
      const sig = pq ? ml_dsa65.sign(message, pair.secretKey, {context:text("JAMSCRIPT_OWNERSHIP_ACTION_V1")})
                     : ed25519Sign(message, pair, true);
      return dual ? u8aConcat(tag, pair.publicKey, sig, body) : u8aConcat(sig, body);
    },
  };
}

export interface NativeStatus {
  id: string;
  state: "committed" | "failed" | "queued" | "submitted" | "finalized" | "rejected" | "unknown";
  service?: number;
  codeHash?: string;
  anchor?: string;
  workPackage?: string;
  confirmation?: "local";
  finalized?: false;
  height?: number;
  finalizedHeader?: string;
  accumulatedSlot?: number;
  signer?: string;
  nonce?: string;
  wroteState?: boolean;
  nextNonce?: string;
  reason?: string;
}

export interface NativeSnapshot {
  service: number;
  codeHash: string;
  finalized: { header_hash: string; slot: number };
  rows: { address: string; value: unknown; nonce: string }[];
}

export function nativeTransactionId(packet: Uint8Array): string {
  return u8aToHex(blake2AsU8a(packet, 256)).slice(2);
}

/** Pin the service and code using a trusted local deployment receipt. */
export function nativeGateway<Local extends boolean = false>(base: string, service: number, codeHash: string, local?: Local) {
  const root = new URL("/v1/", base);
  const check = (sid: number, hash: string) => {
    if (sid !== service || hash !== codeHash) throw Error("native service mismatch");
  };
  function path(id: string) {
    if (!/^[a-f0-9]{64}$/.test(id)) throw Error("invalid transaction ID");
    return "transactions/" + id;
  }
  async function request<T>(route: string, data?: unknown): Promise<T> {
    const response = await fetch(new URL(route, root), {
      credentials: "omit",
      redirect: "error",
      ...(data === undefined ? {} : {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(data, (_, v) => typeof v === "bigint" ? String(v) : v),
      }),
    });
    if (!response.ok) throw Error(`native gateway HTTP ${response.status}`);
    return response.json();
  }
  function checkMode(value: {confirmation?: string; finalized?: unknown; height?: number}) {
    if (local) {
      if (value.confirmation !== "local" || value.finalized !== false ||
          !Number.isSafeInteger(value.height) || value.height! < 0) throw Error("expected local confirmation");
    } else if (value.confirmation === "local" || value.finalized === false) throw Error("unexpected local deployment");
  }
  async function descriptor() {
    const result = await request<{service: number; confirmation?: string; abi: NativeAbi & { codeHash: string }}>("service");
    check(result.service, result.abi.codeHash);
    checkMode(result);
    return result;
  }
  function validate(id: string, event: NativeStatus) {
    const allowed = local ? ["queued","committed","rejected","failed"] : ["queued","submitted","finalized","rejected","unknown"];
    if (event.id !== id || !allowed.includes(event.state))
      throw Error("unexpected status");
    if (event.state === "committed") {
      checkMode(event);
      if (event.service !== service || event.codeHash !== codeHash || !event.height) throw Error("unexpected local receipt");
    }
    if (event.state === "finalized") {
      if (event.service !== service || event.codeHash !== codeHash || !event.finalizedHeader)
        throw Error("unexpected finalized receipt");
    }
    return event;
  }
  return {
    service: descriptor,
    async query(query: string, addresses: string[]) {
      type LocalSnapshot = Omit<NativeSnapshot,"finalized"> & {finalized:false; height:number; confirmation:"local"};
      const result = await request<Local extends true ? LocalSnapshot : NativeSnapshot>("query", { query, addresses });
      checkMode(result);
      check(result.service, result.codeHash);
      return result;
    },
    async submit(action: string, args: Record<string, Value>, packet: Uint8Array) {
      await descriptor();
      const id = nativeTransactionId(packet);
      const result = await request<NativeStatus>("transactions", {action, args, packet: u8aToHex(packet).slice(2)});
      return validate(id, result);
    },
    status(id: string) {
      return request<NativeStatus>(path(id)).then(event => validate(id, event));
    },
    subscribe(id: string, update: (event: NativeStatus) => void, onError: (error: Error) => void) {
      const source = new EventSource(new URL(path(id) + "/events", root));
      const close = () => source.close();
      source.onmessage = ({data}) => {
        let event: NativeStatus;
        try {
          event = validate(id, JSON.parse(data));
        } catch {
          close();
          onError(Error("invalid native transaction event"));
          return;
        }
        if (event.state !== "queued" && event.state !== "submitted") close();
        update(event);
      };
      source.onerror = () => {
        close();
        onError(Error("stream interrupted, query status by transaction ID"));
      };
      return close;
    },
  };
}
