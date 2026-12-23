"""contract-fixtures/node-kit-cases.json: the refusals every kit shares."""

import json
import threading
import traceback
import unittest
from contextlib import contextmanager
from dataclasses import replace
from http.server import BaseHTTPRequestHandler, HTTPServer

from mock_node import TOKENS, MockNode, captured, fixture

from wrfcoin_node import (
    Account,
    Network,
    NodeApiError,
    SignedTransfer,
    SubmitUncertainError,
    Transfer,
    WrfcoinNode,
    format_wrf,
    parse_wrf,
    sign_transfer,
)

CASES = fixture("node-kit-cases.json")
VECTOR = fixture("transparent-transfer-auth-vector-777.json")
SENDER, TO, AMOUNT, NONCE = (VECTOR["case"][k] for k in ("from", "to", "amount", "nonce"))
OTHER = "0x" + "e" * 40
NETWORK = Network("777", "testnet")
ACCOUNT = Account.from_recovery_phrase(VECTOR["signer"]["mnemonic"])


def sign(amount=AMOUNT, nonce=NONCE, height=None):
    return sign_transfer(Transfer(NETWORK, SENDER, TO, amount, nonce), ACCOUNT, quoted_at_height=height)


@contextmanager
def answering(override=lambda *_: None):
    with MockNode(override) as server:
        yield WrfcoinNode(NETWORK, server.base_url, TOKENS["contributor"], timeout=5), server


@contextmanager
def serving(handle):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self):
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            handle(self)

        do_GET = do_POST = answer

    server = HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_address[1]}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


def printed(error):
    """Everything a program could print of an error, causes included."""
    return "".join(traceback.format_exception(error)) + repr(error)


