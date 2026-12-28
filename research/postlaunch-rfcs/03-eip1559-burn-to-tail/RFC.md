# RFC-03: EIP-1559 Dynamic Base Fee, Burn-to-Tail Emission & Isolated Lanes

- **Tracks:** [`wrfcoin/core4#358`](https://github.com/wrfcoin/core4/issues/358)
- **Existing `core4` alignment:** `docs/MAINNET_EMISSION.md` (exact `C = 2_100_000_000_000_000`, `1,753,200 / (21,000,000 × 31,557,600)`, two-source `first_available` + `burn_available` recycling) and `shared-protocol/src/accounts/paymaster.rs`.
- **Scope:** Post-launch RFC answering the spam-fee vs. sponsored-paymaster question.

## Key Insight

WRFCoin's `MAINNET_EMISSION.md` **already has burn-recycling built into consensus**:
```text
first_available = C - (M - R) - (N - T)
burn_available  = B - R - T
rate(x)         = floor(x * 1_753_200 * target_seconds(h) / (21_000_000 * 31_557_600))
tail_budget     = rate(burn_available)   # drained FIRST
first_budget    = rate(first_available)  # drained SECOND
```
Every irrevocably burned base fee **immediately increases `B`**, which replenishes `burn_available` and funds future station/forecast rewards **without ever breaking `M - B <= C`**.

## Design (Three Pieces)

1. **Integer-only EIP-1559 base fee (`max_change_denom = 8`):**
   - Adjusts deterministically per lane from `used_verify_units` vs `target_verify_units` (`50%` of `lane_max_units`).
   - Floor `MIN_BASE_FEE` ensures quiet periods stay near-zero cost (`0.00001 WRF` per standard transfer), while sustained spam doubles the base fee every ~6 blocks.
   - Base fee is **burned** (incrementing `B`, feeding `burn_available` for tail emission). Optional priority tip goes strictly to the block producer.
2. **Two isolated fee lanes (Solana-inspired):**
   - `transfer` lane: standard wallet sends and governance.
   - `data` lane: weather-station readings and forecast commits.
   - A burst of station/forecast submissions **cannot** spike the transfer base fee, and transfer spam **cannot** price out time-critical weather observations!
3. **Why Paymaster Sponsorship Still Works (Safely):**
   - Sponsored onboarding (`paymaster.rs`) does *not* bypass the base fee or burn.
   - A paymaster stakes real WRF and **pays the burned base fee on the user's behalf**, bounded by per-paymaster and per-sender epoch rate limits and a failure-rate throttle. Spamming a paymaster simply exhausts its staked deposit and triggers the throttle.

## Prototype

- [`fee_market_sim.py`](fee_market_sim.py): exact integer simulation of both isolated lanes, EIP-1559 base-fee updates, capped paymaster sponsorship, and exact `MAINNET_EMISSION.md` two-source supply invariant (`M - B <= C` asserted at every block).
- [`test_fee_market.py`](test_fee_market.py): unit & multi-regime simulation tests (calm, weather burst, transfer spam, long-horizon tail equilibrium).
