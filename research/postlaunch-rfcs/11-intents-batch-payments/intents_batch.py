"""Atomic batch micro-payouts, signed intents, and 3-lane local fee market prototype."""

from __future__ import annotations

import dataclasses
import hashlib
import json
from typing import Dict, Sequence, Set, Tuple

BASE_FEE_MIN = 10
MAX_AMOUNT = 2_100_000_000_000_000
LANE_CAPS: Dict[str, int] = {
    "transfer": 1_000,
    "station_data": 2_000,
    "forecast_commit": 1_500,
}


def _require_pos_int(val: object, label: str, *, max_val: int = MAX_AMOUNT) -> int:
    if isinstance(val, bool) or not isinstance(val, int) or val <= 0 or val > max_val:
        raise ValueError(f"{label} must be an integer in [1, {max_val}] (got {val!r})")
    return val


def _require_nonneg_int(val: object, label: str) -> int:
    if isinstance(val, bool) or not isinstance(val, int) or val < 0:
        raise ValueError(f"{label} must be a non-negative integer (got {val!r})")
    return val


@dataclasses.dataclass(frozen=True)
class IntentOrder:
    intent_id: str
    sender: str
    nonce: int
    pay_amount: int
    min_receive: int
    deadline_height: int


class LocalFeeScheduler:
    """Three isolated EIP-1559 fee lanes so data bursts never price out wallet transfers."""

    def __init__(self) -> None:
        self.fees: Dict[str, int] = {lane: BASE_FEE_MIN for lane in LANE_CAPS}

    def update(self, usage: Dict[str, int]) -> Dict[str, int]:
        next_fees: Dict[str, int] = {}
        for lane, cap in LANE_CAPS.items():
            used = usage.get(lane, 0)
            if isinstance(used, bool) or not isinstance(used, int) or used < 0 or used > cap:
                raise ValueError(f"invalid usage for lane {lane}")
            target = cap // 2
            cur = self.fees[lane]
            if used > target:
                delta = used - target
                next_fees[lane] = cur + max((cur * delta) // target // 8, 1)
            elif used < target:
                delta = target - used
                next_fees[lane] = max(BASE_FEE_MIN, cur - (cur * delta) // target // 8)
            else:
                next_fees[lane] = cur
        self.fees = next_fees
        return dict(self.fees)


class BatchLedger:
    def __init__(self, balances: Dict[str, int]) -> None:
        self.balances: Dict[str, int] = dict(balances)
        # Separate nonce namespaces so batch nonces and intent nonces never collide.
        self.used_batch_nonces: Set[Tuple[str, int]] = set()
        self.used_intent_nonces: Set[Tuple[str, int]] = set()

    def apply_atomic_batch(
        self,
        payer: str,
        payouts: Sequence[Tuple[str, int]],
        *,
        batch_nonce: int,
    ) -> str:
        """All-or-nothing batch settlement requiring mandatory nonce & pre-commit validation."""
        if not isinstance(payer, str) or not payer or payer.strip() != payer:
            raise ValueError("invalid payer identifier")
        nonce = _require_nonneg_int(batch_nonce, "batch_nonce")
        if not payouts:
            raise ValueError("empty batch")
        bkey = (payer, nonce)
        if bkey in self.used_batch_nonces:
            raise ValueError("replayed batch nonce")

        normalized: list[Tuple[str, int]] = []
        total = 0
        for row in payouts:
            if not isinstance(row, tuple) or len(row) != 2:
                raise ValueError("payout row must be a (recipient, amount) tuple")
            rcpt, amt = row
            if not isinstance(rcpt, str) or not rcpt or rcpt.strip() != rcpt:
                raise ValueError("invalid recipient identifier")
            amt_i = _require_pos_int(amt, "payout amount")
            total += amt_i
            if total > MAX_AMOUNT:
                raise ValueError("batch total exceeds maximum supply bound")
            normalized.append((rcpt, amt_i))

        if self.balances.get(payer, 0) < total:
            raise ValueError("insufficient payer balance — entire batch rolled back")

        # Build commitment BEFORE mutating any state so serialization errors leave ledger untouched.
        canonical = json.dumps(
            {"payer": payer, "batch_nonce": nonce, "payouts": sorted(normalized)},
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        batch_root = hashlib.sha256(b"wrfcoin.batch_payout.v2|" + canonical).hexdigest()

        # Commit atomically
        next_balances = dict(self.balances)
        next_balances[payer] -= total
        for rcpt, amt_i in normalized:
            next_balances[rcpt] = next_balances.get(rcpt, 0) + amt_i
        self.used_batch_nonces.add(bkey)
        self.balances = next_balances
        return batch_root

    def fill_intent(self, intent: IntentOrder, solver: str, actual_receive: int, height: int) -> None:
        _require_pos_int(intent.pay_amount, "pay_amount")
        _require_pos_int(intent.min_receive, "min_receive")
        _require_pos_int(actual_receive, "actual_receive")
        _require_nonneg_int(intent.nonce, "intent.nonce")
        if height > intent.deadline_height:
            raise TimeoutError("intent expired")
        if actual_receive < intent.min_receive:
            raise ValueError("solver output below min_receive")
        nkey = (intent.sender, intent.nonce)
        if nkey in self.used_intent_nonces:
            raise ValueError("replayed intent nonce")
        if self.balances.get(intent.sender, 0) < intent.pay_amount:
            raise ValueError("insufficient sender balance")
        if self.balances.get(solver, 0) < actual_receive:
            raise ValueError("insufficient solver inventory")

        self.used_intent_nonces.add(nkey)
        self.balances[intent.sender] -= intent.pay_amount
        self.balances[solver] += intent.pay_amount
        self.balances[solver] -= actual_receive
        self.balances[intent.sender] += actual_receive
