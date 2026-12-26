"""Cross-chain verifiable weather oracle proof bundle exporter & verifier."""

from __future__ import annotations

import dataclasses
import hashlib
import hmac
import json
import struct
from typing import Dict, List, Sequence, Set


def leaf_hash(key: str, payload_json: str) -> bytes:
    kb = key.encode("utf-8")
    pb = payload_json.encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.state_leaf.v1|")
    h.update(struct.pack("<Q", len(kb)) + kb)
    h.update(struct.pack("<Q", len(pb)) + pb)
    return h.digest()


def node_hash(left: bytes, right: bytes) -> bytes:
    a, b = (left, right) if left <= right else (right, left)
    h = hashlib.sha256()
    h.update(b"wrfcoin.merkle_node.v1|")
    h.update(a)
    h.update(b)
    return h.digest()


def build_proof(items: Dict[str, str], key: str) -> tuple[bytes, List[bytes]]:
    keys = sorted(items.keys())
    level = [leaf_hash(k, items[k]) for k in keys]
    levels = [level]
    while len(level) > 1:
        nxt: List[bytes] = []
        for i in range(0, len(level), 2):
            l = level[i]
            r = level[i + 1] if i + 1 < len(level) else l
            nxt.append(node_hash(l, r))
        levels.append(nxt)
        level = nxt
    idx = keys.index(key)
    sibs: List[bytes] = []
    for lv in levels[:-1]:
        si = idx ^ 1
        sibs.append(lv[si] if si < len(lv) else lv[idx])
        idx //= 2
    return levels[-1][0], sibs


def verify_proof(root: bytes, key: str, payload_json: str, sibs: Sequence[bytes]) -> bool:
    cur = leaf_hash(key, payload_json)
    for s in sibs:
        cur = node_hash(cur, s)
    return hmac.compare_digest(cur, root)


def bundle_digest(source_chain_id: str, height: int, state_root: str, key: str, obs_utc: int) -> bytes:
    cb = source_chain_id.encode("utf-8")
    kb = key.encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.oracle_export.v1|")
    h.update(struct.pack("<Q", len(cb)) + cb)
    h.update(struct.pack("<Q", height))
    h.update(bytes.fromhex(state_root))
    h.update(struct.pack("<Q", len(kb)) + kb)
    h.update(struct.pack("<q", obs_utc))
    return h.digest()


def header_digest(
    chain_id: str,
    height: int,
    epoch: int,
    state_root: str,
    next_committee_hash: str,
) -> bytes:
    cb = chain_id.encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.finalized_header.v1|")
    h.update(struct.pack("<Q", len(cb)) + cb)
    h.update(struct.pack("<QQ", height, epoch))
    h.update(bytes.fromhex(state_root))
    h.update(bytes.fromhex(next_committee_hash))
    return h.digest()


def committee_hash(committee: Dict[str, str]) -> str:
    h = hashlib.sha256()
    h.update(b"wrfcoin.committee.v1|")
    for vid in sorted(committee.keys()):
        vb = vid.encode("utf-8")
        kb = committee[vid].encode("utf-8")
        h.update(struct.pack("<Q", len(vb)) + vb)
        h.update(struct.pack("<Q", len(kb)) + kb)
    return h.hexdigest()


@dataclasses.dataclass(frozen=True)
class FinalizedHeader:
    """BFT-finalized block header authenticating state_root & epoch committee."""

    chain_id: str
    height: int
    epoch: int
    state_root: str
    next_committee_hash: str
    quorum_sigs: Dict[str, str]  # validator_id -> signature hex over header_digest


def verify_finalized_header(
    header: FinalizedHeader,
    expected_chain_id: str,
    expected_epoch: int,
    committee: Dict[str, str],
) -> None:
    if header.chain_id != expected_chain_id:
        raise ValueError(f"header chain mismatch: {header.chain_id} != {expected_chain_id}")
    if header.epoch != expected_epoch:
        raise ValueError(f"header epoch mismatch: {header.epoch} != {expected_epoch}")
    if not committee:
        raise ValueError("empty committee")
    need = (2 * len(committee)) // 3 + 1
    digest = header_digest(
        header.chain_id,
        header.height,
        header.epoch,
        header.state_root,
        header.next_committee_hash,
    )
    valid = 0
    for vid, sig in header.quorum_sigs.items():
        secret = committee.get(vid)
        if secret is None:
            continue
        expected = hmac.new(secret.encode("utf-8"), digest, hashlib.sha256).hexdigest()
        if hmac.compare_digest(expected, sig):
            valid += 1
    if valid < need:
        raise ValueError(f"insufficient header quorum: {valid} < {need}")


@dataclasses.dataclass(frozen=True)
class OracleExportBundle:
    source_chain_id: str
    height: int
    state_root: str
    key: str
    payload_json: str
    obs_utc: int
    siblings_hex: tuple[str, ...]
    quorum_sigs: Dict[str, str]  # validator_id -> signature hex (HMAC demo stand-in for Ed25519)
    header: FinalizedHeader | None = None

    def event_replay_id(self) -> str:
        """Economic-event replay ID independent of block height or state_root."""
        h = hashlib.sha256()
        h.update(b"wrfcoin.oracle_event.v1|")
        cb = self.source_chain_id.encode("utf-8")
        kb = self.key.encode("utf-8")
        h.update(struct.pack("<Q", len(cb)) + cb)
        h.update(struct.pack("<Q", len(kb)) + kb)
        h.update(struct.pack("<q", self.obs_utc))
        return h.hexdigest()

    def replay_id(self) -> str:
        return bundle_digest(
            self.source_chain_id, self.height, self.state_root, self.key, self.obs_utc
        ).hex()


