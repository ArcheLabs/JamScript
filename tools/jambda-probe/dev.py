"""Single-service, local-only JamScript DevNode. Run trusted artifacts only."""
import argparse
import asyncio
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import time

from aiohttp import web

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "jam-native"))
from gateway import address, application, unpack_request, wire
from native_client import decode_value, encode_action


def digest(data):
    return hashlib.blake2b(data, digest_size=32).hexdigest()


def deployment(directory, sid):
    code = (directory / "jam-native-service.jam").read_bytes()
    abi = json.loads((directory / "native.abi.json").read_text())
    if not code or abi["codeHash"] != "0x" + digest(code):
        raise ValueError("service code hash mismatch")
    profiles = {a["auth"] for a in abi["actions"]}
    if profiles == {"public"}:
        if abi["format"] not in ("jamscript-native-scalar-v1", "jamscript-native-scalar-v2"):
            raise ValueError("expected scalar service")
    elif profiles not in ({"dual-v1"}, {"ed25519-v1"}) or not abi.get("domain"):
        raise ValueError("expected signed service with its own domain")
    if not 1 <= sid < 2**32:
        raise ValueError("invalid service ID")
    return sid, json.dumps(abi, sort_keys=True), code


def execute(engine, code, sid, height, packet, storage):
    # An isolated child sees a snapshot only. It cannot commit partial writes.
    lines = [f"{k.hex()} {v.hex()}" for k, v in storage.items()]
    data = "\n".join([*lines, "", packet.hex(), ""])
    result = subprocess.run([engine, code, str(sid), str(height)], input=data, text=True,
                            stdout=subprocess.PIPE, timeout=120, check=True,
                            env={**os.environ, "RAYON_NUM_THREADS": "1"})
    header, *entries, end = result.stdout.splitlines()
    slot, gas, output = header.split(" ")
    if end != "END" or int(slot) != height or not int(gas):
        raise RuntimeError("incomplete VM response")
    snapshot = {}
    for entry in entries:
        key, value = entry.split(" ")
        snapshot[bytes.fromhex(key)] = bytes.fromhex(value)
    return int(gas), bytes.fromhex(output), snapshot


