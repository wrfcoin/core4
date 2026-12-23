"""Talk to a WRFCoin node's own API."""

from __future__ import annotations

import json
import re
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any, Literal, cast
from urllib.parse import quote as escape
from urllib.parse import SplitResult, urlencode, urlsplit

from . import api_types as t
from .account import Account
from .errors import (
    NodeApiError,
    NodeSyncingError,
    NotIncludedYetError,
    NotSettledYetError,
    SubmitUncertainError,
    TransferPendingError,
    WrongNetworkError,
)
from .transfer import Network, SignedTransfer, Transfer, check_address, check_u64, exact_integer, sign_transfer

LOOPBACK = {"localhost", "127.0.0.1", "::1"}
#: The node refuses a sender and nonce it has seen in the last 10 minutes, so a repeat before that is no use.
REPLAY_WINDOW = 600.0
#: After a refusal (a rate limit, say) the node has forgotten the transfer; it may be posted again soon.
REFUSED_PAUSE = 60.0
#: A node that has no code of its own for a transfer it already holds says it in these words, with a 400.
ALREADY_HELD = re.compile(r"replay detected|already in mempool", re.IGNORECASE)
HISTORY_PAGE = 100


@dataclass(frozen=True)
class Quote:
    transfer: Transfer
    #: Burned network fee in base units, charged on top of the amount.
    fee: int
    quoted_at_height: int


@dataclass(frozen=True)
class Settlement:
    """What became of a signed transfer.

    - `included`: paid. A transfer with this sender, recipient and amount is in a block made after the quote.
    - `replaced`: not paid, and it never can be. Every number used since the quote is shown to belong to
      another transfer.
    - `unclear`: its number is used, but this node cannot show by what. Look at the account before paying again.
    """

    state: Literal["included", "replaced", "unclear"]
    #: With `included`.
    tx_id: str | None = None
    block_height: int | None = None
    #: With `unclear`: equal transfers that may be this one or an older one.
    candidates: tuple[t.AddressTransaction, ...] = ()


@dataclass
class _Shown:
    """What the answers during one `settle` have shown."""

    nonces: bool = False


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:
        return None  # a redirect could carry the token or a transfer to another host


