"""What can go wrong, by what the caller should do next."""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .transfer import SignedTransfer


class NodeApiError(Exception):
    """The node answered and refused. `code` is the node's own error code."""

    def __init__(self, status: int, code: str, message: str, request_id: str | None = None) -> None:
        super().__init__(f"{code} (HTTP {status}): {message}")
        self.status = status
        self.code = code
        self.message = message
        self.request_id = request_id


class WrongNetworkError(Exception):
    """The node is on another chain than the one this client was made for. Nothing was signed."""


class NodeSyncingError(Exception):
    """The node has not caught up with the chain, so its balances and nonces are old. Nothing was signed."""


class TransferPendingError(Exception):
    """This client's last transfer from the account is not in a block yet. Settle `signed` first."""

    def __init__(self, signed: SignedTransfer) -> None:
        super().__init__("The last transfer from this account is not in a block yet; call settle() with it first")
        self.signed = signed


class SubmitUncertainError(Exception):
    """The transfer was posted and may or may not have been taken. Keep `signed` and call `settle(signed)`.

    Do not sign another transfer in its place: both could be paid.
    """

    def __init__(self, message: str, signed: SignedTransfer) -> None:
        super().__init__(message)
        self.signed = signed


class NotIncludedYetError(Exception):
    """The transfer was not seen in a block in time. This is not proof that it failed."""


class NotSettledYetError(Exception):
    """`settle` ran out of time. The transfer can still be paid: keep `signed` and call `settle(signed)` again."""

    def __init__(self, message: str, signed: SignedTransfer) -> None:
        super().__init__(message)
        self.signed = signed
