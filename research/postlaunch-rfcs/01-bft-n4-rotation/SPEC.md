# RFC-01: Fault-Tolerant `n ≥ 4` BFT Producer Set & Live Rotation

- **Tracks:** [`wrfcoin/core4#356`](https://github.com/wrfcoin/core4/issues/356)
- **Existing `core4` alignment:** `shared-protocol/src/consensus/producer_set.rs` (`ProducerMember`, `ProducerSetChange`, canonical `wrfcoin.producer_set.v1|` hash)
- **Scope:** Post-launch hardening (does not touch frozen genesis or live `888`).

## Problem

Mainnet `111` launches with **`n = 3`** block producers. Under Byzantine quorum rules:

```text
f       = floor((n - 1) / 3)
quorum  = floor(2n / 3) + 1   # > 2/3 supermajority for any n (equals 2f + 1 when n = 3f + 1)
```

| Committee size `n` | Max Byzantine/offline faults `f` | Quorum `2f + 1` | Tolerates 1 reboot without pausing finality? |
|---:|---:|---:|---|
| 3 | 0 | **3** | **No** (100% uptime required) |
| **4** | **1** | **3** | **Yes** (25% fault tolerance) |
| 5 | 1 | 4 | Yes |
| 7 | 2 | 5 | Yes (tolerates 2 simultaneous faults) |

Because `n = 3` yields `f = 0`, any OS patch, container upgrade, or crash on a single producer **stalls finality** until that node recovers (blocks may continue, but `bftFinalizedHeight` stops advancing).

## Design

1. **Causal, monotonic `ProducerSetChange` epochs:**
   - Every rotation increments `epoch` by exactly 1 and sets `effective_height > carry_height` (matching `producer_set.rs`).
   - Canonical member order is strictly sorted by `producer_id`; duplicates, empty sets, weak keys, or non-canonical payout addresses fail closed.
   - Separate privilege preserved: rotating block producers does **not** silently rotate the BFT finality committee unless explicitly transitioned in a paired epoch.
2. **Safe rotation overlap window (no liveness cliff):**
   - Step A: Stand up the new 4th producer as a **non-voting synced follower**, verify replay parity (`state_root` match) over ≥ 100 blocks.
   - Step B: Submit the `ProducerSetChange` (epoch `e+1`, `effective_height = H + lag`, e.g., `lag = 64`).
   - Step C: At `H + lag`, quorum shifts automatically from `3/3` to `3/4`; verify finality continues when **any 1** of the 4 producers is taken offline.
3. **Key rotation without payout drift:**
   - Keep `producer_id` and `payout_address` fixed; rotate only `public_key` when replacing hardware keys.
4. **Equivocation safety & partition invariant:**
   - Quorum intersection rule: any two distinct quorums `Q1, Q2` of size `2f + 1` intersect in at least `f + 1` members, so at least one honest member would have to double-sign to finalize conflicting blocks at the same `(height, round)`.
   - Double-signing produces a self-verifying `EquivocationProof` (two distinct block hashes signed by the same `public_key` at the same height/round), jailing/slashing that producer in the next safe rotation.

## Prototype

- [`bft_rotation_sim.py`](bft_rotation_sim.py): deterministic simulator verifying `n=3` stall vs `n=4` zero-pause reboot, `n=3 → 4 → 7` live rotation, canonical `wrfcoin.producer_set.v1|` hashing, partition safety (split-brain impossibility), and equivocation detection.
- [`test_bft_rotation.py`](test_bft_rotation.py): unit & fault-injection test suite.
