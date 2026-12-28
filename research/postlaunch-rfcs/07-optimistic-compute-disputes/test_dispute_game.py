import hashlib
import unittest

from dispute_game import (
    DisputeGameLedger,
    build_artifact_tree,
    build_obs_tree,
    crps_proxy_scaled,
    sign_obs_registration,
)

# Deterministically derived dummy test keys; not real credentials.
ORACLE_KEY = hashlib.sha256(b"dispute-test-oracle-1").hexdigest()
NEGATIVE_KEY = hashlib.sha256(b"dispute-test-negative-oracle").hexdigest()
ORACLES = {"oracle-1": ORACLE_KEY}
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
        secret: str = ORACLE_KEY,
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
            self._register(ledger, "job-1", obs_root, pub_height=150, secret=NEGATIVE_KEY)

        ledger.authorize_job_tiles("job-1", ("tile-01", "tile-02"))
        ledger.publish_artifact(
            "job-1",
            {
                "tile-01": (1_200, 1_500, 1_800, good_crps),
                "tile-02": (1_100, 1_450, 1_900, crps_proxy_scaled(obs, 1_100, 1_450, 1_900)),
            },
            height=120,
            retain_until=160,
        )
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


class TestArtifactAvailabilityGate(unittest.TestCase):
    """Payment needs a canonical job-bound tile set and a validated, retained artifact.

    Miniature model: `publish_artifact` stands in for a data-availability store the
    ledger trusts. It does not model real dissemination or proof of retention.
    """

    OBS = 1_500
    TILES = ("tile-01", "tile-02")

    def _values(self, ids=None):
        ids = ids or self.TILES
        return {t: (1_200, 1_500, 1_800, crps_proxy_scaled(self.OBS, 1_200, 1_500, 1_800)) for t in ids}

    def _setup(self, job="job-av", *, artifact=None, challenge_blocks=10, register_obs=True):
        artifact = artifact if artifact is not None else self._values()
        root, _ = build_artifact_tree(artifact)
        obs_root, _ = build_obs_tree(
            {t: self.OBS for t in self.TILES},
            job_id=job, variable=VAR, window_start_utc=WIN_START, window_end_utc=WIN_END,
        )
        ledger = DisputeGameLedger(trusted_oracles=ORACLES, challenge_blocks=challenge_blocks)
        ledger.submit(job, "worker-a", root, 1_000, height=100, variable=VAR,
                      window_start_utc=WIN_START, window_end_utc=WIN_END)
        if register_obs:
            self._register_obs(ledger, job, obs_root, 150)
        return ledger, artifact, obs_root  # deadline == 160 once obs registered at 150

    def _register_obs(self, ledger, job, obs_root, pub_height=150):
        sig = sign_obs_registration(ORACLE_KEY, job, VAR, WIN_START, WIN_END, obs_root, pub_height)
        ledger.register_authoritative_obs_root(job, VAR, WIN_START, WIN_END, obs_root, pub_height,
                                               oracle_id="oracle-1", oracle_sig=sig)

    def test_bare_well_shaped_root_cannot_be_paid(self) -> None:
        ledger, _, _ = self._setup()
        with self.assertRaises(ValueError):
            ledger.finalize("job-av", height=161, reward=0)
        self.assertEqual(ledger.payouts, {})
        self.assertFalse(ledger.submissions["job-av"].settled)

    def test_complete_authorized_retained_artifact_is_paid(self) -> None:
        ledger, art, obs_root = self._setup(register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        ledger.publish_artifact("job-av", art, height=120, retain_until=160)
        self._register_obs(ledger, "job-av", obs_root, 150)
        ledger.finalize("job-av", height=161, reward=0)
        self.assertEqual(ledger.payouts["worker-a"], 1_000)

    def test_missing_extra_and_unauthorized_tiles_rejected(self) -> None:
        ledger, art, obs_root = self._setup(register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        with self.assertRaises(ValueError):
            ledger.publish_artifact("job-av", {k: v for k, v in art.items() if k != "tile-02"}, 120, 160)
        # extra tile changes the root as well, but it must be refused as not authorized
        extra = dict(art, **{"tile-99": art["tile-01"]})
        with self.assertRaises(ValueError):
            ledger.publish_artifact("job-av", extra, 120, 160)
        self._register_obs(ledger, "job-av", obs_root, 150)
        with self.assertRaises(ValueError):
            ledger.finalize("job-av", height=161, reward=0)

    def test_mismatched_values_or_wrong_root_rejected(self) -> None:
        ledger, art, obs_root = self._setup(register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        bad = dict(art, **{"tile-02": (1_200, 1_500, 1_800, 1)})
        with self.assertRaises(ValueError):
            ledger.publish_artifact("job-av", bad, 120, 160)
        with self.assertRaises(ValueError):
            ledger.publish_artifact("job-av", {"tile-01": (1, 2, 3), "tile-02": art["tile-02"]}, 120, 160)
        self._register_obs(ledger, "job-av", obs_root, 150)
        with self.assertRaises(ValueError):
            ledger.finalize("job-av", height=161, reward=0)

    def test_incomplete_authorization_or_publication_blocks_payment(self) -> None:
        ledger, art, obs_root = self._setup(register_obs=False)
        # artifact published but no authorized set: not payable
        with self.assertRaises(ValueError):
            ledger.publish_artifact("job-av", art, 120, 160)
        with self.assertRaises(ValueError):
            ledger.authorize_job_tiles("job-av", ())
        with self.assertRaises(ValueError):
            ledger.authorize_job_tiles("job-av", ("tile-01", "tile-01"))
        ledger.authorize_job_tiles("job-av", self.TILES)
        with self.assertRaises(ValueError):
            ledger.authorize_job_tiles("job-av", self.TILES)  # no re-authorization
        self._register_obs(ledger, "job-av", obs_root, 150)
        with self.assertRaises(ValueError):
            ledger.finalize("job-av", height=161, reward=0)  # authorized but nothing published

    def test_availability_must_cover_the_full_challenge_period(self) -> None:
        # Published before obs registration, but retention ends one block early.
        ledger, art, obs_root = self._setup(register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        ledger.publish_artifact("job-av", art, height=120, retain_until=159)
        self._register_obs(ledger, "job-av", obs_root, 150)
        with self.assertRaises(ValueError):
            ledger.finalize("job-av", height=161, reward=0)
        self.assertEqual(ledger.payouts, {})

        # Published at height 120, but obs claims earlier publication at height 110.
        ledger2, art2, obs_root2 = self._setup(register_obs=False)
        ledger2.authorize_job_tiles("job-av", self.TILES)
        ledger2.publish_artifact("job-av", art2, height=120, retain_until=160)
        self._register_obs(ledger2, "job-av", obs_root2, 110)
        with self.assertRaises(ValueError):
            ledger2.finalize("job-av", height=161, reward=0)
        self.assertEqual(ledger2.payouts, {})

    def test_backdated_late_and_noninteger_heights_rejected_and_dispute_still_works(self) -> None:
        ledger, art, _ = self._setup(register_obs=True)
        ledger.authorize_job_tiles("job-av", self.TILES)
        # Backdated (120) and late (151) publication after obs@150 MUST fail.
        for bad_h in (120, 151, float("nan"), float("inf"), 120.0, True, -1):
            with self.assertRaises(ValueError, msg=bad_h):
                ledger.publish_artifact("job-av", art, height=bad_h, retain_until=160)
        with self.assertRaises(ValueError):
            ledger.finalize("job-av", height=161, reward=0)
        self.assertEqual(ledger.payouts, {})

        # Pre-obs invalid heights and retain_until < height rejected.
        ledger2, art2, obs_root2 = self._setup(register_obs=False)
        ledger2.authorize_job_tiles("job-av", self.TILES)
        for bad_h, bad_r in (
            (float("nan"), 160),
            (120, float("nan")),
            (120, float("inf")),
            (120, True),
            (120, 119),
            (120.5, 160),
            (True, 160),
            (-5, 160),
        ):
            with self.assertRaises(ValueError, msg=(bad_h, bad_r)):
                ledger2.publish_artifact("job-av", art2, height=bad_h, retain_until=bad_r)
        with self.assertRaises(ValueError):
            ledger2.register_authoritative_obs_root(
                "job-av", VAR, WIN_START, WIN_END, obs_root2, float("nan"),
                oracle_id="oracle-1", oracle_sig="unused",
            )
        with self.assertRaises(ValueError):
            ledger2.register_authoritative_obs_root(
                "job-av", VAR, WIN_START, WIN_END, obs_root2, True,
                oracle_id="oracle-1", oracle_sig="unused",
            )
        self._register_obs(ledger2, "job-av", obs_root2, pub_height=150)
        with self.assertRaises(ValueError):
            ledger2.finalize("job-av", height=float("nan"), reward=0)

        # Absence of published artifact does not block valid fraud disputes.
        lie = dict(self._values(), **{"tile-02": (1_200, 1_500, 1_800, 5)})
        ledger3, art3, _ = self._setup(artifact=lie, register_obs=True)
        _, proofs = build_artifact_tree(art3)
        _, obs_proofs = build_obs_tree(
            {t: self.OBS for t in self.TILES},
            job_id="job-av", variable=VAR, window_start_utc=WIN_START, window_end_utc=WIN_END)
        res = ledger3.dispute_tile("job-av", "watcher", 200, "tile-02", 1_200, 1_500, 1_800, 5,
                                   proofs["tile-02"], self.OBS, height=155, obs_proof=obs_proofs["tile-02"])
        self.assertEqual(res, "WORKER_SLASHED")

    def test_post_submit_mutation_cannot_change_the_stored_artifact(self) -> None:
        ledger, art, obs_root = self._setup(register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        ledger.publish_artifact("job-av", art, height=120, retain_until=160)
        self._register_obs(ledger, "job-av", obs_root, 150)
        art["tile-01"] = (1, 2, 3, 4)          # caller mutates its own dict afterwards
        art["tile-77"] = (1, 2, 3, 4)
        with self.assertRaises(ValueError):
            ledger.publish_artifact("job-av", art, 125, 170)  # no overwrite / republish
        ledger.finalize("job-av", height=161, reward=0)       # stored snapshot still valid
        self.assertEqual(ledger.payouts["worker-a"], 1_000)

    def test_fraudulent_committed_value_stays_challengeable_with_artifact_published(self) -> None:
        lie = dict(self._values(), **{"tile-02": (1_200, 1_500, 1_800, 5)})
        ledger, art, obs_root = self._setup(artifact=lie, register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        ledger.publish_artifact("job-av", art, height=120, retain_until=160)
        self._register_obs(ledger, "job-av", obs_root, 150)
        root, proofs = build_artifact_tree(art)
        obs_root, obs_proofs = build_obs_tree(
            {t: self.OBS for t in self.TILES},
            job_id="job-av", variable=VAR, window_start_utc=WIN_START, window_end_utc=WIN_END)
        res = ledger.dispute_tile("job-av", "watcher", 200, "tile-02", 1_200, 1_500, 1_800, 5,
                                  proofs["tile-02"], self.OBS, height=155, obs_proof=obs_proofs["tile-02"])
        self.assertEqual(res, "WORKER_SLASHED")

    def test_invalid_reward_leaves_submission_open_and_allows_single_valid_retry(self) -> None:
        ledger, art, obs_root = self._setup(register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        ledger.publish_artifact("job-av", art, height=120, retain_until=160)
        self._register_obs(ledger, "job-av", obs_root, 150)

        for bad_reward in (None, -1_001, -1, True, 1.5, "10"):
            with self.assertRaises(ValueError, msg=bad_reward):
                ledger.finalize("job-av", height=161, reward=bad_reward)  # type: ignore[arg-type]
            self.assertFalse(ledger.submissions["job-av"].settled)
            self.assertEqual(ledger.payouts, {})

        # Exactly one valid retry succeeds with bond (1,000) + reward (250).
        ledger.finalize("job-av", height=161, reward=250)
        self.assertTrue(ledger.submissions["job-av"].settled)
        self.assertEqual(ledger.payouts, {"worker-a": 1_250})
        with self.assertRaisesRegex(ValueError, "already settled"):
            ledger.finalize("job-av", height=162, reward=250)

    def test_duplicate_and_conflicting_obs_root_cannot_reset_challenge_deadline(self) -> None:
        # 156 Evidence: identical and conflicting obs_root retries after registration are rejected.
        ledger, art, obs_root = self._setup(register_obs=False)
        self._register_obs(ledger, "job-av", obs_root, pub_height=150)
        orig_deadline = ledger.submissions["job-av"].challenge_deadline
        self.assertEqual(orig_deadline, 160)

        with self.assertRaisesRegex(ValueError, "already registered"):
            self._register_obs(ledger, "job-av", obs_root, pub_height=155)
        self.assertEqual(ledger.submissions["job-av"].challenge_deadline, orig_deadline)

        other_root, _ = build_obs_tree(
            {t: self.OBS + 50 for t in self.TILES},
            job_id="job-av", variable=VAR, window_start_utc=WIN_START, window_end_utc=WIN_END,
        )
        with self.assertRaisesRegex(ValueError, "already registered"):
            self._register_obs(ledger, "job-av", other_root, pub_height=159)
        self.assertEqual(ledger.submissions["job-av"].challenge_deadline, orig_deadline)
        self.assertEqual(ledger.authoritative_obs["job-av"].obs_root, obs_root)

    def test_failed_challenge_then_valid_challenge_and_boundary_finalize_reconcile(self) -> None:
        # 157 Evidence: bond conservation across failed challenge (ch1), valid challenge (ch2), and finalize.
        lie = dict(self._values(), **{"tile-02": (1_200, 1_500, 1_800, 5)})
        ledger, art, obs_root = self._setup(artifact=lie, register_obs=False)
        ledger.authorize_job_tiles("job-av", self.TILES)
        ledger.publish_artifact("job-av", art, height=120, retain_until=160)
        self._register_obs(ledger, "job-av", obs_root, pub_height=150)
        _, proofs = build_artifact_tree(art)
        _, obs_proofs = build_obs_tree(
            {t: self.OBS for t in self.TILES},
            job_id="job-av", variable=VAR, window_start_utc=WIN_START, window_end_utc=WIN_END,
        )
        t1 = art["tile-01"]
        r1 = ledger.dispute_tile(
            "job-av", "ch1", 200, "tile-01", *t1, proofs["tile-01"], self.OBS, height=155, obs_proof=obs_proofs["tile-01"]
        )
        self.assertEqual(r1, "CHALLENGER_SLASHED")
        t2 = art["tile-02"]
        r2 = ledger.dispute_tile(
            "job-av", "ch2", 200, "tile-02", *t2, proofs["tile-02"], self.OBS, height=160, obs_proof=obs_proofs["tile-02"]
        )
        self.assertEqual(r2, "WORKER_SLASHED")
        with self.assertRaisesRegex(ValueError, "already settled"):
            ledger.finalize("job-av", height=161, reward=0)

        # Total inflow = worker_bond (1000) + ch1_bond (200) + ch2_bond (200) = 1400.
        self.assertEqual(ledger.payouts, {"worker-a": 100, "ch2": 700})
        self.assertEqual(ledger.burned, 600)
        self.assertEqual(sum(ledger.payouts.values()) + ledger.burned, 1_400)


if __name__ == "__main__":
    unittest.main()
