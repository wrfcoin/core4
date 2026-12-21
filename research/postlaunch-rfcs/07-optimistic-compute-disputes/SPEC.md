# RFC-07: Optimistic Fraud Proofs & Optional TEE Attestations for Forecast Compute

- **Tracks:** [`wrfcoin/core4#360`](https://github.com/wrfcoin/core4/issues/360)
- **Scope:** Keeps heavy GPU forecast ensemble compute **off-chain** while making dishonest results cheaply **slashable on-chain** (Arbitrum/Truebit-style optimistic verification + optional hardware/TEE attestation slot).

## Design

1. **Commit + Bond:**
   - Worker posts a compact `ComputeSubmission`: `(job_id, artifact_root, claimed_mean_crps, worker_bond)` plus an optional `tee_attestation_hash` (`None` allowed — hardware/TEE boosts consumer confidence without excluding home GPUs!).
2. **Challenge Window (`CHALLENGE_BLOCKS`):**
   - Anyone can re-run a single disputed tile/sample locally.
   - If the claimed integer CRPS doesn't match the deterministic `i128` CRPS recomputed from `(obs, p10, p50, p90)`, the challenger posts a `FraudChallenge` with a small `challenger_bond` and the disputed leaf's Merkle proof against `artifact_root`.
3. **On-Chain Resolution (O(log N), micro-cost):**
   - Contract/node checks the Merkle proof of the claimed tile score against `artifact_root`, then recomputes the exact integer `crps_proxy_scaled(obs, p10, p50, p90)` on-chain (3 subtractions, 3 multiplications, 1 division!).
   - **If worker lied (`recomputed != claimed_tile_crps`):** worker's bond is slashed — `50%` awarded to challenger, `50%` burned (feeds `burn_available`!). Challenger gets their bond back.
   - **If challenger filed a frivolous dispute:** challenger's bond is forfeited (`50%` to worker, `50%` burned).
4. **Finalization:**
   - After `CHALLENGE_BLOCKS` with no successful dispute, the worker's submission finalizes and unlocks both bond and forecast reward.

## Prototype
- [`dispute_game.py`](dispute_game.py) + [`test_dispute_game.py`](test_dispute_game.py) (reusing exact Forecast Mining v3 integer `crps_proxy_scaled` math!).
