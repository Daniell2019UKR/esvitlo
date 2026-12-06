"""Prepare Rust Telegram state after stopping the old sender."""

import argparse
import hashlib
import json
import os
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("token_file", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("legacy", type=Path, nargs="?")
    args = parser.parse_args()
    token = args.token_file.read_text(encoding="utf-8").strip()
    if not token:
        parser.error("empty token file")
    state = {"offset": 0, "subscriptions": {}, "queue": []}
    if args.legacy:
        state = json.loads(args.legacy.read_text(encoding="utf-8"))
        old_fingerprint = hashlib.sha256(json.dumps(token).encode()).hexdigest()
        if state.get("tokenFingerprint") != old_fingerprint:
            parser.error("token does not match legacy Telegram state")
        if state.get("queue") != []:
            parser.error("legacy Telegram queue still contains deliveries")
        if not isinstance(state.get("subscriptions"), dict) or type(state.get("offset")) is not int:
            parser.error("invalid legacy Telegram state")
        del state["tokenFingerprint"]
        for sub in state["subscriptions"].values():
            if sub.get("view") == "intervals":
                sub["view"] = "text"
            if sub.get("lastGroupRequestAt", 0) > 10_000_000_000:
                sub["lastGroupRequestAt"] //= 1000
    state["fingerprint"] = hashlib.sha256(token.encode()).hexdigest()
    fd = os.open(args.destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as output:
        json.dump(state, output, ensure_ascii=False)
    print(f"Prepared state with {len(state['subscriptions'])} subscriptions")


if __name__ == "__main__":
    main()
