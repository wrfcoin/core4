import unittest

from dispute_game import (
    DisputeGameLedger,
    build_artifact_tree,
    build_obs_tree,
    crps_proxy_scaled,
    sign_obs_registration,
)

ORACLES = {"oracle-1": "oracle-secret-1"}
VAR = "wind_speed_10m"
WIN_START = 10_000
WIN_END = 13_600


class TestOptimisticComputeDisputes(unittest.TestCase):
    def _register(
        self,
        ledger: DisputeGameLedger,
        job_id: str,
        obs_root: bytes,
        pub_height: int,
        *,
        oracle_id: str = "oracle-1",
        secret: str = "oracle-secret-1",
        variable: str = VAR,
    ) -> None:
        sig = sign_obs_registration(secret, job_id, variable, WIN_START, WIN_END, obs_root, pub_height)
        ledger.register_authoritative_obs_root(
            job_id,
            variable,
            WIN_START,
            WIN_END,
            obs_root,
            pub_height,
            oracle_id=oracle_id,
            oracle_sig=sig,
        )

    def test_delayed_observation_publication_and_frivolous_dispute_penalized(self) -> None:
        obs = 1_500
        obs_root, obs_proofs = build_obs_tree(
            {"tile-01": obs, "tile-02": obs},
            job_id="job-1",
            variable=VAR,
            window_start_utc=WIN_START,
            window_end_utc=WIN_END,
        )
        good_crps = crps_proxy_scaled(obs, 1_200, 1_500, 1_800)
        root, proofs = build_artifact_tree(
            {
                "tile-01": (1_200, 1_500, 1_800, good_crps),
                "tile-02": (1_100, 1_450, 1_900, crps_proxy_scaled(obs, 1_100, 1_450, 1_900)),
            }
        )
        ledger = DisputeGameLedger(
            trusted_oracles=ORACLES,
            challenge_blocks=10,
            min_worker_bond=1_000,
            min_challenger_bond=200,
        )
        # Pre-submission registration MUST be rejected.
        with self.assertRaises(ValueError):
            self._register(ledger, "job-1", obs_root, pub_height=150)

        ledger.submit(
            "job-1",
            "worker-a",
            root,
            1_000,
            height=100,
            variable=VAR,
            window_start_utc=WIN_START,
            window_end_utc=WIN_END,
            tee_attestation_hash="tee-ok",
        )
        # Cannot finalize before authoritative obs_root is registered.
        with self.assertRaises(ValueError):
            ledger.finalize("job-1", height=200, reward=0)
        # Same-height registration violates strict causal ordering.
        with self.assertRaises(ValueError):
            self._register(ledger, "job-1", obs_root, pub_height=100)
        # Forged oracle signature rejected.
        with self.assertRaises(PermissionError):
            self._register(ledger, "job-1", obs_root, pub_height=150, secret="wrong")

        # Genuinely delayed observation publication at height 150 sets deadline = 160.
        self._register(ledger, "job-1", obs_root, pub_height=150)
        self.assertEqual(ledger.submissions["job-1"].challenge_deadline, 160)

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
            height=155,
            obs_proof=obs_proofs["tile-01"],
        )
        self.assertEqual(res, "CHALLENGER_SLASHED")
        self.assertEqual(ledger.payouts["worker-a"], 100)
        self.assertEqual(ledger.burned, 100)
        self.assertFalse(ledger.submissions["job-1"].settled)
        with self.assertRaises(ValueError):
            ledger.finalize("job-1", height=160, reward=0)
        ledger.finalize("job-1", height=161, reward=0)
        self.assertEqual(ledger.payouts["worker-a"], 1_100)

    def test_dishonest_worker_slashed_and_cross_job_obs_proof_rejected(self) -> None:
        obs = 1_500
        obs_root, obs_proofs = build_obs_tree(
            {"tile-01": obs, "tile-02": obs},
            job_id="job-bad",
            variable=VAR,
            window_start_utc=WIN_START,
            window_end_utc=WIN_END,
        )
        other_root, other_proofs = build_obs_tree(
            {"tile-01": obs, "tile-02": obs},
            job_id="job-other",
            variable=VAR,
            window_start_utc=WIN_START,
            window_end_utc=WIN_END,
        )
        self.assertNotEqual(obs_root, other_root)

        root, proofs = build_artifact_tree(
            {
                "tile-01": (1_200, 1_500, 1_800, 0),
                "tile-02": (1_200, 1_500, 1_800, 200_000),
            }
        )
        ledger = DisputeGameLedger(
            trusted_oracles=ORACLES,
            challenge_blocks=10,
            min_worker_bond=1_000,
            min_challenger_bond=200,
        )
        ledger.submit(
            "job-bad",
            "cheater",
            root,
            1_000,
            height=100,
            variable=VAR,
            window_start_utc=WIN_START,
            window_end_utc=WIN_END,
        )
        self._register(ledger, "job-bad", obs_root, pub_height=120)
        # Cross-job observation proof must fail.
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
                obs,
                height=125,
                obs_proof=other_proofs["tile-01"],
            )
        # Tampered value must fail.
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
                height=125,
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
            height=125,
            obs_proof=obs_proofs["tile-01"],
        )
        self.assertEqual(res, "WORKER_SLASHED")
        self.assertTrue(ledger.submissions["job-bad"].slashed)
        self.assertEqual(ledger.payouts["watcher"], 700)
        self.assertEqual(ledger.burned, 500)

    def test_rejects_non_32byte_artifact_root_and_slashes_invalid_quantile_order(self) -> None:
        ledger = DisputeGameLedger(trusted_oracles=ORACLES, challenge_blocks=10)
        with self.assertRaisesRegex(ValueError, "32 bytes"):
            ledger.submit("job-empty", "worker-x", b"", 1_000, height=100)

        # Invalid committed quantile ordering (p10 > p50) must be slashable rather than stuck.
        obs = 1_500
        obs_root, obs_proofs = build_obs_tree(
            {"tile-01": obs},
            job_id="job-qbad",
            variable=VAR,
            window_start_utc=WIN_START,
            window_end_utc=WIN_END,
        )
        root, proofs = build_artifact_tree({"tile-01": (1_800, 1_500, 1_200, 0)})
        ledger.submit(
            "job-qbad", "cheater", root, 1_000, height=100, variable=VAR, window_start_utc=WIN_START, window_end_utc=WIN_END
        )
        self._register(ledger, "job-qbad", obs_root, pub_height=110)
        res = ledger.dispute_tile(
            "job-qbad",
            "watcher",
            200,
            "tile-01",
            1_800,
            1_500,
            1_200,
            0,
            proofs["tile-01"],
            obs,
            height=115,
            obs_proof=obs_proofs["tile-01"],
        )
        self.assertEqual(res, "WORKER_SLASHED")
        self.assertTrue(ledger.submissions["job-qbad"].slashed)


if __name__ == "__main__":
    unittest.main()
