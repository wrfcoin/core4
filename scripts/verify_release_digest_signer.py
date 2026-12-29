#!/usr/bin/env python3
"""Offline pre-run verifier for a release binary's digest, pinned signer, provenance, and features.

Checks the signature on SHA256SUMS against a pinned signer fingerprint, then the binary,
its provenance and its build manifest against the signed digests.
Never downloads keys, never contacts keyservers or the network, never runs the binary.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Callable, Sequence

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
FPR40_RE = re.compile(r"^[0-9A-F]{40}$")
SHA256SUM_LINE_RE = re.compile(r"^([0-9a-f]{64}) [ *](.+)$")
IN_TOTO_TYPE = "https://in-toto.io/Statement/v1"
SLSA_V1_TYPE = "https://slsa.dev/provenance/v1"


class VerificationError(ValueError):
    """Raised when any release verification check fails."""


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise VerificationError(reason)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def parse_sha256sums(text: str) -> dict[str, str]:
    entries: dict[str, str] = {}
    for idx, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        match = SHA256SUM_LINE_RE.match(line)
        require(match is not None, f"malformed SHA256SUMS line {idx}")
        digest, name = match.group(1), match.group(2)
        require(
            name == os.path.basename(name) and name not in ("", ".", "..") and "/" not in name and "\\" not in name,
            f"unsafe artifact name in SHA256SUMS line {idx}: {name!r}",
        )
        require(name not in entries, f"duplicate SHA256SUMS entry for {name!r}")
        entries[name] = digest
    require(bool(entries), "SHA256SUMS contains no entries")
    return entries


def parse_manifest_env(text: str) -> dict[str, str]:
    fields: dict[str, str] = {}
    for idx, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        require("=" in line, f"malformed manifest line {idx}")
        key, value = line.split("=", 1)
        require(bool(key) and key not in fields, f"duplicate or empty manifest key {key!r}")
        fields[key] = value
    return fields


def default_list_packets(sig_path: Path, gpg_bin: str = "gpg") -> int:
    proc = subprocess.run(
        [gpg_bin, "--batch", "--list-packets", str(sig_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    require(proc.returncode == 0, f"gpg --list-packets failed for {sig_path.name}")
    return sum(1 for line in proc.stdout.splitlines() if ":signature packet:" in line)


def default_gpg_verify(
    sig_path: Path,
    data_path: Path,
    keyring_path: Path,
    gpg_bin: str = "gpg",
) -> tuple[int, str]:
    proc = subprocess.run(
        [
            gpg_bin,
            "--batch",
            "--no-auto-key-retrieve",
            "--no-default-keyring",
            "--keyring",
            str(keyring_path),
            "--status-fd",
            "1",
            "--verify",
            str(sig_path),
            str(data_path),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.returncode, proc.stdout


def parse_and_check_gpg_status(
    returncode: int,
    status_output: str,
    expected_fingerprints: set[str],
) -> str:
    require(returncode == 0, "GPG signature verification failed")
    bad_markers = ("BADSIG", "ERRSIG", "EXPSIG", "EXPKEYSIG", "REVKEYSIG", "NO_PUBKEY")
    has_goodsig = False
    valid_fprs: list[str] = []
    for raw_line in status_output.splitlines():
        if not raw_line.startswith("[GNUPG:] "):
            continue
        parts = raw_line.split()
        if len(parts) < 2:
            continue
        tag = parts[1]
        require(tag not in bad_markers, f"GPG verification reported {tag}")
        if tag == "GOODSIG":
            has_goodsig = True
        elif tag == "VALIDSIG":
            require(len(parts) >= 3, "malformed VALIDSIG status line")
            # Field index 2 is the signing subkey/primary fpr; field index 11 in GnuPG
            # is the primary key fingerprint when present. Accept only if matched against pin.
            signing_fpr = parts[2].upper()
            require(FPR40_RE.match(signing_fpr) is not None, "malformed VALIDSIG signing fingerprint")
            primary_fpr = parts[11].upper() if len(parts) >= 12 and FPR40_RE.match(parts[11].upper()) else signing_fpr
            valid_fprs.append(primary_fpr)
    require(has_goodsig, "GPG status missing GOODSIG")
    require(len(valid_fprs) == 1, f"expected exactly 1 VALIDSIG, found {len(valid_fprs)}")
    matched = valid_fprs[0]
    require(
        matched in expected_fingerprints,
        f"signer fingerprint {matched} is not in pinned allowlist",
    )
    return matched


def verify_provenance_doc(
    provenance_path: Path,
    artifact_name: str,
    actual_sha256: str,
) -> dict[str, str]:
    try:
        doc = json.loads(provenance_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise VerificationError(f"failed to parse provenance JSON: {exc}") from exc
    require(isinstance(doc, dict), "provenance must be a JSON object")
    require(doc.get("_type") == IN_TOTO_TYPE, f"unexpected provenance _type: {doc.get('_type')!r}")
    require(doc.get("predicateType") == SLSA_V1_TYPE, f"unexpected predicateType: {doc.get('predicateType')!r}")
    subjects = doc.get("subject")
    require(isinstance(subjects, list) and len(subjects) == 1, "provenance must contain exactly one subject")
    subject = subjects[0]
    require(isinstance(subject, dict), "provenance subject must be an object")
    require(subject.get("name") == artifact_name, f"provenance subject name mismatch: {subject.get('name')!r}")
    digest = (subject.get("digest") or {}).get("sha256")
    require(isinstance(digest, str) and HEX64_RE.match(digest) is not None, "provenance missing valid sha256 digest")
    require(digest == actual_sha256, f"provenance digest mismatch: {digest} != {actual_sha256}")
    predicate = doc.get("predicate") or {}
    source = ((predicate.get("buildDefinition") or {}).get("externalParameters") or {}).get("source") or {}
    return {
        "source_repo": str(source.get("repository", "")),
        "source_ref": str(source.get("ref", "")),
    }


def parse_pinned_fingerprints(expected_fingerprints: Sequence[str]) -> set[str]:
    require(bool(expected_fingerprints), "at least one --expected-fingerprint is required")
    pinned: set[str] = set()
    for raw in expected_fingerprints:
        require("\n" not in raw and "\r" not in raw, "expected fingerprint must be single-line")
        norm = raw.strip().replace(" ", "").upper()
        require(FPR40_RE.match(norm) is not None, f"expected fingerprint must be 40 uppercase hex chars: {raw!r}")
        pinned.add(norm)
    return pinned


def verify_detached_signature(
    *,
    data: Path,
    sig: Path,
    keyring: Path,
    expected_fingerprints: Sequence[str],
    list_packets_fn: Callable[[Path], int] = default_list_packets,
    gpg_verify_fn: Callable[[Path, Path, Path], tuple[int, str]] = default_gpg_verify,
) -> dict[str, object]:
    """Verify one detached signature against a pinned primary-key allowlist."""
    pinned = parse_pinned_fingerprints(expected_fingerprints)
    require(data.exists() and not data.is_symlink() and data.is_file(),
            f"signed artifact must be a regular non-symlink file: {data}")
    require(sig.is_file() and not sig.is_symlink() and sig.stat().st_size > 0,
            f"missing or empty signature file: {sig}")
    require(keyring.is_file() and not keyring.is_symlink(), f"missing pinned keyring: {keyring}")
    packet_count = list_packets_fn(sig)
    require(packet_count == 1, f"expected exactly 1 OpenPGP signature packet, found {packet_count}")
    rc, status_out = gpg_verify_fn(sig, data, keyring)
    signer_fpr = parse_and_check_gpg_status(rc, status_out, pinned)
    return {
        "data": data.name,
        "signer_fingerprint": signer_fpr,
    }


def verify_release_artifact(
    *,
    artifact: Path,
    sums_file: Path,
    sums_sig: Path,
    keyring: Path,
    expected_fingerprints: Sequence[str],
    provenance: Path | None = None,
    require_provenance: bool = False,
    manifest: Path | None = None,
    expected_features: str | None = None,
    list_packets_fn: Callable[[Path], int] = default_list_packets,
    gpg_verify_fn: Callable[[Path, Path, Path], tuple[int, str]] = default_gpg_verify,
) -> dict[str, object]:
    pinned = parse_pinned_fingerprints(expected_fingerprints)

    require(artifact.exists() and not artifact.is_symlink() and artifact.is_file(),
            f"artifact must be a regular non-symlink file: {artifact}")
    require(sums_file.is_file() and not sums_file.is_symlink(), f"missing SHA256SUMS: {sums_file}")
    require(sums_sig.is_file() and not sums_sig.is_symlink() and sums_sig.stat().st_size > 0,
            f"missing or empty signature file: {sums_sig}")
    require(keyring.is_file() and not keyring.is_symlink(), f"missing pinned keyring: {keyring}")

    # 1. Verify exact signature packet count and pinned signer BEFORE trusting SHA256SUMS.
    packet_count = list_packets_fn(sums_sig)
    require(packet_count == 1, f"expected exactly 1 OpenPGP signature packet, found {packet_count}")
    rc, status_out = gpg_verify_fn(sums_sig, sums_file, keyring)
    signer_fpr = parse_and_check_gpg_status(rc, status_out, pinned)

    # 2. Parse SHA256SUMS and verify the binary digest.
    sums = parse_sha256sums(sums_file.read_text(encoding="utf-8"))
    artifact_name = artifact.name
    require(artifact_name in sums, f"{artifact_name!r} is missing from SHA256SUMS")
    actual_sha256 = sha256_file(artifact)
    require(actual_sha256 == sums[artifact_name],
            f"binary digest mismatch for {artifact_name}: {actual_sha256} != {sums[artifact_name]}")

    result: dict[str, object] = {
        "artifact": artifact_name,
        "sha256": actual_sha256,
        "signer_fingerprint": signer_fpr,
    }

    # 3. Verify provenance if present or required (and require it to be covered by signed SHA256SUMS).
    if require_provenance and provenance is None:
        raise VerificationError("provenance file is required (--require-provenance)")
    if provenance is not None:
        require(provenance.is_file() and not provenance.is_symlink(), f"missing provenance file: {provenance}")
        prov_name = provenance.name
        require(prov_name in sums, f"provenance {prov_name!r} is not covered by signed SHA256SUMS")
        prov_sha = sha256_file(provenance)
        require(prov_sha == sums[prov_name], f"provenance file hash mismatch in SHA256SUMS for {prov_name}")
        result["provenance"] = verify_provenance_doc(provenance, artifact_name, actual_sha256)

    # 4. Verify build manifest features if provided or required.
    if expected_features is not None and manifest is None:
        raise VerificationError("--manifest is required when --expected-features is set")
    if manifest is not None:
        require(manifest.is_file() and not manifest.is_symlink(), f"missing manifest file: {manifest}")
        man_name = manifest.name
        require(man_name in sums, f"manifest {man_name!r} is not covered by signed SHA256SUMS")
        man_sha = sha256_file(manifest)
        require(man_sha == sums[man_name], f"manifest file hash mismatch in SHA256SUMS for {man_name}")
        fields = parse_manifest_env(manifest.read_text(encoding="utf-8"))
        require(fields.get("ARTIFACT_NAME") == artifact_name, "manifest ARTIFACT_NAME mismatch")
        require(fields.get("ARTIFACT_SHA256") == actual_sha256, "manifest ARTIFACT_SHA256 mismatch")
        actual_features = fields.get("CARGO_FEATURES", "")
        if expected_features is not None:
            require(
                actual_features == expected_features,
                f"manifest CARGO_FEATURES mismatch: got {actual_features!r}, expected {expected_features!r}",
            )
        result["features"] = actual_features

    return result


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Offline release binary digest, signer, provenance, and feature verifier")
    parser.add_argument("--verify-detached-only", action="store_true")
    parser.add_argument("--data", type=Path)
    parser.add_argument("--artifact", type=Path)
    parser.add_argument("--sums", type=Path)
    parser.add_argument("--sig", required=True, type=Path)
    parser.add_argument("--keyring", required=True, type=Path)
    parser.add_argument("--expected-fingerprint", required=True, action="append", dest="fingerprints")
    parser.add_argument("--provenance", type=Path)
    parser.add_argument("--require-provenance", action="store_true")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--expected-features")
    args = parser.parse_args(argv)
    try:
        if args.verify_detached_only:
            require(args.data is not None, "--data is required with --verify-detached-only")
            report = verify_detached_signature(
                data=args.data,
                sig=args.sig,
                keyring=args.keyring,
                expected_fingerprints=args.fingerprints,
            )
        else:
            require(args.artifact is not None, "--artifact is required")
            require(args.sums is not None, "--sums is required")
            report = verify_release_artifact(
                artifact=args.artifact,
                sums_file=args.sums,
                sums_sig=args.sig,
                keyring=args.keyring,
                expected_fingerprints=args.fingerprints,
                provenance=args.provenance,
                require_provenance=args.require_provenance,
                manifest=args.manifest,
                expected_features=args.expected_features,
            )
    except VerificationError as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True), file=sys.stderr)
        return 1
    print(json.dumps({"ok": True, **report}, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
