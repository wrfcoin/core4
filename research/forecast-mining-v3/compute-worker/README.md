# WRFCoin Compute Worker — Phase 0 Prototype

Runnable, zero-dependency Python 3 prototype implementing [RFC-V3-GPU-WORK.md](../RFC-V3-GPU-WORK.md) completely off-chain (zero impact on Mainnet `111` launch).

## Files
- [`worker.py`](worker.py) — validates `wrfcoin-job-v1`, runs chunked compute with checkpoint/resume, emits quantized integer `p10/p50/p90` artifacts (`0.01` units) + SHA-256 commit receipt, verifies commitments, enforces anti-leak windows, and scores in exact integer basis points with anti-clone leave-one-out diversity and `<= 30,000 bps` (`3.00×`) multiplier cap.
- [`sample_job.json`](sample_job.json) — synthetic `0.1°`-aligned Southern Plains example job.
- [`test_worker.py`](test_worker.py) — offline unit tests (checkpoint/resume byte identity, anti-leak, tamper rejection, anti-clone grouping, multiplier cap, quantile ordering).

## Quickstart
```bash
# Run unit tests
python3 -m unittest test_worker.py -v

# Partial run (stops cleanly after 3 chunks), then resume to completion
python3 worker.py run --job sample_job.json --out-dir /tmp/wc-demo --miner-id rig-a --salt demo-salt --max-chunks 3
python3 worker.py run --job sample_job.json --out-dir /tmp/wc-demo --miner-id rig-a --salt demo-salt
```

## Phase 1 GPU Backend Hook
Replace `compute_chunk()` in `worker.py` with a native CUDA / ROCm / PyTorch / WRF kernel while keeping the exact same `wrfcoin-job-v1` envelope, quantized `p10/p50/p90` artifact, SHA-256 commit receipt, and integer scorer.

## Scoring contract notes
`score_submissions` checks scheduled tile, variable, and lead-hour membership arithmetically (without allocating the full grid or its Cartesian product), including rows that are never scored. Observation keys must be scheduled, `lead_hours` rejects booleans, and `entry_count` must be a strict integer equal to the entry list length. Whether a miner covered every scheduled key is checked only against the observation keys supplied for scoring, so exact target coverage beyond the observed keys cannot be established from these inputs.
In `pool-proto/super_ensemble.py`, pass `expected_member_ids` to refuse members outside the caller-supplied selection; without an external job commitment, the aggregator cannot prove the supplied selection equals the full scheduled ensemble. Every counted member requires a non-spot-check primary (orphaned spot checks are ignored); conflicting primaries are rejected; identical duplicate primaries earn no extra credit; and only distinct qualified matching checkers (different rig, matching seed and value) receive credit.
