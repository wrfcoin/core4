"""Verifiable Data Availability Sampling (DAS) prototype aligned with core4 da/src/sampling.rs."""

from __future__ import annotations

import dataclasses
import enum
import hashlib
import hmac
import struct
from typing import Dict, List, Optional, Sequence, Set


class SampleOutcome(str, enum.Enum):
    AVAILABLE = "available"
    UNAVAILABLE = "unavailable"
    INCONCLUSIVE = "inconclusive"


def _chunk_leaf(idx: int, data: bytes) -> bytes:
    return hashlib.sha256(b"wrfcoin.da_chunk.v1|" + struct.pack("<Q", idx) + data).digest()


def _node(a: bytes, b: bytes) -> bytes:
    x, y = (a, b) if a <= b else (b, a)
    return hashlib.sha256(b"wrfcoin.da_node.v1|" + x + y).digest()


def encode_with_xor_parity(data_chunks: Sequence[bytes]) -> List[bytes]:
    """Pads chunks to equal length and appends 1 XOR parity chunk (minimal demo erasure coding)."""
    if not data_chunks:
        raise ValueError("empty chunk list")
    width = max(len(c) for c in data_chunks)
    padded = [c.ljust(width, b"\x00") for c in data_chunks]
    parity = bytearray(width)
    for c in padded:
        for i, byte in enumerate(c):
            parity[i] ^= byte
    return padded + [bytes(parity)]


def reconstruct_single_missing(chunks: Sequence[Optional[bytes]]) -> bytes:
    missing = [i for i, c in enumerate(chunks) if c is None]
    if len(missing) != 1:
        raise ValueError("expected exactly 1 missing chunk for single-parity recovery")
    present = [c for c in chunks if c is not None]
    width = len(present[0])
    out = bytearray(width)
    for c in present:
        for i, byte in enumerate(c):
            out[i] ^= byte
    return bytes(out)


@dataclasses.dataclass(frozen=True)
class DaCommitment:
    root: bytes
    num_chunks: int
    proofs: Dict[int, tuple[bytes, ...]]


def commit_chunks(chunks: Sequence[bytes]) -> DaCommitment:
    leaves = [_chunk_leaf(i, c) for i, c in enumerate(chunks)]
    levels = [leaves]
    cur = leaves
    while len(cur) > 1:
        nxt = [_node(cur[i], cur[i + 1] if i + 1 < len(cur) else cur[i]) for i in range(0, len(cur), 2)]
        levels.append(nxt)
        cur = nxt
    proofs: Dict[int, tuple[bytes, ...]] = {}
    for idx in range(len(chunks)):
        i = idx
        sibs: List[bytes] = []
        for lv in levels[:-1]:
            si = i ^ 1
            sibs.append(lv[si] if si < len(lv) else lv[i])
            i //= 2
        proofs[idx] = tuple(sibs)
    return DaCommitment(root=levels[-1][0], num_chunks=len(chunks), proofs=proofs)


def verify_chunk_proof(root: bytes, idx: int, data: bytes, proof: Sequence[bytes]) -> bool:
    cur = _chunk_leaf(idx, data)
    for s in proof:
        cur = _node(cur, s)
    return hmac.compare_digest(cur, root)


def choose_indices(node_secret: bytes, height: int, root: bytes, k: int, num_chunks: int) -> List[int]:
    """Per-node-secret random sample indices (matches da/src/sampling.rs unpredictability rule)."""
    if len(node_secret) < 16:
        raise ValueError("node_secret must be >= 16 bytes")
    if num_chunks < 1 or k < 1:
        raise ValueError("invalid sampling parameters")
    k = min(k, num_chunks)
    chosen: List[int] = []
    seen: Set[int] = set()
    counter = 0
    while len(chosen) < k:
        digest = hmac.new(
            node_secret,
            struct.pack("<QQ", height, counter) + root,
            hashlib.sha256,
        ).digest()
        idx = int.from_bytes(digest[:8], "little") % num_chunks
        if idx not in seen:
            seen.add(idx)
            chosen.append(idx)
        counter += 1
    return chosen


def detection_confidence(withheld_fraction: float, samples: int) -> float:
    if not (0.0 <= withheld_fraction <= 1.0) or samples < 0:
        raise ValueError("invalid confidence parameters")
    return 1.0 - (1.0 - withheld_fraction) ** samples


def sample_availability(
    commitment: DaCommitment,
    indices: Sequence[int],
    peer_responses: Sequence[Dict[int, Optional[bytes]]],
    distinct_peers_required: int = 2,
    *,
    peer_ids: Optional[Sequence[str]] = None,
) -> SampleOutcome:
    """Three-valued verdict: timeout (key absent) != missing/bad proof (withholding).

    Aggregates outcomes across ALL requested indices so an inconclusive index never
    hides a later confirmed withholding. Deduplicates by authenticated peer_id (or
    canonical response content fingerprint when peer_ids are not supplied).
    """
    if not indices:
        raise ValueError("indices cannot be empty")
    if distinct_peers_required < 1:
        raise ValueError("distinct_peers_required must be >= 1")
    if peer_ids is not None and len(peer_ids) != len(peer_responses):
        raise ValueError("peer_ids length must match peer_responses")

    saw_inconclusive = False
    for idx in indices:
        verified = False
        bad_peer_keys: Set[str] = set()
        for p_idx, resp in enumerate(peer_responses):
            if idx not in resp:
                continue
            chunk = resp[idx]
            if chunk is not None and verify_chunk_proof(commitment.root, idx, chunk, commitment.proofs[idx]):
                verified = True
                break
            if peer_ids is not None:
                bad_peer_keys.add(f"peer:{peer_ids[p_idx]}")
            else:
                fp = "none" if chunk is None else hashlib.sha256(chunk).hexdigest()
                bad_peer_keys.add(f"fp:{fp}")
        if verified:
            continue
        if len(bad_peer_keys) >= distinct_peers_required:
            return SampleOutcome.UNAVAILABLE
        saw_inconclusive = True
    return SampleOutcome.INCONCLUSIVE if saw_inconclusive else SampleOutcome.AVAILABLE
