"""Read multiple addresses from one finalized Jamixir block."""
import argparse
import json
from pathlib import Path

from native_client import query_at, rpc


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("service", type=int)
    parser.add_argument("query")
    parser.add_argument("addresses", nargs="*")
    parser.add_argument("--abi", type=Path, default=Path(__file__).parent / "dist/native.abi.json")
    args = parser.parse_args()
    abi = json.loads(args.abi.read_text())
    keys = [bytes.fromhex(value.removeprefix("0x")) for value in args.addresses]
    block = rpc("finalizedBlock")
    values = query_at(rpc, abi, args.service, block["header_hash"], args.query, keys)
    print(json.dumps({"finalized": block, "service": args.service, "query": args.query,
                      "values": dict(zip(args.addresses, values, strict=True)) if keys else values[0]}, indent=2))


if __name__ == "__main__":
    main()
