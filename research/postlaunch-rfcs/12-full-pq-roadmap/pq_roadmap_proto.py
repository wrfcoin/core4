"""Full PQ policy, suite-table, hybrid-KEM combiner, and non-PQ quarantine prototype."""

from __future__ import annotations

import dataclasses
import hashlib
import struct
from typing import Dict, Tuple


# Matches shared-protocol/src/crypto/agility.rs byte lengths (fixed values or
# max lengths for variable-width DER/secp256k1 signatures; see SUITE_SIG_RANGES).
SUITE_SPECS: Dict[int, Tuple[str, int, int, bool]] = {
    # tag: (name, pubkey_bytes_without_tag, sig_bytes_without_tag_or_max, is_post_quantum)
    0x01: ("Ed25519", 32, 64, False),
    0x02: ("P256WebAuthn", 65, 72, False),  # DER 64..=72
    0x03: ("Secp256k1OffChain", 33, 65, False),  # pubkey 33 or 65; sig 64 or 65
    0x10: ("HybridEd25519MlDsa65", 32 + 1_952, 64 + 3_309, True),
    0x11: ("HybridEd25519MlDsa87", 32 + 2_592, 64 + 4_627, True),
    0x12: ("MlDsa65", 1_952, 3_309, True),
    0x13: ("MlDsa87", 2_592, 4_627, True),
    0x14: ("HybridEd25519SlhDsa192s", 32 + 48, 64 + 16_224, True),
    0x20: ("HybridP256WebAuthnMlDsa65", 65 + 1_952, 72 + 3_309, True),  # DER 64..=72 + 3309
}

# Exact accepted (min, max) signature lengths without tag per agility.rs:validate_signature_len.
SUITE_SIG_RANGES: Dict[int, Tuple[int, int]] = {
    0x01: (64, 64),
    0x02: (64, 72),
    0x03: (64, 65),
    0x10: (64 + 3_309, 64 + 3_309),
    0x11: (64 + 4_627, 64 + 4_627),
    0x12: (3_309, 3_309),
    0x13: (4_627, 4_627),
    0x14: (64 + 16_224, 64 + 16_224),
    0x20: (64 + 3_309, 72 + 3_309),
}

# Exact accepted pubkey lengths without tag (distinguishing 0x03 compressed 33 / uncompressed 65).
SUITE_PUBKEY_LENGTHS: Dict[int, Tuple[int, ...]] = {
    0x01: (32,),
    0x02: (65,),
    0x03: (33, 65),
    0x10: (32 + 1_952,),
    0x11: (32 + 2_592,),
    0x12: (1_952,),
    0x13: (2_592,),
    0x14: (32 + 48,),
    0x20: (65 + 1_952,),
}

# Active producer-root suite enforced in Rust (producer_pq_auth.rs) vs planned future suites.
ACTIVE_PRODUCER_ROOT_SUITES = frozenset({0x11})
PLANNED_PRODUCER_ROOT_SUITES = frozenset({0x13, 0x14})
ROOT_GOVERNANCE_SUITES = ACTIVE_PRODUCER_ROOT_SUITES | PLANNED_PRODUCER_ROOT_SUITES
ACTIVE_HYBRID_USER_SUITES = frozenset({0x10, 0x11})


def validate_tagged_key_length(raw_bytes: bytes) -> Tuple[int, str]:
    if len(raw_bytes) < 2:
        raise ValueError("empty tagged key")
    tag = raw_bytes[0]
    if tag not in SUITE_SPECS:
        raise ValueError(f"unknown suite tag 0x{tag:02x}")
    name, _, _, _ = SUITE_SPECS[tag]
    allowed = tuple(1 + n for n in SUITE_PUBKEY_LENGTHS[tag])
    if len(raw_bytes) not in allowed:
        raise ValueError(f"invalid pubkey length for {name}: got {len(raw_bytes)}, expected one of {allowed}")
    return tag, name


def validate_tagged_signature_length(raw_bytes: bytes) -> Tuple[int, str]:
    if len(raw_bytes) < 2:
        raise ValueError("empty tagged signature")
    tag = raw_bytes[0]
    if tag not in SUITE_SPECS:
        raise ValueError(f"unknown suite tag 0x{tag:02x}")
    name, _, _, _ = SUITE_SPECS[tag]
    lo, hi = SUITE_SIG_RANGES[tag]
    payload_len = len(raw_bytes) - 1
    if not (lo <= payload_len <= hi):
        raise ValueError(
            f"invalid signature length for {name}: got {len(raw_bytes)}, expected {1 + lo}..={1 + hi}"
        )
    return tag, name


