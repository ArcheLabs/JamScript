"""Loopback-only browser relay for a single signed Jamixir tiny service."""
import asyncio
import json
import re
from urllib.parse import urlsplit

from aiohttp import web

from native_client import _check_code, inspect_packet, nonce_at, query_at, rpc
from protocol import digest, last_accumulation, receipt_at, submit_call

TERMINAL = {"finalized", "unknown", "rejected"}


def wire(value):
    # Keep u64 lossless across the browser JSON boundary.
    if type(value) is int:
        return str(value)
    if isinstance(value, dict):
        return {k: wire(v) for k, v in value.items()}
    return value


def address(value):
    if not isinstance(value, str) or not re.fullmatch(r"0x[0-9a-fA-F]{64}", value):
        raise ValueError("invalid address")
    return bytes.fromhex(value[2:])


def unpack_request(abi, data):
    if set(data) != {"action", "args", "packet"} or not isinstance(data["args"], dict):
        raise ValueError("invalid submission")
    name = data["action"]
    action, = [a for a in abi["actions"] if a["name"] == name]
    values = data["args"].copy()
    for k, ty in zip(action["fields"][1:], action["types"][1:], strict=True):
        v = values[k]
        if ty == "address":
            values[k] = address(v)
        elif ty == "u64" and isinstance(v, str) and re.fullmatch(r"0|[1-9][0-9]{0,19}", v):
            values[k] = int(v)
    if not isinstance(data["packet"], str) or not re.fullmatch(r"[0-9A-Fa-f]{2,32766}", data["packet"]):
        raise ValueError("invalid packet")
    packet = bytes.fromhex(data["packet"])
    owner, nonce = inspect_packet(abi, packet, action["auth"], name, values)
    return name, packet, owner, nonce


class Gateway:
    def __init__(self, sid, abi, code):
        self.sid, self.abi, self.code = sid, abi, code
        if not abi["actions"] or any(a["auth"] not in ("dual-v1", "ed25519-v1") for a in abi["actions"]):
            raise ValueError("gateway requires a signed wallet service")
        self.jobs = {}
        self.active = None

    def head(self):
        block = rpc("finalizedBlock")
        _check_code(rpc, self.abi, self.sid, block["header_hash"])
        return block

    def read(self, name, owners):
        block = self.head()
        h = block["header_hash"]
        values = query_at(rpc, self.abi, self.sid, h, name, owners)
        rows = [dict(address="0x"+key.hex(), value=wire(value),
                     nonce=str(nonce_at(rpc, self.abi, self.sid, h, key)))
                for key, value in zip(owners, values, strict=True)]
        return dict(service=self.sid, codeHash=self.abi["codeHash"], finalized=block, rows=rows)

    async def query(self, request):
        data = await request.json()
        if (not isinstance(data, dict) or set(data) != {"query", "addresses"}
                or not isinstance(data["addresses"], list) or not 1 <= len(data["addresses"]) <= 16):
            raise ValueError("invalid query")
        owners = [address(v) for v in data["addresses"]]
        if data["query"] not in self.abi["queries"]:
            raise ValueError("unknown query")
        return web.json_response(await asyncio.to_thread(self.read, data["query"], owners))

    def relay(self, call, publish):
        name, packet, owner, nonce = call
        h = self.head()["header_hash"]
        cached = receipt_at(self.sid, self.abi, h, digest(packet))
        if cached:
            return cached
        previous = last_accumulation(self.sid, h)
        if nonce == 2**64 - 1 or nonce_at(rpc, self.abi, self.sid, h, owner) != nonce:
            return dict(state="rejected", reason="nonce mismatch or exhausted")
        result = submit_call(self.sid, self.abi, self.code, name, packet, previous,
                             "0x"+owner.hex(), owner, nonce,
                             lambda wp, anchor: publish(dict(state="submitted", workPackage=wp, anchor=anchor)))
        return {**result, "state": "finalized"}

    async def run(self, call, publish):
        loop = asyncio.get_running_loop()
        try:
            result = await asyncio.to_thread(self.relay, call, lambda event: loop.call_soon_threadsafe(publish, event))
        except Exception:
            # A timeout may follow successful submission. Never retry automatically.
            result = dict(state="unknown", reason="check package and finalized account before retry")
        publish(result)

    async def submit(self, request):
        data = await request.json()
        if not isinstance(data, dict):
            raise ValueError("expected object")
        return self.enqueue(unpack_request(self.abi, data))

    def enqueue(self, call):
        key = digest(call[1]).hex()
        if key not in self.jobs:
            if self.active and not self.active.done():
                return web.json_response({"error": "another submission is pending"}, status=409)
            if len(self.jobs) >= 256:
                self.jobs.pop(next(iter(self.jobs)))
            events, changed = [], asyncio.Event()
            self.jobs[key] = events, changed

            def publish(event):
                events.append({**(events[-1] if events else {}), "id": key, **event})
                changed.set()

            publish(dict(state="queued"))
            self.active = asyncio.create_task(self.run(call, publish))
        return web.json_response(self.jobs[key][0][-1], status=202)

    async def status(self, request):
        key = request.match_info["id"]
        job = self.jobs.get(key)
        if (not job or job[0][-1]["state"] == "unknown") and self.abi.get("receiptFormat") == "packet-v1" and re.fullmatch(r"[0-9a-f]{64}", key):
            head = await asyncio.to_thread(self.head)
            found = await asyncio.to_thread(receipt_at, self.sid, self.abi, head["header_hash"], bytes.fromhex(key))
            if found:
                job = [found], asyncio.Event()
        if not job:
            raise web.HTTPNotFound()
        events, changed = job
        if not request.path.endswith("/events"):
            return web.json_response(events[-1])
        response = web.StreamResponse(headers={"Content-Type": "text/event-stream", "Cache-Control": "no-store"})
        await response.prepare(request)
        index = 0
        while True:
            while index < len(events):
                event = events[index]
                index += 1
                await response.write(("data: " + json.dumps(event) + "\n\n").encode())
                if event["state"] in TERMINAL:
                    return response
            changed.clear()
            try:
                await asyncio.wait_for(changed.wait(), timeout=10)
            except asyncio.TimeoutError:
                await response.write(b": waiting\n\n")


