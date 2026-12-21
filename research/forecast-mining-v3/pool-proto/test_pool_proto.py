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

    def _honest_rows(self, n=5):
        return [
            super_ensemble.run_perturbed_member("cyc-2", "35.0,-97.6", 6, "wind_speed_10m", m, f"rig-{m}", 1200, 250)
            for m in range(n)
        ]

    def test_duplicate_member_entries_earn_no_credit(self) -> None:
        base_rows = self._honest_rows()
        base = super_ensemble.aggregate_super_ensemble(base_rows)
        # Exact idempotent duplicate for the same rig earns no extra credit.
        same_rig_dup = base_rows[2]
        out_same = super_ensemble.aggregate_super_ensemble(base_rows + [same_rig_dup])
        self.assertEqual(out_same["payouts"], base["payouts"])
        self.assertEqual((out_same["p10"], out_same["p50"], out_same["p90"]), (base["p10"], base["p50"], base["p90"]))

        # Identical output under a second primary rig ID is an ambiguous beneficiary
        # and MUST be rejected irrespective of arrival order.
        other_rig_dup = super_ensemble.MemberResult(
            same_rig_dup.member_id, "rig-dup", same_rig_dup.perturbation_seed, same_rig_dup.value, is_spot_check=False
        )
        with self.assertRaisesRegex(ValueError, "AMBIGUOUS_PRIMARY"):
            super_ensemble.aggregate_super_ensemble(base_rows + [other_rig_dup])
        with self.assertRaisesRegex(ValueError, "AMBIGUOUS_PRIMARY"):
            super_ensemble.aggregate_super_ensemble([other_rig_dup] + base_rows)

    def test_non_selected_members_are_refused_when_the_selection_is_known(self) -> None:
        rows = self._honest_rows()
        rows.append(
            super_ensemble.run_perturbed_member("cyc-2", "35.0,-97.6", 6, "wind_speed_10m", 99, "rig-x", 1200, 250)
        )
        with self.assertRaisesRegex(ValueError, "NON_SELECTED_MEMBER"):
            super_ensemble.aggregate_super_ensemble(rows, expected_member_ids=range(5))
        # Control: the same rows without the extra member aggregate normally under the same selection.
        out = super_ensemble.aggregate_super_ensemble(self._honest_rows(), expected_member_ids=range(5))
        self.assertEqual(sum(out["payouts"].values()) <= 100_000, True)
        self.assertEqual(len(out["payouts"]), 5)

    def test_non_integer_member_fields_are_rejected(self) -> None:
        for bad in (
            super_ensemble.MemberResult(5, "rig-5", "seed", 1200.0),
            super_ensemble.MemberResult(5, "rig-5", "seed", True),
            super_ensemble.MemberResult(5.0, "rig-5", "seed", 1200),
            super_ensemble.MemberResult(5, "", "seed", 1200),
        ):
            with self.assertRaisesRegex(ValueError, "INVALID_MEMBER_RESULT"):
                super_ensemble.aggregate_super_ensemble(self._honest_rows() + [bad])

    def test_checkers_only_orphaned_checks_ambiguous_primaries_and_checker_qualification(self) -> None:
        # Ensemble made entirely of spot-checkers MUST be rejected.
        only_checks = [
            super_ensemble.run_perturbed_member(
                "cyc-c", "35.0,-97.6", 6, "wind_speed_10m", m, f"chk-{m}", 1200, 200, is_spot_check=True
            )
            for m in range(4)
        ]
        with self.assertRaisesRegex(ValueError, "insufficient clean ensemble members"):
            super_ensemble.aggregate_super_ensemble(only_checks)

        # Orphaned spot-check without a primary MUST NOT influence quantiles or payouts.
        base = super_ensemble.aggregate_super_ensemble(self._honest_rows())
        with_orphan = self._honest_rows() + [
            super_ensemble.MemberResult(99, "orphan-chk", "seed-99", 99_999, is_spot_check=True)
        ]
        out_orphan = super_ensemble.aggregate_super_ensemble(with_orphan)
        self.assertEqual(out_orphan["payouts"], base["payouts"])
        self.assertEqual(out_orphan["spot_checks_passed"], 0)
        self.assertEqual((out_orphan["p10"], out_orphan["p50"], out_orphan["p90"]), (base["p10"], base["p50"], base["p90"]))

        # Self-check and mismatched-seed checker earn NO credit; distinct matching checker credited once.
        primary_0 = self._honest_rows()[0]
        rows = self._honest_rows() + [
            super_ensemble.MemberResult(0, primary_0.rig_id, primary_0.perturbation_seed, primary_0.value, is_spot_check=True),
            super_ensemble.MemberResult(0, "wrong-seed-chk", "other-seed", primary_0.value, is_spot_check=True),
            super_ensemble.MemberResult(0, "good-chk", primary_0.perturbation_seed, primary_0.value, is_spot_check=True),
            super_ensemble.MemberResult(0, "good-chk", primary_0.perturbation_seed, primary_0.value, is_spot_check=True),
        ]
        out_chk = super_ensemble.aggregate_super_ensemble(rows)
        self.assertEqual(out_chk["spot_checks_passed"], 1)
        self.assertNotIn("wrong-seed-chk", out_chk["payouts"])
        self.assertEqual(out_chk["payouts"]["good-chk"], out_chk["payouts"]["rig-1"])

        # Conflicting primaries for the same member MUST be rejected as ambiguous.
        conflict = self._honest_rows() + [
            super_ensemble.MemberResult(0, "rig-alt", primary_0.perturbation_seed, primary_0.value + 1, is_spot_check=False)
        ]
        with self.assertRaisesRegex(ValueError, "AMBIGUOUS_PRIMARY"):
            super_ensemble.aggregate_super_ensemble(conflict)

    def test_checker_for_quarantined_primary_member_earns_no_selected_work_credit(self) -> None:
        # rig-bad submits member 0 (honest) and member 1 (poisoned).
        # checker-0 agrees on member 0; checker-1 catches member 1 and quarantines rig-bad.
        # Because member 0 is dropped from the ensemble, checker-0 must not earn selected-work credit.
        base = [
            super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 0, "rig-bad", 1200, 250),
            super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 1, "rig-bad", 1200, 250, poison_offset=999),
            super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 2, "rig-2", 1200, 250),
            super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 3, "rig-3", 1200, 250),
            super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 4, "rig-4", 1200, 250),
        ]
        chk0 = super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 0, "checker-0", 1200, 250, is_spot_check=True)
        chk1 = super_ensemble.run_perturbed_member("cyc-q", "35.0,-97.6", 6, "wind_speed_10m", 1, "checker-1", 1200, 250, is_spot_check=True)
        for rows in (base + [chk0, chk1], list(reversed(base + [chk0, chk1]))):
            out = super_ensemble.aggregate_super_ensemble(rows, total_pool_reward_units=120)
            self.assertEqual(out["clean_members"], 3)
            self.assertEqual(out["quarantined_rigs"], ["checker-1", "rig-bad"])
            self.assertNotIn("checker-0", out["payouts"])
            self.assertEqual(out["payouts"], {"rig-2": 40, "rig-3": 40, "rig-4": 40})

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

            # 137: shard from a different parent job with identical grid dimensions is refused.
            other_parent = dict(job, job_id="other-parent-same-grid")
            other_shards = tile_sharding.split_job_into_tile_shards(other_parent, root / "other_shards")
            q2 = farm_queue.FarmQueue(lease_secs=60.0)
            q2.enqueue(other_shards[0])
            other_res = q2.run_next("rig-x", root / "other_out", "sx", ensemble_members=8)
            mixed = done[:-1] + [("rig-x", Path(other_res["artifact_path"]))]
            with self.assertRaisesRegex(ValueError, "SHARD_PARENT_JOB_MISMATCH"):
                tile_sharding.merge_tile_artifacts(job, mixed)

            # 138: overlap + gap that cancel in total entry count must both fail merge.
            # Replace last shard with a duplicate of first shard (same total count, 1 overlap + 1 gap).
            overlap_gap = list(reversed(done[:-1] + [done[0]]))
            with self.assertRaisesRegex(ValueError, "overlapping shard entry"):
                tile_sharding.merge_tile_artifacts(job, overlap_gap)

            # Parent IDs differing only by '-' vs 'm' (cycle-a vs cyclema) must never collide.
            parent_dash = dict(job, job_id="cycle-a")
            parent_em = dict(job, job_id="cyclema")
            dash_shards = tile_sharding.split_job_into_tile_shards(parent_dash, root / "dash_shards")
            q3 = farm_queue.FarmQueue(lease_secs=60.0)
            for sp in dash_shards:
                q3.enqueue(sp)
            dash_done = []
            for i in range(len(dash_shards)):
                r3 = q3.run_next(f"rig-d{i}", root / "dash_out", f"sd{i}", ensemble_members=8)
                dash_done.append((f"rig-d{i}", Path(r3["artifact_path"])))
            self.assertEqual(tile_sharding.merge_tile_artifacts(parent_dash, dash_done)["entry_count"], 16)
            with self.assertRaisesRegex(ValueError, "SHARD_PARENT_JOB_MISMATCH"):
                tile_sharding.merge_tile_artifacts(parent_em, dash_done)

    def test_checker_also_acting_as_primary_keeps_only_surviving_role(self) -> None:
        # 139 Evidence: rig-dual is primary on member 2 (clean) and checker on member 0 (clean).
        # Also test when rig-dual is quarantined on another member: both roles are dropped.
        base = [
            super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 0, "rig-0", 1200, 250),
            super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 1, "rig-1", 1200, 250),
            super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 2, "rig-dual", 1200, 250),
            super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 3, "rig-3", 1200, 250),
        ]
        chk_dual = super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 0, "rig-dual", 1200, 250, is_spot_check=True)
        # Drop member 0's primary via quarantine of rig-0 -> rig-dual loses checker credit on 0, keeps primary on 2.
        poison = super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 4, "rig-0", 1200, 250, poison_offset=999)
        catcher = super_ensemble.run_perturbed_member("cyc-d", "35.0,-97.6", 6, "wind_speed_10m", 4, "rig-catch", 1200, 250, is_spot_check=True)
        out = super_ensemble.aggregate_super_ensemble(base + [chk_dual, poison, catcher], total_pool_reward_units=90)
        self.assertEqual(out["clean_members"], 3)
        self.assertEqual(out["payouts"], {"rig-1": 30, "rig-3": 30, "rig-dual": 30})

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
