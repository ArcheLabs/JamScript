"""JIP-2 work packages for the loopback Jamixir tiny development network."""
import base64
import hashlib
import secrets
import sys
import time
from struct import pack

from native_client import _check_code, nonce_at, rpc


def log(*args, **kwargs):
    print(*args, file=sys.stderr, **kwargs)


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
    log("submit", sid, best, digest(wp).hex(), flush=True)
    rpc("submitWorkPackage", 0, encode(wp), [])
    return (digest(wp), b) if with_anchor else digest(wp)


def wait(check):
    deadline = time.monotonic() + 150
    while time.monotonic() < deadline:
        block = rpc("finalizedBlock")
        result = block["slot"] > 0 and check(block["header_hash"])
        if result:
            log("finalized", block, flush=True)
            return result
        time.sleep(2)
    raise TimeoutError("finalized state did not match")


def deploy(code):
    h = digest(code)
    log("code", h.hex(), len(code), flush=True)
    params = rpc("parameters")["V1"]
    if (params["val_count"], params["core_count"]) != (6, 2):
        raise ValueError("expected Jamixir tiny parameters")
    wait(lambda b: rpc("beefyRoot", b) and rpc("stateRoot", b))
    create = (bytes([1, 0]) + h + pack("<QQQQ", len(code), 1_000_000, 100_000, 10**9)
              + bytes(128 + 1 + 8 + 1) + secrets.token_bytes(32))
    wp = submit(0, create, BOOTSTRAP)
    key = encode(b"\x02" + wp + bytes(2))
    result = decode(wait(lambda b: rpc("serviceValue", b, 0, key)))
    if len(result) != 7 or result[:3] != bytes([1, 0, 1]):
        raise ValueError("bootstrap failed", result.hex())
    sid = int.from_bytes(result[3:], "little")
    log("service", sid, flush=True)
    def matches_code(block):
        account = rpc("serviceData", block, sid)
        return account and decode(account)[:33] == bytes(1) + h

    wait(matches_code)
    rpc("submitPreimage", sid, encode(code))
    block = wait(lambda b: matches_code(b) and rpc("servicePreimage", b, sid, encode(h)) == encode(code) and b)
    return sid, wp, block, matches_code


def last_accumulation(sid, block):
    # GP 0.8.1 version-0 service account ends in creation, last accumulation, parent.
    account = decode(rpc("serviceData", block, sid))
    if len(account) != 105 or account[0] != 0:
        raise ValueError("unknown account layout")
    return int.from_bytes(account[-8:-4], "little")


def receipt_at(sid, abi, header, packet_id):
    if abi.get("receiptFormat") != "packet-v1":
        return None
    if len(packet_id) != 32:
        raise ValueError("invalid packet ID")
    _check_code(rpc, abi, sid, header)
    raw = rpc("serviceValue", header, sid, encode(b"\0receipt/v1" + packet_id))
    if raw is None:
        return None
    value = base64.b64decode(raw, validate=True)
    if len(value) != 45 or value[44] > 1:
        raise ValueError("malformed native receipt")
    nonce = int.from_bytes(value[32:40], "little")
    return dict(id=packet_id.hex(), state="finalized", service=sid, codeHash=abi["codeHash"],
                finalizedHeader=header, accumulatedSlot=int.from_bytes(value[40:44], "little"),
                signer="0x"+value[:32].hex(), nonce=str(nonce), nextNonce=str(nonce+1),
                wroteState=bool(value[44]))


def submit_call(sid, abi, code, name, packet, previous, owner, address, nonce, submitted=None):
    wp, anchor = submit(sid, packet, digest(code), with_anchor=True)

    if submitted:
        submitted(wp.hex(), anchor)

    def outcome(header):
        # The package index can expire while the packet receipt stays finalized.
        if abi.get("receiptFormat") == "packet-v1":
            receipt = receipt_at(sid, abi, header, digest(packet))
            if receipt:
                if receipt["signer"] != owner or receipt["nonce"] != str(nonce):
                    raise ValueError("unexpected finalized signer or nonce")
                return dict(receipt, action=name, workPackage=wp.hex(), payloadBytes=len(packet))
        status = rpc("workPackageStatus", header, encode(wp), anchor)
        if "Ready" not in status:
            # A recently submitted best-chain anchor can be ahead of finality.
            # Even both heads can briefly omit it during fork selection.
            if status.get("Failed") == "anchor is not in recent history":
                return None
            if "Failed" in status and rpc("workPackageStatus", rpc("bestBlock")["header_hash"], encode(wp), anchor) == status:
                raise ValueError("package failed or expired, check state before retry")
            return None
        _check_code(rpc, abi, sid, header)
        slot = last_accumulation(sid, header)
        if slot <= previous or slot < status["Ready"]["ready_in"]["slot"]:
            return None
        result = dict(service=sid, action=name, codeHash=abi["codeHash"], workPackage=wp.hex(),
                      finalizedHeader=header, accumulatedSlot=slot, payloadBytes=len(packet))
        if abi.get("receiptFormat") == "packet-v1":
            return None
        if owner:
            next_nonce = nonce_at(rpc, abi, sid, header, address)
            if next_nonce != nonce + 1:
                raise ValueError("nonce did not advance exactly once, inspect finalized state")
            result.update(signer=owner, nonce=str(nonce), nextNonce=str(next_nonce))
        return result
    return wait(outcome)
