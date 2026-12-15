import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from cli import artifact, inspect_packet, read_key
from native_client import dual_address, sign_dual
from protocol import digest


class CliTest(unittest.TestCase):
    def test_key_permissions_and_links(self):
        with TemporaryDirectory() as root:
            key = Path(root) / "key"
            key.write_text(json.dumps(dict(seed="00"*32, kind="ed25519", profile="dual-v1")))
            key.chmod(0o644)
            with self.assertRaises(ValueError):
                read_key(key)
            key.chmod(0o600)
            self.assertEqual(read_key(key)[0], bytes(32))
            link = key.with_suffix(".link")
            link.symlink_to(key)
            with self.assertRaises(OSError):
                read_key(link)

    def test_hash_mismatch(self):
        with TemporaryDirectory() as root:
            path = Path(root)
            (path / "native.abi.json").write_text(json.dumps(dict(codeHash="0x"+digest(b"a").hex())))
            (path / "jam-native-service.jam").write_bytes(b"b")
            with self.assertRaises(ValueError):
                artifact(path)

    def test_external_packet_checks_call_and_signer(self):
        abi = dict(domain=list(range(32)), actions=[
            dict(auth="dual-v1", fields=["from","amount"], types=["address","u64"],
                 name="issue", selector=None)])
        public = bytes(1952)
        owner = dual_address(5, public)
        packet = sign_dual(abi, 8, 5, public, lambda _: bytes(3309), 9, "issue",
                           **{"from": owner, "amount": 17})
        def check(packet, **values):
            return inspect_packet(abi, packet, "dual-v1", "issue", values)
        self.assertEqual(check(packet, amount=17), (owner, 9))
        with self.assertRaises(ValueError):
            check(packet, amount=18)
        with self.assertRaises(ValueError):
            check(packet[:-1], amount=17)
        with self.assertRaises(ValueError):
            check(packet[:1]+b"X"+packet[2:], amount=17)
