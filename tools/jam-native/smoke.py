"""JIP-2 integration test for an isolated Jamixir tiny network only."""
import argparse
import json
from pathlib import Path
from struct import pack, unpack

from native_client import encode_action, query_at, rpc

from protocol import decode, deploy, digest, encode, last_accumulation, submit, wait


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
    sid, _, _, matches_code = deploy(code)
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
        previous = last_accumulation(sid, rpc("finalizedBlock")["header_hash"])
        packet = values["packet"] if example in ("wallet", "dual") else payload(name, **values)
        wp, anchor = submit(sid, packet, code_hash, with_anchor=True)
        def outcome(b):
            if not matches_code(b):
                raise ValueError("service code changed")
            status = rpc("workPackageStatus", b, encode(wp), anchor)
            if "Ready" in status and last_accumulation(sid, b) > previous:
                return b
            if "Failed" in status and last_accumulation(sid, b) == previous and rpc("workPackageStatus", rpc("bestBlock")["header_hash"], encode(wp), anchor) == status:
                raise RuntimeError("work package failed, inspect before retry", wp.hex(), status)
            return None
        block = wait(outcome)
        actual = snapshot(block)
        fields = {k: v.hex() if isinstance(v, bytes) else v for k, v in values.items() if k != "packet"}
        if example == "dual":
            raw = rpc("serviceValue", block, sid, encode(b"\0last-auth-gas/v1"))
            fields["payloadBytes"] = len(packet)
            fields["lastAcceptedAuthGas"] = unpack("<Q", decode(raw))[0] if raw else None
        print(name, fields, "accumulated", last_accumulation(sid, block), actual, flush=True)
        if actual != expected:
            raise ValueError("unexpected state", expected, actual)


if __name__ == "__main__":
    main()
