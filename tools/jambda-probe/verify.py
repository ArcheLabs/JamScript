"""Jambda local execution versus recorded wallet and counter outcomes."""
import hashlib
import json
import subprocess
import sys
from pathlib import Path
from struct import pack

native = Path(__file__).resolve().parents[1] / "jam-native"
sys.path.insert(0, str(native))
from native_client import dual_address
from wallet_smoke import wallet_steps


def check(ok, message):
    if not ok:
        raise ValueError(message)


def execute(path, sid, packets, keys):
    blob = path.read_bytes()
    print(f"service={sid} bytes={len(blob)} sha256={hashlib.sha256(blob).hexdigest()}", flush=True)
    data = "".join(" ".join(v.hex() for v in [pkt, *keys]) + "\n" for pkt in packets)
    result = subprocess.check_output([sys.argv[1], path, str(sid)], text=True, input=data)
    for slot, line in enumerate(result.splitlines(), 1):
        index, gas, output, *values = line.split(" ")
        check(int(index) == slot and int(gas) > 0 and len(values) == len(keys), "invalid result")
        yield int(gas), bytes.fromhex(output), [None if x == "-" else bytes.fromhex(x) for x in values]


def counter(path):
    packets = [pack("<Q", x) for x in (3, 5, 2**64 - 1, 1)]
    rows = execute(path, 1918696915, packets, [b"counter/v1"])
    for packet, expected, (gas, output, values) in zip(packets, (3, 8, 8, 9), rows, strict=True):
        check(output == packet, "counter refine")
        check(values == [pack("<Q", expected)], f"counter accumulate {values}")
        print(f"refineGas={gas} count={expected}")


def wallet(directory):
    path = directory / "jam-native-service.jam"
    abi = json.loads((directory / "native.abi.json").read_text())
    digest = hashlib.blake2b(path.read_bytes(), digest_size=32).hexdigest()
    check(digest == "caf10fc7dfa4f0e7f8b3d6adc3f6cbebe8093adc08c065d0e5e5d3c1ba8f61b4"
          and abi["codeHash"] == "0x" + digest, "expected historical dual-v1 fixture")
    sid = 2267258899
    _, steps = wallet_steps(None, abi, sid)
    packets = [req["packet"] for _, req, _ in steps]
    a = dual_address(5, packets[0][1:1953])
    b = dual_address(0, packets[-1][1:33])
    keys = [prefix + who for prefix in (b"\x01\x0b\x00accounts/v1", b"\0nonce/v1") for who in (a, b)]
    rows = execute(path, sid, packets, keys)
    for (name, req, (records, nonces)), (gas, output, values) in zip(steps, rows, strict=True):
        packet = req["packet"]
        if name in ("wrong signer", "tampered amount"):
            check(not output, name)
        else:
            body = packet[5262 if packet[0] == 5 else 97:]
            check(output[8:] == body and int.from_bytes(output[:8], "little") > 0, name)
        expected = [pack("<QQ", r["balance"], r["changes"]) if r else None for r in records]
        expected.extend(pack("<Q", n) if n else None for n in nonces)
        check(values == expected, f"{name} unexpected storage {values}")
        balances = [r and r["balance"] for r in records]
        print(f"{name} refineGas={gas} balances={balances} nonces={nonces}")


if __name__ == "__main__":
    for arg in sys.argv[2:]:
        path = Path(arg)
        wallet(path) if path.is_dir() else counter(path)