def application(gateway, port, origin=None, *, service_handler=None):
    host = f"127.0.0.1:{port}"
    if origin:
        parsed = urlsplit(origin)
        if (parsed.scheme not in ("http", "https") or not parsed.hostname or parsed.username
                or origin != f"{parsed.scheme}://{parsed.netloc}" or "*" in origin):
            raise ValueError("expected one exact HTTP(S) origin")
    origins = {"http://" + host}
    if origin:
        origins.add(origin)

    @web.middleware
    async def guard(request, handler):
        if request.host != host or request.headers.get("Origin") not in origins | {None}:
            raise web.HTTPForbidden()
        if request.method == "OPTIONS":
            return web.Response(status=204, headers={"Access-Control-Allow-Methods": "GET, POST",
                                                     "Access-Control-Allow-Headers": "Content-Type"})
        if request.method == "POST" and request.content_type != "application/json":
            raise web.HTTPUnsupportedMediaType()
        try:
            return await handler(request)
        except (KeyError, ValueError, TypeError, AttributeError, RecursionError):
            return web.json_response({"error": "invalid request or service mismatch"}, status=400)
        except (OSError, RuntimeError):
            return web.json_response({"error": "node unavailable"}, status=503)

    async def headers(request, response):
        response.headers["Cache-Control"] = "no-store"
        response.headers["Vary"] = "Origin"
        if request.headers.get("Origin") in origins:
            response.headers["Access-Control-Allow-Origin"] = request.headers["Origin"]

    async def service(request):
        return web.json_response(dict(service=gateway.sid, abi=gateway.abi,
                                      finalized=await asyncio.to_thread(gateway.head)))

    app = web.Application(middlewares=[guard], client_max_size=65536)
    app.on_response_prepare.append(headers)
    app.router.add_get("/v1/service", service_handler or service)
    app.router.add_post("/v1/query", gateway.query)
    app.router.add_post("/v1/transactions", gateway.submit)
    app.router.add_get("/v1/transactions/{id}", gateway.status)
    app.router.add_get("/v1/transactions/{id}/events", gateway.status)
    return app


def serve(args, abi, code):
    gateway = Gateway(args.service, abi, code)
    gateway.head()
    web.run_app(application(gateway, args.port, args.origin), host="127.0.0.1", port=args.port,
                access_log=None)
