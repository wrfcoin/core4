"""Keys held in this process only. Nothing here sends one anywhere."""

from __future__ import annotations

import hashlib
import hmac
import re

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from mnemonic import Mnemonic


def address_from_public_key(public_key: bytes) -> str:
    """`0x` and the first 20 bytes of SHA3-256 of the ed25519 public key."""
    if len(public_key) != 32:
        raise ValueError("An ed25519 public key has 32 bytes")
    return "0x" + hashlib.sha3_256(public_key).digest()[:20].hex()


def new_recovery_phrase() -> str:
    """A new 12-word recovery phrase from the system's secure random source."""
    return Mnemonic("english").generate(128)


class Account:
    """One ed25519 key. No attribute or method returns the secret."""

    __slots__ = ("__key", "address", "public_key")

    def __init__(self, key: Ed25519PrivateKey) -> None:
        raw = key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
        self.__key = key
        self.public_key = raw.hex()
        self.address = address_from_public_key(raw)

    @classmethod
    def from_recovery_phrase(cls, phrase: str, passphrase: str = "") -> Account:
        """The same account the WRFCoin web and phone wallets open from this phrase."""
        words = " ".join(phrase.lower().split())
        # Without the checksum test a mistyped word would silently open a different, empty account.
        if not Mnemonic("english").check(words):
            raise ValueError("Not a valid recovery phrase")
        seed = Mnemonic.to_seed(words, passphrase)
        master = hmac.new(b"ed25519 seed", seed, hashlib.sha512).digest()
        return cls(Ed25519PrivateKey.from_private_bytes(master[:32]))

    @classmethod
    def from_secret_hex(cls, secret_hex: str) -> Account:
        """From a 32-byte ed25519 seed as 64 hex digits."""
        if not re.fullmatch(r"[0-9a-fA-F]{64}", secret_hex):
            raise ValueError("A secret key is 64 hex digits")
        return cls(Ed25519PrivateKey.from_private_bytes(bytes.fromhex(secret_hex)))

    def sign(self, message: bytes) -> str:
        return self.__key.sign(message).hex()

    def __repr__(self) -> str:
        return f"Account({self.address})"
