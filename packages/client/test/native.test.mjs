import assert from "node:assert/strict";
import test from "node:test";
import { ml_dsa65 } from "@noble/post-quantum/ml-dsa.js";
import { ed25519Verify } from "@polkadot/util-crypto";
import { nativeWallet } from "@jamscript/client/native";

const bytes = s => new TextEncoder().encode(s);
const abi = {
  domain: Array(32).fill(4),
  actions: [{ name: "issue", fields: ["from", "amount"], types: ["address", "u64"], selector: null, auth: "dual-v1" }],
};

for (const kind of ["ml-dsa-65", "ed25519"]) {
  test("native wallet signs a typed " + kind + " call and locks", () => {
    const seed = new Uint8Array(32).fill(7);
    const wallet = nativeWallet(seed, kind, "dual-v1");
    const pq = kind === "ml-dsa-65";
    const sign = (args = {amount: 42n}) => wallet.sign(abi, 9, 2n, "issue", args);
    const packet = sign();
    const pkEnd = 1 + (pq ? 1952 : 32);
    const end = pkEnd + (pq ? 3309 : 64);
    const key = packet.slice(1,pkEnd);
    const sig = packet.slice(pkEnd,end);
    const body = packet.slice(end);
    assert.equal(packet[0], pq ? 5 : 0);
    assert.equal(body.length, 48);
    assert.equal(Buffer.from(body).readBigUInt64LE(), 2n);
    assert.equal("0x"+Buffer.from(body.slice(8,40)).toString("hex"), wallet.address);
    assert.equal(Buffer.from(body).readBigUInt64LE(40), 42n);
    const msg = Buffer.concat([bytes("JAMSCRIPT_NATIVE_DUAL_V1"), packet.slice(0,1),
      Uint8Array.from(abi.domain), Uint8Array.of(9,0,0,0), body]);
    assert.ok(pq ? ml_dsa65.verify(sig,msg,key,{context:bytes("JAMSCRIPT_OWNERSHIP_ACTION_V1")}) :
      ed25519Verify(msg,sig,key,true));
    assert.throws(() => sign({amount: 1n << 64n}));
    assert.throws(() => sign({from: wallet.address,amount: 1n}));
    assert.throws(() => wallet.sign(abi, -1, 0n, "issue", {amount: 1n}));
    wallet.lock();
    assert.throws(() => sign(), /locked/);
  });
}

test("legacy wallet stays untagged", () => {
  const wallet = nativeWallet(new Uint8Array(32), "ed25519", "ed25519-v1");
  const legacy = {...abi,actions:[{...abi.actions[0],auth:"ed25519-v1"}]};
  assert.equal(wallet.sign(legacy, 9, 2n, "issue", {amount:"42"}).length, 112);
  assert.throws(() => wallet.sign(abi, 9, 2n, "issue", {amount:"42"}));
  assert.throws(() => nativeWallet(new Uint8Array(32), "ml-dsa-65", "ed25519-v1"));
});

test("gateway pins the expected service and rejects remapped transaction IDs", async t => {
  const { nativeGateway } = await import("@jamscript/client/native");
  const client = nativeGateway("http://127.0.0.1:8787", 8, "0x1234");
  let reply = { service: 9, abi: { codeHash: "0x1234" } };
  t.mock.method(globalThis, "fetch", async () => Response.json(reply));
  await assert.rejects(client.service(), /mismatch/);
  reply = { service: 8, codeHash: "0x5678" };
  await assert.rejects(client.query("get", []), /mismatch/);
  const id = "1".repeat(64);
  reply = { id: "2".repeat(64), state: "submitted" };
  await assert.rejects(client.status(id), /unexpected status/);
  reply = { id, state: "finalized", service: 7, codeHash: "0x1234", finalizedHeader: "final" };
  await assert.rejects(client.status(id), /unexpected finalized/);
  reply.service = 8;
  assert.deepEqual(await client.status(id), reply);
  assert.throws(() => client.status("../service"), /invalid transaction ID/);
});

test("DevNode commitments and network finality cannot be substituted", async t => {
  const {nativeGateway} = await import("@jamscript/client/native");
  const url="http://127.0.0.1:17878";
  const network=nativeGateway(url, 13, "0x42");
  const local=nativeGateway(url, 13, "0x42", true);
  const id="a".repeat(64);
  const committed={id,service:13,codeHash:"0x42",state:"committed",
    confirmation:"local",finalized:false,height:3};
  let reply=committed;
  t.mock.method(globalThis,"fetch",async()=>Response.json(reply));
  assert.deepEqual(await local.status(id),committed);
  await assert.rejects(network.status(id),/unexpected status/);
  await assert.rejects(network.query("get",[]),/local deployment/);
  reply={...committed,codeHash:"bad"};
  await assert.rejects(local.status(id),/local receipt/);
  reply={...committed,finalized:true};
  await assert.rejects(local.status(id),/local confirmation/);
  reply={id,service:13,codeHash:"0x42",state:"finalized",finalizedHeader:"head"};
  await assert.rejects(local.status(id),/unexpected status/);
  await assert.rejects(local.query("get",[]),/local confirmation/);
});

test("browser signers require opt-in and bind signatures to the selected identity", async () => {
  const {nativeBrowserWallet}=await import("@jamscript/client/native");
  const profile={...abi,browserWallets:"native-v1"};
  for (const [kind,tag,len] of [["evm",3,20],["polkadot",4,32],["solana",0,32]]) {
    let last;
    const wallet=nativeBrowserWallet(kind,new Uint8Array(len).fill(7),async (payload,domain)=>{
      assert.deepEqual([...domain],abi.domain);
      if(tag)assert.equal(payload.length,32);
      if(last)assert.notDeepEqual(last,payload);
      last=payload;
      return new Uint8Array(tag?65:64);
    });
    const sign=(service,profile)=>wallet.sign(profile,service,0n,"issue",{amount:1n});
    if(tag)await assert.rejects(sign(5,abi));
    const packet=await sign(5,profile);
    assert.equal(packet[0],tag);
    assert.equal(wallet.address,"0x"+Buffer.from(packet.slice(-40,-8)).toString("hex"));
    await sign(6,profile);
    wallet.lock();
    await assert.rejects(sign(5,profile));
  }
});
