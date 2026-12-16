import hashlib
import io
import os
from pathlib import Path
import sqlite3
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from dev import Node, PROBE_PACKAGE, PROBE_TAG, resolve_engine


class CommitTest(unittest.IsolatedAsyncioTestCase):
    async def test_receipt_failure_rolls_back_state_and_height(self):
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.executescript("""
            CREATE TABLE service(height);
            INSERT INTO service VALUES(4);
            CREATE TABLE jobs(id,receipt);
            INSERT INTO jobs VALUES('id',NULL);
            CREATE TABLE kv(key PRIMARY KEY,value);
            INSERT INTO kv VALUES(x'01',x'03');
            CREATE TRIGGER fail BEFORE UPDATE ON jobs BEGIN
                SELECT RAISE(ABORT,'receipt failure');
            END;
        """)
        node = Node(db, None, None, 1000, {"codeHash": "fixture", "actions": [{"auth": "public"}]})
        result = (1, b"call", {b"\x01": b"\x08", b"\x02": b"\x01"})
        with patch("dev.execute", return_value=result):
            with self.assertRaises(sqlite3.IntegrityError):
                await node.apply("id", b"call", None, None)
            self.assertEqual(dict(db.execute("SELECT * FROM kv")), {b"\x01": b"\x03"})
            self.assertEqual(node.height(), 4)
            self.assertEqual(node.receipt("id")["state"], "queued")
            db.execute("DROP TRIGGER fail")
            await node.apply("id", b"call", None, None)
            self.assertEqual(node.receipt("id")["height"], 5)
            self.assertEqual(dict(db.execute("SELECT * FROM kv")), result[2])


class EngineTest(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.target = self.root / "target"
        self.engine = self.root / "cache/jamscript/engines" / PROBE_TAG / "linux-x86_64/probe"
        self.env = patch.dict(os.environ, {"CARGO_TARGET_DIR": str(self.target),
                                           "XDG_CACHE_HOME": str(self.root / "cache")})
        self.addCleanup(self.env.stop)
        self.env.start()
        for name, value in (("system", "Linux"), ("machine", "x86_64"), ("libc_ver", ("glibc", "2.34"))):
            setting = patch(f"dev.platform.{name}", return_value=value)
            setting.start()
            self.addCleanup(setting.stop)

    def test_explicit_engine_precedes_existing_local_engine(self):
        explicit = self.root / "custom"
        explicit.touch(mode=0o700)
        local = self.target / "debug/probe"
        local.parent.mkdir(parents=True)
        local.touch(mode=0o700)
        with patch("dev.urlopen") as download:
            self.assertEqual(resolve_engine(explicit), explicit)
            self.assertEqual(resolve_engine(None), local)
            with self.assertRaisesRegex(ValueError, "--engine is not an executable"):
                resolve_engine(self.root / "missing")
            download.assert_not_called()

    def test_download_and_cache_then_reject_corrupted_download(self):
        binary = b"probe fixture"
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w:gz") as tar:
            entry = tarfile.TarInfo(f"{PROBE_PACKAGE}/probe")
            entry.size = len(binary)
            tar.addfile(entry, io.BytesIO(binary))
        data = archive.getvalue()
        with (patch("dev.PROBE_ARCHIVE_SHA256", hashlib.sha256(data).hexdigest()),
              patch("dev.PROBE_BINARY_SHA256", hashlib.sha256(binary).hexdigest()),
              patch("dev.urlopen", side_effect=[io.BytesIO(data), io.BytesIO(b"corrupted archive")]) as download):
            self.assertEqual(resolve_engine(None), self.engine)
            self.assertEqual(self.engine.read_bytes(), binary)
            self.assertEqual(resolve_engine(None), self.engine)
            self.assertEqual(download.call_count, 1)
            self.engine.write_bytes(b"corrupted cache")
            with self.assertRaisesRegex(ValueError, "archive SHA-256 mismatch"):
                resolve_engine(None)
            self.assertEqual(self.engine.read_bytes(), b"corrupted cache")
            self.assertEqual(download.call_count, 2)
