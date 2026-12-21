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


if __name__ == "__main__":
    unittest.main()
