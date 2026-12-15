"""Disposable test keys only. Never fund these addresses."""
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from pathlib import Path
import subprocess

from native_client import dual_address, sign_dual, nonce_at, query_at, sign_action


def wallet_steps(rpc, abi, sid):
    alice, bob = [Ed25519PrivateKey.from_private_bytes(bytes([i])*32) for i in (1, 2)]
    a, b = [key.public_key().public_bytes_raw() for key in (alice, bob)]

    dual = abi["actions"][0]["auth"] == "dual-v1"
    if dual:
        fixture = Path(__file__).parent / "target/debug/examples/pqc_fixture"
        def pqc(message):
            return subprocess.check_output([fixture], input=message)
        public = pqc(b"")
        a = dual_address(5, public)
        ed_public = b
        b = dual_address(0, ed_public)

    def snapshot(block):
        records = query_at(rpc, abi, sid, block, "getAccount", [a, b])
        nonces = [nonce_at(rpc, abi, sid, block, owner) for owner in (a, b)]
        return records, nonces

    if dual:
        def sign(nonce, name, **args):
            return sign_dual(abi, sid, 5, public, lambda msg: pqc(msg)[1952:], nonce, name, **args)
        issue = sign(0, "issue", **{"from": a, "amount": 100})
        sent = sign(1, "transfer", **{"from": a, "to": b, "amount": 30})
        forged = sent[:1] + bytes([sent[1] ^ 1]) + sent[2:]
        returned = sign_dual(abi, sid, 0, ed_public, bob.sign, 0, "transfer", **{"from": b, "to": a, "amount": 5})
    else:
        issue = sign_action(abi, sid, alice, 0, "issue", **{"from": a, "amount": 100})
        args = {"from": a, "to": b, "amount": 30}
        sent = sign_action(abi, sid, alice, 1, "transfer", **args)
        message = b"JAMSCRIPT_NATIVE_ED25519_V1" + bytes(abi["domain"]) + sid.to_bytes(4, "little") + sent[64:]
        forged = bob.sign(message) + sent[64:]
        returned = sign_action(abi, sid, bob, 0, "transfer", **{"from": b, "to": a, "amount": 5})
    initial = ([dict(balance=100, changes=1), None], [1, 0])
    after = ([dict(balance=70, changes=2), dict(balance=30, changes=1)], [2, 0])
    final = ([dict(balance=75, changes=3), dict(balance=25, changes=2)], [2, 1])
    return snapshot, [
        ("issue", dict(packet=issue), initial),
        ("wrong signer", dict(packet=forged), initial),
        ("tampered amount", dict(packet=sent[:-8] + (31).to_bytes(8, "little")), initial),
        ("transfer", dict(packet=sent), after),
        ("replay", dict(packet=sent), after),
        ("return", dict(packet=returned), final),
    ]
