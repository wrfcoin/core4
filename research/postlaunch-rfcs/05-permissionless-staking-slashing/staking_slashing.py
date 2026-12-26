"""Deterministic stake/bond-weighted committee, delegation, unbonding & slashing prototype."""

from __future__ import annotations

import dataclasses
from typing import Dict, List, Tuple

BPS = 10_000
MAX_COMMISSION_BPS = 2_000
EQUIVOCATION_SLASH_BPS = 500   # 5%
DOWNTIME_SLASH_BPS = 50        # 0.5%
MIN_SELF_BOND = 1_000
UNBONDING_BLOCKS = 100
JAIL_DURATION_DOWNTIME = 20
JAIL_DURATION_EQUIVOCATION = 200


@dataclasses.dataclass
class UnbondingEntry:
    delegator: str
    shares: int
    original_amount: int
    effective_stake_at_start: int
    unlock_height: int
    slashed_amount: int = 0


@dataclasses.dataclass
class Validator:
    operator_id: str
    commission_bps: int
    dual_role: bool
    total_stake: int = 0
    total_shares: int = 0
    self_bond_shares: int = 0
    shares_by_delegator: Dict[str, int] = dataclasses.field(default_factory=dict)
    unbonding: List[UnbondingEntry] = dataclasses.field(default_factory=list)
    jailed_until: int = 0
    missed_blocks: int = 0
    slashed_burn_total: int = 0

    def __post_init__(self) -> None:
        if not (0 <= self.commission_bps <= MAX_COMMISSION_BPS):
            raise ValueError("commission_bps out of range")

    def delegate(self, delegator: str, amount: int) -> int:
        if amount <= 0:
            raise ValueError("delegation amount must be positive")
        if self.total_shares == 0 or self.total_stake == 0:
            new_shares = amount
        else:
            new_shares = (amount * self.total_shares) // self.total_stake
        if new_shares == 0:
            raise ValueError("amount too small for 1 share")
        self.total_stake += amount
        self.total_shares += new_shares
        self.shares_by_delegator[delegator] = self.shares_by_delegator.get(delegator, 0) + new_shares
        if delegator == self.operator_id:
            self.self_bond_shares += new_shares
        return new_shares

    def stake_of(self, delegator: str) -> int:
        s = self.shares_by_delegator.get(delegator, 0)
        if s == 0 or self.total_shares == 0:
            return 0
        return (s * self.total_stake) // self.total_shares

    def self_bond(self) -> int:
        return self.stake_of(self.operator_id)

    def start_unbond(self, delegator: str, shares: int, height: int) -> UnbondingEntry:
        have = self.shares_by_delegator.get(delegator, 0)
        if shares <= 0 or shares > have:
            raise ValueError("insufficient shares to unbond")
        amount = (shares * self.total_stake) // self.total_shares
        self.shares_by_delegator[delegator] = have - shares
        if delegator == self.operator_id:
            self.self_bond_shares -= shares
        self.total_shares -= shares
        self.total_stake -= amount
        entry = UnbondingEntry(
            delegator=delegator,
            shares=shares,
            original_amount=amount,
            effective_stake_at_start=amount,
            unlock_height=height + UNBONDING_BLOCKS,
        )
        self.unbonding.append(entry)
        return entry

    def claim_unbonded(self, delegator: str, height: int) -> int:
        paid = 0
        keep: List[UnbondingEntry] = []
        for entry in self.unbonding:
            if entry.delegator == delegator and height >= entry.unlock_height:
                paid += entry.original_amount - entry.slashed_amount
            else:
                keep.append(entry)
        self.unbonding = keep
        return paid

    def distribute_reward(self, reward: int) -> int:
        """Applies commission to operator, compounds remainder across all active shares."""
        if reward <= 0 or self.total_shares == 0:
            return 0
        commission = (reward * self.commission_bps) // BPS
        pool = reward - commission
        self.total_stake += pool
        return commission

    def slash(self, bps: int, height: int, is_equivocation: bool) -> int:
        """Slashes active stake AND pending unbonding balances (anti-dodge rule)."""
        if not (0 < bps <= BPS):
            raise ValueError("invalid slash bps")
        active_cut = (self.total_stake * bps) // BPS
        self.total_stake -= active_cut
        # Aggregate eligible pending exposure PER DELEGATOR first so splitting a
        # withdrawal into multiple entries never changes individual slash liability.
        pending = [e for e in self.unbonding if height < e.unlock_height and (e.original_amount - e.slashed_amount) > 0]
        pool_total = sum(e.original_amount - e.slashed_amount for e in pending)
        target_unbond_cut = (pool_total * bps + BPS - 1) // BPS if pool_total > 0 else 0
        unbond_cut = 0
        if pool_total > 0 and target_unbond_cut > 0:
            by_del: Dict[str, List[UnbondingEntry]] = {}
            for entry in pending:
                by_del.setdefault(entry.delegator, []).append(entry)
            del_totals: List[Tuple[str, int, int, int]] = []
            assigned = 0
            for delegator in sorted(by_del.keys()):
                del_rem = sum(e.original_amount - e.slashed_amount for e in by_del[delegator])
                num = del_rem * target_unbond_cut
                base = min(del_rem, num // pool_total)
                frac = num % pool_total
                del_totals.append((delegator, del_rem, base, frac))
                assigned += base
            leftover = target_unbond_cut - assigned
            order = sorted(range(len(del_totals)), key=lambda i: (-del_totals[i][3], del_totals[i][0]))
            extras: Dict[str, int] = {}
            for i in order:
                if leftover <= 0:
                    break
                delegator, del_rem, base, _ = del_totals[i]
                if base < del_rem:
                    extras[delegator] = 1
                    leftover -= 1
            for delegator, _, base, _ in del_totals:
                del_cut = base + extras.get(delegator, 0)
                rem_del_cut = del_cut
                for entry in sorted(by_del[delegator], key=lambda e: (e.unlock_height, e.original_amount - e.slashed_amount)):
                    if rem_del_cut <= 0:
                        break
                    erem = entry.original_amount - entry.slashed_amount
                    ecut = min(erem, rem_del_cut)
                    entry.slashed_amount += ecut
                    rem_del_cut -= ecut
                    unbond_cut += ecut
        total_burned = active_cut + unbond_cut
        self.slashed_burn_total += total_burned
        duration = JAIL_DURATION_EQUIVOCATION if is_equivocation else JAIL_DURATION_DOWNTIME
        self.jailed_until = max(self.jailed_until, height + duration)
        return total_burned

    def can_unjail(self, height: int) -> bool:
        return height >= self.jailed_until and self.self_bond() >= MIN_SELF_BOND

    def eligible(self, height: int) -> bool:
        return height >= self.jailed_until and self.self_bond() >= MIN_SELF_BOND


class StakingRegistry:
    def __init__(self, max_committee: int = 4) -> None:
        self.max_committee = max_committee
        self.validators: Dict[str, Validator] = {}
        self.burned_from_slashing: int = 0

    def register(self, operator_id: str, self_bond: int, commission_bps: int = 500, dual_role: bool = False) -> Validator:
        if operator_id in self.validators:
            raise ValueError("duplicate operator")
        if self_bond < MIN_SELF_BOND:
            raise ValueError("self_bond below MIN_SELF_BOND")
        v = Validator(operator_id=operator_id, commission_bps=commission_bps, dual_role=dual_role)
        v.delegate(operator_id, self_bond)
        self.validators[operator_id] = v
        return v

    def select_committee(self, height: int, dual_role_only: bool = False) -> List[Validator]:
        cands = [
            v
            for v in self.validators.values()
            if v.eligible(height) and (not dual_role_only or v.dual_role)
        ]
        cands.sort(key=lambda v: (-v.total_stake, v.operator_id))
        return cands[: self.max_committee]

    def slash_operator(self, operator_id: str, height: int, is_equivocation: bool) -> int:
        v = self.validators[operator_id]
        bps = EQUIVOCATION_SLASH_BPS if is_equivocation else DOWNTIME_SLASH_BPS
        burned = v.slash(bps, height, is_equivocation=is_equivocation)
        self.burned_from_slashing += burned
        return burned
