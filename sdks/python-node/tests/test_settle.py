"""What becomes of a transfer whose answer was lost, against a small model of the node's rules.

From native-chain/src/bin/launch_api (helpers.rs replay check, routes/transactions.rs, routes/chain.rs):
- a sender and nonce seen in the last 10 minutes is answered 409; that list survives a restart;
- the waiting list does not survive a restart, and refuses a number it already holds;
- a block takes each nonce once, in order; a used one is accepted into the waiting list and never mined.
"""

import json
import unittest
from dataclasses import replace
from unittest import mock
from urllib.parse import parse_qs, urlsplit

from wrfcoin_node import (
    Account,
    Network,
    NodeApiError,
    NodeSyncingError,
    NotIncludedYetError,
    NotSettledYetError,
    Settlement,
    SubmitUncertainError,
    TransferPendingError,
    WrfcoinNode,
    WrongNetworkError,
)

MINUTE = 60
NETWORK = Network("model", "local")
SENDER = Account.from_secret_hex("11" * 32)
BOB, EVE = "0x" + "b" * 40, "0x" + "e" * 40


class Clock:
    """Stands in for the `time` module: sleeping moves it on and runs what is planned."""

    def __init__(self):
        self.now = 1000.0
        self.plan = []

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        end = self.now + seconds
        while self.plan and self.plan[0][0] <= end:
            at, run = self.plan.pop(0)
            self.now = max(self.now, at)
            run()
        self.now = end

    def at(self, minutes, run):
        self.plan.append((self.now + minutes * MINUTE, run))


class ModelNode:
    def __init__(self, clock):
        self.clock = clock
        self.height, self.nonce, self.sync = 100, 7, "synced"
        self.waiting, self.seen, self.rows, self.posts = [], {}, [], []
        self.window_start, self.ids = 1, 0
        #: (method, path) -> "lost", "down", an answer, or None
        self.fault = lambda method, path: None

    def other(self, to=EVE, amount="5"):
        """Another program with the same key."""
        self.seen[str(self.nonce)] = self.clock.now
        self.ids += 1
        self.waiting.append({"to": to, "amount": amount, "nonce": str(self.nonce), "id": f"other-{self.ids}"})

    def mine(self):
        self.height += 1
        while tx := next((t for t in self.waiting if int(t["nonce"]) == self.nonce), None):
            self.waiting.remove(tx)
            self.nonce += 1
            row = {"tx_id": tx["id"], "tx_type": "Transfer", "block_height": self.height, "from": SENDER.address}
            self.rows.insert(0, {**row, "to": tx["to"], "amount_base_units": tx["amount"]})

    def request(self, path, body=None):
        method = "GET" if body is None else "POST"
        fault = self.fault(method, path)
        if isinstance(fault, tuple):
            return fault
        if fault == "down":
            raise OSError("no connection")
        answer = self.answer(path, body)
        if fault == "lost":
            raise OSError("no answer")
        return answer

    def answer(self, path, body):
        url = urlsplit(path)
        if body is not None:
            tx = json.loads(body)
            self.posts.append(tx)
            if self.clock.now - self.seen.get(tx["nonce"], float("-inf")) < 10 * MINUTE:
                return no(409, "REPLAY_REJECTED")
            if any(t["nonce"] == tx["nonce"] for t in self.waiting):
                return no(400, "TRANSACTION_REJECTED", "Failed to add transaction: Launch protocol replay detected")
            self.seen[tx["nonce"]] = self.clock.now
            self.ids += 1  # a new id each time, as the node makes it from the time too
            tx_id = f"tx-{self.ids}"
            self.waiting.append({"to": tx["to"], "amount": str(tx["amount"]), "nonce": tx["nonce"], "id": tx_id})
            return ok({"accepted": True, "tx_id": tx_id}, 202)
        if url.path == "/network/info":
            info = {"chain_id": "model", "network_id": "local", "genesis_hash": "0x00", "chain_height": self.height}
            return 200, {}, {**info, "sync_status": self.sync, "transfer_fee": {"base_units": "0"}}
        if url.path == f"/addresses/{SENDER.address}":
            return ok({"nonce": str(self.nonce), "spendable_balance": "1000"})
        if url.path == f"/addresses/{SENDER.address}/transactions":
            offset, limit = (int(parse_qs(url.query)[key][0]) for key in ("offset", "limit"))
            rows = [row for row in self.rows if row["block_height"] >= self.window_start]
            return ok({"transactions": rows[offset : offset + limit], "window_start_height": self.window_start})
        row = next((r for r in self.rows if f"/{r['tx_id']}/" in path), None)
        return ok({"status": "included", "block_height": row["block_height"]} if row else {"status": "pending"})


