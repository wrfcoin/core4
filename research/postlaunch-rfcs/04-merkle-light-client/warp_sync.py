"""Warp-sync snapshot manifest verification matching a BFT-finalized state_root."""

from __future__ import annotations

import dataclasses
import hashlib
from typing import Dict, Sequence

from light_client_proto import CanonicalMerkleTree


@dataclasses.dataclass(frozen=True)
class WarpSnapshotManifest:
    chain_id: str
    height: int
    header_hash: str
    state_root: str
    chunk_hashes: tuple[str, ...]
    created_at_utc: int


def verify_warp_snapshot(
    manifest: WarpSnapshotManifest,
    expected_chain_id: str,
    finalized_height: int,
    finalized_header_hash: str,
    finalized_state_root: str,
    chunks: Sequence[bytes],
    items_after_restore: Dict[str, str],
    now_utc: int,
    max_weak_subjectivity_age_secs: int = 14 * 86_400,
) -> bool:
    if manifest.chain_id != expected_chain_id:
        raise ValueError("snapshot chain_id mismatch")
    if now_utc - manifest.created_at_utc > max_weak_subjectivity_age_secs:
        raise ValueError("snapshot older than weak-subjectivity horizon")
    if manifest.height != finalized_height or manifest.header_hash != finalized_header_hash:
        raise ValueError("snapshot does not match finalized header")
    if manifest.state_root != finalized_state_root:
        raise ValueError("snapshot state_root mismatch")
    if len(chunks) != len(manifest.chunk_hashes):
        raise ValueError("chunk count mismatch")
    for idx, (chunk, expected_hex) in enumerate(zip(chunks, manifest.chunk_hashes)):
        got = hashlib.sha256(chunk).hexdigest()
        if got != expected_hex:
            raise ValueError(f"chunk {idx} hash mismatch")
    rebuilt_root = CanonicalMerkleTree(items_after_restore).root.hex()
    if rebuilt_root != finalized_state_root:
        raise ValueError("restored state Merkle root mismatch")
    return True
