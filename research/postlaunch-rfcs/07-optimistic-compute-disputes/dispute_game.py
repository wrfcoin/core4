"""Optimistic fraud-proof dispute game for off-chain GPU forecast compute artifacts."""

from __future__ import annotations

import dataclasses
import hashlib
import hmac
import struct
from typing import Dict, List, Optional, Sequence, Tuple


def pinball_loss_scaled(obs: int, q: int, tau_bps: int) -> int:
    diff = obs - q
    return diff * tau_bps if diff >= 0 else -diff * (10_000 - tau_bps)


def crps_proxy_scaled(obs: int, p10: int, p50: int, p90: int) -> int:
    if not (p10 <= p50 <= p90):
        raise ValueError("quantile ordering violated")
    return (
        pinball_loss_scaled(obs, p10, 1_000)
        + pinball_loss_scaled(obs, p50, 5_000)
        + pinball_loss_scaled(obs, p90, 9_000)
    ) // 3


def tile_leaf(tile_id: str, p10: int, p50: int, p90: int, claimed_crps: int) -> bytes:
    tb = tile_id.encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.tile_result.v1|")
    h.update(struct.pack("<Q", len(tb)) + tb)
    h.update(struct.pack("<qqqq", p10, p50, p90, claimed_crps))
    return h.digest()


def merkle_node(a: bytes, b: bytes) -> bytes:
    x, y = (a, b) if a <= b else (b, a)
    return hashlib.sha256(b"wrfcoin.tile_node.v1|" + x + y).digest()


def build_artifact_tree(tiles: Dict[str, Tuple[int, int, int, int]]) -> tuple[bytes, Dict[str, List[bytes]]]:
    keys = sorted(tiles.keys())
    leaves = [tile_leaf(k, *tiles[k]) for k in keys]
    levels = [leaves]
    cur = leaves
    while len(cur) > 1:
        nxt = [merkle_node(cur[i], cur[i + 1] if i + 1 < len(cur) else cur[i]) for i in range(0, len(cur), 2)]
        levels.append(nxt)
        cur = nxt
    proofs: Dict[str, List[bytes]] = {}
    for idx, k in enumerate(keys):
        i = idx
        sibs: List[bytes] = []
        for lv in levels[:-1]:
            si = i ^ 1
            sibs.append(lv[si] if si < len(lv) else lv[i])
            i //= 2
        proofs[k] = sibs
    return levels[-1][0], proofs


def verify_tile_leaf(root: bytes, tile_id: str, p10: int, p50: int, p90: int, claimed_crps: int, sibs: Sequence[bytes]) -> bool:
    cur = tile_leaf(tile_id, p10, p50, p90, claimed_crps)
    for s in sibs:
        cur = merkle_node(cur, s)
    return hmac.compare_digest(cur, root)


def obs_leaf(tile_id: str, obs_value: int) -> bytes:
    tb = tile_id.encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.obs_leaf.v1|")
    h.update(struct.pack("<Q", len(tb)) + tb)
    h.update(struct.pack("<q", obs_value))
    return h.digest()


def build_obs_tree(obs_by_tile: Dict[str, int]) -> tuple[bytes, Dict[str, List[bytes]]]:
    keys = sorted(obs_by_tile.keys())
    leaves = [obs_leaf(k, obs_by_tile[k]) for k in keys]
    levels = [leaves]
    cur = leaves
    while len(cur) > 1:
        nxt = [merkle_node(cur[i], cur[i + 1] if i + 1 < len(cur) else cur[i]) for i in range(0, len(cur), 2)]
        levels.append(nxt)
        cur = nxt
    proofs: Dict[str, List[bytes]] = {}
    for idx, k in enumerate(keys):
        i = idx
        sibs: List[bytes] = []
        for lv in levels[:-1]:
            si = i ^ 1
            sibs.append(lv[si] if si < len(lv) else lv[i])
            i //= 2
        proofs[k] = sibs
    return levels[-1][0], proofs


def verify_obs_leaf(obs_root: bytes, tile_id: str, obs_value: int, sibs: Sequence[bytes]) -> bool:
    cur = obs_leaf(tile_id, obs_value)
    for s in sibs:
        cur = merkle_node(cur, s)
    return hmac.compare_digest(cur, obs_root)


@dataclasses.dataclass
class ComputeSubmission:
    job_id: str
    worker: str
    artifact_root: bytes
    worker_bond: int
    submit_height: int
    challenge_deadline: int
    obs_root: Optional[bytes] = None
    tee_attestation_hash: Optional[str] = None
    settled: bool = False
    slashed: bool = False


