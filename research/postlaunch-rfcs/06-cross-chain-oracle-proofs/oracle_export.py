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

    def __init__(self, expected_chain_id: str, committee: Dict[str, str], max_age_secs: int = 3_600) -> None:
        self.expected_chain_id = expected_chain_id
        self.committee = dict(committee)
        self.max_age_secs = max_age_secs
        self.consumed: Set[str] = set()

    def verify_and_consume(self, bundle: OracleExportBundle, now_utc: int) -> Dict[str, object]:
        if bundle.source_chain_id != self.expected_chain_id:
            raise ValueError(f"wrong source chain: {bundle.source_chain_id}")
        if now_utc < bundle.obs_utc or (now_utc - bundle.obs_utc) > self.max_age_secs:
            raise ValueError("stale or future observation bundle")
        eid = bundle.event_replay_id()
        if eid in self.consumed:
            raise ValueError("replayed oracle economic event rejected")

        need = (2 * len(self.committee)) // 3 + 1
        digest = bytes.fromhex(bundle.replay_id())
        valid = 0
        for vid, sig in bundle.quorum_sigs.items():
            secret = self.committee.get(vid)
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
        if "obs_utc" in data and int(data["obs_utc"]) != bundle.obs_utc:
            raise ValueError("obs_utc does not match proved payload")

        self.consumed.add(eid)
        return data
