"""Atomic batch micro-payouts, signed intents, and 3-lane local fee market prototype."""

from __future__ import annotations

import dataclasses
import hashlib
import json
from typing import Dict, List, Sequence, Set, Tuple

BASE_FEE_MIN = 10
LANE_CAPS: Dict[str, int] = {
    "transfer": 1_000,
    "station_data": 2_000,
    "forecast_commit": 1_500,
}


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
        # Validate ALL lanes before mutating any lane fee (atomic update).
        next_fees: Dict[str, int] = {}
        for lane, cap in LANE_CAPS.items():
            used = usage.get(lane, 0)
            if used < 0 or used > cap:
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
        self.used_nonces: Set[Tuple[str, int]] = set()

    def apply_atomic_batch(
        self,
        payer: str,
        payouts: Sequence[Tuple[str, int]],
        *,
        batch_nonce: int | None = None,
    ) -> str:
        """All-or-nothing batch settlement returning a canonical SHA-256 batch root."""
        if not payouts:
            raise ValueError("empty batch")
        if batch_nonce is not None:
            bkey = (payer, batch_nonce)
            if bkey in self.used_nonces:
                raise ValueError("replayed batch nonce")
        total = 0
        for rcpt, amt in payouts:
            if not rcpt or amt <= 0:
                raise ValueError("invalid payout row")
            total += amt
        if self.balances.get(payer, 0) < total:
            raise ValueError("insufficient payer balance — entire batch rolled back")

        if batch_nonce is not None:
            self.used_nonces.add((payer, batch_nonce))
        self.balances[payer] -= total
        for rcpt, amt in payouts:
            self.balances[rcpt] = self.balances.get(rcpt, 0) + amt

        canonical = json.dumps(
            {"payer": payer, "batch_nonce": batch_nonce, "payouts": sorted(payouts)},
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        return hashlib.sha256(b"wrfcoin.batch_payout.v1|" + canonical).hexdigest()

    def fill_intent(self, intent: IntentOrder, solver: str, actual_receive: int, height: int) -> None:
        if intent.pay_amount <= 0 or intent.min_receive <= 0 or actual_receive <= 0:
            raise ValueError("intent amounts must be strictly positive")
        if height > intent.deadline_height:
            raise TimeoutError("intent expired")
        if actual_receive < intent.min_receive:
            raise ValueError("solver output below min_receive")
        nkey = (intent.sender, intent.nonce)
        if nkey in self.used_nonces:
            raise ValueError("replayed intent nonce")
        if self.balances.get(intent.sender, 0) < intent.pay_amount:
            raise ValueError("insufficient sender balance")
        if self.balances.get(solver, 0) < actual_receive:
            raise ValueError("insufficient solver inventory")

        self.used_nonces.add(nkey)
        self.balances[intent.sender] -= intent.pay_amount
        self.balances[solver] += intent.pay_amount
        self.balances[solver] -= actual_receive
        self.balances[intent.sender] += actual_receive