def ok(data, status=200):
    return status, {}, {"ok": True, "data": data}


def no(status, code, message="m"):
    return status, {}, {"ok": False, "data": None, "error": {"code": code, "message": message}}


class SettleTest(unittest.TestCase):
    def setUp(self):
        self.clock = Clock()
        patch = mock.patch("wrfcoin_node.client.time", self.clock)
        patch.start()
        self.addCleanup(patch.stop)
        self.model = ModelNode(self.clock)
        self.node = self.client()

    def client(self, network=NETWORK):
        node = WrfcoinNode(network, token="mock")
        node._request = lambda path, body=None: self.model.request(path, body)
        return node

    def signed(self, amount=5):
        return self.node.sign(self.node.quote(SENDER.address, BOB, amount), SENDER)

    def lose_answer(self, transfer):
        self.model.fault = lambda method, _: "lost" if method == "POST" else None
        with self.assertRaises(SubmitUncertainError) as caught:
            self.node.submit(transfer)
        self.assertIs(caught.exception.signed, transfer)
        self.model.fault = lambda *_: None

    def refused_posts(self, *answer):
        self.model.fault = lambda method, _: no(*answer) if method == "POST" else None

    def assertOnlyPosted(self, transfer, times=None):
        self.assertEqual({post["auth_signature"] for post in self.model.posts}, {transfer.signature})
        if times is not None:
            self.assertEqual(len(self.model.posts), times)

    def assertPaidOnce(self):
        self.assertEqual(sum(row["to"] == BOB for row in self.model.rows), 1)

    def test_the_first_copy_is_still_waiting(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.clock.at(1, self.model.mine)
        self.assertEqual(self.node.settle(transfer), Settlement("included", "tx-1", 101))
        self.assertOnlyPosted(transfer, 2)
        self.assertPaidOnce()

    def test_the_post_never_arrived(self):
        transfer = self.signed()
        self.model.fault = lambda method, _: "down" if method == "POST" else None
        with self.assertRaises(SubmitUncertainError):
            self.node.submit(transfer)
        self.model.fault = lambda *_: None
        self.clock.at(1, self.model.mine)
        self.assertEqual(self.node.settle(transfer).state, "included")
        self.assertOnlyPosted(transfer, 1)

    def test_replay_rejected_can_mean_another_transfer(self):
        transfer = self.signed()
        self.model.other()
        with self.assertRaises(SubmitUncertainError) as caught:
            self.node.submit(transfer)
        self.assertEqual(caught.exception.__cause__.code, "REPLAY_REJECTED")
        self.clock.at(1, self.model.mine)
        self.assertEqual(self.node.settle(transfer), Settlement("replaced"))
        self.assertOnlyPosted(transfer)

    def test_the_node_restarted_and_forgot_it(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.model.waiting = []
        self.clock.at(5, self.model.mine)
        self.clock.at(12, self.model.mine)
        self.assertEqual(self.node.settle(transfer).block_height, 102)
        self.assertOnlyPosted(transfer, 3)
        self.assertPaidOnce()

    def test_after_10_minutes_the_first_copy_still_waits(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.clock.sleep(11 * MINUTE)
        with self.assertRaises(SubmitUncertainError) as caught:
            self.node.submit(transfer)
        self.assertEqual(caught.exception.__cause__.status, 400)
        self.clock.at(1, self.model.mine)
        self.assertEqual(self.node.settle(transfer).state, "included")
        self.assertPaidOnce()

    def test_a_used_nonce_is_never_posted_again(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.model.mine()
        self.clock.sleep(11 * MINUTE)
        self.assertEqual(self.node.settle(transfer).state, "included")
        self.assertOnlyPosted(transfer, 1)

    def test_a_number_once_seen_as_used_is_not_posted_again_when_an_older_answer_follows(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.model.mine()
        rows, self.model.rows = self.model.rows, []
        self.clock.at(1, lambda: setattr(self.model, "nonce", 7))
        self.clock.at(12, lambda: (setattr(self.model, "nonce", 8), setattr(self.model, "rows", rows)))
        self.assertEqual(self.node.settle(transfer).state, "included")
        self.assertOnlyPosted(transfer, 1)

    def test_an_older_equal_payment_is_not_taken_for_this_one(self):
        self.model.other(to=BOB)
        self.model.mine()
        transfer = self.signed()
        self.model.other()
        self.model.mine()
        self.assertEqual(self.node.settle(transfer).state, "replaced")
        # Without the height of the quote it cannot be told apart, and settle says so.
        result = self.node.settle(replace(transfer, quoted_at_height=None))
        self.assertEqual((result.state, [row["block_height"] for row in result.candidates]), ("unclear", [101]))

    def test_a_history_a_block_behind_or_shortened_is_unclear(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.model.mine()
        rows, self.model.rows = self.model.rows, []
        self.clock.at(2, lambda: setattr(self.model, "rows", rows))
        self.assertEqual(self.node.settle(transfer), Settlement("included", "tx-1", 101))
        self.model.window_start = 4000
        self.assertEqual(self.node.settle(transfer), Settlement("unclear"))
        self.assertOnlyPosted(transfer, 1)

    def test_a_block_between_the_reads_of_a_quote_does_not_hide_a_missing_payment(self):
        self.model.other()
        reads = []

        def fault(method, path):
            reads.append(path)
            if len(reads) == 2:
                self.model.mine()

        self.model.fault = fault
        transfer = self.signed()
        self.lose_answer(transfer)
        self.model.mine()
        self.model.rows = [row for row in self.model.rows if row["to"] != BOB]
        self.assertEqual(self.node.settle(transfer).state, "unclear")

    def test_the_history_is_read_to_the_end(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        self.model.mine()
        for _ in range(250):
            self.model.other(amount="1")
            self.model.mine()
        self.assertEqual(self.node.settle(transfer), Settlement("included", "tx-1", 101))

    def test_failed_reads_a_rate_limit_and_a_syncing_node_do_not_stop_it(self):
        transfer = self.signed()
        calls = []

        def fault(method, path):
            calls.append(path)
            if len(calls) < 3:
                return "down"
            if len(calls) < 6:
                return 502, {}, None
            return no(429, "RATE_LIMITED") if len(calls) < 9 or (method == "POST" and len(calls) < 14) else None

        self.model.fault = fault
        self.clock.at(2.1, lambda: setattr(self.model, "sync", "syncing"))
        self.clock.at(3, lambda: setattr(self.model, "sync", "synced"))
        self.clock.at(6, self.model.mine)
        self.assertEqual(self.node.settle(transfer).state, "included")
        self.assertOnlyPosted(transfer, 1)

    def test_out_of_time_is_not_failure(self):
        transfer = self.signed()
        self.refused_posts(400, "TRANSACTION_REJECTED")
        with self.assertRaises(NotSettledYetError) as caught:
            self.node.settle(transfer, timeout=5 * MINUTE)
        self.assertIs(caught.exception.signed, transfer)
        self.assertEqual(caught.exception.__cause__.code, "TRANSACTION_REJECTED")

    def test_a_refused_token_and_another_chain_stop_it_at_once(self):
        transfer = self.signed()
        self.model.fault = lambda _, path: no(403, "FORBIDDEN") if path.startswith("/addresses/") else None
        with self.assertRaises(NodeApiError):
            self.node.settle(transfer)
        with self.assertRaises(WrongNetworkError):
            self.client(replace(NETWORK, chain_id="other")).settle(transfer)
        self.assertEqual((self.model.posts, self.clock.now), ([], 1000.0))

    def test_a_second_transfer_waits_until_the_first_is_in_a_block(self):
        transfer = self.signed()
        self.lose_answer(transfer)
        with self.assertRaises(TransferPendingError) as caught:
            self.signed(6)
        self.assertIs(caught.exception.signed, transfer)
        self.model.mine()
        self.assertEqual(self.signed(6).nonce, 8)

    def test_a_refused_transfer_does_not_block_the_next_one(self):
        transfer = self.signed()
        self.refused_posts(400, "TRANSACTION_REJECTED")
        with self.assertRaises(NodeApiError):
            self.node.submit(transfer)
        self.assertEqual(self.signed(6).nonce, 7)

    def test_a_node_that_is_catching_up_gives_no_quote(self):
        self.model.sync = "syncing"
        with self.assertRaisesRegex(NodeSyncingError, "catching up"):
            self.signed()

    def test_wait_for_inclusion_outlives_single_errors(self):
        tx_id = self.node.submit(self.signed())["tx_id"]
        faults = [None, "down", (502, {}, None), no(429, "RATE_LIMITED")]
        self.model.fault = lambda *_: faults.pop(0) if faults else None
        self.clock.at(1, self.model.mine)
        self.assertEqual(self.node.wait_for_inclusion(tx_id)["block_height"], 101)
        self.assertEqual(faults, [])
        self.model.fault = lambda *_: no(429, "RATE_LIMITED")
        with self.assertRaises(NotIncludedYetError) as caught:
            self.node.wait_for_inclusion(tx_id)
        self.assertEqual(caught.exception.__cause__.status, 429)


if __name__ == "__main__":
    unittest.main()
