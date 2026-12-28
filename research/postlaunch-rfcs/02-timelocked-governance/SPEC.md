# RFC-02: `k-of-n` Timelocked Governance Upgrade Spec

- **Tracks:** [`wrfcoin/core4#357`](https://github.com/wrfcoin/core4/issues/357)
- **Existing `core4` alignment:** `shared-protocol/src/governance/` (`schedule_extension.rs`, `GovernedParameter`)
- **Scope:** First post-launch `core4` governance release.

## Problem

Mainnet `111` launches with **one single hardware governance key** (`1-of-1`). That creates:
1. A single point of failure (loss or compromise of one key freezes or compromises upgrades).
2. Zero public inspection window between signing an upgrade and executing it.

## Design

### 1. Threshold Authorization (`k-of-n`)
- Governance state stores an active `GovernancePolicy`:
  - `epoch`: monotonically increasing `u64`
  - `signers`: sorted, deduplicated set of `n` Ed25519 public keys (`1 ≤ k ≤ n`)
  - `threshold`: `k` (recommended launch upgrade: `2-of-3`, then `3-of-5`)
  - `guardians`: optional veto-only set with `veto_threshold` (`≥ 1`) to **cancel** a queued proposal during timelock (guardians can *never* pass or accelerate a proposal!)
  - `timelock_blocks`: mandatory delay between queuing and execution (e.g., `2_880` blocks ≈ 48 h at 60 s blocks)
  - `expiry_blocks`: window after `eta_height` before an unexecuted proposal expires (e.g., `10_080` blocks)

### 2. Domain-Separated Proposal Hash
```text
SHA-256(
  "wrfcoin.gov_proposal.v1|"
  || chain_id_len || chain_id
  || u64_LE(nonce)
  || u64_LE(policy_epoch)
  || u64_LE(action_tag)
  || action_payload_bytes
  || u64_LE(eta_height)
  || u64_LE(expires_height)
)
```
Binds every approval strictly to one chain (`111` vs `888`), one nonce, one policy epoch, one exact action payload, and one execution window.

### 3. Lifecycle State Machine
```text
Proposed -> Queued (once >= k valid distinct signer approvals; eta = queue_height + timelock_blocks)
         -> Executed (height >= eta and height <= expires_height)
         -> Cancelled (guardians reach veto_threshold, OR signers reach k veto votes, before execution)
         -> Expired (height > expires_height without execution)
```

### 4. Safety Rules
- **Fail closed:** duplicate signers, unauthorized keys, stale `policy_epoch`, or replayed `nonce` reject immediately.
- **No self-bypass:** changing `GovernancePolicy` (e.g. `2-of-3 → 3-of-5`) goes through the **exact same timelock** and cannot shorten an already-queued proposal's delay.
- **Emergency cancel only:** guardians can strictly *halt* a queued proposal — never enact code or move funds.

## Prototype

- [`gov_multisig.py`](gov_multisig.py): runnable state machine covering `2-of-3` / `3-of-5`, real domain-separated proposal digests, timelock delay, guardian veto cancel, expiry, replay protection, and self-rotation.
- [`test_gov_multisig.py`](test_gov_multisig.py): deterministic transition & edge-case tests.
