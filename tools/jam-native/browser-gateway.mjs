// Disposable network only. Every run creates fresh accounts and issues test units.
import { chromium } from "playwright-core";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import assert from "node:assert/strict";

const receipt = JSON.parse(readFileSync("deploy.json"));
const abi = JSON.parse(readFileSync("art/native.abi.json"));
assert.equal(receipt.codeHash, abi.codeHash);
const browser = await chromium.launch({executablePath: process.env.CHROMIUM, headless: true});
const server = createServer((req, res) => {
  res.writeHead(200, {"Content-Type": "text/html"});
  res.end("<!doctype html>");
});
try {
  await new Promise((resolve, reject) =>
    server.once("error", reject).listen(5173, "127.0.0.1", resolve));
  const page = await browser.newPage();
  page.on("console", msg => console.log(msg.text()));
  await page.goto("http://127.0.0.1:5173/");
  await page.addScriptTag({path: "sdk.js"});
  const result = await page.evaluate(async ({receipt, abi}) => {
    const {service, codeHash} = receipt;
    const gateway = JamNative.nativeGateway("http://127.0.0.1:8787", service, codeHash);
    const wallets = ["ml-dsa-65", "ed25519"].map(kind => {
      const seed = crypto.getRandomValues(new Uint8Array(32));
      const wallet = JamNative.nativeWallet(seed, kind, "dual-v1");
      seed.fill(0);
      return wallet;
    });
    const addresses = wallets.map(w => w.address);
    const read = () => gateway.query("getAccount", addresses);
    console.log(JSON.stringify(await read()));
    async function call(index, action, args) {
      const nonce = BigInt((await read()).rows[index].nonce);
      const packet = wallets[index].sign(abi, service, nonce, action, args);
      const {id} = await gateway.submit(action, args, packet);
      if ((await gateway.submit(action, args, packet)).id !== id) throw Error("duplicate submitted");
      // Simulate a closed stream. A new subscription must replay from queued.
      await new Promise((resolve, reject) => {
        const stop = gateway.subscribe(id, event => {
          stop();
          event.state === "queued" ? resolve() : reject(Error("missing initial state"));
        }, reject);
      });
      const history = [];
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(Error("gateway timeout")), 200000);
        gateway.subscribe(id, event => {
          history.push(event.state);
          console.log(JSON.stringify(event));
          if (event.state === "finalized") { clearTimeout(timer); resolve(); }
          if (["rejected","unknown"].includes(event.state)) reject(Error(event.reason));
        }, reject);
      });
      if (history.join() !== "queued,submitted,finalized" ||
          (await gateway.status(id)).state !== "finalized") throw Error("invalid status");
      console.log(JSON.stringify(await read()));
    }
    try {
      await call(0, "issue", {amount: 100n});
      await call(0, "transfer", {to: addresses[1], amount: 30n});
      await call(1, "transfer", {to: addresses[0], amount: 5n});
      return await read();
    } finally {
      wallets.forEach(w => w.lock());
    }
  }, {receipt, abi});
  assert.deepEqual(result.rows.map(r => [r.value.balance,r.nonce]), [["75","2"],["25","1"]]);
  console.log("PASS", browser.version());
} finally {
  server.close();
  await browser.close();
}
