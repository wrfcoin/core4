#!/usr/bin/env python3
"""Tests for Forecast Mining v3 schemas, FarmQueue scheduler, and public report generator."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

BASE = Path(__file__).resolve().parent
SCHEMAS = BASE.parent / "schemas"
sys.path.insert(0, str(BASE))

import farm_queue  # noqa: E402
import report  # noqa: E402
import worker  # noqa: E402

SAMPLE_JOB = BASE / "sample_job.json"


class V3SuiteTests(unittest.TestCase):
    def _write_job(self, path: Path, job_id: str, cls: str, scarcity: int, cutoff: str) -> Path:
        job = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
        job["job_id"] = job_id
        job["class"] = cls
        job["scarcity_multiplier_bps"] = scarcity
        job["commit_cutoff_utc"] = cutoff
        path.write_text(json.dumps(job), encoding="utf-8")
        return path

    def test_schemas_are_valid_json_draft_2020_12(self) -> None:
        for name in ("job-v1.schema.json", "artifact-v1.schema.json", "commit-receipt-v1.schema.json"):
            doc = json.loads((SCHEMAS / name).read_text(encoding="utf-8"))
            self.assertEqual(doc["$schema"], "https://json-schema.org/draft/2020-12/schema")
            self.assertIn("required", doc)

    def test_live_preempts_hindcast_and_scarcity_breaks_ties(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            q = farm_queue.FarmQueue(lease_secs=60.0)
            q.enqueue(self._write_job(root / "h1.json", "hind-high", "hindcast", 25_000, "2027-02-01T01:00:00Z"))
            q.enqueue(self._write_job(root / "l1.json", "live-low", "live", 12_000, "2027-02-01T03:00:00Z"))
            q.enqueue(self._write_job(root / "l2.json", "live-high", "live", 20_000, "2027-02-01T03:30:00Z"))

            self.assertEqual(q.claim_next("rig-1", now=100.0).job["job_id"], "live-high")
            self.assertEqual(q.claim_next("rig-1", now=101.0).job["job_id"], "live-low")
            self.assertEqual(q.claim_next("rig-1", now=102.0).job["job_id"], "hind-high")
            self.assertIsNone(q.claim_next("rig-1", now=103.0))

    def test_expired_lease_reclaimed_and_pause_resume(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            q = farm_queue.FarmQueue(lease_secs=30.0)
            jid = q.enqueue(self._write_job(root / "j.json", "job-lease", "live", 15_000, "2027-02-01T03:00:00Z"))

            first = q.claim_next("crashed-rig", now=1000.0)
            self.assertIsNotNone(first)
            self.assertIsNone(q.claim_next("backup-rig", now=1029.0))
            second = q.claim_next("backup-rig", now=1030.0)
            self.assertEqual(second.job["job_id"], jid)
            self.assertEqual(second.attempts, 2)

            q.pause(jid)
            self.assertIsNone(q.claim_next("backup-rig", now=2000.0))
            q.resume(jid)
            self.assertEqual(q.claim_next("backup-rig", now=2001.0).job["job_id"], jid)

    def test_run_next_signs_offline_receipt_and_emits_report_with_escaping(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            q = farm_queue.FarmQueue(lease_secs=60.0, max_vram_gb=24.0, max_workers=2)
            q.enqueue(SAMPLE_JOB)
            res = q.run_next(
                "rig-a",
                root / "out",
                "salt-a",
                ensemble_members=12,
                role_secret_hex="11" * 32,
            )
            self.assertEqual(res["status"], "complete")
            self.assertEqual(res["signature_alg"], "hmac-sha256-offline-sim")
            self.assertGreater(res["telemetry"]["chunks_per_sec"], 0)
            commit = json.loads(Path(res["commit_path"]).read_text(encoding="utf-8"))
            self.assertEqual(commit["signature"]["role"], "forecaster")

            # Score and render both Markdown and HTML reports (verify XSS escaping too).
            art = json.loads(Path(res["artifact_path"]).read_text(encoding="utf-8"))
            obs_path = root / "obs.json"
            obs_path.write_text(
                json.dumps({"observations": {e["key"]: e["p50"] for e in art["entries"]}, "regimes": {}}),
                encoding="utf-8",
            )
            scored = worker.score_submissions(
                SAMPLE_JOB,
                obs_path,
                [(Path(res["artifact_path"]), Path(res["commit_path"]), "salt-a")],
                reveal_now_utc="2027-02-01T04:10:00Z",
                allow_synthetic_offline=True,
            )
            score_path = root / "score.json"
            score_path.write_text(json.dumps(scored), encoding="utf-8")

            md_path, html_path = report.write_reports(
                Path(res["artifact_path"]),
                score_path,
                root / "reports",
                title="Test <script>alert(1)</script> Briefing",
            )
            md = md_path.read_text(encoding="utf-8")
            html_out = html_path.read_text(encoding="utf-8")
            self.assertIn("+8.70%", md)
            self.assertIn("+4.37%", md)
            self.assertIn("Two registered targets are not proof of lasting skill.", md)
            self.assertIn("<svg", html_out)
            self.assertNotIn("<script>alert(1)</script>", html_out)
            self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", html_out)

    def test_blind_holdout_seed_is_deterministic_and_strict(self) -> None:
        h = "a" * 64
        s1 = farm_queue.derive_blind_holdout_seed("hind-1", h)
        s2 = farm_queue.derive_blind_holdout_seed("hind-1", h)
        self.assertEqual(s1, s2)
        self.assertNotEqual(s1, farm_queue.derive_blind_holdout_seed("hind-2", h))
        with self.assertRaises(ValueError):
            farm_queue.derive_blind_holdout_seed("hind-1", "not-a-hash")


if __name__ == "__main__":
    unittest.main()
