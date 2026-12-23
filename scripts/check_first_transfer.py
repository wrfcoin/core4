#!/usr/bin/env python3
"""Run every program of the two first-transfer pages and compare what it prints with the page.

    python3 scripts/check_first_transfer.py [ts py rs java]

The pages are docs/first-transfer.md and docs/send-test-transfer.md, read as one text. The programs talk
to a stand-in on this computer, never to the website or a real node. It serves answers captured from the
real handlers: launch-api-responses.json as chain 888, and website-newest-block.json. They run in a terminal of their
own, because they ask for the recovery words. The words are the published test phrase.
"""

from __future__ import annotations

import copy
import json
import os
import pty
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PAGES = [ROOT / "docs/first-transfer.md", ROOT / "docs/send-test-transfer.md"]
LANGUAGES = ("ts", "py", "rs", "java")
TOKEN = "mock-contributor"
TIMEOUT = 900  # seconds for one command; the first Rust build is the slowest
VECTOR = json.loads((ROOT / "contract-fixtures/transparent-transfer-auth-vector-777.json").read_text())
WORDS, SENDER, TO = VECTOR["signer"]["mnemonic"], VECTOR["case"]["from"], VECTOR["case"]["to"]
CAPTURED = {
    r["name"]: r["body"]
    for r in json.loads((ROOT / "contract-fixtures/launch-api-responses.json").read_text())["responses"]
}
WEBSITE = json.loads(
    (ROOT / "contract-fixtures/website-newest-block.json")
    .read_text()
    .replace('"BLOCK_HASH"', json.dumps(CAPTURED["block"]["data"]["hash"]))
    .replace('"PREVIOUS_HASH"', json.dumps(CAPTURED["block"]["data"]["prev_block_hash"]))
)["body"]
STEPS = {"sh": 1, "ts": 3, "py": 3, "rs": 3, "java": 2}
BLOCK = re.compile(r"^<!-- (file|run|output): (.*?) -->\n```\w+\n(.*?)^```$", re.MULTILINE | re.DOTALL)


class StandInNode(ThreadingHTTPServer):
    """Puts each accepted transfer into the next block at once."""

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server_address[1]}"
        self.reset()

    def reset(self) -> None:
        self.paid: dict | None = None
        self.requests = 0

    def answer(self, method: str, path: str, token: str | None, body: dict | None) -> tuple[int, dict]:
        self.requests += 1
        reply = lambda name: copy.deepcopy(CAPTURED[name])  # noqa: E731
        path = path.partition("?")[0]
        if path == "/network/info":
            pin = dict(
                line.split("=", 1)
                for line in (ROOT / "packaging/windows/chain-888.conf").read_text().splitlines()
                if line.startswith("WRFCOIN_")
            )
            info = reply("network info")
            info["chain_id"], info["network_id"] = pin["WRFCOIN_CHAIN_ID"], pin["WRFCOIN_NETWORK_ID"]
            info["genesis_hash"] = "0x" + pin["WRFCOIN_GENESIS_HASH"].strip().removeprefix("0x")
            info["chain_height"] = 3 if self.paid else 2
            return 200, info
        if path == "/api/blockchain/blocks":
            return 200, WEBSITE
        if path == "/chain/block/2":
            return 200, reply("block")
        if token != TOKEN:
            return 401, {"ok": False, "data": None, "error": {"code": "UNAUTHORIZED", "message": "no token"}}
        if method == "POST" and path == "/transactions/submit" and body:
            nonce = str(VECTOR["case"]["nonce"])
            if (body["from"], body["to"], body["nonce"], body["amount"]) != (SENDER, TO, nonce, 50_000_000):
                return 400, reply("transfer refused")
            self.paid = body
            return 202, reply("transfer")
        if path == f"/addresses/{SENDER}":
            account = reply("account")
            account["data"]["nonce"] = str(VECTOR["case"]["nonce"] + bool(self.paid))
            return 200, account
        if path == f"/addresses/{SENDER}/transactions":
            history = reply("address transactions")
            history["data"]["transactions"][0]["amount_base_units"] = "50000000"
            return 200, history
        if path == f"/transactions/{CAPTURED['transfer']['data']['tx_id']}/status":
            return 200, reply("transaction included" if self.paid else "transaction pending")
        return 404, reply("block not found")


class Handler(BaseHTTPRequestHandler):
    server: StandInNode

    def log_message(self, *args: object) -> None:
        pass

    def reply(self) -> None:
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        token = (self.headers.get("Authorization") or "").removeprefix("Bearer ") or None
        status, body = self.server.answer(self.command, self.path, token, json.loads(raw) if raw else None)
        data = json.dumps(body, separators=(",", ":")).encode()  # as the real handlers write it
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST = reply


