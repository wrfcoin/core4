# RFC-11: Intent Execution, Atomic Batch Payouts & 3-Lane Local Fee Market

- **Tracks:** [`wrfcoin/core4#358`](https://github.com/wrfcoin/core4/issues/358)
- **Scope:** Solana-inspired local fee isolation + atomic batch settlement for tiny weather-station/forecast micro-payouts + replay-safe signed user intents.

## Design
1. **3-lane local fee market:** extends RFC-03 (`03-eip1559-burn-to-tail`) into 3 completely independent congestion lanes:
   - `transfer` (wallet sends & governance)
   - `station_data` (personal weather station readings)
   - `forecast_commit` (GPU/CPU forecast commit-reveal payloads)
2. **Atomic batch micro-payouts:** settles `N` station/forecast rewards in a single root commitment with exact conservation (`sum(debits) == sum(credits)`) and rollback-all semantics if any recipient is invalid.
3. **Signed user intents:** user declares `(intent_id, nonce, from_account, pay_amount, min_receive, deadline_height)`. Solvers may fill before `deadline_height` **only** if `actual_receive >= min_receive` and the nonce has not been consumed.

## Prototype
- [`intents_batch.py`](intents_batch.py) + [`test_intents_batch.py`](test_intents_batch.py)