def enforce_suite_policy(tag: int, role: str, require_pq: bool, *, include_planned: bool = False) -> str:
    """Enforce suite policy. Defaults to active Rust producer roots (0x11 only);
    callers testing future roadmap suites must pass include_planned=True explicitly."""
    if tag not in SUITE_SPECS:
        raise ValueError(f"unknown suite tag 0x{tag:02x}")
    if tag == 0x03:
        raise PermissionError("secp256k1 off-chain suite forbidden in consensus")
    name, _, _, is_pq = SUITE_SPECS[tag]
    if require_pq and not is_pq:
        raise PermissionError(f"classical suite {name} rejected under require_pq policy")
    allowed_roots = ROOT_GOVERNANCE_SUITES if include_planned else ACTIVE_PRODUCER_ROOT_SUITES
    if role in ("producer", "governance") and require_pq and tag not in allowed_roots:
        raise PermissionError(f"suite {name} below active/required PQ threshold for {role}")
    return name


def hybrid_kem_combine(
    ss_x25519: bytes,
    ss_mlkem768: bytes,
    ct_x25519: bytes,
    ct_mlkem768: bytes,
) -> bytes:
    """Dual-secret hybrid KEM combiner closing Harvest-Now-Decrypt-Later.

    Secure if EITHER X25519 OR ML-KEM-768 remains unbroken (domain-separated SHA3-256).
    """
    if len(ss_x25519) != 32 or len(ss_mlkem768) != 32:
        raise ValueError("shared secrets must be 32 bytes each")
    if len(ct_x25519) != 32 or len(ct_mlkem768) != 1_088:
        raise ValueError("ciphertexts must be 32 B (X25519) and 1,088 B (ML-KEM-768)")
    h = hashlib.sha3_256()
    h.update(b"wrfcoin.hybrid_kem.v1|")
    for part in (ss_x25519, ss_mlkem768, ct_x25519, ct_mlkem768):
        h.update(struct.pack("<Q", len(part)))
        h.update(part)
    return h.digest()


@dataclasses.dataclass(frozen=True)
class CryptoSubsystemStatus:
    name: str
    quantum_safe: bool
    active_on_mainnet: bool


MANDATORY_ACTIVE_PQ_SUBSYSTEMS = frozenset({
    "hybrid_user_accounts",
    "station_owner_actions",
    "desktop_client",
    "producer_hybrid_mldsa87",
    "p2p_x25519_mlkem768",
})
OPTIONAL_PQ_SUBSYSTEMS = frozenset({"privacy_zk_circuits"})
REQUIRED_PQ_SUBSYSTEMS = MANDATORY_ACTIVE_PQ_SUBSYSTEMS | OPTIONAL_PQ_SUBSYSTEMS


def check_pq_claim(
    subsystems: Tuple[CryptoSubsystemStatus, ...],
    require_fully_pq: bool,
) -> bool:
    """Fail-closed audit helper: requires complete 6-layer inventory with mandatory layers active & PQ."""
    if not require_fully_pq:
        return True
    if not subsystems:
        raise ValueError("cannot claim fully PQ: empty subsystem inventory")
    seen_names: set[str] = set()
    for s in subsystems:
        if s.name in seen_names:
            raise ValueError(f"cannot claim fully PQ: duplicate subsystem entry {s.name!r}")
        seen_names.add(s.name)
    for s in subsystems:
        if not isinstance(s.quantum_safe, bool) or not isinstance(s.active_on_mainnet, bool):
            raise ValueError(
                f"cannot claim fully PQ: subsystem {s.name!r} status fields must be exact booleans"
            )
    by_name = {s.name: s for s in subsystems}
    missing = sorted(REQUIRED_PQ_SUBSYSTEMS - set(by_name.keys()))
    if missing:
        raise ValueError(f"cannot claim fully PQ: missing subsystem status for {missing}")
    for name in sorted(MANDATORY_ACTIVE_PQ_SUBSYSTEMS):
        st = by_name[name]
        if st.active_on_mainnet is not True or st.quantum_safe is not True:
            raise ValueError(f"cannot claim fully PQ: mandatory subsystem {name!r} is not active and quantum-safe")
    for s in subsystems:
        if s.active_on_mainnet is True and s.quantum_safe is not True:
            raise ValueError(f"cannot claim fully PQ: active subsystem {s.name!r} is not quantum-safe")
    return True
