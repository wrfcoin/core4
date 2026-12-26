#!/usr/bin/env python3
"""Vectorized CPU baseline benchmark for Forecast Mining v3 (uses numpy if present).

Runs a large multi-member analog/ensemble bias-correction & quantile batch
matching `worker.py`'s exact integer unit convention (0.01 m/s wind speed) and
reports throughput (tiles/sec, member-evals/sec, elapsed ms) + SHA-256 digest.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import time

import numpy as np


def run_numpy_bench(*, tiles: int = 500, members: int = 1000, leads: int = 16, batches: int = 10) -> dict:
    rng = np.random.default_rng(20261220)
    # Synthetic forecast ensemble errors (int32, 0.01 m/s units) — representative
    # of a 500-airport x 1000-member x 16-lead cycle run across multiple batches.
    total_evals = tiles * members * leads * batches
    t0 = time.perf_counter()

    # Fixed historical analog bank (500 sites x 2048 days, 0.01 m/s).
    hist_err = rng.integers(-600, 601, size=(tiles, 2048), dtype=np.int32)
    base_fcst = rng.integers(500, 2200, size=(tiles, leads), dtype=np.int32)

    quantiles_accum = np.zeros((tiles, leads, 3), dtype=np.int64)
    for b in range(batches):
        # Gather deterministic analog perturbations and compute integer quantiles.
        idx = rng.integers(0, 2048, size=(members,), dtype=np.int32)
        ens = base_fcst[:, :, None] + hist_err[:, idx][:, None, :]  # (tiles, leads, members)
        ens = np.maximum(0, ens)
        ens.sort(axis=2)
        p10 = ens[:, :, max(0, (members - 1) * 10 // 100)]
        p50 = ens[:, :, (members - 1) * 50 // 100]
        p90 = ens[:, :, min(members - 1, (members - 1) * 90 // 100)]
        quantiles_accum[:, :, 0] += p10
        quantiles_accum[:, :, 1] += p50
        quantiles_accum[:, :, 2] += p90

    quantiles_avg = (quantiles_accum // batches).astype(np.int32)
    elapsed = time.perf_counter() - t0
    assert bool(np.all(quantiles_avg[:, :, 0] <= quantiles_avg[:, :, 1]))
    assert bool(np.all(quantiles_avg[:, :, 1] <= quantiles_avg[:, :, 2]))
    digest = hashlib.sha256(quantiles_avg.tobytes()).hexdigest()

    return {
        "backend": f"cpu-numpy-{np.__version__}",
        "tiles": tiles,
        "members": members,
        "leads": leads,
        "batches": batches,
        "total_member_evaluations": int(total_evals),
        "elapsed_secs": round(elapsed, 3),
        "member_evals_per_sec": round(total_evals / max(1e-6, elapsed)),
        "artifact_sha256": digest,
        "sample_tile0_lead0_p10_p50_p90": quantiles_avg[0, 0].tolist(),
    }


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--tiles", type=int, default=500)
    p.add_argument("--members", type=int, default=512)
    p.add_argument("--leads", type=int, default=8)
    p.add_argument("--batches", type=int, default=10)
    args = p.parse_args()
    print(json.dumps(run_numpy_bench(tiles=args.tiles, members=args.members, leads=args.leads, batches=args.batches), indent=2))


if __name__ == "__main__":
    main()