class DisputeGameLedger:
    def __init__(self, challenge_blocks: int = 50, min_worker_bond: int = 1_000, min_challenger_bond: int = 100) -> None:
        self.challenge_blocks = challenge_blocks
        self.min_worker_bond = min_worker_bond
        self.min_challenger_bond = min_challenger_bond
        self.submissions: Dict[str, ComputeSubmission] = {}
        self.authoritative_obs_roots: Dict[str, bytes] = {}
        self.burned: int = 0
        self.payouts: Dict[str, int] = {}

    def register_authoritative_obs_root(self, job_id: str, obs_root: bytes, height: int) -> None:
        """Oracle/consensus-side commitment registration (never controlled by worker)."""
        if len(obs_root) != 32:
            raise ValueError("authoritative obs_root must be 32 bytes")
        if job_id in self.authoritative_obs_roots:
            raise ValueError(f"authoritative obs_root already registered for {job_id!r}")
        self.authoritative_obs_roots[job_id] = obs_root
        sub = self.submissions.get(job_id)
        if sub is not None and not sub.settled:
            sub.obs_root = obs_root
            # Challenge window begins only once authoritative observations are published.
            sub.challenge_deadline = height + self.challenge_blocks

    def submit(
        self,
        job_id: str,
        worker: str,
        artifact_root: bytes,
        worker_bond: int,
        height: int,
        tee_attestation_hash: Optional[str] = None,
    ) -> ComputeSubmission:
        if job_id in self.submissions:
            raise ValueError(f"duplicate job_id {job_id!r} cannot overwrite active submission")
        if worker_bond < self.min_worker_bond:
            raise ValueError("worker_bond below minimum")
        auth_root = self.authoritative_obs_roots.get(job_id)
        sub = ComputeSubmission(
            job_id=job_id,
            worker=worker,
            artifact_root=artifact_root,
            worker_bond=worker_bond,
            submit_height=height,
            challenge_deadline=height + self.challenge_blocks,
            obs_root=auth_root,
            tee_attestation_hash=tee_attestation_hash,
        )
        self.submissions[job_id] = sub
        return dataclasses.replace(sub)

    def dispute_tile(
        self,
        job_id: str,
        challenger: str,
        challenger_bond: int,
        tile_id: str,
        p10: int,
        p50: int,
        p90: int,
        claimed_crps: int,
        proof: Sequence[bytes],
        attested_obs: int,
        height: int,
        *,
        obs_proof: Optional[Sequence[bytes]] = None,
    ) -> str:
        sub = self.submissions[job_id]
        auth_root = self.authoritative_obs_roots.get(job_id)
        if sub.settled:
            raise ValueError("submission already settled")
        if auth_root is None or sub.obs_root != auth_root:
            raise ValueError("authoritative obs_root missing or disagrees with oracle state")
        if height > sub.challenge_deadline:
            raise TimeoutError("challenge window closed")
        if challenger_bond < self.min_challenger_bond:
            raise ValueError("challenger_bond below minimum")
        if obs_proof is None or not verify_obs_leaf(auth_root, tile_id, attested_obs, obs_proof):
            raise ValueError("observation merkle proof invalid")
        if not verify_tile_leaf(sub.artifact_root, tile_id, p10, p50, p90, claimed_crps, proof):
            raise ValueError("tile merkle proof invalid")

        recomputed = crps_proxy_scaled(attested_obs, p10, p50, p90)
        if recomputed != claimed_crps:
            # Worker caught lying: settle & slash worker bond (50% challenger, 50% burn), return challenger bond
            sub.settled = True
            sub.slashed = True
            reward = sub.worker_bond // 2
            burn = sub.worker_bond - reward
            self.payouts[challenger] = self.payouts.get(challenger, 0) + challenger_bond + reward
            self.burned += burn
            return "WORKER_SLASHED"
        # Frivolous challenge: forfeit challenger bond ONLY; keep submission open until deadline
        # so a real fraud proof on another tile can still slash a dishonest worker!
        comp = challenger_bond // 2
        burn = challenger_bond - comp
        self.payouts[sub.worker] = self.payouts.get(sub.worker, 0) + comp
        self.burned += burn
        return "CHALLENGER_SLASHED"

    def finalize(self, job_id: str, height: int, reward: int) -> None:
        sub = self.submissions[job_id]
        auth_root = self.authoritative_obs_roots.get(job_id)
        if sub.settled:
            raise ValueError("already settled")
        if auth_root is None or sub.obs_root != auth_root:
            raise ValueError("cannot finalize submission without matching authoritative obs_root")
        if height <= sub.challenge_deadline:
            raise ValueError("challenge window still open")
        sub.settled = True
        self.payouts[sub.worker] = self.payouts.get(sub.worker, 0) + sub.worker_bond + reward
