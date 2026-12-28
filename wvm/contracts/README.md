# WRFCoin Smart Contract Library (`wvm/contracts/`)

Six real `#![no_std]` Rust smart contracts compiled to **`wasm32-unknown-unknown`** (zero Solidity, zero floats, zero external dependencies) and executed end-to-end inside `wrfcoin-wvm` (`wasmi = "=2.0.6"`).

| # | Contract | Export | What It Proves |
|---|---|---|---|
| 01 | `01-quorum-wind-insurance/` | `settle` | 3-station median quorum (1 spoofed/glitchy sensor ignored) + dispute-window height check + single-shot escrow payout |
| 02 | `02-forecast-bounty/` | `settle_tournament` | Severe-event forecast tournament with deterministic compiled forecasts pinned to synthetic station `101`, target obs height `495`, and settle height `500` + exact integer CRPS + tie split |
| 03 | `03-energy-cdd-hedge/` | `settle_cdd` | Cooling Degree-Day rebate above `18.00°C` capped strictly at collateral |
| 04 | `04-mrv-water-escrow/` | `release_tranche` | Milestone escrow gated on height AND attested habitable temperature range `[0°C, 40°C]` |
| 05 | `05-station-revenue-split/` | `distribute` | `40% / 40% / 20%` hardware/host/maintainer revenue split with exact integer remainder conservation (zero dust) |
| 06 | `06-weather-duel/` | `settle_duel` | Head-to-head temperature duel with deterministic compiled forecasts pinned to synthetic station `101`, target obs height `495`, and settle height `500` + integer CRPS |