class ExternalChainOracleVerifier:
    """Simulates a Solidity/Solana/Base light-verifier contract checking WRFCoin facts."""

    def __init__(
        self,
        expected_chain_id: str,
        committee: Dict[str, str],
        max_age_secs: int = 3_600,
        epoch: int = 0,
        last_finalized_height: int = -1,
    ) -> None:
        if not committee or len(set(committee.values())) != len(committee):
            raise ValueError("committee must be non-empty with unique keys")
        self.expected_chain_id = expected_chain_id
        self.committee = dict(committee)
        self.epoch = epoch
        self.last_finalized_height = last_finalized_height
        self.last_transition_height = last_finalized_height
        self.accepted_header_digests: Dict[int, str] = {}
        earliest_height = max(0, last_finalized_height)
        self.committee_history: List[tuple[int, int, Dict[str, str]]] = [
            (epoch, earliest_height, dict(committee))
        ]
        self.max_age_secs = max_age_secs
        self.consumed: Set[str] = set()

    def _committee_for_height(self, height: int) -> tuple[int, Dict[str, str]]:
        earliest_epoch, earliest_h, earliest_comm = self.committee_history[0]
        if height < earliest_h:
            raise ValueError(
                f"bundle height {height} predates earliest trusted committee height {earliest_h}"
            )
        chosen_epoch, chosen_comm = earliest_epoch, earliest_comm
        for ep, start_h, comm in self.committee_history[1:]:
            if start_h <= height:
                chosen_epoch, chosen_comm = ep, comm
            else:
                break
        return chosen_epoch, chosen_comm

    def advance_epoch(self, header: FinalizedHeader, next_committee: Dict[str, str]) -> None:
        if not next_committee or len(set(next_committee.values())) != len(next_committee):
            raise ValueError("next_committee must be non-empty with unique keys")
        if header.height <= self.last_transition_height:
            raise ValueError("epoch transition header height must strictly advance")
        if header.height < self.last_finalized_height:
            raise ValueError(
                f"epoch transition at height {header.height} precedes accepted finality {self.last_finalized_height}"
            )
        verify_finalized_header(header, self.expected_chain_id, self.epoch, self.committee)
        hd_hex = header_digest(
            header.chain_id,
            header.height,
            header.epoch,
            header.state_root,
            header.next_committee_hash,
        ).hex()
        if header.height == self.last_finalized_height:
            known = self.accepted_header_digests.get(header.height)
            if known is None or not hmac.compare_digest(known, hd_hex):
                raise ValueError(
                    "same-height epoch transition header conflicts with previously accepted header"
                )
        if not hmac.compare_digest(committee_hash(next_committee), header.next_committee_hash):
            raise ValueError("next committee does not match header.next_committee_hash")
        self.accepted_header_digests[header.height] = hd_hex
        self.committee = dict(next_committee)
        self.epoch += 1
        self.last_transition_height = header.height
        if header.height > self.last_finalized_height:
            self.last_finalized_height = header.height
        self.committee_history.append((self.epoch, header.height + 1, dict(next_committee)))

    def verify_and_consume(
        self,
        bundle: OracleExportBundle,
        now_utc: int,
    ) -> Dict[str, object]:
        if bundle.source_chain_id != self.expected_chain_id:
            raise ValueError(f"wrong source chain: {bundle.source_chain_id}")
        if now_utc < bundle.obs_utc or (now_utc - bundle.obs_utc) > self.max_age_secs:
            raise ValueError("stale or future observation bundle")
        eid = bundle.event_replay_id()
        if eid in self.consumed:
            raise ValueError("replayed oracle economic event rejected")

        if bundle.header is None:
            raise ValueError("missing finalized header")
        expected_epoch, expected_comm = self._committee_for_height(bundle.height)
        verify_finalized_header(bundle.header, self.expected_chain_id, expected_epoch, expected_comm)
        if bundle.header.height != bundle.height or bundle.header.state_root != bundle.state_root:
            raise ValueError("bundle does not match finalized header height/state_root")
        hd_hex = header_digest(
            bundle.header.chain_id,
            bundle.header.height,
            bundle.header.epoch,
            bundle.header.state_root,
            bundle.header.next_committee_hash,
        ).hex()
        known_hd = self.accepted_header_digests.get(bundle.height)
        if known_hd is not None and not hmac.compare_digest(known_hd, hd_hex):
            raise ValueError("bundle finalized header conflicts with previously accepted header at this height")

        need = (2 * len(expected_comm)) // 3 + 1
        digest = bytes.fromhex(bundle.replay_id())
        valid = 0
        for vid, sig in bundle.quorum_sigs.items():
            secret = expected_comm.get(vid)
            if secret is None:
                continue
            expected = hmac.new(secret.encode("utf-8"), digest, hashlib.sha256).hexdigest()
            if hmac.compare_digest(expected, sig):
                valid += 1
        if valid < need:
            raise ValueError(f"insufficient oracle quorum: {valid} < {need}")

        ok = verify_proof(
            bytes.fromhex(bundle.state_root),
            bundle.key,
            bundle.payload_json,
            [bytes.fromhex(s) for s in bundle.siblings_hex],
        )
        if not ok:
            raise ValueError("invalid merkle state proof")

        data = json.loads(bundle.payload_json)
        if "obs_utc" not in data or int(data["obs_utc"]) != bundle.obs_utc:
            raise ValueError("obs_utc missing or does not match proved payload")

        self.accepted_header_digests[bundle.height] = hd_hex
        if bundle.height > self.last_finalized_height:
            self.last_finalized_height = bundle.height
        self.consumed.add(eid)
        return data
