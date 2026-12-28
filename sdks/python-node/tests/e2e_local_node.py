"""A real send on a throwaway chain.

Starts `launch_api` with an empty data folder and new random keys, and drives it only through
the kit. Loopback only, no peers. Not part of the unit tests: it needs a built node.

    python tests/e2e_local_node.py <path to launch_api> [--slow]
"""

from __future__ import annotations

import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from dataclasses import replace
from pathlib import Path

from wrfcoin_node import (
    Account,
    Network,
    NodeApiError,
    SignedTransfer,
    SubmitUncertainError,
    Transfer,
    WrfcoinNode,
    WrongNetworkError,
    parse_wrf,
    sign_transfer,
)

# An identity no real chain uses, so nothing signed here is valid anywhere else.
NETWORK = Network("sdk-e2e", "local")


def refused(code, call, *args):
    try:
        call(*args)
    except NodeApiError as error:
        assert error.code == code, error
    else:
        raise AssertionError(f"expected {code}")


def uncertain(call, *args):
    try:
        call(*args)
    except SubmitUncertainError as error:
        return error.__cause__
    raise AssertionError("expected SubmitUncertainError")


class Deaf(WrfcoinNode):
    """Its posts reach the node and the answers are lost."""

    def _request(self, path, body=None):
        answer = super()._request(path, body)
        if body is not None and answer[0] != 429:
            raise OSError("answer lost")
        return answer


def patient(post):
    """The node allows an account a few posts a minute; that is not what is tested here."""
    while True:
        try:
            return post()
        except NodeApiError as error:
            if error.status != 429:
                raise
            time.sleep(10)


