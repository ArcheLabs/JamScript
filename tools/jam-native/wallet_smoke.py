"""Disposable test keys only. Never fund these addresses."""
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from native_client import nonce_at, query_at, sign_action


def wallet_steps(rpc, abi, sid):
    alice, bob = [Ed25519PrivateKey.from_private_bytes(bytes([i])*32) for i in (1, 2)]
    a, b = [key.public_key().public_bytes_raw() for key in (alice, bob)]

    def snapshot(block):
        records = query_at(rpc, abi, sid, block, "getAccount", [a, b])
        nonces = [nonce_at(rpc, abi, sid, block, owner) for owner in (a, b)]
        return records, nonces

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
