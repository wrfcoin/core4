"""Deterministic k-of-n timelocked governance state machine prototype."""

from __future__ import annotations

import copy
import dataclasses
import enum
import hashlib
import json
import struct
from types import MappingProxyType
from typing import Dict, FrozenSet, List, Mapping, Optional, Set


class ProposalStatus(str, enum.Enum):
    PENDING = "pending"
    QUEUED = "queued"
    EXECUTED = "executed"
    CANCELLED = "cancelled"
    EXPIRED = "expired"


class ActionKind(str, enum.Enum):
    SCHEDULE_EXTENSION = "schedule_extension"
    PRODUCER_SET_CHANGE = "producer_set_change"
    PARAMETER_UPDATE = "parameter_update"
    ROTATE_GOV_POLICY = "rotate_gov_policy"


@dataclasses.dataclass(frozen=True)
class GovernancePolicy:
    epoch: int
    signers: FrozenSet[str]
    threshold: int
    guardians: FrozenSet[str]
    veto_threshold: int
    timelock_blocks: int
    expiry_blocks: int

    def __post_init__(self) -> None:
        if not self.signers:
            raise ValueError("signers cannot be empty")
        if not (1 <= self.threshold <= len(self.signers)):
            raise ValueError("threshold must satisfy 1 <= k <= n")
        if self.guardians and not (1 <= self.veto_threshold <= len(self.guardians)):
            raise ValueError("veto_threshold must satisfy 1 <= v <= len(guardians)")
        if self.timelock_blocks < 1:
            raise ValueError("timelock_blocks must be >= 1")
        if self.expiry_blocks < 1:
            raise ValueError("expiry_blocks must be >= 1")


@dataclasses.dataclass(frozen=True)
class ProposalView:
    """Immutable external view of a governance proposal."""

    proposal_id: str
    chain_id: str
    nonce: int
    policy_epoch: int
    action_kind: ActionKind
    payload_bytes: bytes
    created_height: int
    status: ProposalStatus
    approvals: FrozenSet[str]
    vetoes: FrozenSet[str]
    eta_height: Optional[int]
    expires_height: Optional[int]

    @property
    def payload(self) -> Mapping[str, object]:
        return MappingProxyType(json.loads(self.payload_bytes.decode("utf-8")))


@dataclasses.dataclass
class Proposal:
    proposal_id: str
    chain_id: str
    nonce: int
    policy_epoch: int
    action_kind: ActionKind
    payload: Dict[str, object]
    created_height: int
    approved_payload_bytes: bytes = b""
    status: ProposalStatus = ProposalStatus.PENDING
    approvals: Set[str] = dataclasses.field(default_factory=set)
    vetoes: Set[str] = dataclasses.field(default_factory=set)
    eta_height: Optional[int] = None
    expires_height: Optional[int] = None

    def view(self) -> ProposalView:
        return ProposalView(
            proposal_id=self.proposal_id,
            chain_id=self.chain_id,
            nonce=self.nonce,
            policy_epoch=self.policy_epoch,
            action_kind=self.action_kind,
            payload_bytes=self.approved_payload_bytes,
            created_height=self.created_height,
            status=self.status,
            approvals=frozenset(self.approvals),
            vetoes=frozenset(self.vetoes),
            eta_height=self.eta_height,
            expires_height=self.expires_height,
        )


def compute_proposal_id(
    chain_id: str,
    nonce: int,
    policy_epoch: int,
    action_kind: ActionKind,
    payload: Dict[str, object],
) -> str:
    chain_b = chain_id.encode("utf-8")
    kind_b = action_kind.value.encode("utf-8")
    payload_b = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    h = hashlib.sha256()
    h.update(b"wrfcoin.gov_proposal.v1|")
    h.update(struct.pack("<Q", len(chain_b)) + chain_b)
    h.update(struct.pack("<QQ", nonce, policy_epoch))
    h.update(struct.pack("<Q", len(kind_b)) + kind_b)
    h.update(struct.pack("<Q", len(payload_b)) + payload_b)
    return h.hexdigest()