class Node:
    def __init__(self, db, engine, code, sid, abi):
        self.db, self.engine, self.code = db, engine, code
        self.sid, self.abi = sid, abi
        self.public = abi["actions"][0]["auth"] == "public"
        self.wake = asyncio.Event()
        self.wake.set()
        self.writable = True

    def height(self):
        return self.db.execute("SELECT height FROM service").fetchone()[0]

    def info(self):
        return dict(service=self.sid, codeHash=self.abi["codeHash"], height=self.height(),
                    confirmation="local", finalized=False, writable=self.writable)

    async def service(self, request):
        return web.json_response(dict(**self.info(), abi=self.abi))

    async def health(self, request):
        return web.json_response(self.info(), status=200 if self.writable else 503)

    def value(self, key):
        row = self.db.execute("SELECT value FROM kv WHERE key=?", (key,)).fetchone()
        return row[0] if row else None

    async def query(self, request):
        data = await request.json()
        name = data["query"]
        field = self.abi.get("queries", {}).get(name, name if self.public else None)
        schema = self.abi["storage"][field].encode()
        layout = self.abi.get("storageTypes", {}).get(field, "u64")
        if self.public:
            raw = self.value(schema)
            value = int.from_bytes(raw, "little") if raw is not None else None
            if layout == "bool" and value is not None:
                value = bool(value)
            return web.json_response(dict(**self.info(), value=wire(value)))
        owners = data["addresses"]
        if not isinstance(owners, list) or not 1 <= len(owners) <= 16:
            raise ValueError("invalid addresses")
        rows = []
        for owner in owners:
            key = address(owner)
            raw = self.value(bytes(layout["prefix"]) + key)
            nonce = self.value(b"\0nonce/v1" + key) or bytes(8)
            rows.append(dict(address=owner, nonce=str(int.from_bytes(nonce, "little")),
                             value=None if raw is None else wire(decode_value(layout, raw))))
        return web.json_response(dict(**self.info(), rows=rows))

    def receipt(self, tx):
        row = self.db.execute("SELECT receipt FROM jobs WHERE id=?", (tx,)).fetchone()
        if not row:
            raise web.HTTPNotFound()
        return json.loads(row[0]) if row[0] else dict(id=tx, state="queued", finalized=False)

    async def status(self, request):
        tx = request.match_info["id"]
        result = self.receipt(tx)
        if not request.path.endswith("/events"):
            return web.json_response(result)
        stream = web.StreamResponse(headers={"Content-Type": "text/event-stream"})
        await stream.prepare(request)
        while True:
            await stream.write(("data: " + json.dumps(result) + "\n\n").encode())
            if result["state"] != "queued" or not self.writable:
                return stream
            await asyncio.sleep(1)
            result = self.receipt(tx)

    async def submit(self, request):
        data = await request.json()
        if not isinstance(data, dict):
            raise ValueError("invalid transaction")
        if self.public:
            if set(data) != {"action", "args", "requestId"} or not re.fullmatch(
                    r"[a-zA-Z0-9_-]{1,96}", data["requestId"]):
                raise ValueError("requestId required")
            packet = encode_action(self.abi, data["action"], **data["args"])
            tx = digest(data["requestId"].encode())
            owner = nonce = None
        else:
            _, packet, owner, nonce = unpack_request(self.abi, data)
            tx = digest(packet)
            nonce = nonce.to_bytes(8, "little")
        return self.enqueue(tx, packet, owner, nonce)

    def enqueue(self, tx, packet, owner, nonce, *, on_insert=None):
        old = self.db.execute("SELECT packet FROM jobs WHERE id=?", (tx,)).fetchone()
        if old and old[0] != packet:
            raise web.HTTPConflict(text="requestId already used")
        if not old:
            if not self.writable:
                raise web.HTTPServiceUnavailable()
            if self.db.execute("SELECT count(*) FROM jobs WHERE receipt IS NULL").fetchone()[0] >= 32:
                raise web.HTTPTooManyRequests()
            with self.db:
                self.db.execute("INSERT INTO jobs(id,packet,owner,nonce) VALUES(?,?,?,?)",
                                (tx, packet, owner, nonce))
                if on_insert:
                    on_insert(self.db, tx)
            self.wake.set()
        result = self.receipt(tx)
        return web.json_response(result, status=202 if result["state"] == "queued" else 200)

    async def apply(self, tx, packet, owner, nonce):
        before = dict(self.db.execute("SELECT key,value FROM kv"))
        height = self.height() + 1
        receipt = dict(id=tx, service=self.sid, codeHash=self.abi["codeHash"],
                       confirmation="local", finalized=False, state="rejected")
        key = b"\0nonce/v1" + (owner or b"")
        if owner and before.get(key, bytes(8)) != nonce:
            receipt["reason"] = "nonce mismatch"
        else:
            gas, refined, after = await asyncio.to_thread(
                execute, self.engine, self.code, self.sid, height, packet, before)
            receipt["refineGas"] = gas
            if owner and not refined:
                receipt["reason"] = "signature rejected"
            elif owner and int.from_bytes(after.get(key, b""), "little") != int.from_bytes(nonce, "little") + 1:
                receipt["reason"] = "nonce did not advance"
            elif not owner and refined != packet:
                receipt["reason"] = "invalid refine result"
            elif before == after:
                receipt["reason"] = "no state change"
            else:
                if owner:
                    receipt.update(signer="0x" + owner.hex(), nonce=str(int.from_bytes(nonce, "little")),
                                   nextNonce=str(int.from_bytes(after[key], "little")))
                    if self.abi.get("receiptFormat") == "packet-v1":
                        record = after.get(b"\0receipt/v1" + bytes.fromhex(tx), b"")
                        if (len(record) != 45 or record[:44] != owner + nonce + height.to_bytes(4, "little")
                                or record[44] > 1):
                            raise RuntimeError("invalid packet receipt")
                        receipt["wroteState"] = bool(record[44])
                receipt.update(state="committed", height=height, committedAt=int(time.time()))
        with self.db:
            if receipt["state"] == "committed":
                self.db.executemany("DELETE FROM kv WHERE key=?", [(k,) for k in before.keys() - after.keys()])
                self.db.executemany("INSERT OR REPLACE INTO kv VALUES(?,?)",
                                    [(k, v) for k, v in after.items() if before.get(k) != v])
                self.db.execute("UPDATE service SET height=?", (height,))
            self.db.execute("UPDATE jobs SET receipt=? WHERE id=?", (json.dumps(receipt), tx))

    async def worker(self):
        while True:
            await self.wake.wait()
            self.wake.clear()
            while row := self.db.execute(
                    "SELECT id,packet,owner,nonce FROM jobs WHERE receipt IS NULL ORDER BY rowid LIMIT 1").fetchone():
                try:
                    await self.apply(*row)
                except (subprocess.SubprocessError, ValueError, RuntimeError, OSError):
                    with self.db:
                        result = dict(id=row[0], state="failed", finalized=False, reason="VM execution failed")
                        self.db.execute("UPDATE jobs SET receipt=? WHERE id=?", (json.dumps(result), row[0]))

    async def lifespan(self, app):
        task = asyncio.create_task(self.worker())
        def stopped(task):
            self.writable = False
            if not task.cancelled():
                print("Queue stopped:", task.exception(), file=sys.stderr)
        task.add_done_callback(stopped)
        yield
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)


