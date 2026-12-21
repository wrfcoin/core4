# Distributed Home-GPU Pool Prototypes (Phase 0, Stdlib Only)

Four runnable prototypes proving how home workstations and small GPU racks pool together over ordinary broadband with tiny uploads and zero mid-run MPI sync (100% off-chain; zero impact on Mainnet `111`).

| File | Idea | Verified Behavior |
|---|---|---|
| [`super_ensemble.py`](super_ensemble.py) | **Super-Ensemble Pooling** | Splits a cycle into N perturbed members, runs spot-checks, quarantines poisoned rigs, emits one compact `p10/p50/p90` artifact + pro-rata payouts |
| [`tile_sharding.py`](tile_sharding.py) | **Geographic Tile & Hindcast Sharding** | Shards `wrfcoin-job-v1` into `0.1°` tiles through `farm_queue.FarmQueue`, merges order-independently with gap/overlap guards |
| [`diloco_trainer.py`](diloco_trainer.py) | **Low-Communication Training (DiLoCo)** | Workers run `H=50` local SGD steps, send `int16`-quantized deltas (`~100×` less traffic than per-step float32 sync), outer momentum update cuts holdout MSE |
| [`diversity_pool.py`](diversity_pool.py) | **Multi-Model Diversity Pool** | Combines `analog_search`, `surrogate_ml`, `physics_nest_sim` (+ clone) using integer CRPS & leave-one-out: diverse pool beats best solo model while clones earn `0` marginal bonus |

## Run Tests
```bash
python3 -m unittest test_pool_proto.py -v
```
