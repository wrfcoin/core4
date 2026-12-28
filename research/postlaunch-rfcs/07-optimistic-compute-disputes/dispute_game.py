"""Optimistic fraud-proof dispute game for off-chain GPU forecast compute artifacts."""

from __future__ import annotations

import dataclasses
import hashlib
import hmac
import struct
import types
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


def obs_leaf(
    job_id: str,
    variable: str,
    window_start_utc: int,
    window_end_utc: int,
    tile_id: str,
    obs_value: int,
) -> bytes:
    """Bind observation leaf to job, variable, verification interval, tile, and value."""
    h = hashlib.sha256()
    h.update(b"wrfcoin.obs_leaf.v2|")
    for s in (job_id, variable, tile_id):
        b = s.encode("utf-8")
        h.update(struct.pack("<Q", len(b)) + b)
    h.update(struct.pack("<qqq", window_start_utc, window_end_utc, obs_value))
    return h.digest()


def build_obs_tree(
    obs_by_tile: Dict[str, int],
    *,
    job_id: str,
    variable: str,
    window_start_utc: int,
    window_end_utc: int,
) -> tuple[bytes, Dict[str, List[bytes]]]:
    if window_end_utc <= window_start_utc:
        raise ValueError("invalid observation verification window")
    keys = sorted(obs_by_tile.keys())
    leaves = [
        obs_leaf(job_id, variable, window_start_utc, window_end_utc, k, obs_by_tile[k])
        for k in keys
    ]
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


def verify_obs_leaf(
    obs_root: bytes,
    job_id: str,
    variable: str,
    window_start_utc: int,
    window_end_utc: int,
    tile_id: str,
    obs_value: int,
    sibs: Sequence[bytes],
) -> bool:
    cur = obs_leaf(job_id, variable, window_start_utc, window_end_utc, tile_id, obs_value)
    for s in sibs:
        cur = merkle_node(cur, s)
    return hmac.compare_digest(cur, obs_root)


def obs_registration_digest(
    job_id: str,
    variable: str,
    window_start_utc: int,
    window_end_utc: int,
    obs_root: bytes,
    publication_height: int,
    *,
    chain_id: str = "111",
    instance_id: str = "dispute-game-v1",
) -> bytes:
    h = hashlib.sha256()
    h.update(b"wrfcoin.obs_registration.v2|")
    for s in (chain_id, instance_id, job_id, variable):
        b = s.encode("utf-8")
        h.update(struct.pack("<Q", len(b)) + b)
    h.update(struct.pack("<qqQ", window_start_utc, window_end_utc, publication_height))
    h.update(obs_root)
    return h.digest()


def sign_obs_registration(
    oracle_secret: str,
    job_id: str,
    variable: str,
    window_start_utc: int,
    window_end_utc: int,
    obs_root: bytes,
    publication_height: int,
    *,
    chain_id: str = "111",
    instance_id: str = "dispute-game-v1",
) -> str:
    digest = obs_registration_digest(
        job_id,
        variable,
        window_start_utc,
        window_end_utc,
        obs_root,
        publication_height,
        chain_id=chain_id,
        instance_id=instance_id,
    )
    return hmac.new(oracle_secret.encode("utf-8"), digest, hashlib.sha256).hexdigest()


@dataclasses.dataclass(frozen=True)
class AuthoritativeObsRecord:
    job_id: str
    variable: str
    window_start_utc: int
    window_end_utc: int
    obs_root: bytes
    publication_height: int
    oracle_id: str


@dataclasses.dataclass
class ComputeSubmission:
    job_id: str
    worker: str
    variable: str
    window_start_utc: int
    window_end_utc: int
    artifact_root: bytes
    worker_bond: int
    submit_height: int
    challenge_deadline: Optional[int] = None
    obs_root: Optional[bytes] = None
    obs_publication_height: Optional[int] = None
    tee_attestation_hash: Optional[str] = None
    settled: bool = False
    slashed: bool = False


@dataclasses.dataclass(frozen=True)
class PublishedArtifact:
    """Immutable snapshot of the full artifact held by the (modelled) availability store."""

    tiles: "types.MappingProxyType[str, Tuple[int, int, int, int]]"
    published_height: int
    retain_until: int


