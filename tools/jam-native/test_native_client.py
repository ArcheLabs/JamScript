import base64
import unittest
from struct import pack

from native_client import decode_value, encode_action, query_at


class MapAbiTest(unittest.TestCase):
    def setUp(self):
        self.a = bytes([1]) * 32
        self.b = bytes([2]) * 32
        self.code = bytes(range(32))
        self.layout = {"key": "address", "prefix": [1, 1, 0, 97], "record": True,
                       "fields": [{"name": "total", "type": "u64"},
                                  {"name": "live", "type": "bool"},
                                  {"name": "owner", "type": "address"}]}
        self.abi = {
            "codeHash": "0x" + self.code.hex(), "format": "jamscript-native-map-v1",
            "encoding": "packed-le", "queries": {"get": "accounts"},
            "storage": {"accounts": "a"}, "storageTypes": {"accounts": self.layout},
            "actions": [{"name": "issue", "auth": "public", "selector": "0x8ec5f406cd3af7fa",
                         "fields": ["owner", "amount"], "types": ["address", "u64"]},
                        {"name": "transfer"}],
        }

    def test_action_encoding(self):
        expected = bytes.fromhex("8ec5f406cd3af7fa") + self.a + pack("<Q", 258)
        self.assertEqual(encode_action(self.abi, "issue", amount=258, owner=self.a), expected)
        for bad in (self.a[:-1], self.a + b"x", self.a.hex()):
            with self.assertRaises(ValueError):
                encode_action(self.abi, "issue", owner=bad, amount=1)
        self.abi["actions"][0]["selector"] = None
        with self.assertRaises(ValueError):
            encode_action(self.abi, "issue", owner=self.a, amount=1)

    def test_query_pins_header_and_distinguishes_missing(self):
        def rpc(method, block, sid, *args):
            self.assertEqual((block, sid), ("final", 7))
            if method == "serviceData":
                return base64.b64encode(bytes(1) + self.code)
            self.assertEqual(method, "serviceValue")
            key = base64.b64decode(args[0])
            self.assertEqual(key[:4], b"\1\1\0a")
            if key[4:] == self.b:
                return None
            self.assertEqual(key[4:], self.a)
            return base64.b64encode(bytes(9) + self.a)

        result = query_at(rpc, self.abi, 7, "final", "get", [self.a, self.b])
        self.assertEqual(result, [{"total": 0, "live": False, "owner": "0x" + self.a.hex()}, None])
        self.abi["codeHash"] = "0x" + self.b.hex()
        with self.assertRaisesRegex(ValueError, "code mismatch"):
            query_at(rpc, self.abi, 7, "final", "get", [self.a])

    def test_noncanonical_data(self):
        for raw in (bytes(40), bytes(42), bytes(8) + b"\x02" + self.a):
            with self.assertRaises(ValueError):
                decode_value(self.layout, raw)
        self.layout["prefix"][0] = 2
        with self.assertRaises(ValueError):
            query_at(None, self.abi, 7, "final", "get", [self.a])


class WalletTest(unittest.TestCase):
    def setUp(self):
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        self.key = Ed25519PrivateKey.generate()
        self.owner = self.key.public_key().public_bytes_raw()
        self.abi = {"domain": list(range(32)), "codeHash": "01"*32, "actions": [
            dict(auth="ed25519-v1", fields=["from"], types=["address"], name="claim", selector=None)
        ]}

    def test_wallet_encoding(self):
        from native_client import sign_action
        packet = sign_action(self.abi, 8, self.key, 9, "claim", **{"from": self.owner})
        body = pack("<Q", 9) + self.owner
        self.assertEqual(packet[64:], body)
        self.key.public_key().verify(packet[:64], b"JAMSCRIPT_NATIVE_ED25519_V1" +
                                     bytes(range(32)) + pack("<I", 8) + body)
        with self.assertRaises(ValueError):
            sign_action(self.abi, 8, self.key, 9, "claim", **{"from": bytes(32)})
        with self.assertRaises(ValueError):
            encode_action(self.abi, "claim", **{"from": self.owner})

    def test_nonce(self):
        from native_client import nonce_at
        def read(method, block, sid, *args):
            self.assertEqual((block, sid), ("final", 8))
            if method == "serviceData":
                return base64.b64encode(bytes(1) + bytes([1])*32)
            self.assertEqual(base64.b64decode(args[0]), b"\0nonce/v1"+self.owner)
            return raw
        for raw, expected in [(None, 0), (base64.b64encode(pack("<Q", 11)), 11)]:
            self.assertEqual(nonce_at(read, self.abi, 8, "final", self.owner), expected)
        raw = "AA=="
        with self.assertRaises(ValueError):
            nonce_at(read, self.abi, 8, "final", self.owner)


class DualWalletTest(unittest.TestCase):
    def test_separate_keys_and_packets(self):
        from native_client import dual_address, sign_dual
        abi = {"domain": list(range(32)), "actions": [
            dict(auth="dual-v1", fields=["from"], types=["address"], name="claim", selector=None)
        ]}
        for tag, size, sig_size in [(0, 32, 64), (5, 1952, 3309)]:
            public = bytes(size)
            owner = dual_address(tag, public)
            self.assertEqual(owner[0], tag)
            messages = []
            def sign(message):
                messages.append(message)
                return bytes(sig_size)
            packet = sign_dual(abi, 4, tag, public, sign, 2, "claim", **{"from": owner})
            body = pack("<Q", 2) + owner
            self.assertEqual(packet, bytes([tag]) + public + bytes(sig_size) + body)
            self.assertEqual(messages, [b"JAMSCRIPT_NATIVE_DUAL_V1" + bytes([tag]) +
                                        bytes(range(32)) + pack("<I", 4) + body])
            with self.assertRaises(ValueError):
                sign_dual(abi, 4, tag, public, sign, 2, "claim", **{"from": bytes(32)})
            with self.assertRaises(ValueError):
                sign_dual(abi, 4, tag, public, lambda _: b"", 2, "claim", **{"from": owner})

    def test_invalid_keys(self):
        from native_client import dual_address
        for tag, size in [(0, 1952), (5, 32), (1, 32), (5, 1951)]:
            with self.assertRaises(ValueError):
                dual_address(tag, bytes(size))
