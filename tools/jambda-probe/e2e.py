"""Exercise the real jams dev executable with temporary databases and test wallets."""
import json
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "jam-native"))
from native_client import dual_address
from wallet_smoke import wallet_steps

jams, engine, counter, wallet = map(Path, sys.argv[1:])
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]


def rpc(path, data=None, expected=200):
    req = Request(f"http://127.0.0.1:{port}/v1/" + path,
                  None if data is None else json.dumps(data).encode(),
                  {"Content-Type": "application/json"})
    try:
        with urlopen(req, timeout=4) as response:
            assert response.status == expected
            return json.load(response)
    except HTTPError as exc:
        if exc.code != expected:
            raise


def wait(tx, state):
    for _ in range(1200):
        result = rpc("transactions/" + tx)
        if result["state"] != "queued":
            assert result["state"] == state and result["finalized"] is False, result
            return result
        time.sleep(0.1)
    raise TimeoutError(tx)


@contextmanager
def node(db, *args):
    proc = subprocess.Popen([jams, "dev", "--data", db, "--port", str(port), "--engine", engine, *args])
    try:
        for _ in range(300):
            assert proc.poll() is None
            try:
                if rpc("health")["writable"]:
                    break
            except OSError:
                time.sleep(0.1)
        else:
            raise TimeoutError("startup")
        yield proc
    finally:
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=15)


with tempfile.TemporaryDirectory() as tmp:
    db = Path(tmp) / "counter"
    call = dict(requestId="first", action="increment", args=dict(delta=3))
    with node(db, "--artifact", counter) as proc:
        tx = rpc("transactions", call, 202)["id"]
        first = wait(tx, "committed")
        assert first == rpc("transactions", call)
        rpc("transactions", dict(call, args=dict(delta=4)), 409)
        second = rpc("transactions", dict(call, requestId="second", args=dict(delta=5)), 202)
        proc.kill()
    with node(db):
        assert wait(second["id"], "committed")["height"] == 2
        assert rpc("query", dict(query="count"))["value"] == "8"
        assert wait(tx, "committed") == first
        overflow = rpc("transactions", dict(call, requestId="overflow", args=dict(delta=2**64-1)), 202)
        wait(overflow["id"], "rejected")
        assert rpc("query", dict(query="count"))["value"] == "8"
        assert rpc("health")["height"] == 2
        # Move beyond TinySpec's 24-slot lookup window with queued writes.
        jobs = [rpc("transactions", dict(call, requestId=f"batch{i}"), 202) for i in range(24)]
        assert wait(jobs[-1]["id"], "committed")["height"] == 26
        assert rpc("query", dict(query="count"))["value"] == "80"
        print("Counter OK after SIGKILL and 26 commits", flush=True)
    result = subprocess.run([jams, "dev", "--data", db, "--engine", engine, "--artifact", wallet],
                            capture_output=True, timeout=15)
    assert result.returncode and b"deployment mismatch" in result.stderr
    with node(db):
        assert rpc("health")["height"] == 26

    db = Path(tmp) / "wallet"
    sid = 2267258899
    with node(db, "--artifact", wallet, "--service", str(sid)):
        abi = rpc("service")["abi"]
        _, steps = wallet_steps(None, abi, sid)
        a = dual_address(5, steps[0][1]["packet"][1:1953])
        b = dual_address(0, steps[-1][1]["packet"][1:33])
        owners = ["0x" + k.hex() for k in (a, b)]
        query = dict(query="getAccount", addresses=owners)
        for name, req, (records, nonces) in steps:
            data = dict(action="transfer", packet=req["packet"].hex(), args=dict(to=owners[1], amount="30"))
            if name == "issue":
                data.update(action="issue", args=dict(amount="100"))
            if name == "tampered amount":
                data["args"]["amount"] = "31"
            if name == "return":
                data.update(args=dict(to=owners[0], amount="5"))
            if name == "wrong signer":
                # The gateway detects the changed public key before queueing.
                rpc("transactions", data, 400)
            elif name == "replay":
                assert rpc("transactions", data) == transfer
            else:
                job = rpc("transactions", data, 202)
                state = "rejected" if name == "tampered amount" else "committed"
                receipt = wait(job["id"], state)
                if name == "transfer":
                    transfer = receipt
            rows = rpc("query", query)["rows"]
            assert [int(row["nonce"]) for row in rows] == nonces
            assert [row["value"] for row in rows] == [
                {k: str(v) for k, v in r.items()} if r else None for r in records]
            print(name, nonces, flush=True)
    with node(db):
        assert rpc("query", query)["rows"] == rows
        assert wait(transfer["id"], "committed") == transfer
        assert rpc("health")["height"] == 3
        print("Wallet OK after restart", flush=True)
