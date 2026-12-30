#!/usr/bin/env python3
"""Check or record the sha256 of the router wasm.

public/mainnet.contracts.json names the wasm these sources must build to:

  contracts.executor.wasmSha256           the deployed contract
  contracts.executorCandidate.wasmSha256  the next one, when the sources have
                                          moved on from the deployed contract

While a candidate is present the sources must match it; otherwise they must
match the deployed contract. Either way a mismatch is an error.

  wasm_hash.py check   compare target/.../wowmax_stellar_router.wasm
  wasm_hash.py record  write its hash into contracts.executorCandidate
"""

import hashlib
import json
import pathlib
import sys

CONTRACTS = pathlib.Path(__file__).resolve().parent.parent
WASM = CONTRACTS / "target/wasm32v1-none/release/wowmax_stellar_router.wasm"
MANIFEST = CONTRACTS.parent / "public/mainnet.contracts.json"


def main() -> int:
    if len(sys.argv) != 2 or sys.argv[1] not in ("check", "record"):
        print(__doc__, file=sys.stderr)
        return 2
    actual = hashlib.sha256(WASM.read_bytes()).hexdigest()
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    contracts = manifest["contracts"]
    candidate = contracts.get("executorCandidate")

    if sys.argv[1] == "record":
        if candidate is None:
            print("no contracts.executorCandidate entry to record into", file=sys.stderr)
            return 1
        candidate["wasmSha256"] = actual
        MANIFEST.write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
        )
        print(f"recorded candidate: {actual}")
        return 0

    role = "deployed contract" if candidate is None else "candidate"
    expected = (candidate or contracts["executor"])["wasmSha256"]
    print(f"expected ({role}): {expected}")
    print(f"built:  {actual}")
    if expected != actual:
        print("error: the router wasm does not match the recorded hash", file=sys.stderr)
        return 1
    print("match")
    return 0


if __name__ == "__main__":
    sys.exit(main())
