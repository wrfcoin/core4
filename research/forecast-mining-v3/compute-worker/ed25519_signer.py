#!/usr/bin/env python3
"""Real Ed25519 role-key signer for Forecast Mining v3 commit receipts.

Uses system `openssl` (3.x) for genuine Ed25519 key generation, signing, and
verification — zero Python crypto dependencies, zero fake fallback!
Keys are written mode 0600 and strictly scoped to `role: "forecaster"` (never
a wallet spend key).
"""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import worker  # noqa: E402

# RFC 8410 DER SubjectPublicKeyInfo prefix for raw 32-byte Ed25519 public key.
_ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")


def _run_openssl(args: list[str], *, input_bytes: bytes | None = None) -> bytes:
    proc = subprocess.run(
        ["openssl", *args],
        input=input_bytes,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"openssl {' '.join(args[:2])} failed (rc={proc.returncode}): {err}")
    return proc.stdout


def generate_forecaster_keypair(priv_pem_path: Path) -> str:
    """Create a new mode-0600 Ed25519 private key PEM keeping the O_EXCL fd open."""
    priv_pem_path.parent.mkdir(parents=True, exist_ok=True)
    # Keep the exclusively created fd open through generation & write so the inode cannot be swapped.
    fd = os.open(priv_pem_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        st = os.fstat(fd)
        if not os.path.samestat(st, os.fstat(fd)) or (st.st_mode & 0o170000) != 0o100000:
            raise ValueError("refusing non-regular key file descriptor")
        if hasattr(os, "getuid") and st.st_uid != os.getuid():
            raise ValueError("refusing key file not owned by current user")
        pem = _run_openssl(["genpkey", "-algorithm", "ED25519"])
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "wb") as fh:
            fd = -1  # ownership transferred to file object
            fh.write(pem)
            fh.flush()
            os.fsync(fh.fileno())
    except Exception:
        if fd >= 0:
            os.close(fd)
        priv_pem_path.unlink(missing_ok=True)
        raise
    return public_key_hex_from_private(priv_pem_path)


def public_key_hex_from_private(priv_pem_path: Path) -> str:
    der = _run_openssl(["pkey", "-in", str(priv_pem_path), "-pubout", "-outform", "DER"])
    if len(der) != len(_ED25519_SPKI_PREFIX) + 32 or not der.startswith(_ED25519_SPKI_PREFIX):
        raise ValueError("unexpected Ed25519 SPKI DER encoding")
    return der[len(_ED25519_SPKI_PREFIX) :].hex()


def _pub_hex_to_pem_bytes(pubkey_hex: str) -> bytes:
    raw = bytes.fromhex(pubkey_hex)
    if len(raw) != 32:
        raise ValueError("Ed25519 public key must be 32 bytes (64 hex chars)")
    der = _ED25519_SPKI_PREFIX + raw
    return _run_openssl(["pkey", "-pubin", "-inform", "DER", "-outform", "PEM"], input_bytes=der)


def sign_commit_receipt_ed25519(commit_doc: dict[str, Any], priv_pem_path: Path) -> dict[str, Any]:
    """Return a copy of `commit_doc` carrying a real Ed25519 `forecaster` signature."""
    if "signature" in commit_doc:
        raise ValueError("commit_doc already contains a signature block")
    # Validate ownership, file type, and mode on the opened descriptor AND keep
    # that exact descriptor open throughout key extraction and signing via /dev/fd.
    key_fd = os.open(priv_pem_path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        st = os.fstat(key_fd)
        if (st.st_mode & 0o170000) != 0o100000:
            raise ValueError(f"refusing non-regular key file {priv_pem_path}")
        if hasattr(os, "getuid") and st.st_uid != os.getuid():
            raise ValueError(f"refusing key file {priv_pem_path} not owned by current user")
        mode = st.st_mode & 0o777
        if mode & 0o077:
            raise ValueError(f"refusing key file {priv_pem_path} with overly open mode {oct(mode)} (require 0600)")
        pem_bytes = os.read(key_fd, 64 * 1024)
    finally:
        os.close(key_fd)

    payload = worker.canonical_json(commit_doc)
    der = _run_openssl(["pkey", "-pubout", "-outform", "DER"], input_bytes=pem_bytes)
    if len(der) != len(_ED25519_SPKI_PREFIX) + 32 or not der.startswith(_ED25519_SPKI_PREFIX):
        raise ValueError("unexpected Ed25519 SPKI DER encoding")
    pubkey_hex = der[len(_ED25519_SPKI_PREFIX) :].hex()
    with tempfile.TemporaryDirectory() as tmp:
        key_tmp = Path(tmp) / "ephemeral.pem"
        msg_path = Path(tmp) / "msg.bin"
        sig_path = Path(tmp) / "sig.bin"
        tfd = os.open(key_tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        with os.fdopen(tfd, "wb") as kfh:
            kfh.write(pem_bytes)
        msg_path.write_bytes(payload)
        _run_openssl(
            [
                "pkeyutl",
                "-sign",
                "-inkey",
                str(key_tmp),
                "-rawin",
                "-in",
                str(msg_path),
                "-out",
                str(sig_path),
            ]
        )
        sig = sig_path.read_bytes()
    if len(sig) != 64:
        raise ValueError(f"expected 64-byte Ed25519 signature, got {len(sig)}")

    return {
        **commit_doc,
        "signature": {
            "alg": "ed25519",
            "role": "forecaster",
            "signer_pubkey_hex": pubkey_hex,
            "sig_hex": sig.hex(),
        },
    }


def verify_commit_receipt_ed25519(signed_doc: dict[str, Any]) -> bool:
    """Verify an Ed25519-signed commit receipt strictly over canonical unsigned bytes."""
    sig_block = signed_doc.get("signature")
    if not isinstance(sig_block, dict):
        return False
    if sig_block.get("alg") != "ed25519" or sig_block.get("role") != "forecaster":
        return False
    try:
        pubkey_hex = sig_block["signer_pubkey_hex"]
        sig_bytes = bytes.fromhex(sig_block["sig_hex"])
        if len(pubkey_hex) != 64 or len(sig_bytes) != 64:
            return False
        pub_pem = _pub_hex_to_pem_bytes(pubkey_hex)
    except Exception:  # noqa: BLE001
        return False

    unsigned = {k: v for k, v in signed_doc.items() if k != "signature"}
    payload = worker.canonical_json(unsigned)
    with tempfile.TemporaryDirectory() as tmp:
        pub_path = Path(tmp) / "pub.pem"
        msg_path = Path(tmp) / "msg.bin"
        sig_path = Path(tmp) / "sig.bin"
        pub_path.write_bytes(pub_pem)
        msg_path.write_bytes(payload)
        sig_path.write_bytes(sig_bytes)
        proc = subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-verify",
                "-pubin",
                "-inkey",
                str(pub_path),
                "-rawin",
                "-in",
                str(msg_path),
                "-sigfile",
                str(sig_path),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        return proc.returncode == 0