class CasesTest(unittest.TestCase):
    def test_a_token_that_cannot_be_a_header_is_refused_and_never_repeated(self):
        for token in CASES["tokens"]["accepted"]:
            WrfcoinNode(NETWORK, token=token)
        for token in CASES["tokens"]["refused"]:
            with self.subTest(token=token):
                with self.assertRaisesRegex(ValueError, "plain characters") as caught:
                    WrfcoinNode(NETWORK, token=token)
                if token.strip():
                    self.assertNotIn(token.replace("\0", " ").split()[0], str(caught.exception))

    def test_no_error_of_a_refused_or_failed_request_holds_the_token(self):
        token = "mock-" + "token-never-shown"
        with serving(lambda _: None) as closed:
            pass
        node = WrfcoinNode(NETWORK, closed, token)
        for call in (lambda: node.account(SENDER), lambda: node.submit(sign())):
            with self.assertRaises(Exception) as caught:
                call()
            self.assertNotIn(token, printed(caught.exception))
        with answering() as (_, server), self.assertRaises(NodeApiError) as caught:
            WrfcoinNode(NETWORK, server.base_url, token).account(SENDER)
        self.assertNotIn(token, printed(caught.exception))

    def test_addresses_https_or_this_computer_with_a_token_never_a_login(self):
        urls = CASES["base_urls"]
        for url in urls["accepted_with_token"]:
            WrfcoinNode(NETWORK, url, "mock")
        for url in urls["refused_with_token"]:
            with self.subTest(url=url), self.assertRaisesRegex(ValueError, "plain http"):
                WrfcoinNode(NETWORK, url, "mock")
        for url in [*urls["refused_always"], "https://node.example:port"]:
            with self.subTest(url=url), self.assertRaises(ValueError):
                WrfcoinNode(NETWORK, url)
        scheme, user, word, host = (urls["login_parts"][k] for k in ("scheme", "user", "word", "host"))
        # A login without a host reads as a port, and the library's error would show it.
        with self.assertRaises(ValueError) as caught:
            WrfcoinNode(NETWORK, "".join([scheme, user, ":", word]))
        self.assertNotIn(word, printed(caught.exception))
        for login in (f"{user}:{word}", user, f":{word}"):
            for place in (host, f"{host}:port", "["):
                with self.subTest(place=place), self.assertRaises(ValueError) as caught:
                    WrfcoinNode(NETWORK, "".join([scheme, login, "@", place]))
                self.assertNotIn(word, printed(caught.exception))
                self.assertNotIn(user, printed(caught.exception))

    def test_the_address_that_was_checked_is_the_one_used(self):
        # Python's parser drops a tab or line break inside an address.
        with answering() as (_, server):
            node = WrfcoinNode(NETWORK, server.base_url.replace("127.", "127\t.") + "/", TOKENS["reader"])
            self.assertEqual(node.network_info(), captured("network info")["body"])
            self.assertEqual(server.requests[0]["path"], "/network/info")

    def test_amounts_are_exact_up_to_64_bits(self):
        for text, units in CASES["wrf_amounts"]["accepted"]:
            self.assertEqual(parse_wrf(text), int(units))
            self.assertEqual(parse_wrf(format_wrf(int(units))), int(units))
        for text in CASES["wrf_amounts"]["refused"]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                parse_wrf(text)
        for units in CASES["transfer_amounts"]["accepted"]:
            signed = sign(int(units), height=5)
            self.assertIn(f'"amount": {units},', json.dumps(signed.body()))
            self.assertEqual(json.loads(signed.to_json())["amount"], units)
            self.assertEqual(SignedTransfer.from_json(signed.to_json()), signed)
        for units in CASES["transfer_amounts"]["refused"]:
            with self.subTest(units=units), self.assertRaises(ValueError):
                sign(int(units))

    def test_a_number_the_node_leaves_out_is_an_error_not_0(self):
        def quote_with(field, value):
            account, info = captured("account")["body"], captured("network info")["body"]
            if field == "fee":
                info["transfer_fee"]["base_units"] = value
            else:
                account["data"][field] = value
            answers = {"/network/info": (200, info), f"/addresses/{SENDER}": (200, account)}
            with answering(lambda _, path, body: answers.get(path)) as (node, _):
                return node.quote(SENDER, TO, 1)

        for text in CASES["node_integers"]["accepted"]:
            self.assertEqual(quote_with("nonce", text).transfer.nonce, int(text))
        for field in ("nonce", "spendable_balance", "fee"):
            for value in CASES["node_integers"]["refused"]:
                with self.subTest(field=field, value=value), self.assertRaises(NodeApiError) as caught:
                    quote_with(field, value)
                self.assertEqual(caught.exception.code, "BAD_RESPONSE")

    def test_only_the_nodes_own_refusal_is_a_refusal(self):
        answers = CASES["submit_answers"]
        cases = [(True, a) for a in answers["refused"]] + [(False, a) for a in answers["uncertain"]] + [(False, "drop")]
        for refused, answer in cases:
            reply = answer if answer == "drop" else (answer["status"], answer["body"])
            override = lambda method, path, body, reply=reply: reply if method == "POST" else None
            with self.subTest(refused=refused, answer=answer), answering(override) as (node, server):
                signed = sign()
                with self.assertRaises(NodeApiError if refused else SubmitUncertainError) as caught:
                    node.submit(signed)
                if refused:
                    self.assertEqual(caught.exception.code, answer["body"]["error"]["code"])
                else:
                    self.assertIs(caught.exception.signed, signed)
                self.assertEqual(len(server.requests), 1)

    def test_replaced_only_when_the_history_accounts_for_every_used_number(self):
        address = {"sender": SENDER, "recipient": TO, "other": OTHER}
        settle = CASES["settle"]
        for case in settle["cases"]:
            account = captured("account")["body"]
            account["data"]["nonce"] = case["account_nonce"]
            histories = list(case["histories"])

            def override(method, path, body, account=account, histories=histories):
                if path == f"/addresses/{SENDER}":
                    return 200, account
                if not path.startswith(f"/addresses/{SENDER}/transactions"):
                    return None
                history = histories.pop(0) if len(histories) > 1 else histories[0]
                rows = [
                    {
                        "tx_id": row["id"], "tx_type": row["type"], "block_height": row["block_height"],
                        "from": address.get(row["from"]), "to": address.get(row["to"]),
                        "amount_base_units": row["amount"], **({"nonce": row["nonce"]} if "nonce" in row else {}),
                    }
                    for row in history
                ]  # fmt: skip
                return 200, {"ok": True, "data": {"address": SENDER, "transactions": rows}}

            with self.subTest(case["name"]), answering(override) as (node, server):
                signed = sign(int(settle["amount"]), int(settle["nonce"]), case["quoted_at_height"])
                timeout = 0.5 if case["expect"] == "unclear" else 20  # only `unclear` waits until the end
                self.assertEqual(node.settle(signed, timeout=timeout, poll=0.005).state, case["expect"])
                reads = sum("/transactions" in request["path"] for request in server.requests)
                self.assertGreaterEqual(reads, len(case["histories"]))
                self.assertEqual({r["method"] for r in server.requests}, {"GET"})

    def test_a_transfer_saved_by_any_kit_is_written_the_same_way_and_settled_here(self):
        for case in fixture("node-kit-saved-transfers.json")["cases"]:
            nonce, fee = int(case["nonce"]), case["fee"] and int(case["fee"])
            transfer = Transfer(NETWORK, SENDER, TO, int(case["amount"]), nonce)
            signed = sign_transfer(transfer, ACCOUNT, fee, case["quoted_at_height"])
            self.assertEqual(signed.to_json(), case["saved_by"]["python"])
            self.assertEqual(set(case["saved_by"]), {"python", "rust", "typescript"})
            for kit, text in case["saved_by"].items():
                posts = []

                def override(method, path, body, posts=posts, nonce=nonce, amount=case["amount"]):
                    if method == "POST":
                        posts.append(body)  # the mock then checks the signature and accepts it
                    if path == f"/addresses/{SENDER}":
                        account = captured("account")["body"]
                        account["data"]["nonce"] = str(nonce + len(posts))
                        return 200, account
                    if "/transactions?" in path:
                        history = captured("address transactions")["body"]
                        history["data"]["transactions"][0].update(block_height=101, to=TO, amount_base_units=amount)
                        return 200, history
                    return None

                with self.subTest(case["name"], saved_by=kit), answering(override) as (node, _):
                    result = node.settle(SignedTransfer.from_json(text), timeout=5, poll=0.001)
                    self.assertEqual(result.state, case["settles_as"])
                    self.assertEqual(posts, [json.loads(case["post"])])

    def test_a_height_that_is_no_height_is_refused(self):
        for height in CASES["settle"]["refused_heights"]:
            info = {**captured("network info")["body"], "chain_height": height}
            with self.subTest(height=height):
                with answering(lambda _, path, body, i=info: (200, i) if path == "/network/info" else None) as (node, _):
                    with self.assertRaises(NodeApiError) as caught:
                        node.quote(SENDER, TO, 1)
                    self.assertEqual(caught.exception.code, "BAD_RESPONSE")
                saved = json.dumps({**json.loads(sign().to_json()), "quoted_at_height": height})
                with self.assertRaises((TypeError, ValueError)):
                    SignedTransfer.from_json(saved)
                with answering() as (node, server):
                    with self.assertRaises((TypeError, ValueError)):
                        node.settle(replace(sign(), quoted_at_height=height), timeout=0)
                    self.assertEqual(server.requests, [])

    def test_a_damaged_saved_transfer_is_refused(self):
        good = json.loads(sign().to_json())
        for change in ({"amount": 5}, {"amount": "05"}, {"nonce": None}, {"from": "x"}, {"auth_signature": None}, {"fee": 0}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                SignedTransfer.from_json(json.dumps({**good, **change}))
        with self.assertRaises(ValueError):
            SignedTransfer.from_json("[]")

    def test_a_redirect_is_followed_by_neither_the_token_nor_the_transfer(self):
        reached = []

        def target(handler):
            reached.append(handler.path)
            handler.send_response(200)
            handler.end_headers()

        with serving(target) as elsewhere:
            for status in CASES["submit_answers"]["redirects"]:

                def source(handler, status=status):
                    handler.send_response(status)
                    handler.send_header("Location", elsewhere)
                    handler.send_header("Content-Length", "0")
                    handler.end_headers()

                with self.subTest(status=status), serving(source) as url:
                    node = WrfcoinNode(NETWORK, url, "mock")
                    with self.assertRaises(NodeApiError):
                        node.account(SENDER)
                    with self.assertRaises(SubmitUncertainError):
                        node.submit(sign())
        self.assertEqual(reached, [])


if __name__ == "__main__":
    unittest.main()
