#!/usr/bin/env python3
"""2. Geographic Tile & Hindcast Sharding prototype (stdlib only).

Splits a regional wrfcoin-job-v1 campaign (or multi-date hindcast) into
independent 0.1-deg tile shards dispatched via `farm_queue.FarmQueue`, then
merges completed shards into ONE deterministic grid artifact regardless of
worker completion order (proving zero gaps and zero overlaps).
"""
from __future__ import annotations

import json
import sys
import tempfile
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "compute-worker"))
import farm_queue  # noqa: E402
import worker  # noqa: E402


def _shard_job_id(parent_job_id: str, tile: str) -> str:
    """Preserve parent_job_id verbatim and escape only the coordinate suffix."""
    lat_s, lon_s = tile.split(",")
    coord = f"{lat_s}_{lon_s}".replace("-", "m")
    return f"{parent_job_id}.t{coord}"


def split_job_into_tile_shards(parent_job: dict[str, Any], out_dir: Path) -> list[Path]:
    """Write one standalone wrfcoin-job-v1 shard file per 0.1-deg tile."""
    worker.validate_job(parent_job)
    out_dir.mkdir(parents=True, exist_ok=True)
    paths: list[Path] = []
    for tile in worker.enumerate_tiles(parent_job):
        lat_s, lon_s = tile.split(",")
        lat, lon = float(lat_s), float(lon_s)
        shard = {
            **parent_job,
            "job_id": _shard_job_id(parent_job["job_id"], tile),
            "region_bounds": {
                "lat_min": lat,
                "lat_max": lat,
                "lon_min": lon,
                "lon_max": lon,
                "grid_step_deg": parent_job["region_bounds"]["grid_step_deg"],
            },
        }
        shard_job_id = worker.validate_path_segment(shard["job_id"], "shard job_id")
        p = out_dir / f"{shard_job_id}.json"
        p.write_text(json.dumps(shard, sort_keys=True, indent=2), encoding="utf-8")
        paths.append(p)
    return paths


def merge_tile_artifacts(
    parent_job: dict[str, Any],
    shard_results: list[tuple[str, Path]],
) -> dict[str, Any]:
    """Merge (rig_id, artifact_path) pairs deterministically with gap/overlap guards."""
    expected_tiles = worker.enumerate_tiles(parent_job)
    expected_keys = [
        f"{t}|h{h}|{v}"
        for t in expected_tiles
        for h in parent_job["lead_hours"]
        for v in parent_job["variables"]
    ]
    shard_id_to_tile = {
        _shard_job_id(parent_job["job_id"], t): t
        for t in expected_tiles
    }
    by_key: dict[str, dict[str, Any]] = {}
    rig_counts: dict[str, int] = {}

    for rig_id, art_path in shard_results:
        art = json.loads(art_path.read_text(encoding="utf-8"))
        art_job_id = art.get("job_id")
        assigned_tile = shard_id_to_tile.get(art_job_id) if isinstance(art_job_id, str) else None
        if assigned_tile is None:
            raise ValueError(
                f"SHARD_PARENT_JOB_MISMATCH: shard job_id {art_job_id!r} does not belong to {parent_job['job_id']!r}"
            )
        expected_shard_keys = {
            f"{assigned_tile}|h{h}|{v}"
            for h in parent_job["lead_hours"]
            for v in parent_job["variables"]
        }
        shard_seen: set[str] = set()
        for entry in art["entries"]:
            k = entry["key"]
            if entry.get("tile") != assigned_tile or k not in expected_shard_keys:
                raise ValueError(
                    f"SHARD_TILE_MISMATCH: entry {k!r} does not match assigned tile {assigned_tile!r}"
                )
            if k in by_key:
                raise ValueError(f"overlapping shard entry {k!r}")
            by_key[k] = entry
            shard_seen.add(k)
            rig_counts[rig_id] = rig_counts.get(rig_id, 0) + 1
        if shard_seen != expected_shard_keys:
            raise ValueError(
                f"SHARD_TILE_INCOMPLETE: shard {art_job_id!r} missing {len(expected_shard_keys - shard_seen)} entries"
            )

    missing = sorted(set(expected_keys) - set(by_key))
    extra = sorted(set(by_key) - set(expected_keys))
    if missing or extra:
        raise ValueError(f"incomplete/invalid shard merge: missing={len(missing)} extra={len(extra)}")

    ordered = [by_key[k] for k in expected_keys]
    merged_bytes = worker.canonical_json({"job_id": parent_job["job_id"], "entries": ordered})
    return {
        "job_id": parent_job["job_id"],
        "tile_count": len(expected_tiles),
        "entry_count": len(ordered),
        "merged_sha256": worker.sha256_hex(merged_bytes),
        "rig_entry_counts": dict(sorted(rig_counts.items())),
    }


if __name__ == "__main__":
    sample = json.loads((Path(__file__).resolve().parent.parent / "compute-worker" / "sample_job.json").read_text())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        shards = split_job_into_tile_shards(sample, root / "shards")
        q = farm_queue.FarmQueue(lease_secs=60.0)
        for sp in shards:
            q.enqueue(sp)
        done = []
        i = 0
        while True:
            rig = f"home-rig-{i % 3}"
            res = q.run_next(rig, root / "out", f"salt-{i}", ensemble_members=16)
            if res is None:
                break
            done.append((rig, Path(res["artifact_path"])))
            i += 1
        print(json.dumps(merge_tile_artifacts(sample, done), indent=2, sort_keys=True))
