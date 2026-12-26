# RFC-05: Permissionless Validator & Attester Staking, Delegation & Slashing

- **Tracks:** [`wrfcoin/core4#362`](https://github.com/wrfcoin/core4/issues/362)
- **Scope:** Post-launch decentralization roadmap (transitions from 3 team-run producers and team-run attesters to stake/bond-weighted open participation).

## Design Summary

1. **Dual-role bonding (optional restaking):**
   - Operators register with a minimum self-bond (`MIN_SELF_BOND`).
   - Optionally opt into both **block-production/BFT finality** and **weather/forecast attestation** committees using the same bond — earning extra fees while taking correlated slash risk for misbehavior in either role.
2. **Delegation & integer share accounting:**
   - Delegators buy validator **shares** at exact integer ratio `(amount * total_shares) // total_stake` (avoiding rounding inflation on slashing or reward compounding).
   - Rewards grow `total_stake` without minting new shares; slashing shrinks `total_stake` proportionally across self-bond and all delegators.
3. **Unbonding queue (cannot dodge slashing):**
   - Exiting stake enters a mandatory unbonding window (`UNBONDING_BLOCKS`, e.g., `10_080`).
   - Any slashable offense committed **before** the unbonding completion height slashes the unbonding balance proportionally before withdrawal!
4. **Slashing & Jail rules:**
   - **Equivocation (double-sign):** heavy slash (`500 bps` = 5%) + permanent/long jail.
   - **Extended downtime (liveness fault):** small slash (`50 bps` = 0.5%) + short jail once missed blocks cross threshold; operator must submit `unjail` after cooldown.
   - **Reward distribution:** pro-rata by stake weight, minus capped operator commission (`0..=2000 bps`).
   - **Committee cap & rotation:** top `max_committee_size` non-jailed operators meeting `MIN_SELF_BOND`, ranked deterministically by `(total_stake DESC, operator_id ASC)`.
   - All slashed WRF is irrevocably **burned**, feeding `burn_available` in `MAINNET_EMISSION.md`!

## Prototype
- [`staking_slashing.py`](staking_slashing.py) + [`test_staking_slashing.py`](test_staking_slashing.py)
