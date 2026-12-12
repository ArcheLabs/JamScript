"""Developer commands for an isolated Jamixir tiny network."""
import argparse
import json
import os
from pathlib import Path
import secrets
import stat
import subprocess
import sys

from native_client import encode_action, nonce_at, rpc, _check_code, _encode, dual_address
from protocol import deploy, digest, encode, last_accumulation, submit, wait

HERE = Path(__file__).resolve().parent


def artifact(path):
    abi = json.loads((path / "native.abi.json").read_text())
    code = (path / "jam-native-service.jam").read_bytes()
    if not code or abi["codeHash"] != "0x" + digest(code).hex():
        raise ValueError("artifact code hash mismatch")
    return abi, code


def build(args):
    env = dict(os.environ, JAM_NATIVE_OUT=str(args.output.resolve()))
    for key in ("JAM_SIGNING_DOMAIN", "JAM_WALLET_PROFILE"):
        env.pop(key, None)
    if args.profile != "public":
        env["JAM_SIGNING_DOMAIN"] = args.domain or secrets.token_hex(32)
        if args.profile == "dual-v1":
            env["JAM_WALLET_PROFILE"] = args.profile
    elif args.domain is not None:
        raise ValueError("public builds cannot specify a signing domain")
    args.output.mkdir(parents=True, exist_ok=False)
    try:
        subprocess.run([HERE.parents[1] / "scripts/build-jam-native.sh", args.source.resolve()],
                       env=env, check=True, stdout=sys.stderr)
    except Exception:
        if not any(args.output.iterdir()):
            args.output.rmdir()
        raise
    abi, code = artifact(args.output)
    return dict(artifact=str(args.output), codeHash=abi["codeHash"], size=len(code),
                profile=args.profile, domain=bytes(abi.get("domain", [])).hex() or None)


def wallet(seed, kind, profile, **params):
    request = json.dumps(dict(kind=kind, profile=profile, **params)).encode()
    return json.loads(subprocess.check_output(["node", HERE / "signer.mjs"], input=seed + request))


def keygen(args):
    seed = secrets.token_bytes(32)
    info = wallet(seed, args.kind, args.profile)
    fd = os.open(args.key, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(dict(kind=args.kind, profile=args.profile, seed=seed.hex()), f)
    return dict(**info, kind=args.kind, profile=args.profile)


def read_key(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)) as f:
        st = os.fstat(f.fileno())
        if not stat.S_ISREG(st.st_mode) or st.st_mode & 0o077 or st.st_uid != os.geteuid():
            raise ValueError("expected an owner-only regular key file")
        data = json.load(f)
    seed = bytes.fromhex(data["seed"])
    if len(seed) != 32:
        raise ValueError("invalid seed length")
    return seed, data["kind"], data["profile"]


def inspect_packet(abi, packet, auth, name, values):
    if auth == "dual-v1":
        tag = packet[0] if packet else None
        public_len, signature_len = {0: (32, 64), 5: (1952, 3309)}[tag]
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


