# RFC-06: Cross-Chain Verifiable Weather Oracle Proof Export

- **Tracks:** [`wrfcoin/core4#363`](https://github.com/wrfcoin/core4/issues/363)
- **Scope:** Post-launch ecosystem & demand expansion (Ethereum / Base / Solana apps verifying WRFCoin weather observations & forecast scorecards without trusting any REST API).

## Design

An external smart contract or relayer consumes one self-contained `OracleExportBundle`:
1. **Finalized header anchor** (`chain_id`, `height`, `header_hash`, `state_root`, `timestamp_utc`).
2. **BFT quorum signatures** over `wrfcoin.oracle_export.v1|` (verifying against the external contract's synced producer/committee set).
3. **Sorted-pair SHA-256 Merkle inclusion proof** binding one weather observation or forecast scorecard entry (`obs:station-id:ts_utc` -> canonical JSON/compact integer values) directly into `state_root`.
4. **Freshness & replay defenses:**
   - Verifier rejects if `now_utc - observation_utc > max_age_secs` (no stale weather replayed as live!).
   - Verifier tracks `bundle_id` / `(source_chain_id, height, leaf_key)` so the same bundle cannot trigger two insurance payouts.
   - Verifier rejects mismatched `source_chain_id` (prevents Testnet `888` observations from settling Mainnet `111` contracts!).
5. **Pull-based stream monetization:** external contracts pay a deterministic per-pull fee receipt (feeding WRFCoin station/forecast demand rather than relying solely on block emission).

## Prototype
- [`oracle_export.py`](oracle_export.py) + [`test_oracle_export.py`](test_oracle_export.py)
