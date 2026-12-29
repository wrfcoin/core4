#!/usr/bin/env python3
"""Real-GPG and parsed-workflow integration tests for release signing gates.

Uses disposable temporary GNUPGHOME directories and throwaway keys only.
Exercises:
  - scripts/verify_release_signatures.sh with pinned primary and signing subkeys
  - scripts/verify_release_digest_signer.py against real GPG output
  - Actual Bash `run:` blocks parsed from .github/workflows/release-signing.yml
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

try:
    import yaml
except ImportError:  # pragma: no cover - CI asserts pyyaml is installed
    yaml = None

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/release-signing.yml"
VERIFY_SIGS = ROOT / "scripts/verify_release_signatures.sh"
FEATURES = (
    "full-mining,p2p,hsm,upgrade-notice-fetch,"
    "local-proposal-reservation,pin-rejection-fence,share-block-slots"
)
COMMIT = "a" * 40
IN_TOTO_TYPE = "https://in-toto.io/Statement/v1"
SLSA_V1_TYPE = "https://slsa.dev/provenance/v1"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class EphemeralGpgHome:
    """Isolated throwaway GnuPG home with primary + signing subkey support."""

    def __init__(self, path: Path) -> None:
        self.home = path
        self.home.mkdir(parents=True, exist_ok=True)
        self.home.chmod(stat.S_IRWXU)
        self.env = {**os.environ, "GNUPGHOME": str(self.home)}

    def _gpg(self, *args: str, input_bytes: bytes | None = None) -> subprocess.CompletedProcess[bytes]:
        return subprocess.run(
            ["gpg", "--batch", "--yes", *args],
            env=self.env,
            input=input_bytes,
            capture_output=True,
            check=True,
        )

    def create_key_with_subkey(self, uid: str) -> tuple[str, str]:
        self._gpg("--pinentry-mode", "loopback", "--passphrase", "", "--quick-gen-key", uid, "ed25519", "cert", "never")
        primary_fpr = self._list_fprs(uid)[0]
        self._gpg("--pinentry-mode", "loopback", "--passphrase", "", "--quick-add-key", primary_fpr, "ed25519", "sign", "never")
        all_fprs = self._list_fprs(uid)
        sub_fprs = [f for f in all_fprs if f != primary_fpr]
        if not sub_fprs:
            raise RuntimeError(f"failed to add signing subkey for {uid}")
        return primary_fpr, sub_fprs[-1]

    def create_primary_signer(self, uid: str) -> str:
        self._gpg("--pinentry-mode", "loopback", "--passphrase", "", "--quick-gen-key", uid, "ed25519", "sign,cert", "never")
        return self._list_fprs(uid)[0]

    def _list_fprs(self, uid: str) -> list[str]:
        out = self._gpg("--with-colons", "--list-secret-keys", uid).stdout.decode("utf-8")
        return [line.split(":")[9].upper() for line in out.splitlines() if line.startswith("fpr:")]

    def export_public(self, fpr: str) -> bytes:
        return self._gpg("--export", fpr).stdout

    def import_public(self, data: bytes) -> None:
        self._gpg("--import", input_bytes=data)

    def sign_detached(self, path: Path, key_fpr: str) -> Path:
        # Trailing `!` forces GnuPG to sign with that exact key/subkey rather than auto-selecting.
        self._gpg(
            "--pinentry-mode", "loopback", "--passphrase", "",
            "--local-user", f"{key_fpr}!",
            "--armor", "--detach-sign", str(path),
        )
        return path.with_name(path.name + ".asc")


def _load_step_script(job_name: str, step_name: str) -> tuple[str, str | None]:
    assert yaml is not None, "pyyaml is required for parsed workflow tests"
    doc = yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))
    for step in doc["jobs"][job_name]["steps"]:
        if step.get("name") == step_name:
            return step["run"], step.get("working-directory")
    raise AssertionError(f"step {step_name!r} not found in job {job_name!r}")


def _populate_release_artifacts(
    checkout: Path,
    *,
    binaries: tuple[str, ...] = ("wrfcoin-node-linux-x86_64", "wrfcoin-node-linux-aarch64"),
    features: str = FEATURES,
    include_manifests: bool = True,
) -> Path:
    art = checkout / "artifacts"
    art.mkdir(parents=True, exist_ok=True)
    sums_lines: list[str] = []
    chk_lines: list[str] = ["# WRFCoin Release Checksums", ""]

    for name in binaries:
        bin_path = art / name
        bin_bytes = f"synthetic-binary-{name}\n".encode("utf-8")
        bin_path.write_bytes(bin_bytes)
        bin_sha = sha256_bytes(bin_bytes)

        buildinfo = art / f"{name}.buildinfo.json"
        buildinfo.write_text(json.dumps({"target": name, "features": features}), encoding="utf-8")

        prov = art / f"{name}.provenance.json"
        prov_doc = {
            "_type": IN_TOTO_TYPE,
            "predicateType": SLSA_V1_TYPE,
            "subject": [{"name": name, "digest": {"sha256": bin_sha}}],
            "predicate": {
                "buildDefinition": {
                    "externalParameters": {
                        "source": {"repository": "wrfcoin/core4", "ref": COMMIT}
                    }
                }
            },
        }
        prov.write_text(json.dumps(prov_doc), encoding="utf-8")

        tracked = [bin_path, buildinfo, prov]
        if include_manifests:
            manifest = art / f"{name}.build-manifest.env"
            manifest.write_text(
                f"SOURCE_COMMIT={COMMIT}\nARTIFACT_NAME={name}\n"
                f"ARTIFACT_SHA256={bin_sha}\nCARGO_FEATURES={features}\n",
                encoding="utf-8",
            )
            tracked.append(manifest)

        for item in tracked:
            digest = sha256_bytes(item.read_bytes())
            sums_lines.append(f"{digest}  {item.name}")
            chk_lines.append(f"{digest}  {item.name}")

    (art / "SHA256SUMS").write_text("\n".join(sums_lines) + "\n", encoding="utf-8")
    (art / "CHECKSUMS.txt").write_text("\n".join(chk_lines) + "\n", encoding="utf-8")
    return art


def _sign_all(art: Path, gpg: EphemeralGpgHome, key_fpr: str) -> None:
    for item in sorted(art.iterdir()):
        if not item.is_file():
            continue
        if item.name.endswith((".asc", ".sig", ".sha256", ".sha512")):
            continue
        gpg.sign_detached(item, key_fpr)


def _setup_checkout(tmp: Path) -> Path:
    checkout = tmp / "checkout"
    (checkout / "scripts").mkdir(parents=True)
    for name in ("verify_release_signatures.sh", "verify_release_digest_signer.py"):
        dst = checkout / "scripts" / name
        shutil.copy2(ROOT / "scripts" / name, dst)
        if name.endswith(".sh"):
            dst.chmod(0o755)
    return checkout


@unittest.skipIf(shutil.which("gpg") is None, "gpg unavailable")
class RealGpgAndWorkflowTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)
        self.signer = EphemeralGpgHome(self.root / "signer-gnupg")
        self.verifier = EphemeralGpgHome(self.root / "verifier-gnupg")
        self.primary_a = self.signer.create_primary_signer("Release Primary A <a@example.invalid>")
        self.primary_b, self.subkey_b = self.signer.create_key_with_subkey("Release Subkey B <b@example.invalid>")
        self.other_primary, self.other_subkey = self.signer.create_key_with_subkey("Other Signer <other@example.invalid>")
        # Import all public certs into verifier so mixed-signer failures prove allowlist enforcement, not just missing key.
        for fpr in (self.primary_a, self.primary_b, self.other_primary):
            self.verifier.import_public(self.signer.export_public(fpr))

    def _run_verify_script(self, art: Path, pins: str | None) -> subprocess.CompletedProcess[str]:
        env = dict(self.verifier.env)
        if pins is None:
            env.pop("RELEASE_SIGNING_FINGERPRINTS", None)
        else:
            env["RELEASE_SIGNING_FINGERPRINTS"] = pins
        return subprocess.run(
            ["bash", str(VERIFY_SIGS), str(art)],
            env=env,
            capture_output=True,
            text=True,
        )

    def _run_step(
        self,
        checkout: Path,
        job: str,
        step: str,
        extra_env: dict[str, str],
    ) -> subprocess.CompletedProcess[str]:
        script, workdir = _load_step_script(job, step)
        cwd = checkout / workdir if workdir else checkout
        env = {**self.verifier.env, "RELEASE_NODE_FEATURES": FEATURES, **extra_env}
        return subprocess.run(
            ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
        )

    def test_verify_release_signatures_primary_and_subkey_happy_paths(self) -> None:
        art_a = _populate_release_artifacts(self.root / "primary")
        _sign_all(art_a, self.signer, self.primary_a)
        r = self._run_verify_script(art_a, self.primary_a)
        self.assertEqual(r.returncode, 0, r.stderr + r.stdout)

        # Signing subkey succeeds when its PRIMARY fingerprint is pinned.
        art_b = _populate_release_artifacts(self.root / "subkey")
        _sign_all(art_b, self.signer, self.subkey_b)
        r = self._run_verify_script(art_b, self.primary_b)
        self.assertEqual(r.returncode, 0, r.stderr + r.stdout)

        # Pinning only the subkey fingerprint must FAIL.
        r = self._run_verify_script(art_b, self.subkey_b)
        self.assertNotEqual(r.returncode, 0)

    def test_rejects_mixed_signer_even_when_both_certs_are_present(self) -> None:
        # Mixed signers: pinned primary signs SHA256SUMS, another cert's
        # signing subkey signs individual artifacts / CHECKSUMS.txt.
        for target_name in (
            "wrfcoin-node-linux-x86_64",
            "wrfcoin-node-linux-x86_64.build-manifest.env",
            "wrfcoin-node-linux-x86_64.provenance.json",
            "CHECKSUMS.txt",
        ):
            with self.subTest(mixed_file=target_name):
                art = _populate_release_artifacts(self.root / f"mixed-{target_name}")
                _sign_all(art, self.signer, self.subkey_b)
                # Overwrite one artifact's signature with the other cert's signing subkey.
                self.signer.sign_detached(art / target_name, self.other_subkey)
                r = self._run_verify_script(art, self.primary_b)
                self.assertNotEqual(r.returncode, 0, f"mixed signer on {target_name} unexpectedly passed")
                self.assertIn(target_name, r.stderr)

    def _two_packets_one_armor(self, asc: Path) -> None:
        raw = self.signer._gpg("--dearmor", input_bytes=asc.read_bytes()).stdout
        armored = self.signer._gpg("--enarmor", input_bytes=raw + raw).stdout.decode("utf-8")
        asc.write_text(armored.replace("ARMORED FILE", "SIGNATURE"), encoding="utf-8")

    def test_rejects_two_signatures_on_binary_and_sha256sums(self) -> None:
        art = _populate_release_artifacts(self.root / "two-sigs")
        _sign_all(art, self.signer, self.subkey_b)
        for name in ("wrfcoin-node-linux-x86_64", "SHA256SUMS"):
            asc = art / f"{name}.asc"
            original = asc.read_text(encoding="utf-8")
            asc.write_text(original + original, encoding="utf-8")
            r = self._run_verify_script(art, self.primary_b)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn(f"{name}.asc", r.stderr)
            self._two_packets_one_armor(asc)
            r = self._run_verify_script(art, self.primary_b)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn(f"{name}.asc", r.stderr)
            asc.write_text(original, encoding="utf-8")

    def test_rejects_omitted_empty_multiline_and_invalid_pins(self) -> None:
        art = _populate_release_artifacts(self.root / "bad-pins")
        _sign_all(art, self.signer, self.subkey_b)
        for bad in (None, "", "   ", f"{self.primary_b}\n{self.primary_a}", "NOT_A_FINGERPRINT"):
            with self.subTest(pins=bad):
                r = self._run_verify_script(art, bad)
                self.assertNotEqual(r.returncode, 0)

    def test_rejects_changed_sidecar_bytes_with_real_gpg(self) -> None:
        checkout = _setup_checkout(self.root)
        art = _populate_release_artifacts(checkout)
        _sign_all(art, self.signer, self.subkey_b)
        prov = art / "wrfcoin-node-linux-x86_64.provenance.json"
        prov.write_text(prov.read_text(encoding="utf-8") + " ", encoding="utf-8")
        # Re-sign the modified provenance so signature check passes and hash binding is isolated.
        self.signer.sign_detached(prov, self.subkey_b)
        r = self._run_step(
            checkout,
            "verify-signatures",
            "Verify binary digests, pinned signer, provenance, and features",
            {"RELEASE_SIGNING_FINGERPRINTS": self.primary_b},
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("provenance file hash mismatch", r.stderr)

    @unittest.skipIf(yaml is None, "pyyaml unavailable")
    def test_parsed_presign_feature_check_step(self) -> None:
        checkout = _setup_checkout(self.root / "presign")
        # Happy path
        _populate_release_artifacts(checkout)
        r = self._run_step(checkout, "sign-binaries", "Verify release feature manifests before signing", {})
        self.assertEqual(r.returncode, 0, r.stderr + r.stdout)

        # Missing manifest for one of two binaries must FAIL.
        (checkout / "artifacts/wrfcoin-node-linux-aarch64.build-manifest.env").unlink()
        r = self._run_step(checkout, "sign-binaries", "Verify release feature manifests before signing", {})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("missing build manifest", r.stdout + r.stderr)

        # Wrong feature list must FAIL.
        c2 = _setup_checkout(self.root / "presign-wrong")
        _populate_release_artifacts(c2, features="full-mining,p2p")
        r = self._run_step(c2, "sign-binaries", "Verify release feature manifests before signing", {})
        self.assertNotEqual(r.returncode, 0)

        # No binaries must FAIL.
        c3 = _setup_checkout(self.root / "presign-empty")
        (c3 / "artifacts").mkdir(parents=True)
        r = self._run_step(c3, "sign-binaries", "Verify release feature manifests before signing", {})
        self.assertNotEqual(r.returncode, 0)

    @unittest.skipIf(yaml is None, "pyyaml unavailable")
    def test_parsed_verifier_steps_end_to_end_and_failures(self) -> None:
        checkout = _setup_checkout(self.root / "verify-steps")
        art = _populate_release_artifacts(checkout)
        _sign_all(art, self.signer, self.subkey_b)

        # Both verification steps succeed with pinned primary for signing subkey.
        for step in (
            "Verify all signatures",
            "Verify binary digests, pinned signer, provenance, and features",
        ):
            r = self._run_step(checkout, "verify-signatures", step, {"RELEASE_SIGNING_FINGERPRINTS": self.primary_b})
            self.assertEqual(r.returncode, 0, f"{step}: {r.stderr}\n{r.stdout}")

        # Empty, multiline, invalid fingerprint variable must FAIL both steps.
        for bad in ("", f"{self.primary_b}\n{self.primary_a}", "BADFPR"):
            for step in (
                "Verify all signatures",
                "Verify binary digests, pinned signer, provenance, and features",
            ):
                with self.subTest(step=step, bad=bad):
                    r = self._run_step(checkout, "verify-signatures", step, {"RELEASE_SIGNING_FINGERPRINTS": bad})
                    self.assertNotEqual(r.returncode, 0)

        # Missing manifest must FAIL verifier step.
        c_noman = _setup_checkout(self.root / "verify-noman")
        art_noman = _populate_release_artifacts(c_noman, include_manifests=False)
        _sign_all(art_noman, self.signer, self.subkey_b)
        r = self._run_step(
            c_noman,
            "verify-signatures",
            "Verify binary digests, pinned signer, provenance, and features",
            {"RELEASE_SIGNING_FINGERPRINTS": self.primary_b},
        )
        self.assertNotEqual(r.returncode, 0)

        # No binaries must FAIL verifier step.
        c_nobin = _setup_checkout(self.root / "verify-nobin")
        (c_nobin / "artifacts").mkdir(parents=True)
        r = self._run_step(
            c_nobin,
            "verify-signatures",
            "Verify binary digests, pinned signer, provenance, and features",
            {"RELEASE_SIGNING_FINGERPRINTS": self.primary_b},
        )
        self.assertNotEqual(r.returncode, 0)

        # Signed wrong feature list must FAIL verifier step.
        c_feat = _setup_checkout(self.root / "verify-wrong-feat")
        art_feat = _populate_release_artifacts(c_feat, features="full-mining,p2p")
        _sign_all(art_feat, self.signer, self.subkey_b)
        r = self._run_step(
            c_feat,
            "verify-signatures",
            "Verify binary digests, pinned signer, provenance, and features",
            {"RELEASE_SIGNING_FINGERPRINTS": self.primary_b},
        )
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("CARGO_FEATURES mismatch", r.stderr)

        # Mixed signer must FAIL parsed "Verify all signatures" step.
        c_mix = _setup_checkout(self.root / "verify-mixed")
        art_mix = _populate_release_artifacts(c_mix)
        _sign_all(art_mix, self.signer, self.subkey_b)
        self.signer.sign_detached(art_mix / "wrfcoin-node-linux-x86_64", self.other_subkey)
        r = self._run_step(
            c_mix,
            "verify-signatures",
            "Verify all signatures",
            {"RELEASE_SIGNING_FINGERPRINTS": self.primary_b},
        )
        self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
