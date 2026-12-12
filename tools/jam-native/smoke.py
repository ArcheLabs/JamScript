"""JIP-2 integration test for an isolated Jamixir tiny network only."""
import base64
import hashlib
import json
from pathlib import Path
import secrets
from struct import pack
import time
import urllib.request

AUTH = bytes.fromhex("f8d86b97d65319a078e5840f1614c296a5254217794dcc910e72ca174e3c2e86")
BOOTSTRAP = bytes.fromhex("9212e9bc50dcc3e076731c764e76b8a230813cb111b9683bf400ee0211956933")
decode = base64.b64decode


def encode(data):
    return base64.b64encode(data).decode()


def digest(data):
    return hashlib.blake2b(data, digest_size=32).digest()


def rpc(method, *args):
    body = json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=args)).encode()
    req = urllib.request.Request("http://127.0.0.1:19800/rpc", body,
                                 {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as response:
        obj = json.load(response)
    if "error" in obj:
        raise RuntimeError(method, obj["error"])
    return obj["result"]


def submit(sid, payload, expected=None):
    best = rpc("bestBlock")
    final = rpc("finalizedBlock")
    b, f = best["header_hash"], final["header_hash"]
    context = (decode(b) + pack("<I", best["slot"]) + decode(rpc("stateRoot", b))
               + decode(rpc("beefyRoot", b)) + decode(f) + pack("<I", final["slot"])
               + decode(rpc("stateRoot", f)) + bytes(1))
    data = decode(rpc("serviceData", b, sid))
    if data[0] != 0 or len(data) < 33 or (expected and data[1:33] != expected):
        raise ValueError("unexpected service code")
    n = len(payload)
    if n >= 16384:
        raise ValueError("payload too large")
    length = bytes([n]) if n < 128 else bytes([128 | (n >> 8), n & 255])
    item = pack("<I32sQQH", sid, data[1:33], 50_000_000, 10_000_000, 0)
    wp = bytes(4) + AUTH + context + bytes([0, 0, 1]) + item + length + payload + bytes(2)
    print("submit", sid, best, digest(wp).hex(), flush=True)
    rpc("submitWorkPackage", 0, encode(wp), [])
    return digest(wp)


def wait(check):
    deadline = time.monotonic() + 150
    while time.monotonic() < deadline:
        block = rpc("finalizedBlock")
        result = block["slot"] > 0 and check(block["header_hash"])
        if result:
            print("finalized", block, flush=True)
            return result
        time.sleep(2)
    raise TimeoutError("finalized state did not match")


def main():
    blob, = (Path(__file__).parent / "dist").glob("*.jam")
    code = blob.read_bytes()
    h = digest(code)
    print("code", h.hex(), len(code), flush=True)
    params = rpc("parameters")["V1"]
    if (params["val_count"], params["core_count"]) != (6, 2):
        raise ValueError("expected Jamixir tiny parameters")
    wait(lambda b: rpc("beefyRoot", b) and rpc("stateRoot", b))
    create = (bytes([1, 0]) + h + pack("<QQQQ", len(code), 1_000_000, 100_000, 10**9)
              + bytes(128 + 1 + 8 + 1) + secrets.token_bytes(32))
    key = encode(b"\x02" + submit(0, create, BOOTSTRAP) + bytes(2))
    result = decode(wait(lambda b: rpc("serviceValue", b, 0, key)))
    if len(result) != 7 or result[:3] != bytes([1, 0, 1]):
        raise ValueError("bootstrap failed", result.hex())
    sid = int.from_bytes(result[3:], "little")
    print("service", sid, flush=True)
    def matches_code(block):
        account = rpc("serviceData", block, sid)
        return account and decode(account)[:33] == bytes(1) + h

    wait(matches_code)
    rpc("submitPreimage", sid, encode(code))
    wait(lambda b: rpc("servicePreimage", b, sid, encode(h)) == encode(code))
    for delta, total in [(3, 3), (5, 8)]:
        submit(sid, pack("<Q", delta), h)
        wait(lambda b: matches_code(b) and
             rpc("serviceValue", b, sid, encode(b"counter/v1")) == encode(pack("<Q", total)))
        print("counter", total, flush=True)


if __name__ == "__main__":
    main()
