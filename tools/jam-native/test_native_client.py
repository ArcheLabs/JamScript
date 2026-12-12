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
