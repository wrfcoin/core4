# Mainnet emission specification

Only block 1 with the exact strings `001` and `mainnet` selects this policy. The
genesis policy persists in the checkpoint envelope and state commitment. A
height alone cannot authorize a mainnet reward. The testnet flat tier,
including 888, and historical policies keep their existing arithmetic.

## Budget from block 1

One WRF is 100,000,000 base units. The cap C is 2,100,000,000,000,000 base
units of committed supply (balances plus outstanding node reserves).
Cumulative historical issuance may exceed C after burns. There is no delayed
switch at 21 million, separate burn pot, minimum reward or fractional carry.

For height h, take S from the parent state via `issuance_committed_supply`.
The zero-balance genesis starts at S = 0. Compute once before applying the
block and reuse that partition for all its transactions and settlements.

    H = max(0, C - S)
    E = floor(H × 1,753,200 × target_seconds(h) / (21,000,000 × 31,557,600))

The rate is per target year of 365.25 days. This is the existing deterministic
block-time progression, independent of signed timestamps and real block
spacing. Heights 1, 1000, 5000, 25000, 100000, 500000, 1000000, 5000000 and
10000000 start tiers of 14400, 7200, 3600, 600, 120, 30, 15, 5 and 1 seconds.
At full headroom the first budget is 800 WRF. At half headroom and 600 s it
is 1,666,666,666 base units. Faster real blocks advance this schedule faster
in wall time. This rate applies to remaining headroom, so it does not promise
a fixed annual payout.

Multiply in u128 before dividing. The numerator is below 2^86. At or above
C, issuance is zero. A burn increases the next block's headroom. Tiny
amounts can still round to zero. At the first tier one base unit requires
26,250 free units. At the terminal tier it requires 378,000,000 free units.
The existing transparent transfer fee burns 5,000 units when enabled. It
does not by itself guarantee a nonzero tail.

## Issuance paths

`EmissionPartition::from_emission` multiplies E by each share and divides by
10,000. Assign leftover units by descending remainder, breaking ties in the
table order. These are ceilings. Unused capacity stays unissued. The ledger
charges each payment against its own slice and supply headroom.

| Role | Basis points | Authorization and divisor |
|---|---:|---|
| Contribution | 7,000 | Coinbase to the authorized producer takes floor(slice × 2,500 / 10,000), divided again by 10 for empty liveness. Station and forecast decisions share the residual. |
| Attester | 1,500 | Divide across eligible commits settling in the block. Assign residual units in decision and attester ID order. |
| Producer | 1,000 | One settlement to the height-effective producer payout address, in addition to coinbase. |
| Node | 500 | Reserve within headroom, then divide epoch reserves by eligible node count with rotating remainder order. Redeeming a reserve converts it to balance without counting it twice. Unawarded reserves are released. |
| Faucet | 0 | No genesis allocation or periodic faucet payment. |

For station and forecast work, the decision base is the contribution slice
net of normal coinbase multiplied by 10,000 and divided by the maximum
combined multiplier of 20,000. The per-user window limits this to two
decision bases. If nominal awards exceed the remaining budget, allocation
uses the remaining nominal sum at each step as the pro rata denominator. There is no fixed split between
stations and forecasts. When enabled, delayed forecast awards consume the
same pool. Epoch, block and per-forecaster limits use 500, 5,000 and 1,000
basis points respectively, with denominator 10,000 (see
`consensus/forecast_late_score.rs` for the respective bases).

The legacy achievement transition also spends contribution capacity.
Removing that authorization is a separate launch prerequisite. Transfers,
bond movements and fee burns do not create rewards. The 21M cap and the
per-height ceiling are separate checks. This specification does not
activate a network or change the producer roster.
