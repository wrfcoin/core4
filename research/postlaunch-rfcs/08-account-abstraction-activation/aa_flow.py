"""Account abstraction integration prototype matching core4 session_keys.rs & recovery.rs."""

from __future__ import annotations

import dataclasses
import hashlib
import struct
from typing import Dict, FrozenSet, Optional, Set


@dataclasses.dataclass(frozen=True)
class SessionScope:
    allowed_methods: FrozenSet[str]
    allowed_targets: FrozenSet[str]
    valid_from: int
    valid_until: int
    max_value_per_use: int
    max_total_value: int
    max_uses: Optional[int] = None

    def check(self, method: str, target: str, value: int, height: int, uses: int, spent: int) -> None:
        # Deny-by-default on BOTH axes (matches core4 session_keys.rs!)
        if not self.allowed_methods or not self.allowed_targets:
            raise PermissionError("empty allowlist axis denies all uses")
        if method not in self.allowed_methods:
            raise PermissionError(f"method {method!r} not allowed")
        if target not in self.allowed_targets:
            raise PermissionError(f"target {target!r} not allowed")
        if height < self.valid_from or height > self.valid_until:
            raise PermissionError("session key expired or not yet valid")
        if value < 0 or value > self.max_value_per_use:
            raise PermissionError("value exceeds max_value_per_use")
        if spent + value > self.max_total_value:
            raise PermissionError("value exceeds max_total_value")
        if self.max_uses is not None and uses >= self.max_uses:
            raise PermissionError("session key max_uses reached")


@dataclasses.dataclass
class SessionKeyRecord:
    key_id: str
    scope: SessionScope
    uses: int = 0
    cumulative_value_used: int = 0
    revoked: bool = False


def recovery_approval_digest(account: str, candidate_owner: str, initiated_height: int) -> str:
    h = hashlib.sha256()
    h.update(b"wrfcoin.recovery_approval.v1|")
    ab = account.encode("utf-8")
    cb = candidate_owner.encode("utf-8")
    h.update(struct.pack("<Q", len(ab)) + ab)
    h.update(struct.pack("<Q", len(cb)) + cb)
    h.update(struct.pack("<Q", initiated_height))
    return h.hexdigest()


@dataclasses.dataclass
class RecoveryRequest:
    candidate_owner: str
    initiated_height: int
    approvals: Set[str] = dataclasses.field(default_factory=set)
    executable_at_height: Optional[int] = None
    cancelled: bool = False
    executed: bool = False


class SmartAccount:
    def __init__(
        self,
        account_id: str,
        owner_key: str,
        guardians: FrozenSet[str],
        guardian_threshold: int,
        timelock_blocks: int = 100,
        cooldown_blocks: int = 50,
    ) -> None:
        if not (1 <= guardian_threshold <= len(guardians)):
            raise ValueError("invalid guardian_threshold")
        self.account_id = account_id
        self.owner_key = owner_key
        self.passkeys: Set[str] = set()
        self.sessions: Dict[str, SessionKeyRecord] = {}
        self.guardians = guardians
        self.guardian_threshold = guardian_threshold
        self.timelock_blocks = timelock_blocks
        self.cooldown_blocks = cooldown_blocks
        self.cooldown_until: int = 0
        self.pending_policy_change: bool = False
        self.active_recovery: Optional[RecoveryRequest] = None

    def register_passkey(self, owner_sig: str, passkey_id: str) -> None:
        if owner_sig != self.owner_key:
            raise PermissionError("only owner can register passkey")
        self.passkeys.add(passkey_id)

    def register_session(self, caller_key: str, key_id: str, scope: SessionScope) -> None:
        if caller_key != self.owner_key and caller_key not in self.passkeys:
            raise PermissionError("session keys cannot register session keys")
        self.sessions[key_id] = SessionKeyRecord(key_id=key_id, scope=scope)

    def revoke_session(self, caller_key: str, key_id: str) -> None:
        if caller_key != self.owner_key and caller_key not in self.passkeys:
            raise PermissionError("session keys cannot revoke session keys")
        self.sessions[key_id].revoked = True

    def use_session(self, key_id: str, method: str, target: str, value: int, height: int) -> None:
        rec = self.sessions[key_id]
        if rec.revoked:
            raise PermissionError("session key revoked")
        rec.scope.check(method, target, value, height, rec.uses, rec.cumulative_value_used)
        rec.uses += 1
        rec.cumulative_value_used += value

    def initiate_recovery(self, guardian: str, candidate_owner: str, height: int) -> str:
        if guardian not in self.guardians:
            raise PermissionError("not a guardian")
        if height < self.cooldown_until:
            raise ValueError("recovery cooldown active")
        if self.active_recovery is not None and not self.active_recovery.cancelled and not self.active_recovery.executed:
            raise ValueError("recovery already in flight")
        req = RecoveryRequest(candidate_owner=candidate_owner, initiated_height=height, approvals={guardian})
        if len(req.approvals) >= self.guardian_threshold:
            req.executable_at_height = height + self.timelock_blocks
        self.active_recovery = req
        return recovery_approval_digest(self.account_id, candidate_owner, height)

    def approve_recovery(self, guardian: str, digest: str, height: int) -> None:
        req = self.active_recovery
        if req is None or req.cancelled or req.executed:
            raise ValueError("no open recovery")
        expected = recovery_approval_digest(self.account_id, req.candidate_owner, req.initiated_height)
        if digest != expected:
            raise ValueError("recovery approval digest mismatch")
        if guardian not in self.guardians:
            raise PermissionError("not a guardian")
        if guardian in req.approvals:
            raise ValueError("duplicate guardian approval rejected")
        req.approvals.add(guardian)
        if req.executable_at_height is None and len(req.approvals) >= self.guardian_threshold:
            req.executable_at_height = height + self.timelock_blocks

    def cancel_recovery(self, caller_key: str, height: int) -> None:
        if caller_key != self.owner_key and caller_key not in self.passkeys:
            raise PermissionError("only owner can cancel recovery")
        req = self.active_recovery
        if req is None or req.executed:
            raise ValueError("no cancellable recovery")
        req.cancelled = True
        self.cooldown_until = height + self.cooldown_blocks

    def execute_recovery(self, height: int) -> str:
        req = self.active_recovery
        if req is None or req.cancelled or req.executed:
            raise ValueError("no executable recovery")
        if self.pending_policy_change:
            raise ValueError("in-flight policy change blocks recovery execution")
        if req.executable_at_height is None or height < req.executable_at_height:
            raise ValueError("recovery timelock not elapsed")
        req.executed = True
        self.owner_key = req.candidate_owner
        # Revoke all old passkeys and active session keys upon recovery so a lost/stolen
        # device cannot keep acting on the recovered account!
        self.passkeys.clear()
        for sess in self.sessions.values():
            sess.revoked = True
        self.cooldown_until = height + self.cooldown_blocks
        return self.owner_key
