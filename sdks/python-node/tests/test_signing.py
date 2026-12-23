import json
import re
import unittest
from dataclasses import replace

from mock_node import ROOT, fixture

from wrfcoin_node import (
    TESTNET_888,
    Account,
    Network,
    Transfer,
    address_from_public_key,
    format_wrf,
    new_recovery_phrase,
    parse_wrf,
    sign_transfer,
    transfer_message,
)

GOLDEN = json.loads((ROOT / "shared-protocol/tests/fixtures/golden/signing_preimage_v2.json").read_text())
VECTOR = fixture("transparent-transfer-auth-vector-777.json")
WALLET = fixture("wallet-key-scheme-vector.json")


def transfer_of(data):
    network = Network(data["chain_id"], data["network_id"])
    return Transfer(network, data["from"], data["to"], data["amount"], data["nonce"])


class SigningTest(unittest.TestCase):
    def test_golden_case_gives_the_same_bytes_and_a_changed_field_changes_both(self):
        self.assertEqual(GOLDEN["schema"], "wrfcoin.signing-preimage-v2.golden/4")
        case = next(c for c in GOLDEN["cases"] if c["kind"] == "transparent_transfer_authorization_v2")
        account = Account.from_secret_hex(case["signer_secret_hex"])
        self.assertEqual(account.public_key, case["signer_public_key_hex"])
        message = transfer_message(transfer_of(case["input"]))
        self.assertEqual(message.hex(), case["preimage_hex"])
        self.assertEqual(account.sign(message), case["signature_hex"])
        tampered = transfer_message(transfer_of(case["tampered_input"]))
        self.assertNotEqual(tampered.hex(), case["preimage_hex"])
        self.assertNotEqual(account.sign(tampered), case["signature_hex"])

    def test_the_phrase_opens_the_same_account_as_the_wallets(self):
        account = Account.from_recovery_phrase(f"  {WALLET['mnemonic'].upper()} ", WALLET["passphrase"])
        self.assertEqual(account.public_key, WALLET["ed25519_public_key_hex"])
        self.assertEqual(account.address, WALLET["address"])
        # The vector has no passphrase. This address was computed with Node's own crypto.
        account = Account.from_recovery_phrase(WALLET["mnemonic"], "TREZOR é")
        self.assertEqual(account.address, "0xf52ab505adb4f544ce717125ed6c9a84b5054a8a")

    def test_the_kit_builds_the_body_the_node_test_admits(self):
        account = Account.from_recovery_phrase(VECTOR["signer"]["mnemonic"])
        case = VECTOR["case"]
        self.assertEqual(transfer_message(transfer_of(case)).hex(), case["preimage_hex"])
        self.assertEqual(
            sign_transfer(transfer_of(case), account).body(),
            {
                "from": case["from"],
                "to": case["to"],
                "amount": case["amount"],
                "nonce": str(case["nonce"]),
                "transparent_opt_out": True,
                "auth_pubkey": VECTOR["signer"]["ed25519_public_key_hex"],
                "auth_signature": case["signature_hex"],
            },
        )

    def test_a_signature_is_bound_to_its_chain(self):
        moved = replace(transfer_of(VECTOR["case"]), network=TESTNET_888)
        self.assertNotEqual(transfer_message(moved).hex(), VECTOR["case"]["preimage_hex"])

    def test_the_888_pin_is_the_one_the_windows_node_ships(self):
        conf = (ROOT / "packaging/windows/chain-888.conf").read_text()

        def value(key):
            return re.search(rf"^{key}=(.*)$", conf, re.MULTILINE)[1].strip()

        shipped = (value("WRFCOIN_CHAIN_ID"), value("WRFCOIN_NETWORK_ID"), value("WRFCOIN_GENESIS_HASH"))
        self.assertEqual(TESTNET_888, Network(*shipped))

    def test_refuses_what_would_sign_something_else(self):
        account = Account.from_recovery_phrase(VECTOR["signer"]["mnemonic"])
        good = transfer_of(VECTOR["case"])
        for change, error in [
            ({"amount": 0}, ValueError),
            ({"amount": -1}, ValueError),
            ({"amount": 2**64}, ValueError),
            ({"amount": 1.5}, TypeError),
            ({"amount": True}, TypeError),
            ({"amount": "1"}, TypeError),
            ({"nonce": 2**64}, ValueError),
            ({"nonce": -1}, ValueError),
            ({"to": good.to[2:]}, ValueError),
            ({"to": None}, ValueError),
            ({"to": "0x" + "A" * 40}, ValueError),
            ({"to": good.to + "\n"}, ValueError),
            ({"sender": good.to}, ValueError),
        ]:
            with self.subTest(change=change), self.assertRaises(error):
                sign_transfer(replace(good, **change), account)

    def test_refuses_a_mistyped_phrase_and_shows_no_secret(self):
        with self.assertRaises(ValueError):
            Account.from_recovery_phrase(WALLET["mnemonic"].replace("about", "abandon"))
        account = Account.from_recovery_phrase(new_recovery_phrase())
        self.assertEqual(account.address, address_from_public_key(bytes.fromhex(account.public_key)))
        self.assertEqual(repr(account), f"Account({account.address})")

    def test_amounts_are_exact(self):
        self.assertEqual(parse_wrf("1.5"), 150_000_000)
        self.assertEqual(parse_wrf("0.00000001"), 1)
        self.assertEqual(parse_wrf("21000000"), 2_100_000_000_000_000)
        for text in ["", "1.", ".5", "1.123456789", "-1", "1e3", "1,5", " 1", "1\n", "\u0661"]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                parse_wrf(text)
        for text in ["0", "1", "1.5", "0.00000001", "21000000"]:
            self.assertEqual(format_wrf(parse_wrf(text)), text)


if __name__ == "__main__":
    unittest.main()
