"""Exact-integer EIP-1559 + isolated lanes + WRFCoin MAINNET_EMISSION.md simulator."""

from __future__ import annotations

import dataclasses
from typing import Dict, List, Tuple

BASE_UNIT = 100_000_000  # 1 WRF
SUPPLY_CAP = 21_000_000 * BASE_UNIT  # C = 2,100,000,000,000,000
ANNUAL_RATE_NUM = 1_753_200
ANNUAL_RATE_DEN = 21_000_000 * 31_557_600  # 365.25 days

BASE_FEE_MAX_CHANGE_DENOM = 8
MIN_BASE_FEE = 10  # base units per verify unit (10 * 100 units = 0.00001 WRF)
TRANSFER_LANE_MAX_UNITS = 1_000
DATA_LANE_MAX_UNITS = 2_000

TARGET_SECOND_TIERS: Tuple[Tuple[int, int], ...] = (
    (10_000_000, 1),
    (5_000_000, 5),
    (1_000_000, 15),
    (500_000, 30),
    (100_000, 120),
    (25_000, 600),
    (5_000, 3_600),
    (1_000, 7_200),
    (1, 14_400),
)


def target_seconds(height: int) -> int:
    for start, secs in TARGET_SECOND_TIERS:
        if height >= start:
            return secs
    return 14_400


def emission_rate(available: int, height: int) -> int:
    if available <= 0:
        return 0
    return (available * ANNUAL_RATE_NUM * target_seconds(height)) // ANNUAL_RATE_DEN


