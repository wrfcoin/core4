"""Trustless header + BFT quorum + Merkle state-proof light-client verifier prototype."""

from __future__ import annotations

import dataclasses
import hashlib
import hmac
import json
import pathlib
import struct
from types import MappingProxyType
from typing import Dict, List, Mapping, Optional, Sequence, Tuple


def bft_quorum(n: int) -> int:
    if n < 1:
        raise ValueError("empty committee")
    return (2 * n) // 3 + 1


def leaf_hash(key: str, value: str) -> bytes:
    kb = key.encode("utf-8")
    vb = value.encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.state_leaf.v1|")
    h.update(struct.pack("<Q", len(kb)) + kb)
    h.update(struct.pack("<Q", len(vb)) + vb)
    return h.digest()


def node_hash(left: bytes, right: bytes) -> bytes:
    a, b = (left, right) if left <= right else (right, left)
    h = hashlib.sha256()
    h.update(b"wrfcoin.merkle_node.v1|")
    h.update(a)
    h.update(b)
    return h.digest()


class CanonicalMerkleTree:
    """Sorted-key, domain-separated binary SHA-256 Merkle tree."""

    def __init__(self, items: Dict[str, str]) -> None:
        if not items:
            raise ValueError("cannot build empty merkle tree")
        self.keys: List[str] = sorted(items.keys())
        self.items: Dict[str, str] = {k: items[k] for k in self.keys}
        level = [leaf_hash(k, self.items[k]) for k in self.keys]
        self.levels: List[List[bytes]] = [level]
        while len(level) > 1:
            nxt: List[bytes] = []
            for i in range(0, len(level), 2):
                left = level[i]
                right = level[i + 1] if i + 1 < len(level) else left
                nxt.append(node_hash(left, right))
            self.levels.append(nxt)
            level = nxt

    @property
    def root(self) -> bytes:
        return self.levels[-1][0]

    def proof(self, key: str) -> List[bytes]:
        if key not in self.items:
            raise KeyError(key)
        idx = self.keys.index(key)
        siblings: List[bytes] = []
        for level in self.levels[:-1]:
            sib_idx = idx ^ 1
            if sib_idx < len(level):
                siblings.append(level[sib_idx])
            else:
                siblings.append(level[idx])
            idx //= 2
        return siblings


def verify_merkle_proof(root: bytes, key: str, value: str, siblings: Sequence[bytes]) -> bool:
    cur = leaf_hash(key, value)
    for sib in siblings:
        cur = node_hash(cur, sib)
    return hmac.compare_digest(cur, root)


def vote_digest(chain_id: str, height: int, header_hash: str) -> bytes:
    cb = chain_id.encode("utf-8")
    hb = bytes.fromhex(header_hash)
    h = hashlib.sha256()
    h.update(b"wrfcoin.bft_vote.v1|")
    h.update(struct.pack("<Q", len(cb)) + cb)
    h.update(struct.pack("<Q", height) + hb)
    return h.digest()


def demo_sig(secret: str, digest: bytes) -> str:
    """Prototype HMAC-SHA256 stand-in for Ed25519 signature verification."""
    return hmac.new(secret.encode("utf-8"), digest, hashlib.sha256).hexdigest()


@dataclasses.dataclass(frozen=True)
class CommitteeEpoch:
    epoch: int
    effective_height: int
    # maps producer_id -> shared demo verifier secret (pub-key stand-in)
    members: Mapping[str, str]

    def __post_init__(self) -> None:
        if not self.members:
            raise ValueError("empty committee")
        vals = list(self.members.values())
        if len(set(vals)) != len(vals):
            raise ValueError("duplicate verification key across committee members")
        object.__setattr__(self, "members", MappingProxyType(dict(self.members)))


@dataclasses.dataclass(frozen=True)
class HeaderPacket:
    chain_id: str
    height: int
    prev_block_hash: str
    state_root: str
    votes: Dict[str, str]  # producer_id -> signature hex
    next_committee: Optional[CommitteeEpoch] = None

    def compute_hash(self) -> str:
        cb = self.chain_id.encode("utf-8")
        h = hashlib.sha256()
        h.update(b"wrfcoin.light_header.v1|")
        h.update(struct.pack("<Q", len(cb)) + cb)
        h.update(struct.pack("<Q", self.height))
        h.update(bytes.fromhex(self.prev_block_hash))
        h.update(bytes.fromhex(self.state_root))
        if self.next_committee is not None:
            h.update(b"\x01")
            h.update(struct.pack("<QQ", self.next_committee.epoch, self.next_committee.effective_height))
            for pid in sorted(self.next_committee.members.keys()):
                pb = pid.encode("utf-8")
                kb = hashlib.sha256(self.next_committee.members[pid].encode("utf-8")).digest()
                h.update(struct.pack("<Q", len(pb)) + pb)
                h.update(kb)
        else:
            h.update(b"\x00")
        return h.hexdigest()


