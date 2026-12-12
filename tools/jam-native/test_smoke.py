"""Offline ABI checks. Run with python3 -m unittest discover tools/jam-native."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import smoke


class MixedPayloadTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        dist = root / "dist"
        dist.mkdir()
        self.abi = dist / "native.abi.json"
        code = b"fixture"
        (dist / "jam-native-service.jam").write_bytes(code)
        self.metadata = {
            "actions": [{"name": "reserve", "fields": ["enabled", "amount"],
                         "types": ["bool", "u64"], "auth": "public", "selector": None}],
            "storage": {"used": "used/v1", "denied": "denied/v1"},
            "storageTypes": {"used": "u64", "denied": "bool"},
            "format": "jamscript-native-scalar-v2",
            "encoding": "packed-le",
            "codeHash": "0x" + smoke.digest(code).hex(),
        }
        location = patch.object(smoke, "__file__", str(root / "smoke.py"))
        location.start()
        self.addCleanup(location.stop)

    def encoder(self):
        self.abi.write_text(json.dumps(self.metadata))
        return smoke.load_example("limit")[1]

    def test_field_order_and_types(self):
        payload = self.encoder()
        self.assertEqual(payload("reserve", amount=258, enabled=True),
                         bytes.fromhex("010201000000000000"))
        with self.assertRaises(TypeError):
            payload("reserve", enabled=1, amount=2)
        with self.assertRaises(TypeError):
            payload("reserve", enabled=True, amount=False)

    def test_reject_wrong_schema_or_code(self):
        for key, wrong in [("format", "jamscript-native-scalar-v1"), ("storageTypes", {}),
                           ("codeHash", "0x00")]:
            with self.subTest(key=key), patch.dict(self.metadata, {key: wrong}):
                with self.assertRaises(ValueError):
                    self.encoder()
        self.metadata["actions"][0]["types"].reverse()
        with self.assertRaises(ValueError):
            self.encoder()
