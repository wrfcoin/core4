#!/usr/bin/env python3
"""1. Super-Ensemble Pooling prototype (stdlib only).

Splits one forecast cycle into N independent perturbed members so home GPUs
each run 1-2 members with tiny uploads, then aggregates them into ONE compact
p10/p50/p90 artifact with spot-check auditing and pro-rata payout shares.
"""
from __future__ import annotations

import hashlib
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "compute-worker"))
import worker  # noqa: E402


@dataclass(frozen=True)
class MemberResult:
    member_id: int
    rig_id: str
    perturbation_seed: str
    value: int  # 0.01 physical units (integer)
    is_spot_check: bool = False

    @property
    def digest(self) -> str:
        raw = f"{self.member_id}:{self.perturbation_seed}:{self.value}".encode("utf-8")
        return hashlib.sha256(raw).hexdigest()


def run_perturbed_member(
    job_id: str,
    tile: str,
    lead_h: int,
    variable: str,
    member_id: int,
    rig_id: str,
    base_value: int,
    spread: int,
    *,
    is_spot_check: bool = False,
    poison_offset: int = 0,
) -> MemberResult:
    seed = hashlib.sha256(f"{job_id}|{tile}|h{lead_h}|{variable}|m{member_id}".encode("utf-8")).hexdigest()[:16]
    # Symmetric integer perturbation around base_value.
    val_u = int.from_bytes(hashlib.sha256(seed.encode("utf-8")).digest()[:8], "big")
    delta = (val_u % (2 * spread + 1)) - spread
    value = base_value + delta + poison_offset
    return MemberResult(
        member_id=member_id,
        rig_id=rig_id,
        perturbation_seed=seed,
        value=value,
        is_spot_check=is_spot_check,
    )


def aggregate_super_ensemble(
    results: list[MemberResult],
    *,
    total_pool_reward_units: int = 100_000,
) -> dict[str, Any]:
    """Audit spot checks, quarantine failing rigs, emit combined p10/p50/p90 and shares."""
    by_member: dict[int, list[MemberResult]] = {}
    for r in results:
        by_member.setdefault(r.member_id, []).append(r)

    flagged_rigs: set[str] = set()
    spot_checks_passed = 0
    spot_checks_failed = 0
    accepted: list[MemberResult] = []

    for mid in sorted(by_member):
        group = by_member[mid]
        if len(group) >= 2:
            # Spot-check comparison: primary vs independent checker.
            primary = next((x for x in group if not x.is_spot_check), group[0])
            checker = next((x for x in group if x.is_spot_check and x.rig_id != primary.rig_id), None)
            if checker is not None:
                if primary.value == checker.value:
                    spot_checks_passed += 1
                    accepted.append(primary)
                else:
                    spot_checks_failed += 1
                    # Quarantine both until arbitration (fail-closed; never silently accept poisoned output).
                    flagged_rigs.add(primary.rig_id)
                    flagged_rigs.add(checker.rig_id)
                continue
        accepted.append(group[0])

    # Drop ALL outputs from any flagged rig (not just the single caught member).
    clean = [r for r in accepted if r.rig_id not in flagged_rigs]
    if len(clean) < 3:
        raise ValueError("insufficient clean ensemble members after spot-check audit")

    values = sorted(r.value for r in clean)
    n = len(values)
    p10 = values[(n - 1) * 10 // 100]
    p50 = values[(n - 1) * 50 // 100]
    p90 = values[(n - 1) * 90 // 100]
    assert p10 <= p50 <= p90

    # Pro-rata payout across UNIQUE (rig_id, member_id, is_spot_check) contributions
    # so duplicate submissions cannot inflate payout shares.
    credit_counts: dict[str, int] = {}
    seen_credits: set[tuple[str, int, bool]] = set()
    for r in results:
        if r.rig_id in flagged_rigs:
            continue
        ck = (r.rig_id, r.member_id, r.is_spot_check)
        if ck in seen_credits:
            continue
        seen_credits.add(ck)
        credit_counts[r.rig_id] = credit_counts.get(r.rig_id, 0) + 1
    total_credits = sum(credit_counts.values())
    payouts = {
        rig: (total_pool_reward_units * count) // total_credits
        for rig, count in sorted(credit_counts.items())
    }
    artifact_bytes = worker.canonical_json({"members": n, "p10": p10, "p50": p50, "p90": p90})
    return {
        "clean_members": n,
        "p10": p10,
        "p50": p50,
        "p90": p90,
        "spot_checks_passed": spot_checks_passed,
        "spot_checks_failed": spot_checks_failed,
        "quarantined_rigs": sorted(flagged_rigs),
        "artifact_sha256": worker.sha256_hex(artifact_bytes),
        "payouts": payouts,
    }


if __name__ == "__main__":
    # Demo: 20 perturbed members across 5 home rigs, plus 2 spot-checks.
    rows = []
    for m in range(20):
        rows.append(run_perturbed_member("demo-cycle", "35.0,-97.6", 6, "wind_speed_10m", m, f"rig-{m % 5}", 1200, 300))
    for m in (0, 5):
        rows.append(run_perturbed_member("demo-cycle", "35.0,-97.6", 6, "wind_speed_10m", m, "checker-rig", 1200, 300, is_spot_check=True))
    print(json.dumps(aggregate_super_ensemble(rows), indent=2, sort_keys=True))
