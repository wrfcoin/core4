# Mainnet emission specification

Only block 1 with the exact strings `111` and `mainnet` selects this policy. The
genesis policy persists in the checkpoint envelope and state commitment. A
height alone cannot authorize a mainnet reward. The testnet flat tier,
including 888, and historical policies keep their existing arithmetic.

## Budget from block 1

One WRF is 100,000,000 base units. The cap C is 2,100,000,000,000,000 base
units. The invariant is M − B ≤ C at every height, where M counts all
minted units, including reissues, and B counts irrevocable burns. Neither
transfers, locked funds, forfeitures still held in an account, nor unused
reward capacity count as burns. There is no premine. Initial counters are zero.

Take the parent counters, including R (reissued units), N (unpaid node
reserves), and T (the burn-funded portion of N). The two sources are disjoint.

    first_available = C − (M − R) − (N − T)
    burn_available  = B − R − T
    rate(x) = floor(x × 1,753,200 × target_seconds(h) / (21,000,000 × 31,557,600))
    first_budget = rate(first_available)
    tail_budget  = rate(burn_available)
    E = first_budget + tail_budget

The two floors are independent. A block with no unspent burns has zero tail.
The opening partition stays fixed through the block. Each realized payment
uses the remaining tail allowance first, then first issuance. The remaining
tail allowance expires at the next opening. This policy recycles available
burns even on partially filled blocks. Total issuance can exceed 21M over
the chain's lifetime only by recycling burns. In-existence supply plus node
reserves and the two available amounts always sum to C.

Node holds use the same source order. When old holds mature, redeem the
burn-funded portion of the aggregate outstanding holds first. Count a
redeemed unit as minted exactly once. Release any excess held authorization
when the outstanding amount falls, including epochs with no eligible nodes.
A hold cannot fund a second payment. At any height, reissues including
redemptions cannot exceed prior burns less prior reissues. Only actual
journalled burns replenish the reserve. Future inflow and stale-wallet rules
would need to retire the units and journal the burn before they count.

The mainnet state root commits the counters, baseline flag, recycling
record and remaining block allowance. The latter record uses the existing
tagged checkpoint envelope and is absent from historical testnet records.
`GET /network/info` exposes `supply_base_units` as decimal strings for
`total_minted`, `total_burned`, `in_existence`, `never_issued`,
`reissuable_reserve` and `node_reserves`. The two available amounts
exclude pending node holds. An unavailable journal omits this field.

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
| Contribution | 7,000 | Station observations alone can use the full slice. The authenticated coinbase output carries zero. |
| Attester | 1,500 | Scale by paid station work and divide across eligible votes on station decisions crossing in this block. Assign residual units in decision and attester ID order. |
| Producer | 1,000 | Scale by paid station work and pay the height-effective producer payout address. |
| Node | 500 | Reserve within headroom, then divide epoch reserves by eligible node count with rotating remainder order. Redeeming a reserve converts it to balance without counting it twice. Unawarded reserves are released. |
| Faucet | 0 | No genesis allocation or periodic faucet payment. |

For station observations, the decision base is the contribution slice
multiplied by 10,000 and divided by the maximum combined multiplier of
20,000. The per-user window limits this to two decision bases. If nominal
awards exceed the remaining budget, allocation uses the remaining nominal
sum at each step as the pro rata denominator.

Forecasts are practice only. A reveal may be validated, scored and attested
with or without a verification receipt. It cannot advance a station's
observation history. Forecast decisions are excluded before allocation and
retry. State application rejects even a zero-valued forecast reward record.
A delayed score cannot authorize a pool payment or deferred claim.

Mainnet rejects standalone reward transactions and achievement credits.
The zero-valued coinbase transition leaves state unchanged. Historical
testnet achievement credits retain their original contribution debit. Transfers,
bond movements and fee burns do not create rewards. The 21M cap and the
per-height ceiling are separate checks. This specification does not
activate a network or change the producer roster.

## Block-one inputs

Use the exact string pair `111`, `mainnet` and explicit signing V2. Supply
three distinct producer credentials and payouts for `mango-mini`,
`n5-node-a` and `producer-standby`. The schedule begins with `0:v2`.
Give every name in `shared-protocol/src/crypto/mainnet.rs` a height-2
entry. Node service requires the block-one hash, so both the epoch length
and challenge period are recorded as 512 blocks and service starts at 2.
Do not declare a flat tier, faucet or funded account.

Provide one distinct canonical lowercase Ed25519 public key per role through
`WRFCOIN_GENESIS_SCHEDULE_GOVERNANCE_KEYS`,
`WRFCOIN_GENESIS_STATION_REGISTRAR_KEYS` and
`WRFCOIN_GENESIS_BOND_ADMISSION_KEYS`. Block one commits the three values.
The governance key authorizes schedule extensions. The other two keys
are looked up by exact genesis hash after installing the block-one authority.
Offline tools must load and verify that same genesis before resolving keys.
Never deploy fixture credentials.

Block one records the three producer public keys in sorted lowercase hex,
bound to the parent roster. All three must differ from one another and
from all three service and governance keys. The governance key also
authorizes oracle registrations. An uncut writer pins its proposed
governance key before accepting block-one registrations. A restart uses
the archived block-one metadata. The legacy oracle-governance environment
allowlist has no authority on this network.

The mainnet achievement operator set is empty by genesis rule. No operator
key field is accepted. The fee decision is optional and atomic. Either omit
both features or include both `2:paymaster` and `2:transfer_fee_burn`.
Neither feature can start alone, at a different height, or twice. Supporting
this choice does not activate it on any network.

## Producer and contributor accounting

Let C, P and A be the apportioned contribution, producer and attester
ceilings in base units. S counts actual station credits applied at this
height after eligibility, rounding and supply limits. A deferred station
credit counts only when paid. Fees, node payments and nominal awards do
not enter S.

If C or S is zero, both roles earn zero. Otherwise the producer receives
floor(P × S / C) and the attester pool is floor(A × S / C). The product
uses checked u128 arithmetic. Full station utilization preserves the
apportioned ceilings exactly. The authenticated coinbase stays zero.
An empty block can advance the chain without any payment or nonce search.

Only station decisions crossing their approval or rejection threshold in
this block participate. A recorded `contribution:<commit_id>` qualifies
even when its award is zero or deferred. Before reveal, the vote must
match a nonforecast commitment with Real station provenance, from its
commit height through both the commit and reveal deadlines, inclusive.
This covers rejection votes when the producer holds the observation
for lack of approval. Forecast and unmatched votes receive no allocation.

An empty eligible set pays nothing. Any unpaid crossing closes at
finalization with an empty allocation record so a repeated vote cannot
claim it later. There is no debt, catch-up or carry of unused funds.
Legacy chains retain their original order and settlement rules.

For an 800 WRF budget with eligible votes and an authorized producer,
assuming the 40 WRF node hold is active and no previous holds mature:

| Station credits | Producer | Attesters | Minted | Node hold | Unused |
|---:|---:|---:|---:|---:|---:|
| 0 | 0 | 0 | 0 | 40 | 760 |
| 140 | 20 | 30 | 190 | 40 | 570 |
| 560 | 80 | 120 | 760 | 40 | 0 |

Block one has no node hold. With no station credits it issues nothing.
From height two node holds and redemptions follow the independent service
rules. Unused capacity stays in headroom for the next budget calculation.
