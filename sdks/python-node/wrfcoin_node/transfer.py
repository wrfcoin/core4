"""Build and sign a transfer. Works offline."""

from __future__ import annotations

import json
import re
from dataclasses import dataclass

from .account import Account
from .amount import U64_MAX

DOMAIN = b"wrfcoin_transparent_transfer_auth_v2"


@dataclass(frozen=True)
class Network:
    """The chain a signature is bound to. A signature for one chain is worthless on another."""

    chain_id: str
    network_id: str
    #: 64 hex digits. When set, a node reporting another genesis is refused.
    genesis_hash: str | None = None


#: The public testnet, as pinned in `packaging/windows/chain-888.conf`.
TESTNET_888 = Network(
    "888",
    "testnet",
    "553a3758386d9631037d7469686acb4a121ced81dcf5cde256e2d05667c5f332",  # pragma: allowlist secret -- public genesis hash
)


@dataclass(frozen=True)
class Transfer:
    """Everything the signature covers. `amount` is in base units (1 WRF = 100000000)."""

    network: Network
    sender: str
    to: str
    amount: int
    #: Must equal the sender account's current nonce.
    nonce: int


@dataclass(frozen=True)
class SignedTransfer:
    """A transfer anyone may post, for the sender's account only. It holds no secret.

    Store `to_json()` before you submit, to be able to settle it after a crash.
    """

    sender: str
    to: str
    amount: int
    nonce: int
    public_key: str
    signature: str
    #: Not signed. The node refuses the transfer if the chain now charges more than this.
    fee: int | None = None
    #: Not sent. The chain height at the quote: this transfer can only be in a later block.
    quoted_at_height: int | None = None

    def check(self) -> None:
        """Raises `TypeError` or `ValueError` when a field cannot be what was signed."""
        check_address(self.sender, "sender")
        check_address(self.to, "to")
        check_u64(self.amount, "amount", minimum=1)
        check_u64(self.nonce, "nonce")
        for name, value in (("fee", self.fee), ("quoted_at_height", self.quoted_at_height)):
            if value is not None:
                check_u64(value, name)

    def body(self) -> dict[str, object]:
        """The JSON body of `POST /transactions/submit`."""
        self.check()
        body: dict[str, object] = {
            "from": self.sender,
            "to": self.to,
            "amount": self.amount,
            "nonce": str(self.nonce),
            "transparent_opt_out": True,
            "auth_pubkey": self.public_key,
            "auth_signature": self.signature,
        }
        if self.fee is not None:
            body["fee"] = self.fee
        return body

    def to_json(self) -> str:
        """For your own storage. Every WRFCoin kit writes and reads this form; amounts are decimal text."""
        saved = self.body()
        saved["amount"] = str(self.amount)
        if self.fee is not None:
            saved["fee"] = str(self.fee)
        if self.quoted_at_height is not None:
            saved["quoted_at_height"] = self.quoted_at_height
        return json.dumps(saved)

    @classmethod
    def from_json(cls, text: str) -> SignedTransfer:
        saved = json.loads(text)
        if not isinstance(saved, dict):
            raise ValueError("Not a saved transfer")

        def number(name: str) -> int:
            value = exact_integer(saved.get(name))
            if value is None:
                raise ValueError(f"{name} must be a whole number, as text")
            return value

        def text_of(name: str) -> str:
            value = saved.get(name)
            if not isinstance(value, str):
                raise ValueError(f"{name} must be text")
            return value

        signed = cls(
            sender=text_of("from"),
            to=text_of("to"),
            amount=number("amount"),
            nonce=number("nonce"),
            public_key=text_of("auth_pubkey"),
            signature=text_of("auth_signature"),
            fee=number("fee") if "fee" in saved else None,
            quoted_at_height=saved.get("quoted_at_height"),
        )
        signed.check()
        return signed


def exact_integer(value: object) -> int | None:
    """An unsigned 64-bit number in its one plain spelling, or `None`."""
    if not isinstance(value, str) or not re.fullmatch(r"0|[1-9][0-9]{0,19}", value):
        return None
    number = int(value)
    return number if number <= U64_MAX else None


def check_address(value: str, name: str = "address") -> None:
    # The exact string is signed, so a differently written address would be a different message.
    if not isinstance(value, str) or not re.fullmatch(r"0x[0-9a-f]{40}", value):
        raise ValueError(f"{name} must be 0x followed by 40 lowercase hex digits")


def check_u64(value: int, name: str, minimum: int = 0) -> None:
    # A float amount has already lost digits, and True is an int.
    if type(value) is not int:
        raise TypeError(f"{name} must be an int")
    if not minimum <= value <= U64_MAX:
        raise ValueError(f"{name} is out of range")


def _framed(text: str) -> bytes:
    raw = text.encode()
    return len(raw).to_bytes(4, "little") + raw


def transfer_message(transfer: Transfer) -> bytes:
    """The exact bytes the node verifies, core4's `transparent_transfer_authorization_message`."""
    check_u64(transfer.amount, "amount")
    check_u64(transfer.nonce, "nonce")
    texts = (transfer.network.chain_id, transfer.network.network_id, transfer.sender, transfer.to)
    numbers = (transfer.amount, transfer.nonce)
    return DOMAIN + b"".join(map(_framed, texts)) + b"".join(n.to_bytes(8, "little") for n in numbers)


def sign_transfer(
    transfer: Transfer, account: Account, fee: int | None = None, quoted_at_height: int | None = None
) -> SignedTransfer:
    """Sign locally. Works offline."""
    check_address(transfer.sender, "sender")
    check_address(transfer.to, "to")
    check_u64(transfer.amount, "amount", minimum=1)
    if transfer.sender != account.address:
        raise ValueError("This account is not the sender")
    signature = account.sign(transfer_message(transfer))
    signed = SignedTransfer(
        transfer.sender, transfer.to, transfer.amount, transfer.nonce,
        account.public_key, signature, fee, quoted_at_height,
    )  # fmt: skip
    signed.check()
    return signed
