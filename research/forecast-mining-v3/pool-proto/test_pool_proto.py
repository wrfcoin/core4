#!/usr/bin/env python3
"""Unit tests for all four distributed home-GPU pool prototypes."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

BASE = Path(__file__).resolve().parent
sys.path.insert(0, str(BASE))
sys.path.insert(0, str(BASE.parent / "compute-worker"))

import diloco_trainer  # noqa: E402
import diversity_pool  # noqa: E402
import super_ensemble  # noqa: E402
import tile_sharding  # noqa: E402
import farm_queue  # noqa: E402

SAMPLE_JOB = BASE.parent / "compute-worker" / "sample_job.json"


class PoolPrototypesTests(unittest.TestCase):
    def test_super_ensemble_catches_poisoned_rig_and_pays_honest(self) -> None:
        rows = [
            super_ensemble.run_perturbed_member("cyc-1", "35.0,-97.6", 6, "wind_speed_10m", m, f"rig-{m % 4}", 1200, 250)
            for m in range(16)
        ]
        # Clean spot-check passes on member 0 (rig-0).
        rows.append(
            super_ensemble.run_perturbed_member("cyc-1", "35.0,-97.6", 6, "wind_speed_10m", 0, "checker-1", 1200, 250, is_spot_check=True)
        )
        # Poison rig-1 on member 1, caught by checker-2.
        rows = [
            super_ensemble.run_perturbed_member("cyc-1", "35.0,-97.6", 6, "wind_speed_10m", 1, "rig-1", 1200, 250, poison_offset=999)
            if r.member_id == 1
            else r
            for r in rows
        ]
        rows.append(
            super_ensemble.run_perturbed_member("cyc-1", "35.0,-97.6", 6, "wind_speed_10m", 1, "checker-2", 1200, 250, is_spot_check=True)
        )
        out = super_ensemble.aggregate_super_ensemble(rows)
        self.assertEqual(out["spot_checks_passed"], 1)
        self.assertEqual(out["spot_checks_failed"], 1)
        self.assertIn("rig-1", out["quarantined_rigs"])
        self.assertNotIn("rig-1", out["payouts"])
        self.assertLessEqual(out["p10"], out["p50"])
        self.assertLessEqual(out["p50"], out["p90"])

    def test_tile_sharding_merge_is_order_independent_and_rejects_gaps(self) -> None:
        job = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shards = tile_sharding.split_job_into_tile_shards(job, root / "shards")
            self.assertEqual(len(shards), 4)
            q = farm_queue.FarmQueue(lease_secs=60.0)
            for sp in shards:
                q.enqueue(sp)
            done = []
            for i in range(4):
                rig = f"rig-{i % 2}"
                res = q.run_next(rig, root / "out", f"s{i}", ensemble_members=8)
                done.append((rig, Path(res["artifact_path"])))
            forward = tile_sharding.merge_tile_artifacts(job, done)
            reverse = tile_sharding.merge_tile_artifacts(job, list(reversed(done)))
            self.assertEqual(forward["merged_sha256"], reverse["merged_sha256"])
            self.assertEqual(forward["entry_count"], 16)
            with self.assertRaisesRegex(ValueError, "missing"):
                tile_sharding.merge_tile_artifacts(job, done[:-1])

    def test_diloco_converges_with_massive_bandwidth_reduction(self) -> None:
        res = diloco_trainer.run_diloco_training(num_workers=4, outer_rounds=8, local_steps=50)
        self.assertLess(res["final_holdout_mse"], res["initial_holdout_mse"] * 0.1)
        self.assertGreaterEqual(res["bandwidth_reduction_x"], 90.0)

    def test_diversity_pool_beats_solo_and_zeroes_clone_marginal(self) -> None:
        res = diversity_pool.run_diversity_pool_demo()
        self.assertEqual(res["unique_families"], 3)
        self.assertTrue(res["pool_beats_best_solo"])
        by_name = {r["model"]: r for r in res["models"]}
        self.assertEqual(by_name["analog_search"]["clone_group_size"], 2)
        self.assertEqual(by_name["analog_search"]["marginal_gain_scaled"], 0)
        self.assertEqual(by_name["analog_clone"]["marginal_gain_scaled"], 0)


if __name__ == "__main__":
    unittest.main()