def _canonical_tile_ids(tile_ids: Sequence[str]) -> Tuple[str, ...]:
    ids = list(tile_ids)
    if not ids:
        raise ValueError("authorized tile set must not be empty")
    if any(not isinstance(t, str) or not t for t in ids):
        raise ValueError("tile ids must be non-empty strings")
    if len(set(ids)) != len(ids):
        raise ValueError("authorized tile set contains duplicates")
    return tuple(sorted(ids))


def _checked_height(value: object, field: str) -> int:
    if type(value) is not int or value < 0:
        raise ValueError(f"{field} must be a non-negative integer")
    return value


def _checked_tile_values(values: object) -> Tuple[int, int, int, int]:
    if (
        not isinstance(values, (tuple, list))
        or len(values) != 4
        or any(type(v) is not int for v in values)
    ):
        raise ValueError("tile values must be four integers (p10, p50, p90, claimed_crps)")
    return (values[0], values[1], values[2], values[3])


class DisputeGameLedger:
    def __init__(
        self,
        *,
        trusted_oracles: Dict[str, str],
        chain_id: str = "111",
        instance_id: str = "dispute-game-v1",
        challenge_blocks: int = 50,
        min_worker_bond: int = 1_000,
        min_challenger_bond: int = 100,
    ) -> None:
        if not trusted_oracles or any(not k or not v for k, v in trusted_oracles.items()):
            raise ValueError("trusted_oracles must be a non-empty map of oracle_id -> key")
        self.trusted_oracles = dict(trusted_oracles)
        self.chain_id = chain_id
        self.instance_id = instance_id
        self.challenge_blocks = challenge_blocks
        self.min_worker_bond = min_worker_bond
        self.min_challenger_bond = min_challenger_bond
        self.submissions: Dict[str, ComputeSubmission] = {}
        self.authoritative_obs: Dict[str, AuthoritativeObsRecord] = {}
        self.burned: int = 0
        self.payouts: Dict[str, int] = {}
        # Canonical, job-bound authorized tile sets and the published artifacts.
        # Model assumptions: this ledger trusts caller-supplied block heights as a
        # monotonic clock, trusts whoever calls `authorize_job_tiles` (the job
        # issuer), and treats `publish_artifact` as an immediately readable
        # data-availability store; it does not model real dissemination, network
        # propagation, on-chain timestamps, or cryptographic proofs of retention.
        self.job_tiles: Dict[str, Tuple[str, ...]] = {}
        self.artifacts: Dict[str, PublishedArtifact] = {}

    def authorize_job_tiles(self, job_id: str, tile_ids: Sequence[str]) -> Tuple[str, ...]:
        """Bind the exact set of tiles a job must deliver. Set once, before settlement."""
        sub = self.submissions.get(job_id)
        if sub is None:
            raise ValueError(f"unknown job {job_id!r}")
        if sub.settled:
            raise ValueError("submission already settled")
        if job_id in self.job_tiles:
            raise ValueError(f"tile set already authorized for {job_id!r}")
        canonical = _canonical_tile_ids(tile_ids)
        self.job_tiles[job_id] = canonical
        return canonical

    def publish_artifact(
        self,
        job_id: str,
        artifact: Dict[str, Tuple[int, int, int, int]],
        height: int,
        retain_until: int,
    ) -> PublishedArtifact:
        """Store the full artifact so challengers can obtain every committed tile.

        Requires the authorized tile set, exact key equality (no missing/extra tile),
        integer values, and a rebuilt Merkle root equal to the committed root. The
        stored copy is an immutable snapshot, so later mutation of `artifact` by the
        caller changes nothing. One publication per job; no overwrite.
        """
        height = _checked_height(height, "height")
        retain_until = _checked_height(retain_until, "retain_until")
        sub = self.submissions.get(job_id)
        if sub is None:
            raise ValueError(f"unknown job {job_id!r}")
        if sub.settled:
            raise ValueError("submission already settled")
        if job_id in self.authoritative_obs:
            raise ValueError("artifact cannot be published after authoritative observation registration")
        authorized = self.job_tiles.get(job_id)
        if authorized is None:
            raise ValueError("no authorized tile set for this job")
        if job_id in self.artifacts:
            raise ValueError("artifact already published; no overwrite")
        if height < sub.submit_height:
            raise ValueError("artifact cannot be published before submission")
        if retain_until < height:
            raise ValueError("retain_until cannot precede publication height")
        if set(artifact.keys()) != set(authorized):
            raise ValueError("artifact tile set differs from the authorized tile set")
        snapshot = {k: _checked_tile_values(v) for k, v in artifact.items()}
        root, _ = build_artifact_tree(snapshot)
        if not hmac.compare_digest(root, sub.artifact_root):
            raise ValueError("artifact does not match the committed artifact_root")
        stored = PublishedArtifact(types.MappingProxyType(snapshot), height, retain_until)
        self.artifacts[job_id] = stored
        return stored

    def _require_available(self, job_id: str, sub: ComputeSubmission, rec: AuthoritativeObsRecord) -> None:
        authorized = self.job_tiles.get(job_id)
        art = self.artifacts.get(job_id)
        if authorized is None or art is None:
            raise ValueError("artifact availability not established; payment withheld")
        # Re-validate at settlement: the stored snapshot must still be the authorized,
        # committed artifact.
        if set(art.tiles.keys()) != set(authorized):
            raise ValueError("stored artifact differs from the authorized tile set")
        root, _ = build_artifact_tree(dict(art.tiles))
        if not hmac.compare_digest(root, sub.artifact_root):
            raise ValueError("stored artifact does not match the committed artifact_root")
        if type(art.published_height) is not int or art.published_height < 0:
            raise ValueError("stored artifact publication height is invalid")
        if type(art.retain_until) is not int or art.retain_until < art.published_height:
            raise ValueError("stored artifact retention bound is invalid")
        if art.published_height > rec.publication_height:
            raise ValueError("artifact was not available when the challenge window opened")
        if sub.challenge_deadline is None or art.retain_until < sub.challenge_deadline:
            raise ValueError("artifact not retained for the full challenge period")

    def register_authoritative_obs_root(
        self,
        job_id: str,
        variable: str,
        window_start_utc: int,
        window_end_utc: int,
        obs_root: bytes,
        publication_height: int,
        *,
        oracle_id: str,
        oracle_sig: str,
    ) -> AuthoritativeObsRecord:
        """Authenticated oracle commitment registration strictly AFTER worker submission."""
        publication_height = _checked_height(publication_height, "publication_height")
        if len(obs_root) != 32:
            raise ValueError("authoritative obs_root must be 32 bytes")
        if window_end_utc <= window_start_utc:
            raise ValueError("invalid observation verification window")
        secret = self.trusted_oracles.get(oracle_id)
        if secret is None:
            raise PermissionError(f"unauthorized oracle_id {oracle_id!r}")
        expected_sig = sign_obs_registration(
            secret,
            job_id,
            variable,
            window_start_utc,
            window_end_utc,
            obs_root,
            publication_height,
            chain_id=self.chain_id,
            instance_id=self.instance_id,
        )
        if not hmac.compare_digest(expected_sig, oracle_sig):
            raise PermissionError("invalid oracle registration signature")
        if job_id in self.authoritative_obs:
            raise ValueError(f"authoritative obs_root already registered for {job_id!r}")

        sub = self.submissions.get(job_id)
        if sub is None:
            raise ValueError(f"cannot register observations before worker submission for {job_id!r}")
        if sub.settled:
            raise ValueError("submission already settled")
        if publication_height <= sub.submit_height:
            raise ValueError(
                f"causal ordering violation: obs publication height {publication_height} "
                f"must strictly follow submission height {sub.submit_height}"
            )
        if (sub.variable, sub.window_start_utc, sub.window_end_utc) != (
            variable,
            window_start_utc,
            window_end_utc,
        ):
            raise ValueError("observation metadata does not match submitted job")

        rec = AuthoritativeObsRecord(
            job_id=job_id,
            variable=variable,
            window_start_utc=window_start_utc,
            window_end_utc=window_end_utc,
            obs_root=obs_root,
            publication_height=publication_height,
            oracle_id=oracle_id,
        )
        self.authoritative_obs[job_id] = rec
        sub.obs_root = obs_root
        sub.obs_publication_height = publication_height
        sub.challenge_deadline = publication_height + self.challenge_blocks
        return rec

    def submit(
        self,
        job_id: str,
        worker: str,
        artifact_root: bytes,
        worker_bond: int,
        height: int,
        *,
        variable: str = "wind_speed_10m",
        window_start_utc: int = 10_000,
        window_end_utc: int = 13_600,
        tee_attestation_hash: Optional[str] = None,
    ) -> ComputeSubmission:
        height = _checked_height(height, "height")
        if job_id in self.submissions:
            raise ValueError(f"duplicate job_id {job_id!r} cannot overwrite active submission")
        if job_id in self.authoritative_obs:
            raise ValueError(f"late worker submission rejected: observations already published for {job_id!r}")
        if len(artifact_root) != 32:
            raise ValueError("artifact_root must be exactly 32 bytes")
        if window_end_utc <= window_start_utc:
            raise ValueError("invalid job verification window")
        if worker_bond < self.min_worker_bond:
            raise ValueError("worker_bond below minimum")
        sub = ComputeSubmission(
            job_id=job_id,
            worker=worker,
            variable=variable,
            window_start_utc=window_start_utc,
            window_end_utc=window_end_utc,
            artifact_root=artifact_root,
            worker_bond=worker_bond,
            submit_height=height,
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
        height = _checked_height(height, "height")
        sub = self.submissions[job_id]
        rec = self.authoritative_obs.get(job_id)
        if sub.settled:
            raise ValueError("submission already settled")
        if rec is None or sub.obs_root != rec.obs_root or sub.challenge_deadline is None:
            raise ValueError("authoritative obs_root missing or disagrees with oracle state")
        if height < rec.publication_height:
            raise ValueError("dispute height precedes authoritative observation publication")
        if height > sub.challenge_deadline:
            raise TimeoutError("challenge window closed")
        if challenger_bond < self.min_challenger_bond:
            raise ValueError("challenger_bond below minimum")
        if obs_proof is None or not verify_obs_leaf(
            rec.obs_root,
            rec.job_id,
            rec.variable,
            rec.window_start_utc,
            rec.window_end_utc,
            tile_id,
            attested_obs,
            obs_proof,
        ):
            raise ValueError("observation merkle proof invalid")
        if not verify_tile_leaf(sub.artifact_root, tile_id, p10, p50, p90, claimed_crps, proof):
            raise ValueError("tile merkle proof invalid")

        if not (p10 <= p50 <= p90):
            # Invalid committed quantile ordering is provable fraud (slash worker).
            sub.settled = True
            sub.slashed = True
            reward = sub.worker_bond // 2
            burn = sub.worker_bond - reward
            self.payouts[challenger] = self.payouts.get(challenger, 0) + challenger_bond + reward
            self.burned += burn
            return "WORKER_SLASHED"
        recomputed = crps_proxy_scaled(attested_obs, p10, p50, p90)
        if recomputed != claimed_crps:
            sub.settled = True
            sub.slashed = True
            reward = sub.worker_bond // 2
            burn = sub.worker_bond - reward
            self.payouts[challenger] = self.payouts.get(challenger, 0) + challenger_bond + reward
            self.burned += burn
            return "WORKER_SLASHED"
        comp = challenger_bond // 2
        burn = challenger_bond - comp
        self.payouts[sub.worker] = self.payouts.get(sub.worker, 0) + comp
        self.burned += burn
        return "CHALLENGER_SLASHED"

    def finalize(self, job_id: str, height: int, reward: int) -> None:
        height = _checked_height(height, "height")
        reward = _checked_height(reward, "reward")
        sub = self.submissions[job_id]
        rec = self.authoritative_obs.get(job_id)
        if sub.settled:
            raise ValueError("already settled")
        if rec is None or sub.obs_root != rec.obs_root or sub.challenge_deadline is None:
            raise ValueError("cannot finalize submission without matching authoritative obs_root")
        if height <= sub.challenge_deadline:
            raise ValueError("challenge window still open")
        self._require_available(job_id, sub, rec)
        bond = _checked_height(sub.worker_bond, "worker_bond")
        existing = _checked_height(self.payouts.get(sub.worker, 0), "existing_payout")
        total_credit = bond + reward
        new_payout = existing + total_credit
        sub.settled = True
        self.payouts[sub.worker] = new_payout
