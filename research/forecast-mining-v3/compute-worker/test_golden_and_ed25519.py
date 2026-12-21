#!/usr/bin/env python3
"""Tests for cross-language golden vectors and real OpenSSL Ed25519 role-key receipts."""
from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

BASE = Path(__file__).resolve().parent
sys.path.insert(0, str(BASE))

import ed25519_signer  # noqa: E402
import export_golden_vectors  # noqa: E402
import worker  # noqa: E402

SAMPLE_JOB = BASE / "sample_job.json"
GOLDEN_PATH = BASE.parent / "schemas" / "golden-vectors-v1.json"


class GoldenAndEd25519Tests(unittest.TestCase):
    def test_golden_vectors_file_verifies_exactly(self) -> None:
        doc = json.loads(GOLDEN_PATH.read_text(encoding="utf-8"))
        export_golden_vectors.verify_vectors(doc)
        self.assertGreaterEqual(len(doc["pinball_loss_scaled"]), 6)
        self.assertGreaterEqual(len(doc["crps_proxy_scaled"]), 6)
        self.assertEqual(doc["end_to_end_score"]["multiplier_bps"], 25_000)

    def test_pinball_tau_domain_matches_rust_ref(self) -> None:
        self.assertEqual(worker.pinball_loss_scaled(10, 5, 0), 0)
        self.assertEqual(worker.pinball_loss_scaled(10, 5, 10_000), 50_000)
        for bad_tau in (-1, 10_001, True, 5_000.0):
            with self.assertRaisesRegex(ValueError, "tau_bps out of range"):
                worker.pinball_loss_scaled(10, 5, bad_tau)  # type: ignore[arg-type]

    def test_checked_i64_score_export_boundaries(self) -> None:
        # 142: exact signed 64-bit endpoints pass; adjacent values fail without narrowing.
        lo = -(1 << 63)
        hi = (1 << 63) - 1
        self.assertEqual(worker.checked_i64_score(lo), lo)
        self.assertEqual(worker.checked_i64_score(hi), hi)
        for bad in (lo - 1, hi + 1, True, 1.0):
            with self.assertRaisesRegex(ValueError, "signed 64-bit"):
                worker.checked_i64_score(bad)  # type: ignore[arg-type]

    def test_ed25519_sign_verify_and_refusals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            key_a = root / "forecaster_a.pem"
            key_b = root / "forecaster_b.pem"
            pub_a = ed25519_signer.generate_forecaster_keypair(key_a)
            pub_b = ed25519_signer.generate_forecaster_keypair(key_b)
            self.assertEqual(len(pub_a), 64)
            self.assertNotEqual(pub_a, pub_b)
            self.assertEqual(key_a.stat().st_mode & 0o777, 0o600)

            res = worker.run_job(SAMPLE_JOB, root / "run", miner_id="rig-ed", salt="s-ed", ensemble_members=8)
            commit = json.loads(Path(res["commit_path"]).read_text(encoding="utf-8"))
            signed = ed25519_signer.sign_commit_receipt_ed25519(commit, key_a)
            self.assertEqual(signed["signature"]["alg"], "ed25519")
            self.assertEqual(signed["signature"]["role"], "forecaster")
            self.assertEqual(len(signed["signature"]["sig_hex"]), 128)
            self.assertTrue(ed25519_signer.verify_commit_receipt_ed25519(signed))

            # Tamper payload -> verify fails.
            tampered = dict(signed)
            tampered["entry_count"] = signed["entry_count"] + 1
            self.assertFalse(ed25519_signer.verify_commit_receipt_ed25519(tampered))

            # Wrong pubkey -> verify fails.
            wrong_pub = {**signed, "signature": {**signed["signature"], "signer_pubkey_hex": pub_b}}
            self.assertFalse(ed25519_signer.verify_commit_receipt_ed25519(wrong_pub))

            # Overly open key permissions -> refused.
            os.chmod(key_a, 0o644)
            with self.assertRaisesRegex(ValueError, "0600"):
                ed25519_signer.sign_commit_receipt_ed25519(commit, key_a)


if __name__ == "__main__":
    unittest.main()
