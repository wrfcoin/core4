#!/usr/bin/env python3
"""4. Multi-Model Diversity Pool prototype (stdlib only).

Combines three genuinely distinct model families running independently on home
rigs (`analog_search`, `surrogate_ml`, `physics_nest_sim`) plus a duplicate
clone of `analog_search`. Scores with exact integer CRPS + leave-one-out
marginal contribution (reusing `compute-worker/worker.py`).
"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "compute-worker"))
import worker  # noqa: E402


def _quantile_set(obs: list[int], offsets: list[tuple[int, int, int]]) -> list[tuple[int, int, int]]:
    out = []
    for y, (d10, d50, d90) in zip(obs, offsets):
        p10, p50, p90 = y + d10, y + d50, y + d90
        assert p10 <= p50 <= p90
        out.append((p10, p50, p90))
    return out


def run_diversity_pool_demo() -> dict[str, Any]:
    # 6 synthetic severe-wind verification targets (0.01 m/s).
    obs = [1650, 1420, 1890, 1120, 1740, 1580]

    # Three distinct model families with complementary biases (errors partially cancel!).
    models: dict[str, list[tuple[int, int, int]]] = {
        "analog_search": _quantile_set(
            obs,
            [(-260, -140, +10), (-220, -110, +40), (-300, -150, +10), (-180, -80, +60), (-250, -130, +20), (-240, -120, +30)],
        ),
        "surrogate_ml": _quantile_set(
            obs,
            [(-40, +130, +280), (-60, +110, +260), (-20, +150, +310), (-90, +90, +220), (-50, +120, +270), (-40, +120, +260)],
        ),
        "physics_nest_sim": _quantile_set(
            obs,
            [(-120, +20, +150), (-160, -30, +110), (-130, +40, +180), (-140, -10, +130), (-110, +30, +160), (-150, -20, +120)],
        ),
        # Duplicate clone copying analog_search byte-for-byte.
        "analog_clone": _quantile_set(
            obs,
            [(-260, -140, +10), (-220, -110, +40), (-300, -150, +10), (-180, -80, +60), (-250, -130, +20), (-240, -120, +30)],
        ),
    }

    names = sorted(models)

    def ensemble_loss(include: list[str]) -> int:
        total = 0
        for i, y in enumerate(obs):
            # Mean quantile across included models (exact integer floor division).
            p10 = sum(models[m][i][0] for m in include) // len(include)
            p50 = sum(models[m][i][1] for m in include) // len(include)
            p90 = sum(models[m][i][2] for m in include) // len(include)
            total += worker.crps_proxy_scaled(y, p10, p50, p90)
        return total // len(obs)

    # Identify exact clones so copies never multiply rewards.
    clone_groups: dict[str, int] = {}
    for a in names:
        clone_groups[a] = sum(1 for b in names if models[a] == models[b])

    # Pool ensemble over unique families only (prevents clone skewing the mean).
    unique_names = []
    seen_preds = set()
    for m in names:
        sig = tuple(models[m])
        if sig not in seen_preds:
            seen_preds.add(sig)
            unique_names.append(m)

    pool_loss = ensemble_loss(unique_names)
    rows = []
    for m in names:
        solo = ensemble_loss([m])
        clones = clone_groups[m]
        if clones > 1:
            marginal = 0
        else:
            without = ensemble_loss([x for x in unique_names if x != m])
            marginal = max(0, without - pool_loss)
        rows.append(
            {
                "model": m,
                "solo_crps_scaled": solo,
                "clone_group_size": clones,
                "marginal_gain_scaled": marginal,
            }
        )

    best_solo = min(r["solo_crps_scaled"] for r in rows)
    return {
        "unique_families": len(unique_names),
        "best_solo_crps_scaled": best_solo,
        "pool_crps_scaled": pool_loss,
        "pool_beats_best_solo": pool_loss < best_solo,
        "models": rows,
    }


if __name__ == "__main__":
    print(json.dumps(run_diversity_pool_demo(), indent=2, sort_keys=True))