class TimelockedGovernance:
    def __init__(self, chain_id: str, policy: GovernancePolicy) -> None:
        self.chain_id = chain_id
        self.policy = policy
        self.next_nonce: int = 1
        self.proposals: Dict[str, Proposal] = {}
        self.executed_actions: List[Proposal] = []
        # Emergency circuit breaker: unilateral pause permitted once per cooldown window
        # derived dynamically from the CURRENT policy's timelock_blocks * 2;
        # extending any active pause requires k-of-n signer quorum.
        self.paused_until: int = 0
        self.paused_reason: str = ""
        self.last_unilateral_pause_height: Optional[int] = None
        self._min_cooldown_until: int = 0

    @property
    def pause_cooldown_blocks(self) -> int:
        return self.policy.timelock_blocks * 2

    def emergency_pause(
        self,
        actor: str,
        height: int,
        duration_blocks: int,
        reason: str,
        *,
        co_signers: Optional[Set[str]] = None,
    ) -> int:
        if actor not in self.policy.guardians and actor not in self.policy.signers:
            raise PermissionError("only guardians or signers may trigger emergency pause")
        if duration_blocks <= 0 or duration_blocks > self.policy.timelock_blocks:
            raise ValueError("pause duration must be bounded within timelock_blocks")
        supporters = ({actor} | (co_signers or set())) & self.policy.signers
        has_quorum = len(supporters) >= self.policy.threshold
        if not has_quorum and self.is_paused(height):
            raise PermissionError("extending an active pause requires k-of-n signer quorum")
        if not has_quorum and self.last_unilateral_pause_height is not None:
            cooldown_until = max(
                self._min_cooldown_until,
                self.last_unilateral_pause_height + self.pause_cooldown_blocks,
            )
            if height < cooldown_until:
                raise PermissionError(
                    "unilateral pause cooldown active — extending pause requires k-of-n signer quorum"
                )
        if not has_quorum:
            self.last_unilateral_pause_height = height
            self._min_cooldown_until = height + self.pause_cooldown_blocks
        self.paused_until = max(self.paused_until, height + duration_blocks)
        self.paused_reason = reason
        return self.paused_until

    def is_paused(self, height: int) -> bool:
        return height < self.paused_until

    def unpause(self, signers: Set[str]) -> None:
        valid = signers & self.policy.signers
        if len(valid) < self.policy.threshold:
            raise PermissionError("unpause requires k-of-n signer threshold")
        self.paused_until = 0
        self.paused_reason = ""

    def propose(
        self,
        proposer: str,
        action_kind: ActionKind,
        payload: Dict[str, object],
        height: int,
        nonce: Optional[int] = None,
    ) -> Proposal:
        if proposer not in self.policy.signers:
            raise PermissionError("only active governance signers can propose")
        use_nonce = self.next_nonce if nonce is None else nonce
        if use_nonce != self.next_nonce:
            raise ValueError(f"replay/out-of-order nonce: got {use_nonce}, expected {self.next_nonce}")
        pid = compute_proposal_id(self.chain_id, use_nonce, self.policy.epoch, action_kind, payload)
        if pid in self.proposals:
            raise ValueError("duplicate proposal id")
        payload_bytes = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
        prop = Proposal(
            proposal_id=pid,
            chain_id=self.chain_id,
            nonce=use_nonce,
            policy_epoch=self.policy.epoch,
            action_kind=action_kind,
            payload=copy.deepcopy(dict(payload)),
            created_height=height,
            approved_payload_bytes=payload_bytes,
            approvals={proposer},
        )
        self.next_nonce += 1
        self.proposals[pid] = prop
        self._maybe_queue(prop, height)
        return prop.view()  # type: ignore[return-value]

    def _maybe_queue(self, prop: Proposal, height: int) -> None:
        if prop.status == ProposalStatus.PENDING and len(prop.approvals) >= self.policy.threshold:
            prop.status = ProposalStatus.QUEUED
            prop.eta_height = height + self.policy.timelock_blocks
            prop.expires_height = prop.eta_height + self.policy.expiry_blocks

    def approve(self, proposal_id: str, signer: str, height: int) -> ProposalStatus:
        prop = self._get_open(proposal_id)
        if prop.policy_epoch != self.policy.epoch:
            raise ValueError("stale policy_epoch")
        if signer not in self.policy.signers:
            raise PermissionError("unauthorized signer")
        if signer in prop.approvals:
            raise ValueError("duplicate approval from signer")
        prop.approvals.add(signer)
        self._maybe_queue(prop, height)
        return prop.status

    def veto(self, proposal_id: str, actor: str) -> ProposalStatus:
        prop = self._get_open(proposal_id)
        if actor not in self.policy.guardians and actor not in self.policy.signers:
            raise PermissionError("only guardians or signers can veto")
        if actor in prop.vetoes:
            raise ValueError("duplicate veto")
        prop.vetoes.add(actor)

        guardian_vetoes = len(prop.vetoes & self.policy.guardians)
        signer_vetoes = len(prop.vetoes & self.policy.signers)
        guardian_triggered = bool(self.policy.guardians) and guardian_vetoes >= self.policy.veto_threshold
        signer_triggered = signer_vetoes >= self.policy.threshold
        if guardian_triggered or signer_triggered:
            prop.status = ProposalStatus.CANCELLED
        return prop.status

    def execute(self, proposal_id: str, height: int) -> Proposal:
        if self.is_paused(height):
            raise RuntimeError(f"governance execution paused until height {self.paused_until}")
        prop = self._get_open(proposal_id)
        if prop.policy_epoch != self.policy.epoch:
            raise ValueError("stale policy_epoch cannot execute after rotation")
        if prop.status != ProposalStatus.QUEUED:
            raise ValueError(f"cannot execute proposal in status {prop.status.value}")
        if prop.eta_height is None or prop.expires_height is None:
            raise ValueError("queued proposal missing eta_height/expires_height")
        if height > prop.expires_height:
            prop.status = ProposalStatus.EXPIRED
            raise TimeoutError("proposal expired")
        if height < prop.eta_height:
            raise ValueError(f"timelock active until height {prop.eta_height} (now {height})")

        # Recompute and verify commitment over canonical approved payload bytes BEFORE mutating state.
        recomputed_id = compute_proposal_id(
            prop.chain_id,
            prop.nonce,
            prop.policy_epoch,
            prop.action_kind,
            json.loads(prop.approved_payload_bytes.decode("utf-8")),
        )
        if recomputed_id != prop.proposal_id:
            raise ValueError("proposal payload commitment mismatch")
        if compute_proposal_id(prop.chain_id, prop.nonce, prop.policy_epoch, prop.action_kind, prop.payload) != prop.proposal_id:
            raise ValueError("proposal payload mutated after approval")

        new_policy: Optional[GovernancePolicy] = None
        if prop.action_kind == ActionKind.ROTATE_GOV_POLICY:
            p = json.loads(prop.approved_payload_bytes.decode("utf-8"))
            new_policy = GovernancePolicy(
                epoch=self.policy.epoch + 1,
                signers=frozenset(p["signers"]),
                threshold=int(p["threshold"]),
                guardians=frozenset(p.get("guardians", [])),
                veto_threshold=int(p.get("veto_threshold", 0)),
                timelock_blocks=int(p["timelock_blocks"]),
                expiry_blocks=int(p["expiry_blocks"]),
            )

        prop.status = ProposalStatus.EXECUTED
        self.executed_actions.append(prop)
        if new_policy is not None:
            # Preserve prior incident cooldown while ensuring any longer new timelock
            # immediately governs the dynamic pause_cooldown_blocks property.
            if self.last_unilateral_pause_height is not None:
                self._min_cooldown_until = max(
                    self._min_cooldown_until,
                    self.last_unilateral_pause_height + new_policy.timelock_blocks * 2,
                )
            self.policy = new_policy
        return prop.view()  # type: ignore[return-value]

    def get_proposal(self, proposal_id: str) -> ProposalView:
        return self.proposals[proposal_id].view()

    def _get_open(self, proposal_id: str) -> Proposal:
        if proposal_id not in self.proposals:
            raise KeyError("unknown proposal_id")
        prop = self.proposals[proposal_id]
        if prop.status in (ProposalStatus.EXECUTED, ProposalStatus.CANCELLED, ProposalStatus.EXPIRED):
            raise ValueError(f"proposal already finalized as {prop.status.value}")
        return prop
