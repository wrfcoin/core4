import unittest

from dispute_game import (
    DisputeGameLedger,
    build_artifact_tree,
    build_obs_tree,
    crps_proxy_scaled,
)


class TestOptimisticComputeDisputes(unittest.TestCase):
    def test_honest_submission_finalizes_and_frivolous_dispute_penalized(self) -> None:
        obs = 1_500
        obs_root, obs_proofs = build_obs_tree({"tile-01": obs, "tile-02": obs})
        good_crps = crps_proxy_scaled(obs, 1_200, 1_500, 1_800)  # 200_000
        root, proofs = build_artifact_tree(
            {
                "tile-01": (1_200, 1_500, 1_800, good_crps),
                "tile-02": (1_100, 1_450, 1_900, crps_proxy_scaled(obs, 1_100, 1_450, 1_900)),
            }
        )
        ledger = DisputeGameLedger(challenge_blocks=10, min_worker_bond=1_000, min_challenger_bond=200)
        ledger.submit("job-1", "worker-a", root, 1_000, height=100, tee_attestation_hash="tee-ok")
        # Cannot finalize or challenge before authoritative obs_root is registered!
        with self.assertRaises(ValueError):
            ledger.finalize("job-1", height=200, reward=0)
        ledger.register_authoritative_obs_root("job-1", obs_root, height=100)
        res = ledger.dispute_tile(
            "job-1",
            "troll",
            200,
            "tile-01",
            1_200,
            1_500,
            1_800,
            good_crps,
            proofs["tile-01"],
            obs,
            height=105,
            obs_proof=obs_proofs["tile-01"],
        )
        self.assertEqual(res, "CHALLENGER_SLASHED")
        self.assertEqual(ledger.payouts["worker-a"], 100)
        self.assertEqual(ledger.burned, 100)
        # Submission remains open after a failed challenge so real fraud on another tile stays challengeable.
        self.assertFalse(ledger.submissions["job-1"].settled)
        ledger.finalize("job-1", height=111, reward=0)
        self.assertEqual(ledger.payouts["worker-a"], 1_100)

        # Second honest job settles normally after deadline
        ledger.submit("job-2", "worker-a", root, 1_000, height=100)
        ledger.register_authoritative_obs_root("job-2", obs_root, height=100)
        with self.assertRaises(ValueError):
            ledger.finalize("job-2", height=110, reward=500)
        ledger.finalize("job-2", height=111, reward=500)
        self.assertEqual(ledger.payouts["worker-a"], 2_600)

    def test_dishonest_worker_slashed_with_single_tile_proof(self) -> None:
        obs = 1_500
        obs_root, obs_proofs = build_obs_tree({"tile-01": obs, "tile-02": obs})
        root, proofs = build_artifact_tree(
            {
                "tile-01": (1_200, 1_500, 1_800, 0),  # LIE! True CRPS is 200_000
                "tile-02": (1_200, 1_500, 1_800, 200_000),
            }
        )
        ledger = DisputeGameLedger(challenge_blocks=10, min_worker_bond=1_000, min_challenger_bond=200)
        ledger.submit("job-bad", "cheater", root, 1_000, height=100)
        ledger.register_authoritative_obs_root("job-bad", obs_root, height=100)
        # Tampered observation without valid obs_proof must be rejected
        with self.assertRaises(ValueError):
            ledger.dispute_tile(
                "job-bad",
                "watcher",
                200,
                "tile-01",
                1_200,
                1_500,
                1_800,
                0,
                proofs["tile-01"],
                obs + 1,
                height=103,
                obs_proof=obs_proofs["tile-01"],
            )
        res = ledger.dispute_tile(
            "job-bad",
            "watcher",
            200,
            "tile-01",
            1_200,
            1_500,
            1_800,
            0,
            proofs["tile-01"],
            obs,
            height=103,
            obs_proof=obs_proofs["tile-01"],
        )
        self.assertEqual(res, "WORKER_SLASHED")
        self.assertTrue(ledger.submissions["job-bad"].slashed)
        self.assertEqual(ledger.payouts["watcher"], 700)  # 200 bond + 500 bounty
        self.assertEqual(ledger.burned, 500)


if __name__ == "__main__":
    unittest.main()
