# Staged station schedule for offline review

**HOLD for Mainnet.** This [test fixture](../shared-protocol/tests/common/staged-mainnet-schedule.json) satisfies both station lead intervals. Core4 at `adb8896864414c3616d5df89c7c5d732b7c07b45` rejects it for a fresh Mainnet genesis. It is a proposal only. No default, activation, registry, consensus check or historical block changes here.

| Rule | Current base schedule | Proposal | Effect |
|---|---:|---:|---|
| Station submitter key | 2 | 2 | The approval window begins at the same height. |
| Device submission limit | 2 | 2,002 | The flag moves. Effective enforcement still begins at 2,002. |
| Late-data pay | 2 | 4,002 | The age adjustment would first apply at 4,002. |

Each interval spans 2,000 blocks. The [base fixture](../shared-protocol/tests/common/mainnet_fixture.rs) supplies the entry order. The proposal retains `0:v2` and all 28 named features. The other 25 entries remain at 2, making 26 at that height including the submitter key. Both `paymaster` and `transfer_fee_burn` stay absent.

## Why the difference matters

The [device enforcement predicate](../shared-protocol/src/crypto/chain_binding.rs) checks both the limit flag and whether the submitter key was already active 2,000 blocks earlier. The [late-data adjustment](../shared-protocol/src/consensus/proof_of_publishing.rs) uses its own flag when scaling the capped reward. Under the proposal that adjustment would be absent at heights 2 through 4,001 inclusive. A late reading could therefore receive a different amount. The resulting state can diverge from replay of the original schedule.

| Height range | Submitter key | Proposed device flag | Effective limit under either schedule | Proposed late-data adjustment |
|---|---|---|---|---|
| 1 | Off | Off | Off | Off |
| 2–2,001 | On | Off | Off | Off |
| 2,002–4,001 | On | On | On | Off |
| 4,002 onward | On | On | On | On |

## Review scope

This is a one-time comparison against the reviewed [PR #482 head](https://github.com/wrfcoin/core4/commit/adb8896864414c3616d5df89c7c5d732b7c07b45). A squash merge may give the same source a different commit ID. The checker reads local files and compares their exact SHA-256 digests, so it needs no branch name, Git history or network. It intentionally refuses even unrelated edits to a pinned file. Review any new source and its assumptions separately before refreshing those pins. This manual check is outside the regular CI suite.

## Reproduce from the repository root

```sh
python3 -IB scripts/check_staged_schedule.py
python3 -IB scripts/test_check_staged_schedule.py
```

The [offline checker](../scripts/check_staged_schedule.py) verifies the pinned source bytes for the validator, lead rules and base fixture. It compares every ordered entry and reports the boundary states. It accepts an optional path to another review fixture. Exit 0 means that the proposal matches the expected comparison. It still prints HOLD. Invalid inputs and source drift return 1. The script models the flags without starting a node or executing Rust.

For a Rust test environment, run the isolated [integration tests](../shared-protocol/tests/staged_mainnet_schedule.rs).

```sh
cargo test --locked -p wrfcoin-shared-protocol --test staged_mainnet_schedule
```

These tests use explicit schedules without installing process-wide state. They exercise the parser, both lead checks, effective device enforcement, the original positive control and the expected rejection from both the Mainnet validator and the uncut-chain resolver. Moving either dependent feature one block early must report its own conflict.

## Compatibility checks before any future adoption

- [Mainnet validation](../shared-protocol/src/crypto/mainnet.rs) currently requires the entire base at height 2. The two extension lead checks are diagnostics for a proposed cut. Passing them grants no authority to install a genesis or submit an extension.
- A different genesis schedule changes the block-one commitment. Review any new validation policy separately and verify the release manifest, client support, independent genesis derivation and actual block-one pin together. Existing chains must continue replaying their recorded schedules.
- Exercise producer, follower, checkpoint and WAL behavior across 1/2, 2,001/2,002 and 4,001/4,002 with owner, approved submitter and unauthorized input cases. Compare fresh and late rewards, supply and state roots. Preserve original-schedule and Testnet replay controls. These checks remain outstanding.
