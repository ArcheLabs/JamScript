import sqlite3
import unittest
from unittest.mock import patch

from dev import Node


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
