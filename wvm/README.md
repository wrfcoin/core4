# WRFCoin Virtual Machine (`wvm/`) — Hybrid Approach Prototype

Standalone, isolated **post-launch prototype** implementing Layer 2 of WRFCoin's hybrid smart-contract architecture (Refs `wrfcoin/core4#375`, `#365`, `#360`, `#372`).

**Excluded from the root Cargo workspace (`Cargo.toml` `exclude`)**: zero changes to root `Cargo.lock`, `wrfcoin-shared-protocol`, `native-chain`, or mainnet `111` / testnet `888`.

## Hybrid Architecture
1. **Layer 1 — Native Rust (`core4`):** BFT finality, emission, station rewards, hybrid PQ (`ML-DSA-65/87`, `SLH-DSA-192s`, `ML-KEM-768`), and core Forecast Mining v3 settlement stay native for maximum speed and auditability.
2. **Layer 2 — Deterministic Fuel-Metered WASM (`wvm/`, `wasmi = "=2.0.6"`):**
   - `floats(false)`, `wasm_simd(false)`, `wasm_relaxed_simd(false)`, `wasm_memory64(false)`, `wasm_multi_memory(false)`, `consume_fuel(true)`
   - `deterministic`, `prefer-btree-collections`, `portable-dispatch` crate features
   - Hard linear-memory cap (`16 MiB`) via `StoreLimiter`
   - Atomic state snapshot rollback on **any** trap or out-of-fuel
   - Native `"wrf"` host imports: isolated contract storage, block-height-fresh and target-height/station-pinned attested weather reads, exact integer `i128` CRPS scoring, PQ signature verify fuel pricing (`0x10`/`0x11`/`0x14`), and reentrancy-locked escrow transfer
   - Lets parametric weather insurance, data bounties, and future Rust `defi-protocols` modules execute directly on-chain without Solidity footguns.
   - Prototype limitation: contest demos `02` and `06` pin deterministic compiled forecasts to synthetic station `101`, target observation height `495`, and settlement height `500` (refusing wrong-period and station-mismatched records), without modelling real oracle authentication or retroactive settlement policy.
3. **Layer 3 — Optional `revm` L2 / App-Rollup (Later, Only If Needed):**
   - If external Ethereum/MetaMask/Solidity liquidity is ever desired, deploy an optional `revm` L2 consuming attested weather observations via `OracleExportBundle` (`#363` / Draft PR `#369`) rather than bloating L1 nodes.

## Run Tests
```bash
cargo test --manifest-path wvm/Cargo.toml
```