class WrfcoinNode:
    """`network` is the chain you mean to use; it is checked against the node before signing.

    `token` is one your node's operator set: Reader for account and station reads,
    Contributor to send. `timeout` is in seconds and applies to each wait on the network.
    """

    def __init__(
        self,
        network: Network,
        base_url: str = "http://127.0.0.1:8556",
        token: str | None = None,
        *,
        timeout: float = 15.0,
    ) -> None:
        url = _node_url(base_url)
        # Checked here: a bad header value would otherwise be quoted in the error of every request.
        if token and not re.fullmatch(r"[\x21-\x7e]+", token):
            raise ValueError("The token must be plain characters with no spaces or line breaks")
        local = url.hostname in LOOPBACK
        if token and url.scheme == "http" and not local:
            raise ValueError("Refusing to send a token over plain http to another machine; use https or an SSH tunnel")
        self.network = network
        self._base = url.geturl().rstrip("/")
        self._token = token
        self._timeout = timeout
        #: The last transfer of each account that this client posted and that was not refused.
        self._posted: dict[str, SignedTransfer] = {}
        # A proxy from the environment must not see calls to a node on this machine.
        proxies = [urllib.request.ProxyHandler({})] if local else []
        self._opener = urllib.request.build_opener(_NoRedirect, *proxies)

    # --- reads: no token needed ---

    def network_info(self) -> t.NetworkInfo:
        return cast(t.NetworkInfo, self._raw("/network/info"))

    def blocks(self, limit: int = 20) -> t.BlockList:
        """The newest blocks, oldest first. The node caps `limit` at 100."""
        return cast(t.BlockList, self._data("/chain/blocks", limit=limit))

    def block(self, height: int) -> t.Block:
        return cast(t.Block, self._data(f"/chain/block/{int(height)}"))

    def commit_status(self, commit_id: str) -> t.ContributionStatus:
        """Progress of one observation or forecast. An unknown id is a 404 `NodeApiError`."""
        return cast(t.ContributionStatus, self._raw(f"/transactions/commit/{_part(commit_id)}/status"))

    def forecast_status(self) -> t.ForecastStatus:
        return cast(t.ForecastStatus, self._data("/forecast/late-score"))

    def forecast_bucket(self, bucket_id: str) -> t.ForecastBucket:
        return cast(t.ForecastBucket, self._data(f"/forecast/late-score/buckets/{_part(bucket_id)}"))

    def forecast_record(self, commit_id: str) -> t.ForecastRecordView:
        return cast(t.ForecastRecordView, self._data(f"/forecast/late-score/records/{_part(commit_id)}"))

    # --- reads: Reader token ---

    def account(self, address: str) -> t.Account:
        check_address(address)
        return cast(t.Account, self._data(f"/addresses/{address}"))

    def address_transactions(
        self, address: str, *, offset: int | None = None, limit: int | None = None
    ) -> t.AddressTransactions:
        """Transactions in the node's newest blocks, newest first. The node caps `limit` at 100."""
        check_address(address)
        return cast(t.AddressTransactions, self._data(f"/addresses/{address}/transactions", offset=offset, limit=limit))

    def station(self, station_id: str) -> t.StationRegistration:
        return cast(t.StationRegistration, self._raw(f"/transactions/station/registrations/{_part(station_id)}"))

    def observations(
        self, station_id: str, *, after: int | None = None, offset: int | None = None, limit: int | None = None
    ) -> t.ObservationList:
        """Oldest first. Pass `next_after` and `next_offset` back while `has_more`; a page may be empty."""
        path = f"/transactions/contributions/{_part(station_id)}/observations"
        return cast(t.ObservationList, self._data(path, after=after, offset=offset, limit=limit))

    def commit_statuses(
        self, *, offset: int | None = None, limit: int | None = None, status: str | None = None
    ) -> t.ContributionStatusList:
        path = "/transactions/contributions/status"
        return cast(t.ContributionStatusList, self._raw(path, offset=offset, limit=limit, status=status))

    def transaction_status(self, tx_id: str) -> t.TransactionStatus:
        return cast(t.TransactionStatus, self._data(f"/transactions/{_part(tx_id)}/status"))

    # --- sending: Contributor token ---

    def quote(self, sender: str, to: str, amount: int) -> Quote:
        """Read what a transfer would cost and need right now. Show it to the user, then `sign` it.

        Refuses a node on another chain or behind it, an amount the account cannot pay, and a second transfer
        while this client's last one from the account is not in a block.
        """
        check_address(sender, "sender")
        check_address(to, "to")
        check_u64(amount, "amount", minimum=1)
        before = self._checked_info()
        state = self.account(sender)
        # The height again, after the nonce: then every transfer above it used this nonce or a later one, and
        # `settle` can count them.
        info = self._checked_info()
        fee_info = info.get("transfer_fee")
        fee = _node_integer(fee_info.get("base_units") if isinstance(fee_info, dict) else None, "transfer_fee")
        nonce = _node_integer(state.get("nonce"), "nonce")
        spendable = _node_integer(state.get("spendable_balance"), "spendable_balance")
        last = self._posted.get(sender)
        if last and nonce <= last.nonce:
            raise TransferPendingError(last)
        if amount + fee > spendable:
            raise ValueError(f"Not enough spendable balance: {spendable}, needed {amount + fee}")
        height = max(before["chain_height"], info["chain_height"])
        return Quote(Transfer(self.network, sender, to, amount, nonce), fee, height)

    def sign(self, quote: Quote, account: Account) -> SignedTransfer:
        """Sign a quote on this machine."""
        return sign_transfer(quote.transfer, account, quote.fee, quote.quoted_at_height)

    def submit(self, signed: SignedTransfer) -> t.TransferAccepted:
        """Hand a signed transfer to the node, once.

        Accepted means in the node's waiting list, not yet in a block. A `NodeApiError` means this node refused
        it. After a `SubmitUncertainError` call `settle`.
        """
        payload = json.dumps(signed.body()).encode()

        def uncertain(message: str) -> SubmitUncertainError:
            self._posted[signed.sender] = signed
            return SubmitUncertainError(f"{message} Keep this signed transfer and call settle() with it.", signed)

        try:
            status, headers, body = self._request("/transactions/submit", payload)
        except Exception as cause:
            raise uncertain("No readable answer from the node; the transfer may have been accepted.") from cause
        if 200 <= status < 300:
            data = body.get("data") if isinstance(body, dict) and body.get("ok") is True else None
            tx_id = data.get("tx_id") if isinstance(data, dict) and data.get("accepted") is True else None
            if not isinstance(tx_id, str) or not tx_id:
                raise uncertain("The answer does not say that the transfer was accepted.")
            self._posted[signed.sender] = signed
            return cast(t.TransferAccepted, data)
        error = _api_error(status, headers, body)
        # Every 409 is about a transfer the node knows: this one or another with its number.
        if status == 409 or (
            error.code == "TRANSACTION_REJECTED" and ALREADY_HELD.search(error.message)
        ):
            raise uncertain(
                "The node has already seen a transfer with this sender and nonce: this one or another."
            ) from error
        # Only the node's own words are a refusal. A proxy's 4xx, or a 500, says nothing about the transfer.
        node_spoke = isinstance(body, dict) and body.get("ok") is False and isinstance(body.get("error"), dict)
        if not node_spoke or (status >= 500 and error.code != "FEATURE_NOT_ACTIVE"):
            raise uncertain(f"The answer (HTTP {status}) does not say what became of the transfer.") from error
        raise error

    def settle(self, signed: SignedTransfer, *, timeout: float = 900.0, poll: float = 15.0) -> Settlement:
        """Find out what became of a signed transfer, and post the same one again while that is safe. It never signs.

        While the account's nonce has not passed the transfer's, the transfer is in no block, and posting the
        same one again cannot pay twice: the chain takes each nonce once. Once the nonce has passed, it is never
        posted again; the account's history shows whether this transfer or another used the number. While the
        history does not account for every used number (it may be a block behind), it is read again, and at the
        end the answer is `unclear`.

        Single failed reads do not stop it. After `timeout` seconds it raises `NotSettledYetError`, which is not
        proof of failure: call it again later with the same signed transfer.
        """
        signed.check()  # refuses a damaged one before anything is sent
        deadline = time.monotonic() + timeout
        post_again_at = time.monotonic()
        used = 0  # the highest account nonce seen; a later, older answer does not undo it
        refusal: Exception | None = None
        unclear: Settlement | None = None
        shown = _Shown()
        while True:
            failure: Exception | None = None
            try:
                self._checked_info()
                used = max(used, _node_integer(self.account(signed.sender).get("nonce"), "nonce"))
                if used > signed.nonce:
                    last = self._posted.get(signed.sender)
                    if last and last.nonce == signed.nonce:
                        del self._posted[signed.sender]
                    result = self._who_used_the_nonce(signed, used, shown)
                    # More reads can complete the history, but not supply a missing height.
                    if result.state != "unclear" or result.candidates:
                        return result
                    unclear = result
                elif time.monotonic() >= post_again_at:
                    post_again_at = time.monotonic() + REPLAY_WINDOW + 30
                    try:
                        self.submit(signed)
                        refusal = None
                    except Exception as error:
                        # A refusal now does not undo an earlier post: a copy may still be waiting for a block.
                        refusal = error
                        if isinstance(error, NodeApiError):
                            post_again_at = time.monotonic() + REFUSED_PAUSE
            except WrongNetworkError:
                raise
            except Exception as error:
                failure = error
            for stop in (failure, refusal):
                if stop is not None and _token_refused(stop):
                    raise stop
            if time.monotonic() + poll > deadline:
                if unclear:
                    return unclear
                raise NotSettledYetError(
                    f"No final answer after {timeout} s. The transfer can still be paid; settle it again later.", signed
                ) from (failure or refusal)
            time.sleep(poll)

    def wait_for_inclusion(self, tx_id: str, *, timeout: float = 600.0, poll: float = 10.0) -> t.TransactionStatus:
        """Poll until the transfer is in a block. A block takes about 77 seconds on testnet.

        Single failed reads and rate limits do not stop it.
        """
        deadline = time.monotonic() + timeout
        while True:
            seen, cause = "not known", None
            try:
                status = self.transaction_status(tx_id)
                if status["status"] == "included":
                    return status
                seen = status["status"]
            except Exception as error:
                if _token_refused(error) or (isinstance(error, NodeApiError) and error.status == 400):
                    raise
                cause = error
            if time.monotonic() + poll > deadline:
                raise NotIncludedYetError(f"{tx_id} is {seen} after {timeout} s; settle the signed transfer") from cause
            time.sleep(poll)

    def _who_used_the_nonce(self, signed: SignedTransfer, used: int, shown: _Shown) -> Settlement:
        """The account's nonce, now `used`, has passed the transfer's. Was it this transfer?

        The row that shows the transfer's nonce answers that. `shown.nonces` remembers that some answer of this
        `settle` had nonces. From then on only such a row counts, also when an older node answers next.

        An older node's rows do not say which nonce they used, so they are counted. The history may come from a
        moment before `used` was read, so a missing payment proves nothing by itself: the rows must account for
        every number used since the quote. Other actions that use a number (a governance vote, for example) are
        not counted, which leaves `unclear`.
        """
        after = signed.quoted_at_height
        sent: dict[str, t.AddressTransaction] = {}  # by id: a new block between two pages repeats a row
        exact: dict[str, t.AddressTransaction] = {}
        offset = 0
        while True:
            page = self.address_transactions(signed.sender, offset=offset, limit=HISTORY_PAGE)
            if not isinstance(page.get("transactions"), list):
                raise NodeApiError(200, "BAD_RESPONSE", "the node answered without transactions")
            recent = 0
            for row in page["transactions"]:
                nonce = row.get("nonce")
                if isinstance(nonce, str):  # an older node leaves it out
                    shown.nonces = True
                if row["from"] == signed.sender and nonce == str(signed.nonce):
                    exact[row["tx_id"]] = row
                if after is not None and row["block_height"] <= after:
                    continue
                recent += 1
                if row["from"] == signed.sender:
                    sent[row["tx_id"]] = row
            if recent < HISTORY_PAGE:
                break
            offset += HISTORY_PAGE

        def equal(rows: dict[str, t.AddressTransaction]) -> list[t.AddressTransaction]:
            amount = str(signed.amount)
            return [row for row in rows.values() if row["to"] == signed.to and row["amount_base_units"] == amount]

        if shown.nonces:
            paid = equal(exact)
            if paid and len(paid) == len(exact):
                return Settlement("included", paid[0]["tx_id"], paid[0]["block_height"])
            if exact and not paid:
                return Settlement("replaced")
            return Settlement("unclear")
        candidates = equal(sent)
        # Without the height an older, equal payment cannot be told apart from this one.
        if after is not None and candidates:
            first = candidates[-1]
            return Settlement("included", first["tx_id"], first["block_height"])
        # Without the height, count from the account's first number. More rows than numbers is no proof either.
        numbers = used if after is None else used - signed.nonce
        if not candidates and len(sent) == numbers:
            return Settlement("replaced")
        return Settlement("unclear", candidates=tuple(candidates))

    # --- transport ---

    def _checked_info(self) -> t.NetworkInfo:
        """The node's state, if it is on the right chain and up to date."""
        info = self.network_info()
        self._check_network(info)
        height: object = info.get("chain_height")
        if type(height) is not int or height < 0:
            raise NodeApiError(200, "BAD_RESPONSE", "the node sent no usable chain_height")
        if info.get("sync_status") == "syncing":
            raise NodeSyncingError(
                f"The node is still catching up (height {height}); its balances are old. Try again when it is synced."
            )
        return info

    def _check_network(self, info: t.NetworkInfo) -> None:
        want = self.network
        chain_id, network_id, genesis = info.get("chain_id"), info.get("network_id"), info.get("genesis_hash")
        if (chain_id, network_id) != (want.chain_id, want.network_id):
            raise WrongNetworkError(
                f"The node is on {chain_id}/{network_id}, expected {want.chain_id}/{want.network_id}"
            )
        if want.genesis_hash is not None and _bare(str(genesis)) != _bare(want.genesis_hash):
            raise WrongNetworkError(f"The node's genesis is {genesis}, expected {want.genesis_hash}")

    def _request(self, path: str, body: bytes | None = None) -> tuple[int, Any, Any]:
        """Status, headers and the decoded JSON answer (`None` when it is not JSON)."""
        request = urllib.request.Request(self._base + path, data=body)
        if body is not None:
            request.add_header("Content-Type", "application/json")
        if self._token:
            request.add_header("Authorization", f"Bearer {self._token}")
        try:
            response = self._opener.open(request, timeout=self._timeout)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            raw = response.read()
        try:
            return response.status, response.headers, json.loads(raw)
        except ValueError:
            return response.status, response.headers, None

    def _raw(self, path: str, **query: int | str | None) -> dict[str, Any]:
        search = urlencode({key: value for key, value in query.items() if value is not None})
        status, headers, body = self._request(f"{path}?{search}" if search else path)
        if status >= 300:
            raise _api_error(status, headers, body)
        if not isinstance(body, dict):
            raise NodeApiError(status, "BAD_RESPONSE", "the node did not answer with a JSON object")
        return body

    def _data(self, path: str, **query: int | str | None) -> dict[str, Any]:
        body = self._raw(path, **query)
        if body.get("ok") is not True or not isinstance(body.get("data"), dict):
            raise NodeApiError(200, "BAD_RESPONSE", "the node answered without data")
        return cast("dict[str, Any]", body["data"])


