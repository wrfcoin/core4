"""Deterministic, fuel-metered WVM host-function sandbox prototype.

Models the exact execution boundary a `wasmi` WRFCoin Virtual Machine provides:
- Deterministic fuel metering with atomic rollback on out-of-fuel / trap.
- Per-contract isolated storage & reentrancy lock.
- Native weather-obs reads (block-height freshness), exact integer CRPS scoring,
  and PQ signature fuel pricing (`0x10`, `0x11`, `0x14`).
"""

from __future__ import annotations

import copy
import dataclasses
from typing import Callable, Dict, Set, Tuple

FUEL_STORAGE_GET = 20
FUEL_STORAGE_PUT = 50
FUEL_READ_OBS = 100
FUEL_SCORE_CRPS = 40
FUEL_TRANSFER_ESCROW = 80
FUEL_PQ_VERIFY: Dict[int, int] = {
    # Pure WVM identifiers aligned with wvm/src/lib.rs (provisional pending benchmarks).
    # Native hybrid tags (0x10, 0x11, 0x14) require dual verification in native core4.
    0x12: 600,    # pure ML-DSA-65
    0x13: 900,    # pure ML-DSA-87
    0xF4: 20_100, # experimental pure SLH-DSA-192s
}


class OutOfFuel(Exception):
    pass


class ReentrancyBlocked(Exception):
    pass


class HostTrap(Exception):
    pass


@dataclasses.dataclass(frozen=True)
class AttestedObs:
    station_id: str
    height: int
    wind_cm_s: int
    temp_c_x100: int


@dataclasses.dataclass
class ChainWorld:
    height: int
    balances: Dict[str, int]
    storage: Dict[Tuple[str, str], str] = dataclasses.field(default_factory=dict)
    observations: Dict[str, AttestedObs] = dataclasses.field(default_factory=dict)


I64_MIN = -(1 << 63)
I64_MAX = (1 << 63) - 1


class WvmHostContext:
    def __init__(
        self,
        world: ChainWorld,
        contract_id: str,
        fuel_limit: int,
        *,
        active_lock: Set[str] | None = None,
    ) -> None:
        if fuel_limit <= 0:
            raise ValueError("fuel_limit must be positive")
        self._world = world
        self.contract_id = contract_id
        self.fuel_limit = fuel_limit
        self.fuel_used = 0
        # Share the active call-frame lock set across nested execution contexts.
        self._active_lock: Set[str] = active_lock if active_lock is not None else set()

    def _charge(self, cost: int) -> None:
        if self.fuel_used + cost > self.fuel_limit:
            raise OutOfFuel(f"fuel exhausted: {self.fuel_used + cost} > {self.fuel_limit}")
        self.fuel_used += cost

    def storage_get(self, key: str) -> str | None:
        self._charge(FUEL_STORAGE_GET)
        return self._world.storage.get((self.contract_id, key))

    def storage_put(self, key: str, value: str) -> None:
        self._charge(FUEL_STORAGE_PUT)
        self._world.storage[(self.contract_id, key)] = value

    def read_attested_obs(self, station_id: str, max_age_blocks: int) -> AttestedObs:
        self._charge(FUEL_READ_OBS)
        obs = self._world.observations.get(station_id)
        if obs is None:
            raise HostTrap(f"no attested observation for {station_id}")
        if obs.height > self._world.height:
            raise HostTrap(f"future observation for {station_id}: {obs.height} > {self._world.height}")
        if self._world.height - obs.height > max_age_blocks:
            raise HostTrap(f"stale observation for {station_id}: age > {max_age_blocks} blocks")
        return obs

    def score_crps_i128(self, obs: int, p10: int, p50: int, p90: int) -> int:
        self._charge(FUEL_SCORE_CRPS)
        if not (p10 <= p50 <= p90):
            raise HostTrap("quantile ordering violated")

        def pinball(q: int, tau: int) -> int:
            d = obs - q
            return d * tau if d >= 0 else -d * (10_000 - tau)

        crps = (pinball(p10, 1_000) + pinball(p50, 5_000) + pinball(p90, 9_000)) // 3
        if crps < I64_MIN or crps > I64_MAX:
            raise HostTrap("crps overflow")
        return crps

    def charge_pq_verify(self, suite_tag: int) -> int:
        cost = FUEL_PQ_VERIFY.get(suite_tag)
        if cost is None:
            raise HostTrap(f"unsupported PQ suite tag 0x{suite_tag:02x}")
        self._charge(cost)
        return cost

    def transfer_escrow(self, to: str, amount: int) -> None:
        self._charge(FUEL_TRANSFER_ESCROW)
        if amount <= 0:
            raise HostTrap("transfer amount must be positive")
        if to == self.contract_id:
            raise HostTrap("self-transfer not allowed")
        have = self._world.balances.get(self.contract_id, 0)
        if have < amount:
            raise HostTrap("insufficient contract escrow")
        self._world.balances[self.contract_id] = have - amount
        self._world.balances[to] = self._world.balances.get(to, 0) + amount

    def enter(self, target_contract: str) -> None:
        if target_contract in self._active_lock:
            raise ReentrancyBlocked(f"reentrancy blocked on {target_contract}")
        self._active_lock.add(target_contract)

    def exit(self, target_contract: str) -> None:
        self._active_lock.discard(target_contract)


def execute_atomic(
    world: ChainWorld,
    contract_id: str,
    fuel_limit: int,
    fn: Callable[[WvmHostContext], object],
    *,
    active_lock: Set[str] | None = None,
) -> tuple[bool, object, int]:
    """Executes contract call atomically; releases lock ONLY if this frame acquired it."""
    snapshot = copy.deepcopy(world)
    ctx = WvmHostContext(world, contract_id, fuel_limit, active_lock=active_lock)
    acquired = False
    try:
        ctx.enter(contract_id)
        acquired = True
        result = fn(ctx)
        return True, result, ctx.fuel_used
    except BaseException as exc:
        world.height = snapshot.height
        world.balances = snapshot.balances
        world.storage = snapshot.storage
        world.observations = snapshot.observations
        if isinstance(exc, (OutOfFuel, ReentrancyBlocked, HostTrap)):
            return False, exc, ctx.fuel_used
        raise
    finally:
        if acquired:
            ctx.exit(contract_id)


def parametric_wind_policy(
    ctx: WvmHostContext,
    station_id: str,
    threshold_cm_s: int,
    beneficiary: str,
    payout: int,
    max_age_blocks: int = 10,
) -> str:
    """Example parametric weather insurance contract running on WVM host calls."""
    if ctx.storage_get("paid") == "1":
        return "ALREADY_PAID"
    obs = ctx.read_attested_obs(station_id, max_age_blocks=max_age_blocks)
    if obs.wind_cm_s < threshold_cm_s:
        return "BELOW_THRESHOLD"
    ctx.storage_put("paid", "1")
    ctx.transfer_escrow(beneficiary, payout)
    return "PAID"
