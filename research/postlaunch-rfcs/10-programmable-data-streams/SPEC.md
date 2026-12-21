# RFC-10: Programmable Weather Data Streams & Oracle Push-Pull

- **Tracks:** [`wrfcoin/core4#363`](https://github.com/wrfcoin/core4/issues/363), [`wrfcoin/core4#365`](https://github.com/wrfcoin/core4/issues/365)
- **Scope:** Monetizes verified station readings and forecast scorecards so external DeFi, energy, and parametric-insurance consumers **pay per pull** (creating organic demand for WRF beyond block emissions).

## Design
1. **Metered stream registry:** each stream (`stream_id`, e.g., `sp-wind-500`, `kdfw-gust-15m`) publishes `price_per_pull` and `max_staleness_secs`.
2. **Prepaid consumer credits:** consumers deposit WRF into a stream-credit bucket; each verified pull deducts `price_per_pull` deterministically.
3. **Deterministic revenue split (matches `MAINNET_EMISSION.md` proportions):**
   - `70%` data contributors (stations / forecasters)
   - `15%` attesters
   - `10%` block producer
   - `5%` **irrevocably burned** (feeds `burn_available` tail headroom!)
4. **Push-trigger parametric hook (RFC #365 preview):** consumers can attach a threshold condition (e.g., `wind_cm_s >= 2500`) that emits a settlement event once an attested reading passes freshness and dispute delay.

## Prototype
- [`data_streams.py`](data_streams.py) + [`test_data_streams.py`](test_data_streams.py)
