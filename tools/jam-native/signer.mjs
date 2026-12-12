// Receive a disposable development seed through stdin only.
import { readFileSync } from "node:fs";
import { nativeWallet } from "../../packages/client/dist/native.js";

const input = readFileSync(0);
const seed = input.subarray(0, 32);
const req = JSON.parse(input.subarray(32).toString());
const wallet = nativeWallet(seed, req.kind, req.profile);
try {
  const packet = req.abi && wallet.sign(req.abi, req.service, BigInt(req.nonce), req.action, req.args);
  process.stdout.write(JSON.stringify({
    address: wallet.address, packet: packet && Buffer.from(packet).toString("hex"),
  }));
} finally {
  wallet.lock();
  input.fill(0);
}
