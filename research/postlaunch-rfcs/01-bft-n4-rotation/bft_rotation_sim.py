"""Deterministic BFT n>=4 producer-set & live-rotation simulator.

Matches WRFCoin core4's `ProducerSetChange` canonical hash framing:
    "wrfcoin.producer_set.v1|" || u64_LE(epoch) || u64_LE(effective_height)
      || u64_LE(count)
      || for each member sorted by producer_id:
           u64_LE(id_len) || id || u64_LE(addr_len) || payout_address || pubkey[32]
"""

from __future__ import annotations

import dataclasses
import hashlib
import struct
from typing import Dict, List, Optional, Sequence, Set, Tuple


def bft_f(n: int) -> int:
    if n < 1:
        raise ValueError("committee must be non-empty")
    return (n - 1) // 3


def bft_quorum(n: int) -> int:
    """Supermajority (> 2/3) quorum required for intersection across ANY n >= 1.

    Equals 2f + 1 when n = 3f + 1, and correctly yields 3 for n = 3
    (whereas 2 * ((n - 1) // 3) + 1 would wrongly yield 1 for n = 3!).
    """
    if n < 1:
        raise ValueError("committee must be non-empty")
    return (2 * n) // 3 + 1


@dataclasses.dataclass(frozen=True)
class ProducerMember:
    producer_id: str
    payout_address: str
    public_key: bytes  # 32 bytes

    def __post_init__(self) -> None:
        if not self.producer_id:
            raise ValueError("empty producer_id")
        if not self.payout_address:
            raise ValueError("empty payout_address")
        if len(self.public_key) != 32:
            raise ValueError("public_key must be 32 bytes")
        if self.public_key == b"\x00" * 32:
            raise ValueError("all-zero weak public_key rejected")


@dataclasses.dataclass(frozen=True)
class ProducerSetChange:
    epoch: int
    effective_height: int
    members: Tuple[ProducerMember, ...]

    def canonical_members(self) -> Tuple[ProducerMember, ...]:
        return tuple(sorted(self.members, key=lambda m: m.producer_id))

    def validate(self, prev: Optional["ProducerSetChange"] = None, carry_height: int = 0) -> None:
        if not self.members:
            raise ValueError("producer set cannot be empty")
        ids = [m.producer_id for m in self.members]
        keys = [m.public_key for m in self.members]
        if len(set(ids)) != len(ids):
            raise ValueError("duplicate producer_id")
        if len(set(keys)) != len(keys):
            raise ValueError("duplicate public_key")
        if self.effective_height <= carry_height:
            raise ValueError(
                f"non-causal effective_height {self.effective_height} <= carry_height {carry_height}"
            )
        if prev is not None:
            if self.epoch != prev.epoch + 1:
                raise ValueError(f"epoch must increment by 1: got {self.epoch}, prev {prev.epoch}")
            if self.effective_height <= prev.effective_height:
                raise ValueError("effective_height must strictly increase")

    def producer_set_hash(self) -> bytes:
        sorted_m = self.canonical_members()
        buf = bytearray(b"wrfcoin.producer_set.v1|")
        buf += struct.pack("<QQQ", self.epoch, self.effective_height, len(sorted_m))
        for m in sorted_m:
            id_b = m.producer_id.encode("utf-8")
            addr_b = m.payout_address.encode("utf-8")
            buf += struct.pack("<Q", len(id_b)) + id_b
            buf += struct.pack("<Q", len(addr_b)) + addr_b
            buf += m.public_key
        return hashlib.sha3_256(buf).digest()


@dataclasses.dataclass(frozen=True)
class Vote:
    height: int
    round_num: int
    block_hash: str
    producer_id: str


@dataclasses.dataclass(frozen=True)
class EquivocationProof:
    producer_id: str
    height: int
    round_num: int
    block_hash_a: str
    block_hash_b: str


class BftClusterSim:
    """Tracks producer-set history, finality progression, partitions, and equivocation."""

    def __init__(self, genesis_set: ProducerSetChange) -> None:
        genesis_set.validate(prev=None, carry_height=-1)
        self.history: List[ProducerSetChange] = [genesis_set]
        self.finalized_height: int = 0
        self.finalized_hashes: Dict[int, str] = {0: "genesis"}
        self.seen_votes: Dict[Tuple[str, int, int], str] = {}
        self.equivocations: List[EquivocationProof] = []
        self.jailed: Set[str] = set()

    def active_set(self, height: int) -> ProducerSetChange:
        active = self.history[0]
        for change in self.history[1:]:
            if change.effective_height <= height:
                active = change
            else:
                break
        return active

    def schedule_change(self, change: ProducerSetChange, carry_height: int) -> None:
        change.validate(prev=self.history[-1], carry_height=carry_height)
        self.history.append(change)

    def submit_votes(
        self, height: int, round_num: int, block_hash: str, online_voters: Sequence[str]
    ) -> Tuple[bool, int, int]:
        """Returns (finalized, valid_vote_count, required_quorum)."""
        committee = self.active_set(height)
        authorized = {m.producer_id for m in committee.members}
        need = bft_quorum(len(authorized))

        # Record votes and detect equivocations before counting.
        unique_valid: Set[str] = set()
        for voter in online_voters:
            if voter not in authorized or voter in self.jailed:
                continue
            key = (voter, height, round_num)
            prior = self.seen_votes.get(key)
            if prior is not None and prior != block_hash:
                a, b = sorted((prior, block_hash))
                proof = EquivocationProof(voter, height, round_num, a, b)
                if proof not in self.equivocations:
                    self.equivocations.append(proof)
                self.jailed.add(voter)
                continue
            self.seen_votes[key] = block_hash
            unique_valid.add(voter)

        if len(unique_valid) >= need:
            # Safety assertion: never finalize two conflicting hashes at the same height.
            existing = self.finalized_hashes.get(height)
            if existing is not None and existing != block_hash:
                raise RuntimeError(
                    f"SAFETY VIOLATION at height {height}: {existing} vs {block_hash}"
                )
            self.finalized_hashes[height] = block_hash
            if height > self.finalized_height:
                self.finalized_height = height
            return True, len(unique_valid), need
        return False, len(unique_valid), need

    def simulate_partition(
        self, height: int, round_num: int, group_a: Sequence[str], group_b: Sequence[str]
    ) -> Tuple[bool, bool]:
        """Tests that two disjoint groups voting for conflicting blocks never both finalize."""
        if set(group_a) & set(group_b):
            raise ValueError("partition groups must be disjoint")
        fin_a, _, _ = self.submit_votes(height, round_num, f"block-{height}-A", group_a)
        fin_b, _, _ = self.submit_votes(height, round_num, f"block-{height}-B", group_b)
        assert not (fin_a and fin_b), "disjoint groups finalized conflicting blocks!"
        return fin_a, fin_b


def make_member(name: str, seed: int) -> ProducerMember:
    pk = hashlib.sha256(f"pk:{name}:{seed}".encode()).digest()
    addr = f"wrf1{hashlib.sha256(f'addr:{name}'.encode()).hexdigest()[:24]}"
    return ProducerMember(producer_id=name, payout_address=addr, public_key=pk)
