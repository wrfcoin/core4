#!/usr/bin/env python3
"""Unit tests for the Phase 0 headless compute-worker prototype."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ed25519_signer  # noqa: E402
import worker  # noqa: E402

SAMPLE_JOB = Path(__file__).resolve().parent / "sample_job.json"


class ComputeWorkerTests(unittest.TestCase):
    def _build_synthetic_obs(self, artifact_path: Path, obs_path: Path) -> None:
        artifact = json.loads(artifact_path.read_text(encoding="utf-8"))
        obs = {e["key"]: e["p50"] + 150 for e in artifact["entries"]}
        regimes = {
            "35.0,-97.6": {"wind_speed_10m": 1800, "delta_mslp_3h": -700, "delta_temp_6h": -900}
        }
        obs_path.write_text(json.dumps({"observations": obs, "regimes": regimes}), encoding="utf-8")

    def _sign_and_register(
        self,
        root: Path,
        run: dict[str, object],
        *,
        accepted_at_utc: str = "2027-02-01T03:05:00Z",
    ) -> dict[str, object]:
        miner_id = str(run["miner_id"])
        priv = root / f"{miner_id}.pem"
        pub_hex = ed25519_signer.generate_forecaster_keypair(priv)
        commit_path = Path(str(run["commit_path"]))
        unsigned = json.loads(commit_path.read_text(encoding="utf-8"))
        signed = ed25519_signer.sign_commit_receipt_ed25519(unsigned, priv)
        commit_path.write_text(json.dumps(signed, sort_keys=True, indent=2), encoding="utf-8")
        return {
            "job_id": signed["job_id"],
            "signer_pubkey_hex": pub_hex,
            "commit_hash": signed["commit_hash"],
            "artifact_sha256": signed["artifact_sha256"],
            "accepted_at_utc": accepted_at_utc,
        }

    def test_validate_job_requires_reveal_close_utc(self) -> None:
        job = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
        del job["reveal_close_utc"]
        with self.assertRaisesRegex(ValueError, "reveal_close_utc"):
            worker.validate_job(job)

    def test_checkpoint_resume_is_byte_identical(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            full = worker.run_job(
                SAMPLE_JOB,
                root / "full",
                miner_id="rig-a",
                salt="salt-a",
                ensemble_members=16,
                now_utc="2027-02-01T03:00:00Z",
            )
            self.assertEqual(full["status"], "complete")

            part = worker.run_job(
                SAMPLE_JOB,
                root / "resumed",
                miner_id="rig-a",
                salt="salt-a",
                ensemble_members=16,
                max_chunks=3,
                now_utc="2027-02-01T03:00:00Z",
            )
            self.assertEqual(part["status"], "checkpointed")
            self.assertEqual(part["completed_chunks"], 3)

            resumed = worker.run_job(
                SAMPLE_JOB,
                root / "resumed",
                miner_id="rig-a",
                salt="salt-a",
                ensemble_members=16,
                now_utc="2027-02-01T03:30:00Z",
            )
            self.assertEqual(resumed["status"], "complete")
            self.assertEqual(resumed["artifact_sha256"], full["artifact_sha256"])
            self.assertEqual(resumed["commit_hash"], full["commit_hash"])

    def test_anti_leak_tamper_and_operational_auth_refusals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaisesRegex(ValueError, "anti-leak"):
                worker.run_job(
                    SAMPLE_JOB,
                    root / "late",
                    miner_id="rig-a",
                    salt="salt-a",
                    now_utc="2027-02-01T04:00:00Z",
                )

            run = worker.run_job(SAMPLE_JOB, root / "ok", miner_id="rig-a", salt="salt-a")
            obs_path = root / "obs.json"
            self._build_synthetic_obs(Path(run["artifact_path"]), obs_path)

            # Operational scoring without commit registry MUST fail closed.
            with self.assertRaisesRegex(ValueError, "MISSING_COMMIT_REGISTRY"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(Path(run["artifact_path"]), Path(run["commit_path"]), "salt-a")],
                    reveal_now_utc="2027-02-01T04:10:00Z",
                )

            # Unsigned commit receipt with empty registry MUST fail closed.
            with self.assertRaisesRegex(ValueError, "MISSING_COMMIT_TIMESTAMP"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(Path(run["artifact_path"]), Path(run["commit_path"]), "salt-a")],
                    reveal_now_utc="2027-02-01T04:10:00Z",
                    trusted_commit_records={},
                )

            # Real signed commit with late independently attested acceptance time MUST fail.
            signed_run = worker.run_job(
                SAMPLE_JOB, root / "signed", miner_id="rig-b", salt="salt-b", now_utc="2027-02-01T03:00:00Z"
            )
            rec = self._sign_and_register(root, signed_run, accepted_at_utc="2027-02-01T04:00:00Z")
            with self.assertRaisesRegex(ValueError, "LATE_ACCEPTED_COMMIT"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(Path(signed_run["artifact_path"]), Path(signed_run["commit_path"]), "salt-b")],
                    reveal_now_utc="2027-02-01T04:10:00Z",
                    trusted_commit_records={"rig-b": rec},
                )

            with self.assertRaisesRegex(ValueError, "anti-leak"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(Path(run["artifact_path"]), Path(run["commit_path"]), "salt-a")],
                    reveal_now_utc="2027-02-01T04:04:00Z",
                    allow_synthetic_offline=True,
                )

            tampered = Path(run["artifact_path"])
            doc = json.loads(tampered.read_text(encoding="utf-8"))
            doc["entries"][0]["p50"] += 1
            tampered.write_bytes(worker.canonical_json(doc))
            with self.assertRaisesRegex(ValueError, "COMMIT_MISMATCH"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(tampered, Path(run["commit_path"]), "salt-a")],
                    reveal_now_utc="2027-02-01T04:10:00Z",
                    allow_synthetic_offline=True,
                )

    def test_anti_clone_and_multiplier_cap_with_ed25519_auth(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            c1 = worker.run_job(SAMPLE_JOB, root / "c1", miner_id="clone-1", salt="s1", model_bias_offset=0, now_utc="2027-02-01T03:00:00Z")
            c2 = worker.run_job(SAMPLE_JOB, root / "c2", miner_id="clone-2", salt="s2", model_bias_offset=0, now_utc="2027-02-01T03:00:00Z")
            div = worker.run_job(SAMPLE_JOB, root / "d1", miner_id="diverse-1", salt="s3", model_bias_offset=140, now_utc="2027-02-01T03:00:00Z")

            registry = {
                "clone-1": self._sign_and_register(root, c1),
                "clone-2": self._sign_and_register(root, c2),
                "diverse-1": self._sign_and_register(root, div),
            }
            obs_path = root / "obs.json"
            self._build_synthetic_obs(Path(c1["artifact_path"]), obs_path)

            report = worker.score_submissions(
                SAMPLE_JOB,
                obs_path,
                [
                    (Path(c1["artifact_path"]), Path(c1["commit_path"]), "s1"),
                    (Path(c2["artifact_path"]), Path(c2["commit_path"]), "s2"),
                    (Path(div["artifact_path"]), Path(div["commit_path"]), "s3"),
                ],
                reveal_now_utc="2027-02-01T04:10:00Z",
                trusted_commit_records=registry,
            )
            by_id = {r["miner_id"]: r for r in report["results"]}
            self.assertEqual(report["multiplier_bps"], worker.MAX_MULTIPLIER_BPS)
            self.assertEqual(by_id["clone-1"]["clone_group_size"], 2)
            self.assertEqual(by_id["clone-2"]["clone_group_size"], 2)
            self.assertEqual(by_id["clone-1"]["marginal_improvement_scaled"], 0)
            self.assertEqual(by_id["diverse-1"]["clone_group_size"], 1)
            self.assertGreater(by_id["diverse-1"]["weighted_points"], by_id["clone-1"]["weighted_points"])

    def test_quantile_ordering_enforced(self) -> None:
        with self.assertRaisesRegex(ValueError, "quantile ordering"):
            worker.crps_proxy_scaled(500, p10=600, p50=500, p90=700)

    def test_rejects_mismatched_artifact_semantics_and_ignores_unrelated_regime_bonus(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = worker.run_job(SAMPLE_JOB, root / "ok", miner_id="rig-s", salt="ss", now_utc="2027-02-01T03:00:00Z")
            obs_path = root / "obs.json"
            art_path = Path(run["artifact_path"])
            art = json.loads(art_path.read_text(encoding="utf-8"))
            # Unrelated tile regime MUST NOT inflate multiplier_bps above scarcity_multiplier_bps (15000).
            obs = {e["key"]: e["p50"] for e in art["entries"]}
            obs_path.write_text(
                json.dumps({"observations": obs, "regimes": {"99.9,99.9": {"wind_speed_10m": 3000}}}),
                encoding="utf-8",
            )
            rep = worker.score_submissions(
                SAMPLE_JOB,
                obs_path,
                [(art_path, Path(run["commit_path"]), "ss")],
                reveal_now_utc="2027-02-01T04:10:00Z",
                allow_synthetic_offline=True,
            )
            self.assertEqual(rep["multiplier_bps"], 15_000)

            # Duplicate entry key with recomputed valid commit MUST be rejected.
            dup_art = json.loads(art_path.read_text(encoding="utf-8"))
            dup_art["entries"].append(dict(dup_art["entries"][0]))
            dup_bytes = worker.canonical_json(dup_art)
            dup_path = root / "dup.artifact.json"
            dup_path.write_bytes(dup_bytes)
            dup_commit = json.loads(Path(run["commit_path"]).read_text(encoding="utf-8"))
            dup_commit["artifact_sha256"] = worker.sha256_hex(dup_bytes)
            dup_commit["commit_hash"] = worker.make_commitment(dup_commit["job_id"], "rig-s", "ss", dup_bytes)
            dup_commit["entry_count"] = len(dup_art["entries"])
            dup_cpath = root / "dup.commit.json"
            dup_cpath.write_text(json.dumps(dup_commit), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "DUPLICATE_ENTRY_KEY"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(dup_path, dup_cpath, "ss")],
                    reveal_now_utc="2027-02-01T04:10:00Z",
                    allow_synthetic_offline=True,
                )

            # Mismatched embedded dataset sha256 MUST be rejected.
            bad_ds = json.loads(art_path.read_text(encoding="utf-8"))
            bad_ds["input_dataset_sha256"] = "f" * 64
            ds_bytes = worker.canonical_json(bad_ds)
            ds_path = root / "ds.artifact.json"
            ds_path.write_bytes(ds_bytes)
            ds_commit = json.loads(Path(run["commit_path"]).read_text(encoding="utf-8"))
            ds_commit["artifact_sha256"] = worker.sha256_hex(ds_bytes)
            ds_commit["commit_hash"] = worker.make_commitment(ds_commit["job_id"], "rig-s", "ss", ds_bytes)
            ds_cpath = root / "ds.commit.json"
            ds_cpath.write_text(json.dumps(ds_commit), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "ARTIFACT_DATASET_MISMATCH"):
                worker.score_submissions(
                    SAMPLE_JOB,
                    obs_path,
                    [(ds_path, ds_cpath, "ss")],
                    reveal_now_utc="2027-02-01T04:10:00Z",
                    allow_synthetic_offline=True,
                )

    def _score_mutated(self, root: Path, mutate, *, entry_count=None, extra_obs=None):
        """Build a validly committed artifact after `mutate(artifact)` and score it offline."""
        run = worker.run_job(SAMPLE_JOB, root / "base", miner_id="rig-m", salt="sm", now_utc="2027-02-01T03:00:00Z")
        art = json.loads(Path(run["artifact_path"]).read_text(encoding="utf-8"))
        obs = {e["key"]: e["p50"] for e in art["entries"]}
        if extra_obs:
            obs.update(extra_obs)
        mutate(art)
        data = worker.canonical_json(art)
        apath = root / "m.artifact.json"
        apath.write_bytes(data)
        commit = json.loads(Path(run["commit_path"]).read_text(encoding="utf-8"))
        commit["artifact_sha256"] = worker.sha256_hex(data)
        commit["commit_hash"] = worker.make_commitment(commit["job_id"], "rig-m", "sm", data)
        commit["entry_count"] = len(art["entries"]) if entry_count is None else entry_count(len(art["entries"]))
        cpath = root / "m.commit.json"
        cpath.write_text(json.dumps(commit), encoding="utf-8")
        opath = root / "m.obs.json"
        opath.write_text(json.dumps({"observations": obs, "regimes": {}}), encoding="utf-8")
        return worker.score_submissions(
            SAMPLE_JOB, opath, [(apath, cpath, "sm")],
            reveal_now_utc="2027-02-01T04:10:00Z", allow_synthetic_offline=True,
        )

    def _extra_entry(self, art, *, tile=None, lead=None, variable=None):
        e = dict(art["entries"][0])
        e["tile"] = tile or e["tile"]
        e["lead_h"] = lead if lead is not None else e["lead_h"]
        e["variable"] = variable or e["variable"]
        e["unit"] = worker.UNITS[e["variable"]]
        e["key"] = f"{e['tile']}|h{e['lead_h']}|{e['variable']}"
        art["entries"].append(e)

    def test_unscored_rows_must_belong_to_the_scheduled_job(self) -> None:
        # Operational-shape control: the unmodified artifact still scores.
        with tempfile.TemporaryDirectory() as tmp:
            ok = self._score_mutated(Path(tmp), lambda a: None)
            self.assertEqual(ok["results"][0]["matched_obs"], 16)  # 4 tiles x 2 leads x 2 vars
        cases = {
            "tile": lambda a: self._extra_entry(a, tile="99.9,99.9"),
            "lead": lambda a: self._extra_entry(a, lead=2),
            "variable": lambda a: self._extra_entry(a, variable="mslp"),
        }
        for name, mut in cases.items():
            with tempfile.TemporaryDirectory() as tmp:
                with self.assertRaisesRegex(ValueError, "ENTRY_NOT_SCHEDULED", msg=name):
                    self._score_mutated(Path(tmp), mut)

    def test_observation_keys_must_be_scheduled_and_counts_must_be_integers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "OBSERVATION_NOT_SCHEDULED"):
                self._score_mutated(Path(tmp), lambda a: None, extra_obs={"99.9,99.9|h1|wind_speed_10m": 5})
        for name, fn in {"float": lambda n: float(n), "bool": lambda n: True, "str": lambda n: str(n)}.items():
            with tempfile.TemporaryDirectory() as tmp:
                with self.assertRaisesRegex(ValueError, "ENTRY_COUNT_INVALID", msg=name):
                    self._score_mutated(Path(tmp), lambda a: None, entry_count=fn)

    def test_bool_lead_hours_rejected_and_arithmetic_grid_bounds_huge_jobs(self) -> None:
        job = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
        job["lead_hours"] = [True]
        with self.assertRaisesRegex(ValueError, "lead_hours"):
            worker.validate_job(job)

        # Arithmetic check handles a huge global grid without enumerating tiles or Cartesian product.
        huge = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
        huge["region_bounds"] = {"lat_min": -90.0, "lat_max": 90.0, "lon_min": -180.0, "lon_max": 180.0, "grid_step_deg": 0.1}
        huge["lead_hours"] = [1, 6, 12, 24]
        worker.validate_job(huge)
        grid = worker._grid_params(huge)
        leads = set(huge["lead_hours"])
        vars_ = set(huge["variables"])
        self.assertTrue(worker.is_scheduled_key("0.0,0.0|h6|wind_speed_10m", grid, leads, vars_))
        self.assertFalse(worker.is_scheduled_key("-0.0,0.0|h6|wind_speed_10m", grid, leads, vars_))
        self.assertFalse(worker.is_scheduled_key("90.1,0.0|h6|wind_speed_10m", grid, leads, vars_))
        self.assertFalse(worker.is_scheduled_key("0.0,0.0|h06|wind_speed_10m", grid, leads, vars_))
        self.assertFalse(worker.is_scheduled_key("0.0,0.0|h6|mslp", grid, leads, vars_))

        # Scoring with a single observation on a huge grid does not enumerate the grid.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            job_path = root / "huge.json"
            job_path.write_text(json.dumps(huge), encoding="utf-8")
            entry = worker.compute_chunk(huge["job_id"], huge["input_dataset_sha256"], "35.0,-97.6", 6, "wind_speed_10m", 8)
            art = {
                "schema": worker.SCHEMA_ARTIFACT,
                "job_id": huge["job_id"],
                "input_dataset_sha256": huge["input_dataset_sha256"],
                "backend": "cpu-analog-sim",
                "ensemble_members": 8,
                "entries": [entry],
            }
            data = worker.canonical_json(art)
            apath = root / "h.artifact.json"
            apath.write_bytes(data)
            cpath = root / "h.commit.json"
            cpath.write_text(
                json.dumps({
                    "schema": worker.SCHEMA_COMMIT,
                    "job_id": huge["job_id"],
                    "miner_id": "rig-h",
                    "commit_hash": worker.make_commitment(huge["job_id"], "rig-h", "sh", data),
                    "artifact_sha256": worker.sha256_hex(data),
                    "committed_at_utc": "2027-02-01T03:00:00Z",
                    "entry_count": 1,
                }),
                encoding="utf-8",
            )
            opath = root / "h.obs.json"
            opath.write_text(json.dumps({"observations": {entry["key"]: entry["p50"]}, "regimes": {}}), encoding="utf-8")
            rep = worker.score_submissions(
                job_path, opath, [(apath, cpath, "sh")],
                reveal_now_utc="2027-02-01T04:10:00Z", allow_synthetic_offline=True,
            )
            self.assertEqual(rep["results"][0]["matched_obs"], 1)

    def test_unobserved_inverted_quantile_row_is_rejected(self) -> None:
        # 131: An inverted row with no matching observation must fail alongside its observed twin.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = worker.run_job(SAMPLE_JOB, root / "ok", miner_id="rig-q", salt="sq", now_utc="2027-02-01T03:00:00Z")
            art = json.loads(Path(run["artifact_path"]).read_text(encoding="utf-8"))
            self.assertGreaterEqual(len(art["entries"]), 2)
            # Keep entry 0 observed & valid; invert entry 1 (unobserved).
            observed_key = art["entries"][0]["key"]
            art["entries"][1]["p10"] = 900
            art["entries"][1]["p50"] = 500
            art["entries"][1]["p90"] = 600
            art_bytes = worker.canonical_json(art)
            apath = root / "inv.artifact.json"
            apath.write_bytes(art_bytes)
            commit = json.loads(Path(run["commit_path"]).read_text(encoding="utf-8"))
            commit["artifact_sha256"] = worker.sha256_hex(art_bytes)
            commit["commit_hash"] = worker.make_commitment(commit["job_id"], "rig-q", "sq", art_bytes)
            cpath = root / "inv.commit.json"
            cpath.write_text(json.dumps(commit), encoding="utf-8")
            opath = root / "obs.json"
            opath.write_text(json.dumps({"observations": {observed_key: art["entries"][0]["p50"]}, "regimes": {}}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "QUANTILE_ORDER_VIOLATED"):
                worker.score_submissions(
                    SAMPLE_JOB, opath, [(apath, cpath, "sq")],
                    reveal_now_utc="2027-02-01T04:10:00Z", allow_synthetic_offline=True,
                )

    def test_resume_rejects_changed_scoring_config_under_same_job_id(self) -> None:
        # 133: Changing scarcity_multiplier_bps or lead_hours under an unchanged job_id must refuse resume.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out_dir = root / "resumed"
            j1 = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
            jp1 = root / "j1.json"
            jp1.write_text(json.dumps(j1), encoding="utf-8")
            part = worker.run_job(
                jp1, out_dir, miner_id="rig-r", salt="sr", ensemble_members=8, max_chunks=2,
                now_utc="2027-02-01T03:00:00Z",
            )
            self.assertEqual(part["status"], "checkpointed")

            j2 = dict(j1, scarcity_multiplier_bps=int(j1.get("scarcity_multiplier_bps", 10_000)) + 1)
            jp2 = root / "j2.json"
            jp2.write_text(json.dumps(j2), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "run_config"):
                worker.run_job(
                    jp2, out_dir, miner_id="rig-r", salt="sr", ensemble_members=8,
                    now_utc="2027-02-01T03:05:00Z",
                )


if __name__ == "__main__":
    unittest.main()