class LightClientVerifier:
    def __init__(
        self,
        chain_id: str,
        checkpoint_height: int,
        checkpoint_hash: str,
        checkpoint_state_root: str,
        genesis_committee: CommitteeEpoch,
    ) -> None:
        self.chain_id = chain_id
        self.finalized_height = checkpoint_height
        self.finalized_hash = checkpoint_hash
        self.finalized_state_root = checkpoint_state_root
        self.history: List[CommitteeEpoch] = [genesis_committee]

    def active_committee(self, height: int) -> CommitteeEpoch:
        active = self.history[0]
        for c in self.history[1:]:
            if c.effective_height <= height:
                active = c
            else:
                break
        return active

    def verify_and_advance(self, hdr: HeaderPacket, claimed_hash: str) -> None:
        if hdr.chain_id != self.chain_id:
            raise ValueError(f"wrong chain_id: expected {self.chain_id}, got {hdr.chain_id}")
        if hdr.height != self.finalized_height + 1:
            raise ValueError(f"height mismatch: expected {self.finalized_height + 1}, got {hdr.height}")
        if hdr.prev_block_hash != self.finalized_hash:
            raise ValueError("broken header chain (prev_block_hash mismatch)")

        computed = hdr.compute_hash()
        if computed != claimed_hash:
            raise ValueError(f"header hash mismatch: claimed {claimed_hash} != computed {computed}")

        committee = self.active_committee(hdr.height)
        need = bft_quorum(len(committee.members))
        vd = vote_digest(hdr.chain_id, hdr.height, computed)

        valid_voters = 0
        for pid, sig in hdr.votes.items():
            secret = committee.members.get(pid)
            if secret is None:
                continue
            if hmac.compare_digest(demo_sig(secret, vd), sig):
                valid_voters += 1

        if valid_voters < need:
            raise ValueError(f"insufficient BFT quorum: {valid_voters} < {need}")

        # Authenticated rotation only after prior quorum verified above
        if hdr.next_committee is not None:
            latest = self.history[-1]
            if hdr.next_committee.epoch != latest.epoch + 1:
                raise ValueError("non-monotonic producer epoch")
            if hdr.next_committee.effective_height <= hdr.height:
                raise ValueError("non-causal effective_height")
            if hdr.next_committee.effective_height <= latest.effective_height:
                raise ValueError("non-monotonic committee effective_height schedule")
            if not hdr.next_committee.members:
                raise ValueError("empty rotated committee")
            self.history.append(hdr.next_committee)

        self.finalized_height = hdr.height
        self.finalized_hash = computed
        self.finalized_state_root = hdr.state_root

    def verify_state_value(self, key: str, value: str, siblings_hex: Sequence[str]) -> bool:
        return verify_merkle_proof(
            bytes.fromhex(self.finalized_state_root),
            key,
            value,
            [bytes.fromhex(s) for s in siblings_hex],
        )


def export_golden_vectors(out_path: pathlib.Path) -> None:
    state = {
        "acct:alice": "12500000000",
        "acct:bob": "420000000",
        "reward:station-001:epoch-1": "87000000",
        "reward:forecast-002:epoch-1": "0",
    }
    tree = CanonicalMerkleTree(state)
    alice_proof = [p.hex() for p in tree.proof("acct:alice")]
    reward_proof = [p.hex() for p in tree.proof("reward:station-001:epoch-1")]
    payload = {
        "schema": "wrfcoin-light-client-golden-v1",
        "state_root": tree.root.hex(),
        "proofs": [
            {
                "key": "acct:alice",
                "value": "12500000000",
                "siblings": alice_proof,
                "expected_valid": True,
            },
            {
                "key": "acct:alice",
                "value": "99999999999",
                "siblings": alice_proof,
                "expected_valid": False,
            },
            {
                "key": "reward:station-001:epoch-1",
                "value": "87000000",
                "siblings": reward_proof,
                "expected_valid": True,
            },
        ],
    }
    out_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    export_golden_vectors(pathlib.Path(__file__).with_name("golden-light-client-v1.json"))
    print("EXPORTED golden-light-client-v1.json")
