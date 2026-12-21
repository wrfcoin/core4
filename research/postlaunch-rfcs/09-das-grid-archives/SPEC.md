# RFC-09: Verifiable Data Availability Sampling (DAS) for Forecast Grids & Station Archives

- **Tracks:** [`wrfcoin/core4#364`](https://github.com/wrfcoin/core4/issues/364)
- **Existing `core4` modules:** `da/src/{commitment.rs, sampling.rs, light_client.rs}`, `p2p/src/da_challenge.rs`
- **Scope:** Post-launch scaling for large gridded forecast ensembles and historical weather station archives.

## Design (Aligned with `da/src/sampling.rs`)
1. **Unpredictable sampling indices:** `choose_indices(node_secret, height, commitment_root, k, num_chunks)` derives chunk indices using a **per-node secret** (`≥ 16 bytes` entropy) so a withholding producer cannot selectively serve only the sampled indices.
2. **Three-valued verdict (never conflate timeout with withholding):**
   - `Available`: all `k` sampled chunks returned valid Merkle inclusion proofs against `commitment_root`.
   - `Unavailable`: at least `distinct_peers_required` distinct peers answered missing or served an **invalid proof**.
   - `Inconclusive`: network timeout or too few distinct peers (never triggers false slashing!).
3. **Detection confidence:** if a producer withholds fraction `f` of extended chunks, `k` random samples catch the withholding with probability `1 - (1 - f)^k` (`f = 0.50, k = 16 → 99.998%`).
4. **Parity recovery:** XOR parity chunks (stand-in for full 2D Reed-Solomon over GF(2⁸) in production) demonstrate reconstructing a dropped forecast-grid tile chunk without needing the missing block.

## Prototype
- [`das_proto.py`](das_proto.py) + [`test_das_proto.py`](test_das_proto.py)
