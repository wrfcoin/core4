#!/usr/bin/env python3
"""Unit tests for scripts/verify_release_digest_signer.py."""

from __future__ import annotations

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from scripts.verify_release_digest_signer import (
    IN_TOTO_TYPE,
    SLSA_V1_TYPE,
    VerificationError,
    verify_detached_signature,
    verify_release_artifact,
)

GOOD_FPR = "0123456789ABCDEF0123456789ABCDEF01234567"  # pragma: allowlist secret
GOOD_SUBKEY_FPR = "11223344556677889900AABBCCDDEEFF00112233"  # pragma: allowlist secret
OTHER_FPR = "FEDCBA9876543210FEDCBA9876543210FEDCBA98"  # pragma: allowlist secret
EXPECTED_FEATURES = (
    "full-mining,p2p,hsm,upgrade-notice-fetch,"
    "local-proposal-reservation,pin-rejection-fence,share-block-slots"
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def make_status(
    primary_fpr: str,
    *,
    signing_fpr: str | None = None,
    tag: str = "GOODSIG",
    validsig_count: int = 1,
    extra: str = "",
) -> str:
    sig_fpr = signing_fpr or primary_fpr
    lines: list[str] = []
    if tag:
        lines.append(f"[GNUPG:] {tag} {sig_fpr[-16:]} Release Signer")
    for _ in range(validsig_count):
        lines.append(
            f"[GNUPG:] VALIDSIG {sig_fpr} 2026-12-01 1796083200 0 4 0 17 8 00 {primary_fpr}"
        )
    if extra:
        lines.append(extra)
    return "\n".join(lines) + "\n"


class VerifyReleaseDigestSignerTests(unittest.TestCase):
    def _build_fixture(
        self,
        tmpdir: Path,
        *,
        binary: bytes = b"synthetic-node-binary",
        features: str = EXPECTED_FEATURES,
        include_prov_in_sums: bool = True,
        include_manifest_in_sums: bool = True,
        prov_digest_override: str | None = None,
        duplicate_manifest_key: bool = False,
    ) -> dict[str, Path]:
        artifact = tmpdir / "wrfcoin-node-linux-x86_64"
        artifact.write_bytes(binary)
        bin_sha = sha256_bytes(binary)

        prov_path = tmpdir / "wrfcoin-node-linux-x86_64.provenance.json"
        prov_doc = {
            "_type": IN_TOTO_TYPE,
            "predicateType": SLSA_V1_TYPE,
            "subject": [
                {
                    "name": artifact.name,
                    "digest": {"sha256": prov_digest_override or bin_sha},
                }
            ],
            "predicate": {
                "buildDefinition": {
                    "externalParameters": {
                        "source": {
                            "repository": "wrfcoin/core4",
                            "ref": "0" * 40,
                        }
                    }
                }
            },
        }
        prov_path.write_text(json.dumps(prov_doc), encoding="utf-8")

        manifest = tmpdir / "wrfcoin-node-linux-x86_64.build-manifest.env"
        extra = f"\nCARGO_FEATURES={features}" if duplicate_manifest_key else ""
        manifest.write_text(
            f"ARTIFACT_NAME={artifact.name}\n"
            f"ARTIFACT_SHA256={bin_sha}\n"
            f"CARGO_FEATURES={features}{extra}\n",
            encoding="utf-8",
        )

        lines = [f"{bin_sha}  {artifact.name}"]
        if include_prov_in_sums:
            lines.append(f"{sha256_bytes(prov_path.read_bytes())}  {prov_path.name}")
        if include_manifest_in_sums:
            lines.append(f"{sha256_bytes(manifest.read_bytes())}  {manifest.name}")
        sums = tmpdir / "SHA256SUMS"
        sums.write_text("\n".join(lines) + "\n", encoding="utf-8")

        sig = tmpdir / "SHA256SUMS.asc"
        sig.write_text("-----BEGIN PGP SIGNATURE-----\nfake\n-----END PGP SIGNATURE-----\n", encoding="utf-8")
        keyring = tmpdir / "release-keyring.gpg"
        keyring.write_bytes(b"keyring-placeholder")

        return {
            "artifact": artifact,
            "sums": sums,
            "sig": sig,
            "keyring": keyring,
            "provenance": prov_path,
            "manifest": manifest,
        }

    def test_accepts_valid_digest_pinned_signer_provenance_and_features(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            res = verify_release_artifact(
                artifact=fx["artifact"],
                sums_file=fx["sums"],
                sums_sig=fx["sig"],
                keyring=fx["keyring"],
                expected_fingerprints=[GOOD_FPR],
                provenance=fx["provenance"],
                require_provenance=True,
                manifest=fx["manifest"],
                expected_features=EXPECTED_FEATURES,
                list_packets_fn=lambda _: 1,
                gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
            )
            self.assertEqual(res["signer_fingerprint"], GOOD_FPR)
            self.assertEqual(res["features"], EXPECTED_FEATURES)

    def test_subkey_resolves_to_primary_fingerprint_allowlist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            # Pinned primary accepts its signing subkey and reports the primary fingerprint.
            res = verify_release_artifact(
                artifact=fx["artifact"],
                sums_file=fx["sums"],
                sums_sig=fx["sig"],
                keyring=fx["keyring"],
                expected_fingerprints=[GOOD_FPR],
                list_packets_fn=lambda _: 1,
                gpg_verify_fn=lambda _s, _d, _k: (
                    0,
                    make_status(GOOD_FPR, signing_fpr=GOOD_SUBKEY_FPR),
                ),
            )
            self.assertEqual(res["signer_fingerprint"], GOOD_FPR)

            # Pinning only the subkey fingerprint must be rejected.
            with self.assertRaisesRegex(VerificationError, "not in pinned allowlist"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_SUBKEY_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (
                        0,
                        make_status(GOOD_FPR, signing_fpr=GOOD_SUBKEY_FPR),
                    ),
                )

    def test_rejects_missing_goodsig_and_two_validsig(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            with self.assertRaisesRegex(VerificationError, "missing GOODSIG"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR, tag="")),
                )
            with self.assertRaisesRegex(VerificationError, "expected exactly 1 VALIDSIG, found 2"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR, validsig_count=2)),
                )

    def test_rejects_changed_sidecar_bytes_with_unchanged_semantics(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            fx["provenance"].write_text(
                fx["provenance"].read_text(encoding="utf-8") + "\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(VerificationError, "provenance file hash mismatch"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    provenance=fx["provenance"],
                    require_provenance=True,
                    manifest=fx["manifest"],
                    expected_features=EXPECTED_FEATURES,
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            fx["manifest"].write_text(
                fx["manifest"].read_text(encoding="utf-8") + "# harmless comment\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(VerificationError, "manifest file hash mismatch"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    provenance=fx["provenance"],
                    require_provenance=True,
                    manifest=fx["manifest"],
                    expected_features=EXPECTED_FEATURES,
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )

    def test_rejects_tampered_binary_digest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            fx["artifact"].write_bytes(b"tampered-node-binary")
            with self.assertRaisesRegex(VerificationError, "binary digest mismatch"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )

    def test_rejects_wrong_signer_fingerprint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            with self.assertRaisesRegex(VerificationError, "not in pinned allowlist"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(OTHER_FPR)),
                )

    def test_rejects_duplicate_signature_packets_and_revoked_status(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            with self.assertRaisesRegex(VerificationError, "found 2"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 2,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
            with self.assertRaisesRegex(VerificationError, "REVKEYSIG"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR, extra="[GNUPG:] REVKEYSIG ABC")),
                )

    def test_rejects_bad_gpg_exit_and_malformed_or_multiline_fingerprint(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            with self.assertRaisesRegex(VerificationError, "40 uppercase hex"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=["SHORT"],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
            with self.assertRaisesRegex(VerificationError, "single-line"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[f"{GOOD_FPR}\n{OTHER_FPR}"],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
            with self.assertRaisesRegex(VerificationError, "GPG signature verification failed"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (1, ""),
                )

    def test_rejects_missing_duplicate_and_traversal_sums_entries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            good_sha = sha256_bytes(fx["artifact"].read_bytes())
            for content, pattern in [
                (f"{good_sha}  other-binary\n", "missing from SHA256SUMS"),
                (f"{good_sha}  {fx['artifact'].name}\n{good_sha}  {fx['artifact'].name}\n", "duplicate SHA256SUMS"),
                (f"{good_sha}  ../wrfcoin-node-linux-x86_64\n", "unsafe artifact name"),
            ]:
                fx["sums"].write_text(content, encoding="utf-8")
                with self.assertRaisesRegex(VerificationError, pattern):
                    verify_release_artifact(
                        artifact=fx["artifact"],
                        sums_file=fx["sums"],
                        sums_sig=fx["sig"],
                        keyring=fx["keyring"],
                        expected_fingerprints=[GOOD_FPR],
                        list_packets_fn=lambda _: 1,
                        gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                    )

    def test_rejects_uncovered_or_mismatched_provenance_and_missing_feature(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp), include_prov_in_sums=False)
            with self.assertRaisesRegex(VerificationError, "not covered by signed SHA256SUMS"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    provenance=fx["provenance"],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp), prov_digest_override="a" * 64)
            with self.assertRaisesRegex(VerificationError, "provenance digest mismatch"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    provenance=fx["provenance"],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp), features="full-mining,p2p")
            with self.assertRaisesRegex(VerificationError, "CARGO_FEATURES mismatch"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    manifest=fx["manifest"],
                    expected_features=EXPECTED_FEATURES,
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp), duplicate_manifest_key=True)
            with self.assertRaisesRegex(VerificationError, "duplicate or empty manifest key"):
                verify_release_artifact(
                    artifact=fx["artifact"],
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    manifest=fx["manifest"],
                    expected_features=EXPECTED_FEATURES,
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )

    def test_rejects_symlink_and_verifies_detached_only_helper(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fx = self._build_fixture(Path(tmp))
            link = Path(tmp) / "symlink-node"
            link.symlink_to(fx["artifact"])
            with self.assertRaisesRegex(VerificationError, "regular non-symlink"):
                verify_release_artifact(
                    artifact=link,
                    sums_file=fx["sums"],
                    sums_sig=fx["sig"],
                    keyring=fx["keyring"],
                    expected_fingerprints=[GOOD_FPR],
                    list_packets_fn=lambda _: 1,
                    gpg_verify_fn=lambda _s, _d, _k: (0, make_status(GOOD_FPR)),
                )
            det = verify_detached_signature(
                data=fx["artifact"],
                sig=fx["sig"],
                keyring=fx["keyring"],
                expected_fingerprints=[GOOD_FPR],
                list_packets_fn=lambda _: 1,
                gpg_verify_fn=lambda _s, _d, _k: (
                    0,
                    make_status(GOOD_FPR, signing_fpr=GOOD_SUBKEY_FPR),
                ),
            )
            self.assertEqual(det["signer_fingerprint"], GOOD_FPR)

    def test_default_gpg_verify_disables_auto_key_retrieve(self) -> None:
        from unittest import mock
        from scripts.verify_release_digest_signer import default_gpg_verify

        captured: list[list[str]] = []

        def fake_run(cmd, **_kwargs):
            captured.append(list(cmd))
            return mock.Mock(returncode=0, stdout="")

        with mock.patch("scripts.verify_release_digest_signer.subprocess.run", side_effect=fake_run):
            default_gpg_verify(Path("SHA256SUMS.asc"), Path("SHA256SUMS"), Path("ring.gpg"))
        self.assertEqual(len(captured), 1)
        self.assertIn("--no-auto-key-retrieve", captured[0])
        self.assertIn("--no-default-keyring", captured[0])


if __name__ == "__main__":
    unittest.main()
