"""Read multiple addresses from one finalized Jamixir block."""
import argparse
import json
from pathlib import Path

from native_client import nonce_at, query_at, rpc


def main(argv=None):
    parser = argparse.ArgumentParser(prog="jams native query" if argv is not None else None)
    parser.add_argument("service", type=int)
    parser.add_argument("query")
    parser.add_argument("addresses", nargs="*")
    parser.add_argument("--abi", type=Path, default=Path(__file__).parent / "dist/native.abi.json")
    parser.add_argument("--nonces", action="store_true", help="include each signer's next nonce")
    args = parser.parse_args(argv)
    if args.nonces and not args.addresses:
        parser.error("--nonces requires at least one address")
    abi = json.loads(args.abi.read_text())
    keys = [bytes.fromhex(value.removeprefix("0x")) for value in args.addresses]
    block = rpc("finalizedBlock")
    values = query_at(rpc, abi, args.service, block["header_hash"], args.query, keys)
    result = {"finalized": block, "service": args.service, "query": args.query,
              "values": dict(zip(args.addresses, values, strict=True)) if keys else values[0]}
    if args.nonces:
        result["nonces"] = {
            name: nonce_at(rpc, abi, args.service, block["header_hash"], key)
            for name, key in zip(args.addresses, keys, strict=True)
        }
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
