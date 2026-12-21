#!/usr/bin/env python3
"""WRFCoin Forecast Mining v3 — Phase 0 headless compute-worker prototype.

Zero external dependencies (Python 3 stdlib only). Keeps heavy ensemble/analog
computation off-chain in chunked, checkpointable tiles and outputs:
  1. Quantized fixed-point integer p10/p50/p90 artifact (0.01 units, p10<=p50<=p90).
  2. SHA-256 commit receipt bound to (job_id, miner_id, salt, artifact bytes).
  3. Deterministic integer CRPS/pinball + leave-one-out anti-clone score report.

NOTE: Prototype uses a deterministic synthetic CPU analog/ensemble backend.
Plug in CUDA/ROCm/PyTorch/WRF via `compute_chunk()` in Phase 1 without changing
the job envelope, artifact format, commit verification, or integer scorer.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA_JOB = "wrfcoin-job-v1"
SCHEMA_ARTIFACT = "wrfcoin-artifact-v1"
SCHEMA_COMMIT = "wrfcoin-commit-v1"
MAX_MULTIPLIER_BPS = 30_000
ALLOWED_VARS = ("wind_speed_10m", "temp_2m", "mslp")
UNITS = {
    "wind_speed_10m": "0.01 m/s",
    "temp_2m": "0.01 C",
    "mslp": "0.01 hPa",
}


def parse_utc(text: str) -> datetime:
    if not isinstance(text, str) or not text.endswith("Z"):
        raise ValueError(f"UTC ISO timestamp ending in 'Z' required: {text!r}")
    return datetime.fromisoformat(text[:-1] + "+00:00").astimezone(timezone.utc)


def canonical_json(obj: Any) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def is_tenth_degree(val: Any) -> bool:
    return (
        isinstance(val, (int, float))
        and not isinstance(val, bool)
        and math.isfinite(val)
        and abs(round(val * 10) - val * 10) < 1e-9
    )


_TENTH_STR_RE = re.compile(r"^-?\d+\.\d$")


def _parse_tenth_str(text: str) -> int | None:
    if not _TENTH_STR_RE.fullmatch(text):
        return None
    neg = text.startswith("-")
    body = text[1:] if neg else text
    whole, frac = body.split(".", 1)
    mag = int(whole) * 10 + int(frac)
    return -mag if neg else mag


def _grid_params(job: dict[str, Any]) -> tuple[int, int, int, int, int]:
    rb = job["region_bounds"]
    step_i = max(1, round(rb["grid_step_deg"] * 10))
    lat0, lat1 = round(rb["lat_min"] * 10), round(rb["lat_max"] * 10)
    lon0, lon1 = round(rb["lon_min"] * 10), round(rb["lon_max"] * 10)
    return lat0, lat1, lon0, lon1, step_i


def is_scheduled_tile(tile: Any, grid: tuple[int, int, int, int, int]) -> bool:
    """Check 0.1-degree grid membership arithmetically without enumerating tiles."""
    if not isinstance(tile, str):
        return False
    parts = tile.split(",")
    if len(parts) != 2:
        return False
    lat_i = _parse_tenth_str(parts[0])
    lon_i = _parse_tenth_str(parts[1])
    if lat_i is None or lon_i is None:
        return False
    if f"{lat_i / 10:.1f},{lon_i / 10:.1f}" != tile:
        return False
    lat0, lat1, lon0, lon1, step_i = grid
    return (
        lat0 <= lat_i <= lat1
        and lon0 <= lon_i <= lon1
        and (lat_i - lat0) % step_i == 0
        and (lon_i - lon0) % step_i == 0
    )


def is_scheduled_key(
    key: Any,
    grid: tuple[int, int, int, int, int],
    scheduled_leads: set[int],
    scheduled_vars: set[str],
) -> bool:
    """Check `<tile>|h<lead>|<variable>` membership arithmetically in O(1) memory."""
    if not isinstance(key, str):
        return False
    parts = key.split("|")
    if len(parts) != 3:
        return False
    tile, lead_part, var = parts
    if not lead_part.startswith("h"):
        return False
    digits = lead_part[1:]
    if not digits or not digits.isascii() or not digits.isdigit():
        return False
    lead_h = int(digits)
    if lead_part != f"h{lead_h}":
        return False
    return var in scheduled_vars and lead_h in scheduled_leads and is_scheduled_tile(tile, grid)


def validate_job(job: dict[str, Any]) -> None:
    if job.get("schema") != SCHEMA_JOB:
        raise ValueError(f"schema must be {SCHEMA_JOB!r}")
    for key in (
        "job_id",
        "class",
        "workload",
        "input_dataset_sha256",
        "region_bounds",
        "variables",
        "lead_hours",
        "commit_cutoff_utc",
        "reveal_open_utc",
        "reveal_close_utc",
        "valid_window_utc",
    ):
        if key not in job:
            raise ValueError(f"missing required job field {key!r}")
    if job["class"] not in ("live", "hindcast"):
        raise ValueError("job.class must be 'live' or 'hindcast'")
    digest = job["input_dataset_sha256"]
    if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        raise ValueError("input_dataset_sha256 must be 64 lowercase hex chars")

    rb = job["region_bounds"]
    for k in ("lat_min", "lat_max", "lon_min", "lon_max", "grid_step_deg"):
        if k not in rb or not is_tenth_degree(rb[k]):
            raise ValueError(f"region_bounds.{k} must align to 0.1 degree privacy grid")
    if rb["lat_min"] > rb["lat_max"] or rb["lon_min"] > rb["lon_max"] or rb["grid_step_deg"] <= 0:
        raise ValueError("invalid region_bounds ordering or step")

    for v in job["variables"]:
        if v not in ALLOWED_VARS:
            raise ValueError(f"unsupported variable {v!r}; allowed: {ALLOWED_VARS}")
    if (
        not isinstance(job["lead_hours"], list)
        or not job["lead_hours"]
        or any(type(h) is not int or h <= 0 for h in job["lead_hours"])
    ):
        raise ValueError("lead_hours must be non-empty positive integers")

    cutoff = parse_utc(job["commit_cutoff_utc"])
    reveal_open = parse_utc(job["reveal_open_utc"])
    reveal_close = parse_utc(job["reveal_close_utc"])
    vw = job["valid_window_utc"]
    if not isinstance(vw, list) or len(vw) != 2:
        raise ValueError("valid_window_utc must be [start, end]")
    v_start, v_end = parse_utc(vw[0]), parse_utc(vw[1])
    if not (cutoff < reveal_open <= reveal_close < v_start < v_end):
        raise ValueError(
            "must satisfy commit_cutoff_utc < reveal_open_utc <= reveal_close_utc < valid_start < valid_end"
        )

    mult = job.get("scarcity_multiplier_bps", 10_000)
    cap = job.get("max_multiplier_bps", MAX_MULTIPLIER_BPS)
    if type(mult) is not int or type(cap) is not int:
        raise ValueError("multiplier fields must be integer basis points")
    if cap > MAX_MULTIPLIER_BPS or mult < 10_000 or mult > cap:
        raise ValueError(f"scarcity_multiplier_bps must be in [10000, {MAX_MULTIPLIER_BPS}] and <= max_multiplier_bps")


def enumerate_tiles(job: dict[str, Any]) -> list[str]:
    rb = job["region_bounds"]
    step_i = max(1, round(rb["grid_step_deg"] * 10))
    lat0, lat1 = round(rb["lat_min"] * 10), round(rb["lat_max"] * 10)
    lon0, lon1 = round(rb["lon_min"] * 10), round(rb["lon_max"] * 10)
    tiles: list[str] = []
    lat = lat0
    while lat <= lat1:
        lon = lon0
        while lon <= lon1:
            tiles.append(f"{lat / 10:.1f},{lon / 10:.1f}")
            lon += step_i
        lat += step_i
    return tiles


def _det_int(seed_text: str, low: int, high: int) -> int:
    digest = hashlib.sha256(seed_text.encode("utf-8")).digest()
    val = int.from_bytes(digest[:8], "big")
    return low + (val % (high - low + 1))


def compute_chunk(
    job_id: str,
    dataset_sha: str,
    tile: str,
    lead_h: int,
    variable: str,
    ensemble_members: int,
    model_bias_offset: int = 0,
    backend: str = "cpu-analog-sim",
) -> dict[str, Any]:
    """Compute quantized integer p10/p50/p90 for one (tile, lead_h, variable) chunk.

    All units are 0.01 physical units (integers). Replace this body in Phase 1
    with a CUDA/ROCm/WRF/PyTorch kernel while preserving the output schema.
    """
    if ensemble_members < 3:
        raise ValueError("ensemble_members must be >= 3")
    if backend not in ("cpu-analog-sim", "gpu-plug-in-stub"):
        raise ValueError(f"unsupported backend {backend!r}")

    if variable == "wind_speed_10m":
        base = 600 + _det_int(f"{dataset_sha}:{tile}:wind", 0, 1400)  # 6.00..20.00 m/s
        spread_scale = 80 + lead_h * 3
        floor_min = 0
    elif variable == "temp_2m":
        base = -500 + _det_int(f"{dataset_sha}:{tile}:temp", 0, 3500)  # -5.00..30.00 C
        spread_scale = 60 + lead_h * 2
        floor_min = -6000
    else:  # mslp
        base = 99500 + _det_int(f"{dataset_sha}:{tile}:mslp", 0, 3500)  # 995..1030 hPa
        spread_scale = 120 + lead_h * 4
        floor_min = 87000

    members: list[int] = []
    for m in range(ensemble_members):
        delta = _det_int(f"{job_id}:{tile}:{lead_h}:{variable}:{m}", -spread_scale, spread_scale)
        members.append(max(floor_min, base + model_bias_offset + delta))
    members.sort()

    n = len(members)
    p10 = members[max(0, (n - 1) * 10 // 100)]
    p50 = members[(n - 1) * 50 // 100]
    p90 = members[min(n - 1, (n - 1) * 90 // 100)]
    assert p10 <= p50 <= p90

    return {
        "key": f"{tile}|h{lead_h}|{variable}",
        "tile": tile,
        "lead_h": lead_h,
        "variable": variable,
        "unit": UNITS[variable],
        "ensemble_members": ensemble_members,
        "p10": p10,
        "p50": p50,
        "p90": p90,
    }


def make_commitment(job_id: str, miner_id: str, salt: str, artifact_bytes: bytes) -> str:
    h = hashlib.sha256()
    for part in (job_id.encode("utf-8"), b"\x00", miner_id.encode("utf-8"), b"\x00", salt.encode("utf-8"), b"\x00"):
        h.update(part)
    h.update(artifact_bytes)
    return h.hexdigest()


def validate_path_segment(value: str, label: str) -> str:
    """Reject empty, traversal, hidden, or separator-bearing path identifiers."""
    if not isinstance(value, str) or not value or "/" in value or "\\" in value or ".." in value or value.startswith("."):
        raise ValueError(f"unsafe {label} path segment: {value!r}")
    return value


def run_job(
    job_path: Path,
    out_dir: Path,
    miner_id: str,
    salt: str,
    *,
    ensemble_members: int = 32,
    model_bias_offset: int = 0,
    backend: str = "cpu-analog-sim",
    max_chunks: int | None = None,
    now_utc: str | None = None,
) -> dict[str, Any]:
    job = json.loads(job_path.read_text(encoding="utf-8"))
    validate_job(job)

    if now_utc is not None:
        if parse_utc(now_utc) >= parse_utc(job["commit_cutoff_utc"]):
            raise ValueError("anti-leak refusal: current time is at or past commit_cutoff_utc")

    validate_path_segment(miner_id, "miner_id")
    validate_path_segment(job["job_id"], "job_id")
    out_dir.mkdir(parents=True, exist_ok=True)
    ckpt_path = out_dir / f"{job['job_id']}.{miner_id}.ckpt.json"

    tiles = enumerate_tiles(job)
    work_items = [
        (tile, lead_h, var)
        for tile in tiles
        for lead_h in job["lead_hours"]
        for var in job["variables"]
    ]

    run_config = {
        "input_dataset_sha256": job["input_dataset_sha256"],
        "region_bounds": job["region_bounds"],
        "lead_hours": job["lead_hours"],
        "variables": job["variables"],
        "commit_cutoff_utc": job["commit_cutoff_utc"],
        "class": job["class"],
        "scarcity_multiplier_bps": job.get("scarcity_multiplier_bps", 10_000),
        "ensemble_members": ensemble_members,
        "model_bias_offset": model_bias_offset,
        "backend": backend,
    }
    completed: dict[str, dict[str, Any]] = {}
    if ckpt_path.exists():
        ckpt = json.loads(ckpt_path.read_text(encoding="utf-8"))
        if ckpt.get("job_id") != job["job_id"] or ckpt.get("miner_id") != miner_id:
            raise ValueError("checkpoint does not match job_id/miner_id")
        if ckpt.get("run_config") != run_config:
            raise ValueError("checkpoint run_config/dataset does not match current job parameters")
        completed = ckpt.get("completed", {})

    ran_now = 0
    for tile, lead_h, var in work_items:
        key = f"{tile}|h{lead_h}|{var}"
        if key in completed:
            continue
        if max_chunks is not None and ran_now >= max_chunks:
            break
        row = compute_chunk(
            job["job_id"],
            job["input_dataset_sha256"],
            tile,
            lead_h,
            var,
            ensemble_members,
            model_bias_offset=model_bias_offset,
            backend=backend,
        )
        completed[key] = row
        ran_now += 1
        ckpt_path.write_text(
            json.dumps(
                {
                    "job_id": job["job_id"],
                    "miner_id": miner_id,
                    "run_config": run_config,
                    "total_chunks": len(work_items),
                    "completed_count": len(completed),
                    "completed": completed,
                },
                sort_keys=True,
                indent=2,
            ),
            encoding="utf-8",
        )

    if len(completed) < len(work_items):
        return {
            "status": "checkpointed",
            "job_id": job["job_id"],
            "miner_id": miner_id,
            "completed_chunks": len(completed),
            "total_chunks": len(work_items),
            "checkpoint": str(ckpt_path),
        }

    # Deterministic key order guarantees resume produces byte-identical output.
    ordered_rows = [completed[f"{t}|h{h}|{v}"] for t, h, v in work_items]
    artifact = {
        "schema": SCHEMA_ARTIFACT,
        "job_id": job["job_id"],
        "input_dataset_sha256": job["input_dataset_sha256"],
        "backend": backend,
        "ensemble_members": ensemble_members,
        "entries": ordered_rows,
    }
    artifact_bytes = canonical_json(artifact)
    artifact_sha = sha256_hex(artifact_bytes)
    commit_hash = make_commitment(job["job_id"], miner_id, salt, artifact_bytes)

    artifact_path = out_dir / f"{job['job_id']}.{miner_id}.artifact.json"
    commit_path = out_dir / f"{job['job_id']}.{miner_id}.commit.json"
    artifact_path.write_bytes(artifact_bytes)
    commit_doc = {
        "schema": SCHEMA_COMMIT,
        "job_id": job["job_id"],
        "miner_id": miner_id,
        "commit_hash": commit_hash,
        "artifact_sha256": artifact_sha,
        "committed_at_utc": now_utc or "synthetic-offline",
        "entry_count": len(ordered_rows),
    }
    commit_path.write_text(json.dumps(commit_doc, sort_keys=True, indent=2), encoding="utf-8")
    return {
        "status": "complete",
        "job_id": job["job_id"],
        "miner_id": miner_id,
        "completed_chunks": len(ordered_rows),
        "total_chunks": len(work_items),
        "artifact_path": str(artifact_path),
        "artifact_sha256": artifact_sha,
        "commit_path": str(commit_path),
        "commit_hash": commit_hash,
    }


I64_MIN = -(1 << 63)
I64_MAX = (1 << 63) - 1


def checked_i64_score(value: int) -> int:
    """Validate an integer score fits signed 64-bit export range without narrowing."""
    if type(value) is not int or value < I64_MIN or value > I64_MAX:
        raise ValueError(f"score exceeds signed 64-bit range: {value!r}")
    return value


def pinball_loss_scaled(obs: int, q: int, tau_bps: int) -> int:
    """Exact integer pinball loss scaled by 10,000 (tau_bps in 0..=10,000)."""
    if type(tau_bps) is not int or not (0 <= tau_bps <= 10_000):
        raise ValueError(f"tau_bps out of range 0..=10000: {tau_bps!r}")
    diff = obs - q
    if diff >= 0:
        return diff * tau_bps
    return (-diff) * (10_000 - tau_bps)


def crps_proxy_scaled(obs: int, p10: int, p50: int, p90: int) -> int:
    """Exact integer average pinball loss across p10/p50/p90 (scaled by 10,000; lower is better)."""
    if not (p10 <= p50 <= p90):
        raise ValueError(f"quantile ordering violated: p10={p10}, p50={p50}, p90={p90}")
    total = (
        pinball_loss_scaled(obs, p10, 1_000)
        + pinball_loss_scaled(obs, p50, 5_000)
        + pinball_loss_scaled(obs, p90, 9_000)
    )
    return total // 3


def severe_weather_bonus_bps(obs_row: dict[str, Any]) -> int:
    """Bounded severe-weather bonus in integer bps (aligned with MiningLab RFC)."""
    bonus = 0
    if obs_row.get("wind_speed_10m", 0) >= 1_500:  # >= 15.00 m/s
        bonus += 5_000
    if abs(obs_row.get("delta_mslp_3h", 0)) >= 600:  # >= 6.00 hPa / 3h
        bonus += 5_000
    if abs(obs_row.get("delta_temp_6h", 0)) >= 800:  # >= 8.00 C / 6h
        bonus += 5_000
    return bonus


def score_submissions(
    job_path: Path,
    obs_path: Path,
    submissions: list[tuple[Path, Path, str]],
    *,
    reveal_now_utc: str | None = None,
    clone_tolerance: int = 0,
    allow_synthetic_offline: bool = False,
    trusted_commit_records: dict[str, dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """Verify commit hashes, Ed25519 receipt auth, anti-leak window, and score in integer bps."""
    job = json.loads(job_path.read_text(encoding="utf-8"))
    validate_job(job)

    if clone_tolerance < 0:
        raise ValueError("clone_tolerance must be non-negative")
    if not allow_synthetic_offline and trusted_commit_records is None:
        raise ValueError(
            "MISSING_COMMIT_REGISTRY: operational scoring requires trusted_commit_records with attested acceptance times"
        )
    if reveal_now_utc is None:
        if not allow_synthetic_offline:
            raise ValueError("MISSING_REVEAL_TIME: reveal_now_utc is required")
    else:
        now = parse_utc(reveal_now_utc)
        reveal_open = parse_utc(job["reveal_open_utc"])
        if now < reveal_open:
            raise ValueError("anti-leak refusal: reveal attempted before reveal_open_utc")
        close_dt = parse_utc(job["reveal_close_utc"])
        if close_dt < reveal_open:
            raise ValueError("invalid reveal window: reveal_close_utc < reveal_open_utc")
        if now > close_dt:
            raise ValueError("late reveal refusal: reveal attempted after reveal_close_utc")

    obs_doc = json.loads(obs_path.read_text(encoding="utf-8"))
    obs_map: dict[str, int] = obs_doc["observations"]
    regime_map: dict[str, dict[str, Any]] = obs_doc.get("regimes", {})

    # Validate scheduled membership arithmetically without materializing the full
    # tile grid or its Cartesian product with leads and variables.
    grid = _grid_params(job)
    scheduled_vars = set(job["variables"])
    scheduled_leads = set(job["lead_hours"])
    for key in obs_map:
        if not is_scheduled_key(key, grid, scheduled_leads, scheduled_vars):
            raise ValueError(f"OBSERVATION_NOT_SCHEDULED for key {key!r}")

    verified: list[dict[str, Any]] = []
    seen_miners: set[str] = set()
    cutoff_dt = parse_utc(job["commit_cutoff_utc"])
    for artifact_path, commit_path, salt in submissions:
        artifact_bytes = artifact_path.read_bytes()
        commit = json.loads(commit_path.read_text(encoding="utf-8"))
        if commit.get("job_id") != job["job_id"]:
            raise ValueError(f"JOB_ID_MISMATCH: commit={commit.get('job_id')!r} != job={job['job_id']!r}")
        miner_id = commit.get("miner_id")
        if not isinstance(miner_id, str) or not miner_id:
            raise ValueError("missing commit miner_id")
        if miner_id in seen_miners:
            raise ValueError(f"DUPLICATE_MINER_ID: {miner_id!r}")
        seen_miners.add(miner_id)
        committed_at = commit.get("committed_at_utc")
        if not isinstance(committed_at, str) or not committed_at:
            raise ValueError(f"MISSING_COMMIT_TIMESTAMP for miner {miner_id!r}")
        if committed_at == "synthetic-offline":
            if not allow_synthetic_offline:
                raise ValueError(
                    f"MISSING_COMMIT_TIMESTAMP for miner {miner_id!r}: synthetic-offline requires allow_synthetic_offline=True"
                )
        elif parse_utc(committed_at) >= cutoff_dt:
            raise ValueError(f"LATE_COMMIT for miner {miner_id!r}: {committed_at} >= {job['commit_cutoff_utc']}")
        expected = make_commitment(job["job_id"], miner_id, salt, artifact_bytes)
        if expected != commit["commit_hash"]:
            raise ValueError(f"COMMIT_MISMATCH for miner {miner_id!r}")
        if sha256_hex(artifact_bytes) != commit["artifact_sha256"]:
            raise ValueError(f"ARTIFACT_SHA256_MISMATCH for miner {miner_id!r}")

        if not allow_synthetic_offline:
            # Operational path: verify Ed25519 receipt signature, registered identity,
            # artifact metadata binding, and independently attested acceptance time.
            import ed25519_signer  # local import avoids cycle with ed25519_signer -> worker

            assert trusted_commit_records is not None
            rec = trusted_commit_records.get(miner_id)
            if not isinstance(rec, dict):
                raise ValueError(f"UNREGISTERED_COMMIT for miner {miner_id!r}")
            if not ed25519_signer.verify_commit_receipt_ed25519(commit):
                raise ValueError(f"INVALID_COMMIT_SIGNATURE for miner {miner_id!r}")
            sig_pub = commit["signature"]["signer_pubkey_hex"]
            if sig_pub != rec.get("signer_pubkey_hex"):
                raise ValueError(f"SIGNER_IDENTITY_MISMATCH for miner {miner_id!r}")
            if (
                rec.get("job_id") != job["job_id"]
                or rec.get("commit_hash") != commit["commit_hash"]
                or rec.get("artifact_sha256") != commit["artifact_sha256"]
            ):
                raise ValueError(f"ATTESTED_COMMIT_METADATA_MISMATCH for miner {miner_id!r}")
            accepted_at = rec.get("accepted_at_utc")
            if not isinstance(accepted_at, str) or not accepted_at:
                raise ValueError(f"MISSING_ACCEPTED_TIMESTAMP for miner {miner_id!r}")
            if parse_utc(accepted_at) >= cutoff_dt:
                raise ValueError(
                    f"LATE_ACCEPTED_COMMIT for miner {miner_id!r}: {accepted_at} >= {job['commit_cutoff_utc']}"
                )

        artifact = json.loads(artifact_bytes.decode("utf-8"))
        if not isinstance(artifact, dict) or artifact.get("schema") != SCHEMA_ARTIFACT:
            raise ValueError(f"ARTIFACT_SCHEMA_INVALID for miner {miner_id!r}")
        if artifact.get("job_id") != job["job_id"]:
            raise ValueError(f"ARTIFACT_JOB_MISMATCH for miner {miner_id!r}")
        if artifact.get("input_dataset_sha256") != job["input_dataset_sha256"]:
            raise ValueError(f"ARTIFACT_DATASET_MISMATCH for miner {miner_id!r}")
        raw_entries = artifact.get("entries")
        if not isinstance(raw_entries, list) or not raw_entries:
            raise ValueError(f"ARTIFACT_ENTRIES_INVALID for miner {miner_id!r}")
        declared_count = commit.get("entry_count")
        if isinstance(declared_count, bool) or not isinstance(declared_count, int):
            raise ValueError(f"ARTIFACT_ENTRY_COUNT_INVALID for miner {miner_id!r}: entry_count must be an integer")
        if declared_count != len(raw_entries):
            raise ValueError(
                f"ARTIFACT_ENTRY_COUNT_MISMATCH for miner {miner_id!r}: "
                f"commit={commit.get('entry_count')} != len={len(raw_entries)}"
            )
        entries: dict[str, dict[str, Any]] = {}
        for e in raw_entries:
            if not isinstance(e, dict):
                raise ValueError(f"ARTIFACT_ENTRY_INVALID for miner {miner_id!r}")
            ekey = e.get("key")
            if not isinstance(ekey, str) or not ekey:
                raise ValueError(f"ARTIFACT_ENTRY_KEY_INVALID for miner {miner_id!r}")
            if ekey in entries:
                raise ValueError(f"DUPLICATE_ENTRY_KEY for miner {miner_id!r}: {ekey!r}")
            evar = e.get("variable")
            etile = e.get("tile")
            elead = e.get("lead_h")
            if evar not in UNITS or e.get("unit") != UNITS[evar]:
                raise ValueError(f"ARTIFACT_UNIT_MISMATCH for miner {miner_id!r}: {ekey!r}")
            if isinstance(elead, bool) or not isinstance(elead, int) or ekey != f"{etile}|h{elead}|{evar}":
                raise ValueError(f"ARTIFACT_KEY_BINDING_MISMATCH for miner {miner_id!r}: {ekey!r}")
            for qf in ("p10", "p50", "p90"):
                qv = e.get(qf)
                if isinstance(qv, bool) or not isinstance(qv, int):
                    raise ValueError(f"NON_INTEGER_QUANTILE for miner {miner_id!r}: {ekey!r}.{qf}")
            if not (e["p10"] <= e["p50"] <= e["p90"]):
                raise ValueError(f"QUANTILE_ORDER_VIOLATED for miner {miner_id!r}: {ekey!r}")
            # Every row (scored or not) must belong to the scheduled job: a locally
            # consistent key is not enough.
            if not is_scheduled_tile(etile, grid) or evar not in scheduled_vars or elead not in scheduled_leads:
                raise ValueError(f"ENTRY_NOT_SCHEDULED for miner {miner_id!r}: {ekey!r}")
            entries[ekey] = e

        losses: list[int] = []
        matched = 0
        severe_hits = 0
        scored_tiles: set[str] = set()
        for key, obs_val in sorted(obs_map.items()):
            if isinstance(obs_val, bool) or not isinstance(obs_val, int):
                raise ValueError(f"NON_INTEGER_OBSERVATION for key {key!r}")
            entry = entries.get(key)
            if entry is None:
                raise ValueError(f"miner {miner_id!r} missing entry {key!r}")
            losses.append(crps_proxy_scaled(obs_val, entry["p10"], entry["p50"], entry["p90"]))
            matched += 1
            tile = entry["tile"]
            scored_tiles.add(tile)
            if severe_weather_bonus_bps(regime_map.get(tile, {})) > 0:
                severe_hits += 1

        if matched == 0:
            raise ValueError("no overlapping observations to score")
        mean_loss = sum(losses) // matched
        verified.append(
            {
                "miner_id": miner_id,
                "artifact_sha256": commit["artifact_sha256"],
                "entries": entries,
                "matched_obs": matched,
                "mean_crps_scaled": mean_loss,
                "severe_obs": severe_hits,
            }
        )

    # Anti-clone grouping: sort canonically by quantile vector + miner_id BEFORE grouping
    # so clone membership and ensemble medians are 100% permutation-invariant.
    keys_sorted = sorted(obs_map.keys())
    verified.sort(
        key=lambda v: (
            tuple((v["entries"][k]["p10"], v["entries"][k]["p50"], v["entries"][k]["p90"]) for k in keys_sorted),
            v["miner_id"],
            v["artifact_sha256"],
        )
    )
    group_ids: list[int] = []
    rep_indices: list[int] = []
    for i, a in enumerate(verified):
        assigned = None
        for g_idx, rep_i in enumerate(rep_indices):
            b = verified[rep_i]
            is_clone = all(
                abs(a["entries"][k]["p10"] - b["entries"][k]["p10"]) <= clone_tolerance
                and abs(a["entries"][k]["p50"] - b["entries"][k]["p50"]) <= clone_tolerance
                and abs(a["entries"][k]["p90"] - b["entries"][k]["p90"]) <= clone_tolerance
                for k in keys_sorted
            )
            if is_clone:
                assigned = g_idx
                break
        if assigned is None:
            assigned = len(rep_indices)
            rep_indices.append(i)
        group_ids.append(assigned)
    group_sizes = [group_ids.count(g) for g in group_ids]

    # Ensemble median over UNIQUE clone-group representatives (exact integer math).
    def ensemble_loss(skip_group: int | None) -> int:
        active_reps = [r for g, r in enumerate(rep_indices) if g != skip_group]
        if not active_reps:
            return 0
        total = 0
        for k in keys_sorted:
            p10s = sorted(verified[r]["entries"][k]["p10"] for r in active_reps)
            p50s = sorted(verified[r]["entries"][k]["p50"] for r in active_reps)
            p90s = sorted(verified[r]["entries"][k]["p90"] for r in active_reps)
            m = len(p50s)
            total += crps_proxy_scaled(obs_map[k], p10s[m // 2], p50s[m // 2], p90s[m // 2])
        return total // len(keys_sorted)

    full_ens_loss = ensemble_loss(None)
    scarcity_bps = job.get("scarcity_multiplier_bps", 10_000)
    max_bps = min(MAX_MULTIPLIER_BPS, job.get("max_multiplier_bps", MAX_MULTIPLIER_BPS))
    # Restrict severe-weather regime bonus strictly to tiles actually scored in obs_map.
    scored_tiles_all = {v["entries"][k]["tile"] for v in verified for k in keys_sorted}
    max_regime_bonus = max(
        (severe_weather_bonus_bps(regime_map[t]) for t in scored_tiles_all if t in regime_map),
        default=0,
    )
    multiplier_bps = min(max_bps, scarcity_bps + max_regime_bonus)

    results = []
    for i, v in enumerate(verified):
        clone_count = group_sizes[i]
        if len(rep_indices) > 1 and clone_count == 1:
            without_loss = ensemble_loss(group_ids[i])
            raw_marginal = max(0, without_loss - full_ens_loss)
        else:
            raw_marginal = 0
        # Clones receive 0 marginal diversity bonus (identical copies cannot multiply reward).
        marginal = 0 if clone_count > 1 else raw_marginal
        # Inverse-loss skill score scaled by multiplier, divided by clone group size.
        base_points = max(1, 10_000_000 // max(1, v["mean_crps_scaled"]))
        weighted_points = (base_points * multiplier_bps) // (10_000 * clone_count)
        results.append(
            {
                "miner_id": v["miner_id"],
                "matched_obs": v["matched_obs"],
                "mean_crps_scaled": v["mean_crps_scaled"],
                "clone_group_size": clone_count,
                "marginal_improvement_scaled": marginal,
                "multiplier_bps": multiplier_bps,
                "weighted_points": weighted_points,
                "artifact_sha256": v["artifact_sha256"][:16],
            }
        )

    return {
        "job_id": job["job_id"],
        "ensemble_crps_scaled": full_ens_loss,
        "multiplier_bps": multiplier_bps,
        "results": results,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_run = sub.add_parser("run", help="Run a chunked job with checkpoint/resume")
    p_run.add_argument("--job", type=Path, required=True)
    p_run.add_argument("--out-dir", type=Path, required=True)
    p_run.add_argument("--miner-id", required=True)
    p_run.add_argument("--salt", required=True)
    p_run.add_argument("--ensemble-members", type=int, default=32)
    p_run.add_argument("--model-bias-offset", type=int, default=0)
    p_run.add_argument("--backend", default="cpu-analog-sim")
    p_run.add_argument("--max-chunks", type=int, default=None)
    p_run.add_argument("--now-utc", default=None)

    p_score = sub.add_parser("score", help="Verify commitments and score in integer basis points")
    p_score.add_argument("--job", type=Path, required=True)
    p_score.add_argument("--obs", type=Path, required=True)
    p_score.add_argument("--reveal-now-utc", default=None)
    p_score.add_argument("--clone-tolerance", type=int, default=0)
    p_score.add_argument("--commit-registry", type=Path, required=True, help="JSON map of miner_id -> attested commit record")
    p_score.add_argument(
        "--submission",
        action="append",
        required=True,
        help="ARTIFACT_PATH:COMMIT_PATH:SALT",
    )

    args = parser.parse_args(argv)
    if args.cmd == "run":
        res = run_job(
            args.job,
            args.out_dir,
            args.miner_id,
            args.salt,
            ensemble_members=args.ensemble_members,
            model_bias_offset=args.model_bias_offset,
            backend=args.backend,
            max_chunks=args.max_chunks,
            now_utc=args.now_utc,
        )
        print(json.dumps(res, indent=2, sort_keys=True))
        return 0

    subs: list[tuple[Path, Path, str]] = []
    for raw in args.submission:
        parts = raw.split(":", 2)
        if len(parts) != 3:
            raise ValueError("--submission must be ARTIFACT_PATH:COMMIT_PATH:SALT")
        subs.append((Path(parts[0]), Path(parts[1]), parts[2]))
    registry = json.loads(args.commit_registry.read_text(encoding="utf-8"))
    report = score_submissions(
        args.job,
        args.obs,
        subs,
        reveal_now_utc=args.reveal_now_utc,
        clone_tolerance=args.clone_tolerance,
        trusted_commit_records=registry,
    )
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
