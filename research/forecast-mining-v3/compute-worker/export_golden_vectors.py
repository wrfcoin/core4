#!/usr/bin/env python3
"""Export & verify cross-language golden test vectors (Python <-> Rust Core4 <-> TS).

Produces canonical integer-only test vectors so the future post-111 Rust
consensus gate (`quantile_forecast_scoring_v1` + `marginal_contribution_v1`)
must match `worker.py` bit-for-bit on every single case.
"""
from __future__ import annotations

import argparse
import json
import sys
import tempfile
from pathlib import Path
from typing import Any

BASE = Path(__file__).resolve().parent
DEFAULT_OUT = BASE.parent / "schemas" / "golden-vectors-v1.json"
SAMPLE_JOB = BASE / "sample_job.json"
sys.path.insert(0, str(BASE))
import worker  # noqa: E402


def build_vectors() -> dict[str, Any]:
    pinball_cases = [
        {"obs": 1500, "q": 1500, "tau_bps": 5000},
        {"obs": 1800, "q": 1500, "tau_bps": 1000},
        {"obs": 1200, "q": 1500, "tau_bps": 1000},
        {"obs": 1800, "q": 1500, "tau_bps": 9000},
        {"obs": 1200, "q": 1500, "tau_bps": 9000},
        {"obs": -200, "q": -500, "tau_bps": 5000},
    ]
    pinball_vectors = [
        {**c, "expected": worker.pinball_loss_scaled(c["obs"], c["q"], c["tau_bps"])}
        for c in pinball_cases
    ]

    crps_cases = [
        {"obs": 1500, "p10": 1500, "p50": 1500, "p90": 1500},
        {"obs": 1500, "p10": 1200, "p50": 1500, "p90": 1800},
        {"obs": 1950, "p10": 1200, "p50": 1500, "p90": 1800},
        {"obs": 900, "p10": 1200, "p50": 1500, "p90": 1800},
        {"obs": -100, "p10": -450, "p50": -120, "p90": 230},
        {"obs": 101325, "p10": 100950, "p50": 101300, "p90": 101650},
    ]
    crps_vectors = [
        {**c, "expected": worker.crps_proxy_scaled(c["obs"], c["p10"], c["p50"], c["p90"])}
        for c in crps_cases
    ]

    regime_cases = [
        {"name": "calm", "obs": {"wind_speed_10m": 400, "delta_mslp_3h": 100, "delta_temp_6h": 200}},
        {"name": "wind_threshold", "obs": {"wind_speed_10m": 1500, "delta_mslp_3h": 0, "delta_temp_6h": 0}},
        {"name": "pressure_drop", "obs": {"wind_speed_10m": 500, "delta_mslp_3h": -600, "delta_temp_6h": 0}},
        {"name": "temp_swing", "obs": {"wind_speed_10m": 500, "delta_mslp_3h": 0, "delta_temp_6h": -800}},
        {"name": "triple_extreme", "obs": {"wind_speed_10m": 2200, "delta_mslp_3h": -900, "delta_temp_6h": 1100}},
    ]
    regime_vectors = [
        {**c, "expected_bonus_bps": worker.severe_weather_bonus_bps(c["obs"])}
        for c in regime_cases
    ]

    commit_sample = {
        "job_id": "golden-job-01",
        "miner_id": "miner-01",
        "salt": "golden-salt",
        "artifact_utf8": '{"entries":[],"job_id":"golden-job-01"}',
    }
    commit_hash = worker.make_commitment(
        commit_sample["job_id"],
        commit_sample["miner_id"],
        commit_sample["salt"],
        commit_sample["artifact_utf8"].encode("utf-8"),
    )

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        c1 = worker.run_job(SAMPLE_JOB, root / "c1", "clone-1", "s1", ensemble_members=8, model_bias_offset=0)
        c2 = worker.run_job(SAMPLE_JOB, root / "c2", "clone-2", "s2", ensemble_members=8, model_bias_offset=0)
        d1 = worker.run_job(SAMPLE_JOB, root / "d1", "diverse-1", "s3", ensemble_members=8, model_bias_offset=140)
        art = json.loads(Path(c1["artifact_path"]).read_text(encoding="utf-8"))
        obs_path = root / "obs.json"
        obs_path.write_text(
            json.dumps(
                {
                    "observations": {e["key"]: e["p50"] + 150 for e in art["entries"]},
                    "regimes": {"35.0,-97.6": {"wind_speed_10m": 1800, "delta_mslp_3h": -700}},
                }
            ),
            encoding="utf-8",
        )
        score_vector = worker.score_submissions(
            SAMPLE_JOB,
            obs_path,
            [
                (Path(c1["artifact_path"]), Path(c1["commit_path"]), "s1"),
                (Path(c2["artifact_path"]), Path(c2["commit_path"]), "s2"),
                (Path(d1["artifact_path"]), Path(d1["commit_path"]), "s3"),
            ],
            reveal_now_utc="2027-02-01T04:10:00Z",
            allow_synthetic_offline=True,
        )

    return {
        "schema": "wrfcoin-golden-vectors-v1",
        "source": "research/forecast-mining-v3/compute-worker/worker.py",
        "pinball_loss_scaled": pinball_vectors,
        "crps_proxy_scaled": crps_vectors,
        "severe_weather_bonus_bps": regime_vectors,
        "commitment": {**commit_sample, "expected_sha256": commit_hash},
        "end_to_end_score": score_vector,
    }


def verify_vectors(doc: dict[str, Any]) -> None:
    if doc.get("schema") != "wrfcoin-golden-vectors-v1":
        raise ValueError("unexpected golden-vectors schema")
    for c in doc["pinball_loss_scaled"]:
        got = worker.pinball_loss_scaled(c["obs"], c["q"], c["tau_bps"])
        assert got == c["expected"], f"pinball mismatch: {c} got {got}"
    for c in doc["crps_proxy_scaled"]:
        got = worker.crps_proxy_scaled(c["obs"], c["p10"], c["p50"], c["p90"])
        assert got == c["expected"], f"crps mismatch: {c} got {got}"
    for c in doc["severe_weather_bonus_bps"]:
        got = worker.severe_weather_bonus_bps(c["obs"])
        assert got == c["expected_bonus_bps"], f"regime mismatch: {c} got {got}"
    cm = doc["commitment"]
    got_cm = worker.make_commitment(
        cm["job_id"], cm["miner_id"], cm["salt"], cm["artifact_utf8"].encode("utf-8")
    )
    assert got_cm == cm["expected_sha256"], f"commitment mismatch: {got_cm}"
    # Recompute end-to-end score to verify byte-identical determinism.
    fresh = build_vectors()["end_to_end_score"]
    assert fresh == doc["end_to_end_score"], "end_to_end_score mismatch"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args(argv)

    if args.verify:
        doc = json.loads(args.out.read_text(encoding="utf-8"))
        verify_vectors(doc)
        print(
            f"GOLDEN_VECTORS_OK pinball={len(doc['pinball_loss_scaled'])} "
            f"crps={len(doc['crps_proxy_scaled'])} regimes={len(doc['severe_weather_bonus_bps'])} "
            f"e2e_miners={len(doc['end_to_end_score']['results'])}"
        )
        return 0

    vectors = build_vectors()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(vectors, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    print(f"WROTE_GOLDEN_VECTORS {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