def run(args, configure=None):
    os.umask(0o077)
    args.data.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (args.data / "node.lock").open("a") as lock, tempfile.TemporaryDirectory() as tmp:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        db = sqlite3.connect(args.data / "dev.sqlite")
        db.executescript("""
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS service(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                sid INTEGER NOT NULL, abi TEXT NOT NULL, code BLOB NOT NULL, height INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS kv(key BLOB PRIMARY KEY, value BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY, packet BLOB NOT NULL,
                owner BLOB, nonce BLOB, receipt TEXT);
            CREATE INDEX IF NOT EXISTS pending ON jobs(receipt) WHERE receipt IS NULL;
        """)
        saved = db.execute("SELECT sid,abi,code FROM service").fetchone()
        if args.artifact:
            default_sid = saved[0] if saved else 1000
            proposed = deployment(args.artifact, default_sid if args.service is None else args.service)
            if saved and saved != proposed:
                raise ValueError("deployment mismatch, use a fresh data directory")
            if not saved:
                with db:
                    db.execute("INSERT INTO service VALUES(1,?,?,?,0)", proposed)
                saved = proposed
        if not saved:
            raise ValueError("first start requires --artifact DIR")
        sid, metadata, blob = saved
        abi = json.loads(metadata)
        if args.service not in (None, sid) or abi["codeHash"] != "0x" + digest(blob):
            raise ValueError("stored deployment mismatch")
        code = Path(tmp) / "service.jam"
        code.write_bytes(blob)
        engine = args.engine
        if engine is None:
            subprocess.run([HERE / "run.sh", "--build-only"], check=True)
            engine = Path(os.getenv("CARGO_TARGET_DIR", HERE / "target")) / "debug/probe"
        if not engine.is_file() or not os.access(engine, os.X_OK):
            raise ValueError("missing executable --engine")
        node = Node(db, engine.resolve(), code, sid, abi)
        app = application(node, args.port, origin=getattr(args, "origin", None), service_handler=node.service)
        app.router.add_get("/v1/health", node.health)
        if configure:
            configure(app, node)
        app.cleanup_ctx.append(node.lifespan)
        print(json.dumps(node.info()), flush=True)
        try:
            web.run_app(app, host="127.0.0.1", port=args.port, access_log=None)
        finally:
            db.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(prog="jams dev", description=__doc__)
    parser.add_argument("--data", type=Path, default=Path(".jams/dev"))
    parser.add_argument("--artifact", type=Path, help="native service directory on first start")
    parser.add_argument("--service", type=int, help="service ID (default 1000)")
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--engine", type=Path, help="prebuilt Jambda probe")
    try:
        run(parser.parse_args())
    except (ValueError, OSError, sqlite3.Error, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))
