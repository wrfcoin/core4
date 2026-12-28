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

    def test_report_rejects_mismatched_artifact_and_score_job_ids(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            art = json.loads(SAMPLE_JOB.read_text(encoding="utf-8"))
            r1 = worker.run_job(SAMPLE_JOB, root / "o1", "rig-a", "s1", ensemble_members=4)
            other_job = dict(art, job_id="other-job-2")
            other_path = root / "other.json"
            other_path.write_text(json.dumps(other_job), encoding="utf-8")
            r2 = worker.run_job(other_path, root / "o2", "rig-a", "s2", ensemble_members=4)
            art2 = json.loads(Path(r2["artifact_path"]).read_text(encoding="utf-8"))
            obs_path = root / "obs.json"
            obs_path.write_text(
                json.dumps({"observations": {e["key"]: e["p50"] for e in art2["entries"]}, "regimes": {}}),
                encoding="utf-8",
            )
            scored2 = worker.score_submissions(
                other_path,
                obs_path,
                [(Path(r2["artifact_path"]), Path(r2["commit_path"]), "s2")],
                reveal_now_utc="2027-02-01T04:10:00Z",
                allow_synthetic_offline=True,
            )
            score_path = root / "score2.json"
            score_path.write_text(json.dumps(scored2), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "JOB_ID_MISMATCH"):
                report.write_reports(Path(r1["artifact_path"]), score_path, root / "rep")

    def test_stale_lease_and_pause_resume_completion_refused_and_file_change_detected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            jp = self._write_job(root / "j.json", "job-stale", "live", 15_000, "2027-02-01T03:00:00Z")
            q = farm_queue.FarmQueue(lease_secs=30.0)
            q.enqueue(jp)

            # 134: lease reassigned after expiry; stale completion rejected, new lease intact.
            first = q.claim_next("rig-old", now=100.0)
            old_attempt = first.attempts
            second = q.claim_next("rig-new", now=131.0)
            self.assertEqual(second.claimed_by, "rig-new")
            with self.assertRaisesRegex(ValueError, "STALE_LEASE"):
                q.complete_lease("job-stale", "rig-old", old_attempt, {"status": "complete"})
            self.assertEqual(q.items["job-stale"].status, "leased")
            self.assertEqual(q.items["job-stale"].claimed_by, "rig-new")

            # 136: pause + resume invalidates prior lease completion attempt.
            new_attempt = second.attempts
            q.pause("job-stale")
            with self.assertRaisesRegex(ValueError, "STALE_LEASE"):
                q.complete_lease("job-stale", "rig-new", new_attempt, {"status": "complete"})
            q.resume("job-stale")
            with self.assertRaisesRegex(ValueError, "STALE_LEASE"):
                q.complete_lease("job-stale", "rig-new", new_attempt, {"status": "complete"})
            self.assertEqual(q.items["job-stale"].status, "queued")

            # 135: replacing job file between enqueue and run_next is refused.
            mutated = json.loads(jp.read_text(encoding="utf-8"))
            mutated["scarcity_multiplier_bps"] = 29_999
            jp.write_text(json.dumps(mutated), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "JOB_FILE_CHANGED_AFTER_ENQUEUE"):
                q.run_next("rig-new", root / "out", "salt", ensemble_members=4, now=200.0)
            self.assertNotEqual(q.items["job-stale"].status, "complete")

    def test_max_workers_is_telemetry_only_not_enforced_by_claim_next(self) -> None:
        # 140 Evidence: FarmQueue(max_workers=2) still allows a 3rd concurrent lease.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            q = farm_queue.FarmQueue(lease_secs=60.0, max_workers=2)
            for i in range(3):
                q.enqueue(self._write_job(root / f"j{i}.json", f"job-{i}", "live", 15_000, "2027-02-01T03:00:00Z"))
            c1 = q.claim_next("w1", now=10.0)
            c2 = q.claim_next("w2", now=10.0)
            c3 = q.claim_next("w3", now=10.0)
            self.assertIsNotNone(c1)
            self.assertIsNotNone(c2)
            self.assertIsNotNone(c3)
            self.assertEqual(sum(1 for it in q.items.values() if it.status == "leased"), 3)

    def test_report_markup_escaping_parity_and_atomic_write_on_html_failure(self) -> None:
        from unittest import mock
        import report

        artifact = {
            "job_id": "job-rpt-1",
            "backend": "cpu-ref",
            "ensemble_members": 4,
            "entries": [
                {
                    "tile": "35.0,-97.0",
                    "lead_h": 12,
                    "variable": "temp_2m",
                    "p10": -125,
                    "p50": 350,
                    "p90": 900,
                }
            ],
        }
        score_report = {
            "job_id": "job-rpt-1",
            "ensemble_crps_scaled": 1234,
            "multiplier_bps": 15_000,
            "results": [
                {
                    "miner_id": "m1",
                    "matched_obs": 2,
                    "mean_crps_scaled": 1234,
                    "clone_group_size": 1,
                    "marginal_improvement_scaled": 100,
                    "multiplier_bps": 15_000,
                    "weighted_points": 200,
                }
            ],
        }
        evil_title = "Briefing <script>alert(1)</script>\n## Injected"
        md = report.generate_report_markdown(artifact, score_report, title=evil_title)
        ht = report.generate_report_html(artifact, score_report, title=evil_title)
        self.assertNotIn("<script>", md)
        self.assertNotIn("\n## Injected", md)
        self.assertNotIn("<script>", ht)
        self.assertIn("&lt;script&gt;", md)
        self.assertIn("&lt;script&gt;", ht)
        # Same sign, precision, and units across formats.
        self.assertIn("-1.25 °C", md)
        self.assertIn("-1.25 °C", ht)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ap = root / "art.json"
            sp = root / "score.json"
            ap.write_text(json.dumps(artifact), encoding="utf-8")
            sp.write_text(json.dumps(score_report), encoding="utf-8")
            out_dir = root / "out"
            md_path, html_path = report.write_reports(ap, sp, out_dir, title="Old")
            old_md = md_path.read_text(encoding="utf-8")
            old_html = html_path.read_text(encoding="utf-8")

            with mock.patch.object(report, "generate_report_html", side_effect=RuntimeError("boom")):
                with self.assertRaisesRegex(RuntimeError, "boom"):
                    report.write_reports(ap, sp, out_dir, title="New")
            self.assertEqual(md_path.read_text(encoding="utf-8"), old_md)
            self.assertEqual(html_path.read_text(encoding="utf-8"), old_html)


if __name__ == "__main__":
    unittest.main()
