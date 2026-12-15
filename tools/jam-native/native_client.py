"""Fixed-width native ABI helpers and block-pinned JIP-2 queries."""
import base64
import hashlib
import json
import urllib.request
from struct import pack
from contextvars import ContextVar

# Each async relay and its worker thread inherit the selected isolated node.
validator_index = ContextVar("validator_index", default=0)


def rpc(method, *args):
    body = json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=args)).encode()
    index = validator_index.get()
    if type(index) is not int or not 0 <= index < 6:
        raise ValueError("unexpected tiny validator")
    req = urllib.request.Request(f"http://127.0.0.1:{19800+index}/rpc", body,
                                 {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as response:
        obj = json.load(response)
    if "error" in obj:
        raise RuntimeError(method, obj["error"])
    return obj["result"]


def address(value):
    if not isinstance(value, bytes) or len(value) != 32:
        raise ValueError("expected a 32-byte address")
    return value


def encode_field(ty, value):
    if ty == "address":
        return address(value)
    if ty == "bool" and type(value) is bool:
        return bytes([value])
    if ty == "u64" and type(value) is int and 0 <= value < 2**64:
        return pack("<Q", value)
    raise TypeError(f"expected {ty}")


def encode_action(abi, name, **args):
    return _encode(abi, name, "public", args)


def sign_action(abi, sid, key, nonce, name, **args):
    if args.get("from") != key.public_key().public_bytes_raw():
        raise ValueError("signer mismatch")
    body = encode_field("u64", nonce) + _encode(abi, name, "ed25519-v1", args)
    domain = address(bytes(abi["domain"]))
    message = b"JAMSCRIPT_NATIVE_ED25519_V1" + domain + pack("<I", sid) + body
    return key.sign(message) + body


def _encode(abi, name, auth, args):
    actions = abi["actions"]
    action, = [a for a in actions if a["name"] == name]
    names = action["fields"]
    types = action.get("types", ["u64"] * len(names))
    if len(names) != len(args) or args.keys() != set(names) or action["auth"] != auth:
        raise ValueError("invalid action arguments")
    selector = hashlib.blake2b(b"jamscript/action/v1:" + name.encode(), digest_size=32).digest()[:8]
    prefix = selector if len(actions) > 1 else b""
    if action["selector"] != ("0x" + prefix.hex() if prefix else None):
        raise ValueError("selector mismatch")
    return prefix + b"".join(encode_field(t, args[k]) for k, t in zip(names, types, strict=True))


def decode_value(layout, raw):
    fields = {}
    for field in layout["fields"]:
        name, ty = field["name"], field["type"]
        size = {"u64": 8, "address": 32, "bool": 1}[ty]
        if len(raw) < size or name in fields:
            raise ValueError("invalid record")
        item, raw = raw[:size], raw[size:]
        if ty == "bool":
            if item[0] > 1:
                raise ValueError("invalid bool")
            fields[name] = bool(item[0])
        elif ty == "address":
            fields[name] = "0x" + item.hex()
        else:
            fields[name] = int.from_bytes(item, "little")
    if raw or not fields:
        raise ValueError("invalid value length")
    return fields if layout["record"] else fields[""]


def query_at(rpc, abi, sid, block, name, keys):
    """The caller supplies a single finalized header for all reads."""
    state = abi["queries"][name]
    fmt = abi["format"]
    if fmt not in ("jamscript-native-map-v1", "jamscript-native-scalar-v1", "jamscript-native-scalar-v2"):
        raise ValueError("unknown native ABI")
    if abi["encoding"] != ("u64-le" if fmt == "jamscript-native-scalar-v1" else "packed-le"):
        raise ValueError("unexpected encoding")
    layout = "u64" if fmt == "jamscript-native-scalar-v1" else abi["storageTypes"][state]
    schema = abi["storage"][state].encode()
    if isinstance(layout, dict):
        prefix = b"\x01" + pack("<H", len(schema)) + schema
        if (fmt != "jamscript-native-map-v1" or not keys or layout["key"] != "address"
                or bytes(layout["prefix"]) != prefix):
            raise ValueError("inconsistent address map key or missing address")
        storage_keys = [prefix + address(key) for key in keys]
    else:
        if keys or layout not in ("u64", "bool"):
            raise ValueError("scalar query expects no address")
        storage_keys = [schema]
    _check_code(rpc, abi, sid, block)
    result = []
    for key in storage_keys:
        encoded = base64.b64encode(key).decode()
        raw = rpc("serviceValue", block, sid, encoded)
        if raw is None:
            result.append(None)
            continue
        data = base64.b64decode(raw, validate=True)
        if isinstance(layout, dict):
            result.append(decode_value(layout, data))
        else:
            word = int.from_bytes(data, "little")
            if len(data) != 8 or (layout == "bool" and word > 1):
                raise ValueError("invalid stored scalar")
            result.append(bool(word) if layout == "bool" else word)
    return result


def _check_code(rpc, abi, sid, block):
    account = rpc("serviceData", block, sid)
    expected = bytes.fromhex(abi["codeHash"].removeprefix("0x"))
    if (len(expected) != 32 or not account
            or base64.b64decode(account, validate=True)[:33] != bytes(1) + expected):
        raise ValueError("service code mismatch")


def nonce_at(rpc, abi, sid, block, owner):
    """Return the next nonce at a caller-selected finalized header."""
    if not abi["actions"] or any(a["auth"] not in ("ed25519-v1", "dual-v1") for a in abi["actions"]):
        raise ValueError("expected signed actions")
    _check_code(rpc, abi, sid, block)
    key = base64.b64encode(b"\0nonce/v1" + address(owner)).decode()
    raw = rpc("serviceValue", block, sid, key)
    value = bytes(8) if raw is None else base64.b64decode(raw, validate=True)
    if len(value) != 8:
        raise ValueError("invalid nonce")
    return int.from_bytes(value, "little")


def dual_address(tag, public):
    if not isinstance(public, bytes) or (tag, len(public)) not in ((0, 32), (3, 20), (4, 32), (5, 1952)):
        raise ValueError("invalid dual wallet key")
    prefix = bytes([tag])
    digest = hashlib.blake2b(b"JAMSCRIPT_NATIVE_ADDRESS_V1" + prefix + public, digest_size=32).digest()
    return prefix + digest[1:]


def sign_dual(abi, sid, tag, public, sign, nonce, name, **args):
    """The ML-DSA-65 callback must use the JamScript ownership context."""
    if tag not in (0, 5):
        raise ValueError("external wallets require a browser signer")
    if args.get("from") != dual_address(tag, public):
        raise ValueError("signer mismatch")
    body = encode_field("u64", nonce) + _encode(abi, name, "dual-v1", args)
    header = bytes([tag])
    message = b"JAMSCRIPT_NATIVE_DUAL_V1" + header + address(bytes(abi["domain"])) + pack("<I", sid) + body
    sig = sign(message)
    if not isinstance(sig, bytes) or len(sig) != (64 if tag == 0 else 3309):
        raise ValueError("invalid signature length")
    return header + public + sig + body


def inspect_packet(abi, packet, auth, name, values):
    if auth == "dual-v1":
        tag = packet[0] if packet else None
        layouts = {0: (32, 64), 5: (1952, 3309)}
        if abi.get("browserWallets") == "native-v1":
            layouts[3] = (20, 65)
            if tag == 4 and len(packet) > 33 and packet[33] in (0, 1, 2):
                layouts[4] = (32, 66 if packet[33] == 2 else 65)
        if tag not in layouts:
            raise ValueError("unsupported wallet")
        public_len, signature_len = layouts[tag]
        address = dual_address(tag, packet[1:1 + public_len])
        body = packet[1 + public_len + signature_len:]
    elif auth == "ed25519-v1":
        body = packet[64:]
        start = 8 + (8 if len(abi["actions"]) > 1 else 0)
        address = body[start:start + 32]
    else:
        raise ValueError("expected a signed profile")
    if "from" in values or len(body) < 8 or body[8:] != _encode(abi, name, auth, {"from": address, **values}):
        raise ValueError("packet does not match requested action")
    return address, int.from_bytes(body[:8], "little")