def call(args, abi, code):
    sid = args.service
    action, = [a for a in abi["actions"] if a["name"] == args.action]
    values = json.loads(args.args)
    if type(values) is not dict:
        raise ValueError("expected a JSON object")
    block = rpc("finalizedBlock")["header_hash"]
    _check_code(rpc, abi, sid, block)
    previous = last_accumulation(sid, block)
    owner = None
    if args.packet or action["auth"] == "public":
        for k, t in zip(action["fields"], action.get("types", ["u64"] * len(action["fields"])), strict=True):
            if t == "address" and k in values:
                values[k] = bytes.fromhex(values[k].removeprefix("0x"))
    if args.packet:
        packet = args.packet.read_bytes()
        address, nonce = inspect_packet(abi, packet, action["auth"], args.action, values)
        owner = "0x" + address.hex()
        if nonce == 2**64 - 1 or nonce_at(rpc, abi, sid, block, address) != nonce:
            raise ValueError("packet nonce mismatch or exhausted")
    elif action["auth"] == "public":
        if args.key:
            raise ValueError("public calls do not use a key")
        packet = encode_action(abi, args.action, **values)
    else:
        if not args.key:
            raise ValueError("signed calls require --key")
        seed, kind, profile = read_key(args.key)
        if profile != action["auth"]:
            raise ValueError("key profile mismatch")
        owner = wallet(seed, kind, profile)["address"]
        address = bytes.fromhex(owner[2:])
        nonce = nonce_at(rpc, abi, sid, block, address)
        if nonce == 2**64 - 1:
            raise ValueError("nonce exhausted")
        params = {k: str(v) if type(v) is int else v for k, v in values.items()}
        signed = wallet(seed, kind, profile, abi=abi, service=sid, nonce=str(nonce),
                        action=args.action, args=params)
        packet = bytes.fromhex(signed["packet"])
    wp, anchor = submit(sid, packet, digest(code), with_anchor=True)

    def outcome(header):
        status = rpc("workPackageStatus", header, encode(wp), anchor)
        if "Ready" not in status:
            if "Failed" in status and rpc("workPackageStatus", rpc("bestBlock")["header_hash"], encode(wp), anchor) == status:
                raise ValueError("package failed or expired, check state before retry")
            return None
        _check_code(rpc, abi, sid, header)
        slot = last_accumulation(sid, header)
        if slot <= previous or slot < status["Ready"]["ready_in"]["slot"]:
            return None
        result = dict(service=sid, action=args.action, codeHash=abi["codeHash"], workPackage=wp.hex(),
                      finalizedHeader=header, accumulatedSlot=slot, payloadBytes=len(packet))
        if owner:
            next_nonce = nonce_at(rpc, abi, sid, header, address)
            if next_nonce != nonce + 1:
                raise ValueError("nonce did not advance exactly once, inspect finalized state")
            result.update(signer=owner, nonce=str(nonce), nextNonce=str(next_nonce))
        return result
    return wait(outcome)


def main():
    parser = argparse.ArgumentParser(prog="jams native", description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build", help="compile into a new artifact directory")
    b.add_argument("source", type=Path)
    b.add_argument("--output", type=Path, required=True)
    b.add_argument("--profile", choices=["public", "ed25519-v1", "dual-v1"], default="public")
    b.add_argument("--domain", help="32-byte signing domain in hex, default random for wallets")
    k = sub.add_parser("keygen", help="create a plaintext development key with mode 0600")
    k.add_argument("key", type=Path)
    k.add_argument("--kind", choices=["ed25519", "ml-dsa-65"], required=True)
    k.add_argument("--profile", choices=["ed25519-v1", "dual-v1"], default="dual-v1")
    d = sub.add_parser("deploy", help="bootstrap a new tiny service")
    c = sub.add_parser("call", help="submit a JSON action and wait for finalized accumulation")
    for cmd in (d, c):
        cmd.add_argument("artifact", type=Path)
    c.add_argument("service", type=int)
    c.add_argument("action")
    c.add_argument("--args", default="{}", help="JSON object omitting the signer field")
    signing = c.add_mutually_exclusive_group()
    signing.add_argument("--key", type=Path)
    signing.add_argument("--packet", type=Path, help="raw signed packet from an external wallet")
    sub.add_parser("query", help="read finalized values and optional nonces")
    if sys.argv[1:2] == ["query"]:
        import query
        return query.main(sys.argv[2:])
    args = parser.parse_args()
    if args.command == "build":
        result = build(args)
    elif args.command == "keygen":
        result = keygen(args)
    else:
        abi, code = artifact(args.artifact)
        if args.command == "deploy":
            sid, wp, header, _ = deploy(code)
            result = dict(service=sid, codeHash=abi["codeHash"], workPackage=wp.hex(), finalizedHeader=header)
        else:
            result = call(args, abi, code)
    print(json.dumps(result))


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"native command failed: {error}")
