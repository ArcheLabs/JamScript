import json
import threading
import unittest
from unittest.mock import Mock, patch

from aiohttp.test_utils import TestClient, TestServer

from gateway import Gateway, application
from native_client import dual_address, sign_dual


class GatewayTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.abi = dict(domain=list(range(32)), codeHash="0x"+"00"*32, queries={"get": "accounts"},
                        actions=[dict(auth="dual-v1", fields=["from", "amount"],
                                      types=["address", "u64"], name="issue", selector=None)])
        self.gateway = Gateway(8, self.abi, b"test")
        self.origin = "http://127.0.0.1:5173"
        self.client = TestClient(TestServer(application(self.gateway, 8787, self.origin)),
                                 headers={"Host": "127.0.0.1:8787", "Origin": self.origin})
        await self.client.start_server()
        self.addAsyncCleanup(self.client.close)
        public = bytes(1952)
        self.owner = dual_address(5, public)
        self.body = dict(action="issue", args={"amount": "17"}, packet=sign_dual(
            self.abi, 8, 5, public, lambda _: bytes(3309), 0, "issue",
            **{"from": self.owner, "amount": 17}).hex())

    async def test_browser_boundary(self):
        resp = await self.client.options("/v1/transactions")
        self.assertEqual(resp.headers["Access-Control-Allow-Origin"], self.origin)
        for headers in [{"Host": "elsewhere"}, {"Origin": "null"}, {"Origin": self.origin+".evil"}]:
            resp = await self.client.get("/v1/service", headers=headers)
            self.assertEqual(resp.status, 403)
        self.assertEqual((await self.client.post("/rpc", json={})).status, 404)
        self.assertEqual((await self.client.post("/v1/transactions", data="{}")).status, 415)
        self.assertEqual((await self.client.post("/v1/transactions", json={"key":"x"})).status, 400)
        self.assertEqual((await self.client.post("/v1/transactions", json={"packet":"x"*70000})).status, 413)

    async def test_query_pinned_and_lossless(self):
        self.gateway.head = lambda: dict(header_hash="final", slot=12)
        with patch("gateway.query_at", return_value=[dict(balance=2**64-1)]) as query, \
                patch("gateway.nonce_at", return_value=2**63) as nonce:
            resp = await self.client.post("/v1/query", json={"query":"get","addresses":["0x"+self.owner.hex()]})
            row = (await resp.json())["rows"][0]
            self.assertEqual(row["value"]["balance"], str(2**64-1))
            self.assertEqual(row["nonce"], str(2**63))
            self.assertEqual(query.call_args.args[3], "final")
            self.assertEqual(nonce.call_args.args[3], "final")

    async def test_sse_idempotency_and_timeout(self):
        gate = threading.Event()
        def relay(call, publish):
            publish(dict(state="submitted", workPackage="wp"))
            gate.wait(3)
            raise TimeoutError()
        self.gateway.relay = Mock(side_effect=relay)
        async def post(body):
            return await self.client.post("/v1/transactions", json=body)
        first = await (await post(self.body)).json()
        second = await (await post(self.body)).json()
        self.assertEqual(first["id"], second["id"])
        changed = self.body["packet"]
        self.assertEqual((await post(dict(self.body, packet=changed[:4000]+"ff"+changed[4002:]))).status, 409)
        gate.set()
        route = "/v1/transactions/" + first["id"]
        resp = await self.client.get(route + "/events")
        history = [json.loads(line[6:]) for line in (await resp.text()).splitlines() if line.startswith("data: ")]
        self.assertEqual([e["state"] for e in history], ["queued","submitted","unknown"])
        self.assertEqual((await (await self.client.get(route)).json())["workPackage"], "wp")
        self.gateway.relay.assert_called_once()

    async def test_stale_nonce_is_not_submitted(self):
        self.gateway.head = lambda: dict(header_hash="final")
        with patch("gateway.last_accumulation", return_value=3), patch("gateway.nonce_at", return_value=1), \
                patch("gateway.submit_call") as submit:
            resp = await self.client.post("/v1/transactions", json=self.body)
            key = (await resp.json())["id"]
            await self.gateway.active
            status = await self.client.get("/v1/transactions/" + key)
            self.assertEqual((await status.json())["state"], "rejected")
            submit.assert_not_called()

    async def test_gateway_recovers_noop_receipt(self):
        import base64
        self.abi["receiptFormat"] = "packet-v1"
        self.gateway.head = lambda: dict(header_hash="final")
        raw = self.owner + (3).to_bytes(8, "little") + (42).to_bytes(4, "little") + bytes(1)
        key = "ab"*32
        def read(method, header, service, *args):
            self.assertEqual((header,service), ("final",8))
            if method == "serviceData":
                return base64.b64encode(bytes(33))
            self.assertEqual(base64.b64decode(args[0]), b"\0receipt/v1"+bytes.fromhex(key))
            return base64.b64encode(raw)
        with patch("protocol.rpc", side_effect=read):
            resp = await self.client.get("/v1/transactions/" + key)
            data = await resp.json()
            self.assertEqual(data["id"], key)
            self.assertEqual(data["accumulatedSlot"],42)
            self.assertEqual(data["nonce"],"3")
            self.assertFalse(data["wroteState"])
            raw = raw[:-1] + bytes([2])
            self.assertEqual((await self.client.get("/v1/transactions/" + key)).status, 400)

    async def test_persistent_receipt_and_submission_have_one_state(self):
        self.gateway.head = lambda: dict(header_hash="final")
        receipt = dict(id="ab"*32, state="finalized", wroteState=True)
        with patch("gateway.last_accumulation", return_value=3), patch("gateway.nonce_at", return_value=0), \
                patch("gateway.submit_call", return_value=receipt) as submit:
            result = self.gateway.relay(("issue", b"packet", self.owner, 0), lambda _: None)
            self.assertEqual(result, receipt)
            submit.assert_called_once()
        with patch("gateway.receipt_at", return_value=receipt), patch("gateway.submit_call") as submit:
            self.assertEqual(self.gateway.relay(("issue", b"packet", self.owner, 0), lambda _: None), receipt)
            submit.assert_not_called()