def next_base_fee(current_fee: int, used_units: int, max_units: int, min_fee: int = MIN_BASE_FEE) -> int:
    if max_units <= 0:
        raise ValueError("max_units must be positive")
    if used_units < 0 or used_units > max_units:
        raise ValueError("used_units out of lane bounds")
    target = max_units // 2
    if used_units == target:
        return max(min_fee, current_fee)
    if used_units > target:
        delta = used_units - target
        increase = max((current_fee * delta) // target // BASE_FEE_MAX_CHANGE_DENOM, 1)
        return max(min_fee, current_fee + increase)
    delta = target - used_units
    decrease = (current_fee * delta) // target // BASE_FEE_MAX_CHANGE_DENOM
    return max(min_fee, current_fee - decrease)


@dataclasses.dataclass
class SupplyState:
    minted: int = 0   # M (includes reissues)
    burned: int = 0   # B (irrevocable base-fee burns)
    reissued: int = 0  # R (burn-funded subset of M)
    node_reserves: int = 0  # N
    burn_reserves: int = 0  # T

    @property
    def in_existence(self) -> int:
        return self.minted - self.burned

    @property
    def first_available(self) -> int:
        return SUPPLY_CAP - (self.minted - self.reissued) - (self.node_reserves - self.burn_reserves)

    @property
    def burn_available(self) -> int:
        return self.burned - self.reissued - self.burn_reserves

    def assert_invariants(self) -> None:
        assert self.minted >= self.burned >= 0
        assert self.in_existence <= SUPPLY_CAP, f"cap breached: {self.in_existence} > {SUPPLY_CAP}"
        assert self.reissued + self.burn_reserves <= self.burned
        assert self.first_available >= 0
        assert self.burn_available >= 0
        total = self.in_existence + self.node_reserves + self.first_available + self.burn_available
        assert total == SUPPLY_CAP, f"conservation violated: {total} != {SUPPLY_CAP}"


@dataclasses.dataclass
class PaymasterPool:
    deposit: int
    max_per_epoch: int
    used_this_epoch: int = 0

    def sponsor(self, base_fee_cost: int) -> bool:
        if base_fee_cost <= 0:
            return True
        if self.used_this_epoch + 1 > self.max_per_epoch:
            return False
        if self.deposit < base_fee_cost:
            return False
        self.deposit -= base_fee_cost
        self.used_this_epoch += 1
        return True

    def reset_epoch(self) -> None:
        self.used_this_epoch = 0


@dataclasses.dataclass
class BlockResult:
    height: int
    transfer_fee: int
    data_fee: int
    burned_this_block: int
    priority_tips_to_producer: int
    minted_this_block: int
    reissued_this_block: int
    tail_budget: int
    first_budget: int


class FeeMarketSim:
    def __init__(self, initial_supply: SupplyState | None = None) -> None:
        self.supply = initial_supply if initial_supply is not None else SupplyState()
        self.transfer_fee = MIN_BASE_FEE
        self.data_fee = MIN_BASE_FEE
        self.producer_tips_total = 0
        self.history: List[BlockResult] = []
        self.supply.assert_invariants()

    def step(
        self,
        height: int,
        transfer_units: int,
        data_units: int,
        earned_reward_demand: int,
        paymaster: PaymasterPool | None = None,
        sponsored_data_units: int = 0,
        priority_tips: int = 0,
    ) -> BlockResult:
        # 0. Validate ALL inputs BEFORE mutating any state or fee.
        if transfer_units < 0 or transfer_units > TRANSFER_LANE_MAX_UNITS:
            raise ValueError(f"invalid transfer_units: {transfer_units}")
        if data_units < 0 or data_units > DATA_LANE_MAX_UNITS:
            raise ValueError(f"invalid data_units: {data_units}")
        if earned_reward_demand < 0 or sponsored_data_units < 0 or sponsored_data_units > data_units or priority_tips < 0:
            raise ValueError("negative or out-of-range block parameters")

        # 1. Opening budgets (fixed for the block, per MAINNET_EMISSION.md)
        first_budget = emission_rate(self.supply.first_available, height)
        tail_budget = emission_rate(self.supply.burn_available, height)

        # 2. Optional paymaster pays burned base fee for sponsored data units (bounded!)
        paid_data_units = data_units
        if paymaster is not None and sponsored_data_units > 0:
            sponsored_cost = sponsored_data_units * self.data_fee
            if not paymaster.sponsor(sponsored_cost):
                paid_data_units = max(0, data_units - sponsored_data_units)

        # 3. Burn base fees in both isolated lanes; optional priority tip goes to producer (not burned, no supply mint!)
        burned = transfer_units * self.transfer_fee + paid_data_units * self.data_fee
        # Only burn coins that actually exist
        burned = min(burned, self.supply.in_existence)
        self.supply.burned += burned
        self.producer_tips_total += max(0, priority_tips)

        # 4. Realize earned reward: drain tail_budget FIRST, then first_budget
        realized = min(earned_reward_demand, tail_budget + first_budget)
        from_tail = min(realized, tail_budget)
        self.supply.minted += realized
        self.supply.reissued += from_tail
        self.supply.assert_invariants()

        # 5. Update isolated EIP-1559 base fees for NEXT block
        cur_t, cur_d = self.transfer_fee, self.data_fee
        self.transfer_fee = next_base_fee(self.transfer_fee, transfer_units, TRANSFER_LANE_MAX_UNITS)
        self.data_fee = next_base_fee(self.data_fee, paid_data_units, DATA_LANE_MAX_UNITS)

        res = BlockResult(
            height=height,
            transfer_fee=cur_t,
            data_fee=cur_d,
            burned_this_block=burned,
            priority_tips_to_producer=max(0, priority_tips),
            minted_this_block=realized,
            reissued_this_block=from_tail,
            tail_budget=tail_budget,
            first_budget=first_budget,
        )
        self.history.append(res)
        return res


def run_summary() -> Dict[str, int]:
    sim = FeeMarketSim()
    # Calm warmup, then weather burst, then transfer spam
    for h in range(1, 51):
        t_u = 1_000 if 30 <= h <= 45 else 200
        d_u = 2_000 if 15 <= h <= 25 else 500
        sim.step(h, t_u, d_u, earned_reward_demand=50 * BASE_UNIT)
    return {
        "minted": sim.supply.minted,
        "burned": sim.supply.burned,
        "reissued": sim.supply.reissued,
        "transfer_fee_end": sim.transfer_fee,
        "data_fee_end": sim.data_fee,
    }


if __name__ == "__main__":
    print(run_summary())