def _node_url(text: str) -> SplitResult:
    try:
        url = urlsplit(text)
        host, _ = url.hostname, url.port
    except ValueError:
        raise ValueError("base_url is not an address") from None  # the library's error would repeat it
    if url.scheme not in ("http", "https") or not host:
        raise ValueError("base_url must be an http or https address")
    if "@" in url.netloc:
        raise ValueError("base_url must not hold a user name or password")
    if "?" in text or "#" in text:
        raise ValueError("base_url must not hold a query or fragment")
    return url


def _node_integer(value: object, name: str) -> int:
    """An amount or nonce as the node writes them. An empty one is an error, never 0."""
    number = exact_integer(value)
    if number is None:
        raise NodeApiError(200, "BAD_RESPONSE", f"the node sent no usable {name}")
    return number


def _token_refused(error: BaseException | None) -> bool:
    """Asking again would get the same answer."""
    return isinstance(error, NodeApiError) and error.status in (401, 403)


def _part(value: str) -> str:
    return escape(value, safe="")


def _bare(value: str) -> str:
    return value.removeprefix("0x").lower()


def _api_error(status: int, headers: Any, body: Any) -> NodeApiError:
    error = body.get("error") if isinstance(body, dict) else None
    error = error if isinstance(error, dict) else {}
    code = error.get("code") or ("NOT_FOUND" if status == 404 else "HTTP_ERROR")
    return NodeApiError(status, str(code), str(error.get("message") or "request refused"), headers.get("X-Request-Id"))
