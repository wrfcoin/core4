import unittest
from contextlib import contextmanager
from dataclasses import replace
from unittest import mock

from mock_node import TOKENS, MockNode, captured, fixture

from wrfcoin_node import (
    Account,
    Network,
    NodeApiError,
    NotIncludedYetError,
    WrfcoinNode,
    WrongNetworkError,
)

VECTOR = fixture("transparent-transfer-auth-vector-777.json")
SENDER, TO, AMOUNT = (VECTOR["case"][k] for k in ("from", "to", "amount"))
NETWORK = Network("777", "testnet")


def account():
    return Account.from_recovery_phrase(VECTOR["signer"]["mnemonic"])


@contextmanager
def using(token=TOKENS["contributor"], network=NETWORK, override=lambda *_: None):
    with MockNode(override) as server:
        yield WrfcoinNode(network, server.base_url, token, timeout=5), server


def last_part(name, index=-1):
    return captured(name)["uri"].split("/")[index]


class ClientTest(unittest.TestCase):
    def assertRefused(self, status, code, call, *args):
        with self.assertRaises(NodeApiError) as caught:
            call(*args)
        self.assertEqual((caught.exception.status, caught.exception.code), (status, code))

    def test_reads_chain_blocks_and_forecasts_without_a_token(self):
        with using(token=None) as (node, server):
            self.assertEqual(node.network_info(), captured("network info")["body"])
            self.assertEqual(node.blocks(2), captured("blocks")["body"]["data"])
            self.assertEqual(server.requests[-1]["path"], "/chain/blocks?limit=2")
            self.assertEqual(node.block(2), captured("block")["body"]["data"])
            self.assertEqual(node.commit_status(last_part("commit status", -2)), captured("commit status")["body"])
            self.assertEqual(node.forecast_status(), captured("forecasts")["body"]["data"])
            bucket = captured("forecast bucket")["body"]["data"]
            self.assertEqual(node.forecast_bucket(last_part("forecast bucket")), bucket)
            record = captured("forecast record")["body"]["data"]
            self.assertEqual(node.forecast_record(last_part("forecast record")), record)
            self.assertEqual({r["token"] for r in server.requests}, {None})

    def test_reads_accounts_stations_and_observations_with_a_reader_token(self):
        with using(token=TOKENS["reader"]) as (node, server):
            self.assertEqual(node.account(SENDER), captured("account")["body"]["data"])
            station = captured("station")["body"]
            self.assertEqual(node.station(station["station_id"]), station)
            self.assertEqual(node.observations(station["station_id"]), captured("observations")["body"]["data"])
            self.assertEqual(node.commit_statuses(), captured("contribution statuses")["body"])
            history = captured("address transactions")["body"]["data"]
            self.assertEqual(node.address_transactions(SENDER, limit=5), history)
            self.assertEqual(server.requests[-1]["path"], f"/addresses/{SENDER}/transactions?limit=5")

    def test_a_refusal_carries_the_nodes_status_and_code(self):
        with using(token=None) as (node, _):
            self.assertRefused(401, "UNAUTHORIZED", node.account, SENDER)
            self.assertRefused(404, "NOT_FOUND", node.block, 999)
            self.assertRefused(404, "NOT_FOUND", node.commit_status, "none")
        with using(override=lambda *_: (200, "<html>")) as (node, _):
            self.assertRefused(200, "BAD_RESPONSE", node.network_info)

    def test_quote_sign_submit_and_wait(self):
        with using() as (node, server):
            quote = node.quote(SENDER, TO, AMOUNT)
            self.assertEqual(quote.transfer.nonce, VECTOR["case"]["nonce"])
            signed = node.sign(quote, account())
            self.assertEqual(signed.signature, VECTOR["case"]["signature_hex"])
            accepted = node.submit(signed)
            self.assertIs(accepted["accepted"], True)
            # The mock serves the first captured status for this id, "pending".
            with self.assertRaises(NotIncludedYetError):
                node.wait_for_inclusion(accepted["tx_id"], timeout=0.02, poll=0.01)
            posts = [r["body"] for r in server.requests if r["method"] == "POST"]
            fields = {"from", "to", "amount", "nonce", "fee", "transparent_opt_out", "auth_pubkey", "auth_signature"}
            self.assertEqual([set(body) for body in posts], [fields])

    def test_wait_returns_the_block_once_the_node_reports_it(self):
        polls = []

        def override(method, path, body):
            polls.append(path)
            included = captured("transaction included")
            return (included["status"], included["body"]) if len(polls) > 1 else None

        with using(override=override) as (node, _):
            tx_id = captured("transfer")["body"]["data"]["tx_id"]
            self.assertEqual(node.wait_for_inclusion(tx_id, timeout=2, poll=0.01)["block_height"], 3)
        self.assertEqual(len(polls), 2)

    def test_a_changed_transfer_is_refused_by_the_node(self):
        with using() as (node, _):
            signed = node.sign(node.quote(SENDER, TO, AMOUNT), account())
            changed = replace(signed, amount=AMOUNT + 1)
            self.assertRefused(400, "AUTHORIZATION_INVALID", node.submit, changed)

    def test_another_chain_or_genesis_is_refused_before_the_account_is_read(self):
        for network in [Network("888", "testnet"), Network("777", "mainnet"), replace(NETWORK, genesis_hash="0" * 64)]:
            with self.subTest(network=network), using(network=network) as (node, server):
                with self.assertRaises(WrongNetworkError):
                    node.quote(SENDER, TO, AMOUNT)
                self.assertEqual([r["path"] for r in server.requests], ["/network/info"])

    def test_the_fee_counts_toward_the_spendable_balance(self):
        info = captured("network info")["body"]
        info["transfer_fee"].update(active=True, scheduled=True, base_units="5000")
        spendable = int(captured("account")["body"]["data"]["spendable_balance"])
        with using(override=lambda m, path, b: (200, info) if path == "/network/info" else None) as (node, _):
            self.assertEqual(node.quote(SENDER, TO, spendable - 5000).fee, 5000)
            with self.assertRaisesRegex(ValueError, "Not enough"):
                node.quote(SENDER, TO, spendable - 4999)

    def test_calls_to_this_machine_do_not_go_through_a_proxy(self):
        with mock.patch.dict("os.environ", {"http_proxy": "http://127.0.0.1:1", "no_proxy": ""}), using() as (node, _):
            self.assertEqual(node.network_info(), captured("network info")["body"])


if __name__ == "__main__":
    unittest.main()
