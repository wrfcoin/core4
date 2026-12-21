# RFC-13: Deterministic Fuel-Metered WVM Host-Function Spec (`wasmi` vs `revm`)

- **Scope:** Post-launch smart-contract execution environment specification & runnable sandbox prototype.
- **Rule #1:** Never hand-roll a custom bytecode VM interpreter from scratch — embed a battle-tested runtime (`wasmi` for deterministic WASM, or `revm` if running an optional Solidity L2).
- **Zero consensus/genesis changes:** `evm_compatibility` remains parked for mainnet `111`.

## Why Fuel-Metered WASM (`wasmi`) Fits WRFCoin Better Than Raw EVM

| Property | Raw EVM | `wasmi` WVM (Proposed) |
|---|---|---|
| Language / crate reuse | Solidity only | Rust (reuses `defi-protocols` directly!) + multi-language later |
| PQ signature verify | Classical `ecrecover` (`secp256k1`) | Native host call (`ML-DSA-65/87`, `SLH-DSA-192s`) |
| Weather & CRPS math | Expensive 256-bit stack emulation | Single deterministic `i128` host call (`wrf_score_crps_i128`) |
| Clocks | `block.timestamp` (miner-jittered) | Block-height age limits (`max_age_blocks`) |
| Reentrancy | Classic Solidity footgun | Mandatory per-contract execution lock |
| Failure semantics | Partial/tricky gas refunds | Strict snapshot rollback on trap or out-of-fuel |

## Core Host Functions & Fuel Table

| Host Call | Deterministic Fuel Cost | Guarantee |
|---|---:|---|
| `wrf_storage_get(key)` | `20` | Namespaced strictly to caller contract |
| `wrf_storage_put(key, val)` | `50` | Buffered; rolled back atomically on trap/OOF |
| `wrf_read_attested_obs(station_id, max_age_blocks)` | `100` | Rejects stale readings using **block height**, never wall clock |
| `wrf_score_crps_i128(obs, p10, p50, p90)` | `40` | Exact Forecast Mining v3 integer CRPS |
| `wrf_verify_pq_sig(suite_tag, pk, msg, sig)` | `600` (`0x12` pure ML-DSA-65) / `900` (`0x13` pure ML-DSA-87) / `20,100` (`0xF4` experimental pure SLH-DSA-192s) | Pure WVM verification rejects native hybrid tags (`0x10`, `0x11`, `0x14`) which require dual verification in native `core4`; prices are provisional pending benchmark calibration |
| `wrf_transfer_escrow(to, amount)` | `80` | Reentrancy-locked; rolls back if contract traps |

## Hard Determinism Rules
- No floating-point ops (canonical NaN nondeterminism avoided).
- No wall-clock, randomness, filesystem, or network imports.
- Bounded memory (`MAX_MEMORY_BYTES = 16 MiB`) and call depth (`MAX_CALL_DEPTH = 16`).

## Prototype
- [`wvm_host_proto.py`](wvm_host_proto.py) + [`test_wvm_host.py`](test_wvm_host.py)
