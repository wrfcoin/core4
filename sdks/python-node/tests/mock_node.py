"""A node that answers with what the real handlers answered.

The answers are `contract-fixtures/launch-api-responses.json`. Transfers are checked against
bytes built here from the spec, not with the kit's own code.
"""

from __future__ import annotations

import copy
import json
import struct
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

ROOT = Path(__file__).resolve().parents[3]
TOKENS = {"reader": "mock-reader", "contributor": "mock-contributor"}
RANK = {None: 0, "public": 0, TOKENS["reader"]: 1, "reader": 1, TOKENS["contributor"]: 2, "contributor": 2}


def fixture(name):
    return json.loads((ROOT / "contract-fixtures" / name).read_text(encoding="utf-8"))


RESPONSES = fixture("launch-api-responses.json")["responses"]


def captured(name):
    return copy.deepcopy(next(r for r in RESPONSES if r["name"] == name))


def verifies(body):
    message = b"wrfcoin_transparent_transfer_auth_v2"
    for text in ("777", "testnet", body["from"], body["to"]):
        message += struct.pack("<I", len(text)) + text.encode("ascii")
    message += struct.pack("<QQ", body["amount"], int(body["nonce"]))
    try:
        key = Ed25519PublicKey.from_public_bytes(bytes.fromhex(body["auth_pubkey"]))
        key.verify(bytes.fromhex(body["auth_signature"]), message)
    except InvalidSignature:
        return False
    return body["transparent_opt_out"] is True


class MockNode:
    """`override(method, path, body)` may return `(status, body)` or `"drop"` to replace an answer."""

    def __init__(self, override=lambda method, path, body: None):
        self.requests = []
        node = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def answer(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                body = json.loads(raw) if raw else None
                token = (self.headers.get("Authorization") or "").removeprefix("Bearer ") or None
                node.requests.append({"method": self.command, "path": self.path, "token": token, "body": body})
                reply = override(self.command, self.path, body) or node.reply(self.command, self.path, token, body)
                if reply == "drop":
                    self.close_connection = True
                    return
                status, content = reply
                data = content.encode() if isinstance(content, str) else json.dumps(content).encode()
                self.send_response(status)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            do_GET = do_POST = answer

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base_url = f"http://127.0.0.1:{self.server.server_address[1]}"

    @staticmethod
    def reply(method, path, token, body):
        bare = path.partition("?")[0]
        # Answers captured with another role (an operator sees more) are not what a kit user gets.
        usable = (r for r in RESPONSES if r["role"] in RANK)
        match = next((r for r in usable if (r["method"], r["uri"].partition("?")[0]) == (method, bare)), None)
        if match is None:
            return 404, captured("block not found")["body"]
        if RANK.get(token, 0) < RANK[match["role"]]:
            status, code = (403, "FORBIDDEN") if token else (401, "UNAUTHORIZED")
            return status, {"ok": False, "data": None, "error": {"code": code, "message": code}}
        if method == "POST":
            match = captured("transfer" if verifies(body) else "transfer refused")
        return match["status"], match["body"]

    def __enter__(self):
        self.thread = threading.Thread(target=self.server.serve_forever, args=(0.01,), daemon=True)
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()