def run(command: str, folder: Path, env: dict[str, str], answers: list[tuple[str, str]] = []) -> str:
    """Run `command` in a terminal and answer its questions. Returns what the terminal showed."""
    pid, terminal = pty.fork()
    if pid == 0:
        os.chdir(folder)
        os.execvpe("bash", ["bash", "-e", "-c", command], env)
    shown, waiting, end = b"", list(answers), time.monotonic() + TIMEOUT
    seen = 0
    try:
        while True:
            if time.monotonic() > end:
                os.killpg(pid, signal.SIGKILL)
                raise SystemExit(f"FAIL: no end after {TIMEOUT} s: {command}")
            if not select.select([terminal], [], [], 1)[0]:
                continue
            try:
                data = os.read(terminal, 65536)
            except OSError:  # Linux reports the end of a terminal as an error
                break
            if not data:
                break
            shown += data
            if waiting and waiting[0][0].encode() in shown[seen:]:
                seen = len(shown)
                time.sleep(0.3)  # until the program has turned the echo off
                os.write(terminal, waiting.pop(0)[1].encode() + b"\n")
    finally:
        os.close(terminal)
        status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", shown.decode(errors="replace")).replace("\r\n", "\n").replace("\r", "")
    if status or waiting:
        raise SystemExit(f"FAIL (exit {status}, unanswered {len(waiting)}): {command}\n{text[-3000:]}")
    return text


def tidy(text: str) -> str:
    return "\n".join(line.rstrip() for line in text.strip().splitlines())


def main(wanted: list[str]) -> None:
    if not wanted or set(wanted) - set(LANGUAGES):
        raise SystemExit(f"usage: check_first_transfer.py [{' '.join(LANGUAGES)}]")
    text = "\n".join(page.read_text(encoding="utf-8") for page in PAGES)
    parts = BLOCK.findall(text)
    tagged = len(re.findall(r"^<!-- (?:file|run|output):", text, re.MULTILINE))
    if tagged != len(parts):
        raise SystemExit(f"FAIL: {tagged} marks on the page, {len(parts)} readable blocks")
    node = StandInNode()
    threading.Thread(target=node.serve_forever, daemon=True).start()
    env = {k: v for k, v in os.environ.items() if k in ("PATH", "HOME", "JAVA_HOME", "LANG", "CARGO_TARGET_DIR", "CI")}
    env |= {"WRFCOIN_NODE": node.url, "WRFCOIN_CONTRIBUTOR_TOKEN": TOKEN, "TO": TO, "SITE": node.url, "TERM": "dumb"}
    programs = {name: 0 for name in ["sh", *wanted]}
    folder = Path(tempfile.mkdtemp(prefix="first-transfer-"))
    try:
        (folder / "core4").symlink_to(ROOT)
        for kind, note, body in parts:
            # A program that ignored the setting would ask the node of whoever runs this check, or the website.
            offline = "/sign." in note
            if kind == "file" and not offline and "WRFCOIN_NODE" not in body:
                raise SystemExit(f"FAIL: {note} must take the node's address from WRFCOIN_NODE")
            if kind in ("file", "run") and re.search(r":8\d{3}|https?://", body):
                raise SystemExit(f"FAIL: {note} must not name an address: {body}")
        for index, (kind, note, body) in enumerate(parts):
            if kind != "run":
                continue
            if re.search(r"^[^(\n]*\bcd ", body, re.MULTILINE):
                raise SystemExit(f"FAIL: a reader would be left in another folder: {body}")
            language, _, rest = note.partition(", ")
            if language not in programs:
                continue
            if language != "sh" and not list(folder.glob(f"first-{language}*/")):  # the setup block makes the folder
                run(body, folder, env)
                for other, name, text in parts:
                    if other == "file" and name.startswith(f"first-{language}/"):
                        (folder / name).parent.mkdir(parents=True, exist_ok=True)
                        (folder / name).write_text(text, encoding="utf-8")
                continue
            expected = next(b for k, n, b in parts[index:] if k == "output" and language in n.split())
            sends = bool(rest)
            sources = [None]
            if rest.startswith("saved by: "):
                sources = [name for name in rest.removeprefix("saved by: ").split() if name in wanted]
                if not sources:
                    raise SystemExit(f"FAIL: {language} needs a transfer signed in another language; add one")
            for source in sources:
                node.reset()
                if source:
                    signer = next(b for k, n, b in parts if k == "run" and n == f"{source}, answer: yes")
                    run(signer, folder, env, [("Recovery words: ", WORDS), ("save: ", "save")])
                    if node.paid:
                        raise SystemExit(f'FAIL: {source} sent although the answer was "save"')
                    shutil.copy(folder / f"first-{source}/transfer.json", folder / f"first-{language}/transfer.json")
                questions = [("Recovery words: ", WORDS), ("save: ", "yes")] if rest.startswith("answer: ") else []
                # The page mentions these lines of a Java logging library.
                shown = re.sub(r"^SLF4J: .*\n", "", run(body, folder, env, questions), flags=re.MULTILINE)
                if tidy(shown) != tidy(expected):
                    raise SystemExit(f"FAIL: {language} printed\n{tidy(shown)}\n\nthe page says\n{tidy(expected)}")
                if WORDS.split()[0] in shown or bool(node.requests) == ("sign" in body) or sends != bool(node.paid):
                    raise SystemExit(f"FAIL: {language} showed the words, or did not do what the page says")
                print(f"ok: {language}: {body.strip()}{f' # signed by {source}' if source else ''}", flush=True)
            programs[language] += 1
    finally:
        shutil.rmtree(folder, ignore_errors=True)
        node.shutdown()
    if any(count != STEPS[name] for name, count in programs.items()):
        raise SystemExit(f"FAIL: a program is missing, wanted {STEPS}: {programs}")
    print("The programs on both pages print what the pages say")


if __name__ == "__main__":
    main(sys.argv[1:] or list(LANGUAGES))
