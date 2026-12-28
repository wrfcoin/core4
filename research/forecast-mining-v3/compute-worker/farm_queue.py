#!/usr/bin/env python3
"""Continuous GPU-farm job queue scheduler (Phase 0 prototype, stdlib only).

Combines time-sensitive `live` operational cycles (6h synoptic / 1h regional)
with 24/7 `hindcast` backlog jobs so mining rigs never sit idle.

Rules:
  - Priority: `live` always preempts `hindcast`, then highest
    `scarcity_multiplier_bps`, then earliest `commit_cutoff_utc`.
  - Leasing: claimed jobs hold a time-bounded lease (`lease_secs`). Expired
    leases are automatically reclaimed if a worker stalls or crashes.
  - Role-key signing seam: tags commit receipts with `role: "forecaster"`.
    Offline prototype labels simulated HMAC tags clearly as
    `alg: "hmac-sha256-offline-sim"` (never fakes Ed25519).
"""
from __future__ import annotations

import hashlib
import hmac
import json
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import worker  # noqa: E402


@dataclass
class QueueItem:
    job_path: Path
    job: dict[str, Any]
    job_sha256: str = ""
    status: str = "queued"  # queued | leased | paused | complete
    claimed_by: str | None = None
    lease_expires_at: float | None = None
    attempts: int = 0
    result: dict[str, Any] = field(default_factory=dict)

    @property
    def priority_key(self) -> tuple[int, int, str, str]:
        cls_rank = 0 if self.job["class"] == "live" else 1
        scarcity = -int(self.job.get("scarcity_multiplier_bps", 10_000))
        return (cls_rank, scarcity, self.job["commit_cutoff_utc"], self.job["job_id"])


def sign_commit_receipt_offline(commit_doc: dict[str, Any], role_secret_hex: str) -> dict[str, Any]:
    """Attach an offline simulated `forecaster`-role signature tag to a commit receipt."""
    key = bytes.fromhex(role_secret_hex)
    if len(key) < 32:
        raise ValueError("role key must be at least 32 bytes")
    pubkey_sim = hashlib.sha256(b"forecaster-role-pub\x00" + key).hexdigest()
    sig = hmac.new(key, worker.canonical_json(commit_doc), hashlib.sha256).hexdigest()
    return {
        **commit_doc,
        "signature": {
            "alg": "hmac-sha256-offline-sim",
            "role": "forecaster",
            "signer_pubkey_hex": pubkey_sim,
            "sig_hex": sig,
        },
    }


def derive_blind_holdout_seed(job_id: str, finalized_block_hash_hex: str) -> str:
    """Derive post-commit hindcast holdout seed from a finalized block hash."""
    if len(finalized_block_hash_hex) != 64 or any(c not in "0123456789abcdef" for c in finalized_block_hash_hex):
        raise ValueError("finalized_block_hash_hex must be 64 lowercase hex chars")
    return worker.sha256_hex(f"{job_id}\x00{finalized_block_hash_hex}".encode("utf-8"))


class FarmQueue:
    def __init__(self, *, lease_secs: float = 300.0, max_vram_gb: float = 16.0, max_workers: int = 1):
        if lease_secs <= 0 or max_vram_gb <= 0 or max_workers <= 0:
            raise ValueError("queue caps must be positive")
        self.lease_secs = lease_secs
        self.max_vram_gb = max_vram_gb
        self.max_workers = max_workers
        self.items: dict[str, QueueItem] = {}

    def enqueue(self, job_path: Path) -> str:
        raw = job_path.read_bytes()
        job = json.loads(raw.decode("utf-8"))
        worker.validate_job(job)
        job_id = job["job_id"]
        if job_id in self.items:
            raise ValueError(f"duplicate job_id {job_id!r}")
        self.items[job_id] = QueueItem(
            job_path=job_path,
            job=job,
            job_sha256=worker.sha256_hex(raw),
        )
        return job_id

    def reclaim_expired(self, now: float) -> list[str]:
        reclaimed: list[str] = []
        for item in self.items.values():
            if item.status == "leased" and item.lease_expires_at is not None and now >= item.lease_expires_at:
                item.status = "queued"
                item.claimed_by = None
                item.lease_expires_at = None
                reclaimed.append(item.job["job_id"])
        return sorted(reclaimed)

    def pause(self, job_id: str) -> None:
        item = self.items[job_id]
        if item.status == "complete":
            raise ValueError("cannot pause completed job")
        item.status = "paused"
        item.claimed_by = None
        item.lease_expires_at = None

    def resume(self, job_id: str) -> None:
        item = self.items[job_id]
        if item.status == "paused":
            item.status = "queued"

    def claim_next(self, miner_id: str, now: float) -> QueueItem | None:
        self.reclaim_expired(now)
        candidates = [it for it in self.items.values() if it.status == "queued"]
        if not candidates:
            return None
        candidates.sort(key=lambda it: it.priority_key)
        chosen = candidates[0]
        chosen.status = "leased"
        chosen.claimed_by = miner_id
        chosen.lease_expires_at = now + self.lease_secs
        chosen.attempts += 1
        return chosen

    def complete_lease(
        self,
        job_id: str,
        miner_id: str,
        lease_attempt: int,
        result: dict[str, Any],
    ) -> None:
        """Complete a job only if the caller still holds its active lease."""
        item = self.items[job_id]
        if item.status != "leased" or item.claimed_by != miner_id or item.attempts != lease_attempt:
            raise ValueError(
                f"STALE_LEASE for {job_id!r}: holder={item.claimed_by!r} status={item.status!r} attempt={item.attempts}"
            )
        item.status = "complete"
        item.lease_expires_at = None
        item.result = result

    def run_next(
        self,
        miner_id: str,
        out_dir: Path,
        salt: str,
        *,
        ensemble_members: int = 32,
        backend: str = "cpu-analog-sim",
        role_secret_hex: str | None = None,
        now: float | None = None,
    ) -> dict[str, Any] | None:
        t_start = time.monotonic()
        stamp = time.time() if now is None else now
        item = self.claim_next(miner_id, stamp)
        if item is None:
            return None
        lease_attempt = item.attempts

        if item.job_sha256:
            current_raw = item.job_path.read_bytes()
            if worker.sha256_hex(current_raw) != item.job_sha256:
                raise ValueError(f"JOB_FILE_CHANGED_AFTER_ENQUEUE: {item.job['job_id']!r}")

        res = worker.run_job(
            item.job_path,
            out_dir,
            miner_id,
            salt,
            ensemble_members=ensemble_members,
            backend=backend,
        )
        elapsed = max(1e-6, time.monotonic() - t_start)

        if res["status"] == "complete":
            if role_secret_hex:
                commit_path = Path(res["commit_path"])
                commit_doc = json.loads(commit_path.read_text(encoding="utf-8"))
                signed = sign_commit_receipt_offline(commit_doc, role_secret_hex)
                commit_path.write_text(json.dumps(signed, sort_keys=True, indent=2), encoding="utf-8")
                res["signature_alg"] = signed["signature"]["alg"]
            chunks = int(res["completed_chunks"])
            res["telemetry"] = {
                "elapsed_secs": round(elapsed, 6),
                "chunks_per_sec": round(chunks / elapsed, 2),
                "members_per_sec": round((chunks * ensemble_members) / elapsed, 2),
                "max_vram_gb_cap": self.max_vram_gb,
                "max_workers_cap": self.max_workers,
            }
            self.complete_lease(item.job["job_id"], miner_id, lease_attempt, res)
        return res
