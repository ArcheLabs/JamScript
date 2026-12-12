"""JIP-2 integration test for an isolated Jamixir tiny network only."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import secrets
from struct import pack, unpack
import time

from native_client import encode_action, query_at, rpc

AUTH = bytes.fromhex("f8d86b97d65319a078e5840f1614c296a5254217794dcc910e72ca174e3c2e86")
BOOTSTRAP = bytes.fromhex("9212e9bc50dcc3e076731c764e76b8a230813cb111b9683bf400ee0211956933")
decode = base64.b64decode


def encode(data):
    return base64.b64encode(data).decode()


def digest(data):
    return hashlib.blake2b(data, digest_size=32).digest()


def submit(sid, payload, expected=None, *, with_anchor=False):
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
    return (digest(wp), b) if with_anchor else digest(wp)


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


def load_example(example):
    dist = Path(__file__).parent / "dist"
    code = (dist / "jam-native-service.jam").read_bytes()
    abi = json.loads((dist / "native.abi.json").read_text())
    if example in ("accounts", "wallet", "dual"):
        if (abi["format"] != "jamscript-native-map-v1" or abi["queries"] != {"getAccount": "accounts"}
                or abi["codeHash"] != "0x" + digest(code).hex()):
            raise ValueError("expected matching accounts example")
        if any(a["auth"] != {"dual":"dual-v1", "wallet":"ed25519-v1", "accounts":"public"}[example] for a in abi["actions"]):
            raise ValueError("wrong authentication profile")
        if example in ("wallet", "dual"):
            # Load signing dependencies and validate the fixture before creating a service.
            from wallet_smoke import wallet_steps
            wallet_steps(rpc, abi, 0)
            return code, lambda sid: wallet_steps(rpc, abi, sid)
        return code, lambda name, **args: encode_action(abi, name, **args)
    mixed = example == "limit"
    version, encoding = (2, "packed-le") if mixed else (1, "u64-le")
    if (abi["format"] != f"jamscript-native-scalar-v{version}" or abi["encoding"] != encoding
            or abi["codeHash"] != "0x" + digest(code).hex()):
        raise ValueError("native ABI and guest mismatch")
    expected = {
        "limit": ({"reserve": ["enabled", "amount"]}, {"used": "used/v1", "denied": "denied/v1"}),
        "inventory": ({"receive": ["boxes", "units"], "sell": ["amount"]},
                      {"stock": "stock/v1", "sales": "sales/v1"}),
        "counter": ({"increment": ["delta"]}, {"count": "counter/v1"}),
    }
    fields, storage = expected[example]
    if len(abi["actions"]) != len(fields) or abi["storage"] != storage:
        raise ValueError("build the selected example before deployment")
    if mixed and abi["storageTypes"] != {"used": "u64", "denied": "bool"}:
        raise ValueError("invalid storage types")
    prefixes = {}
    types = {}
    for action in abi["actions"]:
        name = action["name"]
        prefix = digest(b"jamscript/action/v1:" + name.encode())[:8] if len(fields) > 1 else b""
        if (action["auth"] != "public" or fields[name] != action["fields"] or name in prefixes
                or action["selector"] != ("0x" + prefix.hex() if prefix else None)):
            raise ValueError("unexpected native action")
        types[name] = action["types"] if mixed else ["u64"] * len(fields[name])
        if mixed and types[name] != ["bool", "u64"]:
            raise ValueError("invalid input types")
        prefixes[name] = prefix

    def payload(name, **args):
        if args.keys() != set(fields[name]):
            raise ValueError("argument mismatch")
        data = bytearray(prefixes[name])
        for key, ty in zip(fields[name], types[name], strict=True):
            if type(args[key]) is not (bool if ty == "bool" else int):
                raise TypeError(f"expected {ty} for {key}")
            data.extend(pack("<B" if ty == "bool" else "<Q", args[key]))
        return bytes(data)

    return code, payload


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--example", choices=("inventory", "counter", "limit", "accounts", "wallet", "dual"), default="counter")
    args = parser.parse_args()
    code, payload = load_example(args.example)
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
    if args.example != "counter":
        check_steps(args.example, sid, h, matches_code, payload)
        return
    for delta, total in [(3, 3), (5, 8)]:
        submit(sid, payload("increment", delta=delta), h)
        wait(lambda b: matches_code(b) and
             rpc("serviceValue", b, sid, encode(b"counter/v1")) == encode(pack("<Q", total)))
        print("counter", total, flush=True)


def check_steps(example, sid, code_hash, matches_code, payload, *, start=0):
    def totals(block):
        def read(key):
            raw = rpc("serviceValue", block, sid, encode(key))
            return None if raw is None else unpack("<Q", decode(raw))[0]
        return tuple(read(k) for k in keys)

    def last_accumulation(block):
        # GP 0.8.1 version-0 service account ends in creation, last accumulation, parent.
        account = decode(rpc("serviceData", block, sid))
        if len(account) != 105 or account[0] != 0:
            raise ValueError("unknown account layout")
        return int.from_bytes(account[-8:-4], "little")

    keys = (b"stock/v1", b"sales/v1")
    steps = [
        ("receive", {"units": 4, "boxes": 3}, (12, None)),
        ("sell", {"amount": 5}, (7, 5)),
        ("sell", {"amount": 8}, (7, 5)),
        ("sell", {"amount": 2}, (5, 7)),
    ]
    if example == "limit":
        keys = (b"used/v1", b"denied/v1")
        steps = [
            ("reserve", {"enabled": True, "amount": 6}, (6, 0)),
            ("reserve", {"enabled": False, "amount": 1}, (6, 1)),
            ("reserve", {"enabled": True, "amount": 5}, (6, 1)),
            ("reserve", {"enabled": True, "amount": 4}, (10, 0)),
        ]
    if example in ("wallet", "dual"):
        snapshot, steps = payload(sid)
        initial = steps[start - 1][2] if start else ([None, None], [0, 0])
        if snapshot(rpc("finalizedBlock")["header_hash"]) != initial:
            raise ValueError("unexpected wallet state")
    elif example == "accounts":
        abi = json.loads((Path(__file__).parent / "dist/native.abi.json").read_text())
        a, b = bytes([1])*32, bytes([2])*32
        def snapshot(block):
            return query_at(rpc, abi, sid, block, "getAccount", [a, b])
        def account(balance, changes):
            return {"balance": balance, "changes": changes}
        after = [account(70, 2), account(30, 1)]
        steps = [
            ("issue", {"owner": a, "amount": 100}, [account(100, 1), None]),
            ("transfer", {"from": a, "to": b, "amount": 30}, after),
            ("transfer", {"from": b, "to": a, "amount": 31}, after),
            ("transfer", {"from": a, "to": a, "amount": 10}, after),
            ("transfer", {"from": b, "to": a, "amount": 5}, [account(75, 3), account(25, 2)]),
        ]
        initial = steps[start - 1][2] if start else [None, None]
        if snapshot(rpc("finalizedBlock")["header_hash"]) != initial:
            raise ValueError("unexpected account state before test")
    else:
        snapshot = totals
    for name, values, expected in steps[start:]:
        previous = last_accumulation(rpc("finalizedBlock")["header_hash"])
        packet = values["packet"] if example in ("wallet", "dual") else payload(name, **values)
        wp, anchor = submit(sid, packet, code_hash, with_anchor=True)
        def outcome(b):
            if not matches_code(b):
                raise ValueError("service code changed")
            status = rpc("workPackageStatus", b, encode(wp), anchor)
            if "Ready" in status and last_accumulation(b) > previous:
                return b
            if "Failed" in status and last_accumulation(b) == previous and rpc("workPackageStatus", rpc("bestBlock")["header_hash"], encode(wp), anchor) == status:
                raise RuntimeError("work package failed, inspect before retry", wp.hex(), status)
            return None
        block = wait(outcome)
        actual = snapshot(block)
        fields = {k: v.hex() if isinstance(v, bytes) else v for k, v in values.items() if k != "packet"}
        if example == "dual":
            raw = rpc("serviceValue", block, sid, encode(b"\0last-auth-gas/v1"))
            fields["payloadBytes"] = len(packet)
            fields["lastAcceptedAuthGas"] = unpack("<Q", decode(raw))[0] if raw else None
        print(name, fields, "accumulated", last_accumulation(block), actual, flush=True)
        if actual != expected:
            raise ValueError("unexpected state", expected, actual)


if __name__ == "__main__":
    main()