class ForkStatusTest(unittest.TestCase):
    def test_anchor_can_reappear_after_both_heads_omit_it(self):
        import protocol
        def advance(check):
            self.assertIsNone(check("temporary-fork"))
            return check("canonical")
        def query(method, header, *args):
            if method == "bestBlock":
                return {"header_hash": "temporary-fork"}
            if method != "workPackageStatus":
                raise AssertionError(method)
            if header == "temporary-fork":
                return {"Failed":"anchor is not in recent history"}
            return {"Ready":{"ready_in":{"slot":12}}}
        with patch("protocol.wait",advance), patch("protocol.rpc",query), \
             patch("protocol.submit",return_value=(bytes(32),"anchor")) as submit, \
             patch("protocol._check_code"), patch("protocol.last_accumulation",return_value=12):
            result=protocol.submit_call(9,{"codeHash":"abc"},b"code","transfer",b"packet",10,None,None,None)
            self.assertEqual(result["finalizedHeader"],"canonical")
            submit.assert_called_once()

    def test_finalized_receipt_survives_missing_package_index(self):
        import protocol
        receipt = dict(id="abc", signer="sender", nonce="7", state="finalized", wroteState=True)
        with patch("protocol.wait", lambda check: check("final")), \
             patch("protocol.submit", return_value=(bytes(32), "anchor")), \
             patch("protocol.receipt_at", return_value=receipt), patch("protocol.rpc") as rpc:
            result = protocol.submit_call(9, {"receiptFormat":"packet-v1"}, b"code",
                                          "transfer", b"packet", 10, "sender", bytes(32), 7)
            self.assertEqual(result["state"], "finalized")
            rpc.assert_not_called()
            with self.assertRaisesRegex(ValueError, "unexpected finalized"):
                protocol.submit_call(9, {"receiptFormat":"packet-v1"}, b"code",
                                     "transfer", b"packet", 10, "sender", bytes(32), 8)