def main(binary: str, slow: bool) -> None:
    # Alice produces the blocks, so the block rewards fund her.
    alice_secret = secrets.token_hex(32)
    alice = Account.from_secret_hex(alice_secret)
    bob, eve = (Account.from_secret_hex(secrets.token_hex(32)) for _ in range(2))
    operator, contributor = secrets.token_hex(32), secrets.token_hex(32)
    with socket.create_server(("127.0.0.1", 0)) as probe:
        port = probe.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    member = {"producer_id": "sdk-e2e", "payout_address": alice.address, "public_key": alice.public_key}

    def mine() -> None:
        request = urllib.request.Request(f"{url}/blocks/mine", json.dumps({"miner_address": alice.address}).encode())
        request.add_header("Authorization", f"Bearer {operator}")
        request.add_header("Content-Type", "application/json")
        with urllib.request.urlopen(request, timeout=60) as response:
            assert response.status == 201

    with tempfile.TemporaryDirectory(prefix="wrfcoin-sdk-e2e-") as folder:
        log = Path(folder, "node.log")
        env = {
            "PATH": os.environ["PATH"],
            "HOME": folder,
            "RUST_LOG": "info",
            "WRFCOIN_API_HOST": "127.0.0.1",
            "WRFCOIN_API_PORT": str(port),
            "WRFCOIN_P2P_ENABLED": "false",
            "WRFCOIN_DATA_DIR": f"{folder}/data",
            "ALLOW_UNENCRYPTED_STORAGE": "true",
            "WRFCOIN_CHAIN_ID": NETWORK.chain_id,
            "WRFCOIN_NETWORK_ID": NETWORK.network_id,
            "WRFCOIN_MIN_WORK_FACTOR": "0",
            "WRFCOIN_OPERATOR_TOKEN": operator,
            "WRFCOIN_CONTRIBUTOR_TOKEN": contributor,
            "WRFCOIN_PRODUCER_SIGNER_PRIVATE_KEY": alice_secret,
            "WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS": alice.public_key,
            "WRFCOIN_GENESIS_PRODUCER_SET": json.dumps({"version": 1, "members": [member]}),
            "WRFCOIN_GENESIS_ORACLE_SET": "none",
        }
        node = WrfcoinNode(NETWORK, url, contributor)

        def start_node():
            with log.open("a") as out:
                return subprocess.Popen([binary], cwd=folder, env=env, stdout=out, stderr=out)

        def ready():
            for attempt in range(120):
                try:
                    node.network_info()
                    return
                except OSError:
                    if child.poll() is not None or attempt == 119:
                        raise
                    time.sleep(0.5)

        child = start_node()
        try:
            ready()
            mine()
            start = node.account(alice.address)
            print("block 1 mined; sender has", start["spendable_balance"], "base units, nonce", start["nonce"])

            amount = parse_wrf("1.5")
            quote = node.quote(alice.address, bob.address, amount)
            signed = node.sign(quote, alice)
            changed = replace(signed, to=eve.address)
            refused("AUTHORIZATION_INVALID", node.submit, changed)
            other = replace(NETWORK, chain_id="888")
            elsewhere = node.sign(replace(quote, transfer=replace(quote.transfer, network=other)), alice)
            refused("AUTHORIZATION_INVALID", node.submit, elsewhere)
            try:
                WrfcoinNode(other, url, contributor).quote(alice.address, bob.address, amount)
                raise AssertionError("a node on another chain was accepted")
            except WrongNetworkError:
                pass
            print("refused: a changed recipient, a signature for chain 888, a node on another chain")

            tx_id = node.submit(signed)["tx_id"]
            assert node.transaction_status(tx_id)["status"] == "pending"
            assert uncertain(node.submit, signed).code == "REPLAY_REJECTED"
            mine()
            status = node.wait_for_inclusion(tx_id, timeout=5, poll=0.2)
            print("transfer", tx_id, "included in block", status["block_height"])

            sender, recipient = node.account(alice.address), node.account(bob.address)
            # Alice also earned the reward of the block that carried her transfer.
            reward = int(sender["earned_balance_total"]) - int(start["earned_balance_total"])
            assert int(recipient["spendable_balance"]) == amount
            assert int(sender["balance"]) == int(start["balance"]) + reward - amount - quote.fee
            assert int(sender["nonce"]) == quote.transfer.nonce + 1
            assert uncertain(node.submit, signed).code == "REPLAY_REJECTED"

            back = node.submit(node.sign(node.quote(bob.address, alice.address, 1), bob))
            mine()
            node.wait_for_inclusion(back["tx_id"], timeout=5, poll=0.2)
            assert int(node.account(bob.address)["balance"]) == amount - 1
            print("balances, nonce and replay refusal match; the recipient spent too")

            # --- lost answers ---
            deaf = Deaf(NETWORK, url, contributor)

            def lost_transfer(post=True):
                to = Account.from_secret_hex(secrets.token_hex(32)).address
                lost = node.sign(node.quote(alice.address, to, 7), alice)
                if post:
                    uncertain(patient, lambda: deaf.submit(lost))
                return SignedTransfer.from_json(lost.to_json())

            def settles(transfer, paid, block_every=3.0):
                """Settles while blocks are made; the recipient must have `paid` in total."""
                results = []
                worker = threading.Thread(target=lambda: results.append(node.settle(transfer, timeout=1200, poll=1)))
                worker.start()
                while worker.is_alive():
                    worker.join(block_every)
                    if worker.is_alive():
                        mine()
                for _ in range(2):
                    mine()
                try:
                    received = int(node.account(transfer.to)["balance"])
                except NodeApiError as error:
                    assert error.status == 404, error
                    received = 0
                assert received == paid, (received, paid)
                return results[0].state

            assert settles(lost_transfer(), 7) == "included"
            print("answer lost, first copy waiting: settled as included, paid once")

            lost = lost_transfer(post=False)
            rival = sign_transfer(Transfer(NETWORK, alice.address, eve.address, 9, lost.nonce), alice)
            patient(lambda: WrfcoinNode(NETWORK, url, contributor).submit(rival))
            assert uncertain(node.submit, lost).code == "REPLAY_REJECTED"
            assert settles(lost, 0) == "replaced"
            print("REPLAY_REJECTED because of another transfer: settled as replaced, not paid")

            if slow:
                lost = lost_transfer()
                child.terminate()
                child.wait(30)
                child = start_node()
                ready()
                assert uncertain(node.submit, lost).code == "REPLAY_REJECTED"
                assert settles(lost, 7, 20) == "included"
                print("node restarted: settled as included after the 10 minutes, paid once")

                lost = lost_transfer()
                time.sleep(615)
                cause = uncertain(node.submit, lost)
                print("the same transfer again after 10 minutes, first copy still waiting:", cause)
                assert cause.status in (400, 409)  # 400 from a node without TRANSACTION_ALREADY_PENDING
                assert settles(lost, 7) == "included"
                print("sent again after 10 minutes: settled as included, paid once")
            print("PASS")
        except BaseException:
            print("\n".join(log.read_text(errors="replace").splitlines()[-25:]), file=sys.stderr)
            raise
        finally:
            child.terminate()
            child.wait(30)


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3) or sys.argv[2:] not in ([], ["--slow"]):
        raise SystemExit("usage: e2e_local_node.py <path to launch_api> [--slow]")
    main(sys.argv[1], "--slow" in sys.argv)
