# RFC-08: Account Abstraction Activation Plan (`SessionKeys` + `SocialRecovery` + Passkeys)

- **Tracks:** [`wrfcoin/core4#361`](https://github.com/wrfcoin/core4/issues/361)
- **Existing `core4` modules:** `shared-protocol/src/accounts/{session_keys.rs, recovery.rs, passkey.rs, authorization.rs}`
- **Scope:** Post-launch activation plan & end-to-end integration simulator pairing the already-compiled `SessionKeys` and `SocialRecovery` features with launch-active `passkey_p256_auth` & `account_authorization_dispatch`.

## Why It Matters for WRFCoin
1. **Safe unattended forecasting/station submission:** A home GPU rig or weather station holds a **scoped, expiring `SessionKey`** (`allowed_methods={"submit_forecast"}`, `allowed_targets={"forecast_pool"}`, `max_value_per_use=0`, `valid_until=H+10_000`) — even if the rig is compromised, the attacker **cannot transfer WRF or revoke the owner's wallet**.
2. **Recoverable without seed-phrase panic:** `SocialRecovery` lets guardians rotate a lost phone/passkey **only after a block-height timelock**, during which the real owner can cancel unconditionally.
3. **Key invariants preserved from `core4`:**
   - **Deny-by-default** on both axes (`allowed_methods` and `allowed_targets` must both be non-empty).
   - **Block-height clocks** (never wall-clock timestamps).
   - **Owner-only session registration/revocation** (a session key cannot extend or self-revoke).
   - **Duplicate guardian approval rejected** outright.
   - **In-flight policy change blocks recovery execution**, and cooldown prevents griefing.

## Staged Activation Checklist
1. Soak `session_keys` on testnet via `schedule_extension` (verify mempool revocation invalidates queued `Use`).
2. Soak `social_recovery` on testnet via `schedule_extension` (verify owner cancel + policy-change race guard).
3. Update clients to surface session-key expiry & recovery-request banners before mainnet governance proposal.

## Prototype
- [`aa_flow.py`](aa_flow.py) + [`test_aa_flow.py`](test_aa_flow.py)
