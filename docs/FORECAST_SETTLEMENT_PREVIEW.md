# Offline forecast settlement review

The native library exposes `forecast_settlement` only with `forecast-settlement-preview`. It has no node configuration, transaction type, API handler, signer, database migration or block execution hook. Enabling the feature permits an offline caller to compare projected awards. It cannot mint WRF, credit an account, release a spend, schedule a feature or confer producer rights.

## Calling the review engine

1. Provide a `Policy` with the exact candidate genesis and rules digests, comparison heartbeat in seconds, forecast share in basis points, controller cap in basis points and comparison denominator. Each choice is explicit. The domain is fixed to the 111/mainnet study. Use a separate review for each policy. Public chain identity and evidence authentication remain caller responsibilities.
2. Derive `Policy::scope()` and bind each event to it. Submit `Event::Seal` before the information cutoff of **every** included forecast. Freeze the complete cohort, product, owner, controlling group, beneficiary, prediction commitment and round. The round identifier must bind benchmark, issue, lead, roster, field contract and scoring rules. The first seal fixes one cutoff and target for every owner in that product and round. Each owner can enter it once. A later opportunity requires a new round, even after a loss. All timestamps are UTC seconds supplied by the caller.
3. Supply `Event::Close` only after each forecast has expired and its observation has been graded. Include exactly one grade for each original intent, the original beneficiary and controller, result and truth references and the independent control evidence reference. An unresolved dispute rejects the entire event without consuming any result. An adjudicated no-award consumes both identifiers. A later revision of an accepted result cannot reopen the same intent.
4. For in-memory replay call `Review::new(policy)` and `Review::apply(event)`. For durable replay use `Journal::create`, `Journal::append` and `Journal::open`. The latter requires the same policy and an independently retained `Anchor`. Receipt amounts are integer base units, with 100,000,000 units per WRF. A seal has no monetary effects. A close returns a projection grouped by payee, the usable forecast envelope and the remaining contribution allowance.

The caller supplies the actual adjudication. Nonzero evidence references alone do not prove correct timing, signature validity, available weather data, accuracy, beneficial ownership or independence. Authenticate the sealed roster and upstream evidence before trusting a projection. Never assign new identifiers to the same forecast to work around a refusal. The component checks supplied identifiers and cannot deduce which nominally different parties share real-world control.

## Comparing two native replay views

Use [the read-only adapter](../native-chain/src/forecast_settlement/native.rs) when adjacent native replay states are available. First seal the cohort using the same review engine or journal. Supply independently verified parent and child block hashes, the policy scope, batch, control evidence reference and grades in `NativeGrades`. Then call either `review.apply_native(&parent, &observed, grades)` or `journal.append_native(&parent, &observed, grades)`. Both native arguments are immutable `Blockchain` views. Only the offline review advances.

- The adapter checks adjacency, nondecreasing timestamps, explicit V2 block hashes under 111/mainnet, each committed state root, and the policy's block-one hash against the retained first block or active node registry. If both identity sources are available they must agree. Missing evidence stops the comparison.
- The parent supplies free fresh and burn-funded headroom **before** this block. The observed child supplies height and timestamp. The adapter checks the current native partition and each role ceiling. It compares contribution spending against newly finalized observation records, including earlier decisions first paid here. A per-block counter alone is insufficient because it sits outside the state-root preimage.
- Both native journals must balance against held supply. The increase in minted units must reconcile to observation, producer and attester credits plus maturing node payouts. New holds are unissued. The forecast comparison then uses the configured comparison clock and the observed contribution debit. No other native allocation is repriced, and a smaller comparison allowance can cause refusal.
- The recorded close uses the actual parent hash. Its control reference is SHA-256 over the ASCII domain `native-forecast-review-v1/111/mainnet/`, the expected child hash and the original control reference, in that order. Retain the original evidence and both hashes independently.

The adapter checks relationships within one supplied pair. It does not authenticate the source, verify signatures or finality, reconstruct transactions, prove ancestry across separate closes, or apply a forecast transition. The generic event interface remains available for manual comparisons. Reopening the journal reproduces its canonical events without rereading native history. To audit the source binding, repeat the projection from independently replayed views and compare anchors. The [accounting tests](../native-chain/src/forecast_settlement/tests/native_tests.rs) use constructed headers and a synthetic observation decision, without live participation.

## Accounting and ordering

The engine orders intents and grades by intent ID. It accepts one complete cohort per strictly increasing close height. Seal and close timestamps cannot regress. For each block, give the free fresh and burn-funded amounts after excluding outstanding holds. For each amount independently, multiply by the shorter of the protocol tier and comparison heartbeat and divide by 378,000,000, rounding down. Sum the results and use the existing emission partition to find the contribution ceiling.

The review range for the forecast share is 500 through 6,000 basis points of **total** capacity. The usable forecast envelope is the smaller of this allowance and the contribution slice remaining after the supplied prior spending. Both products draw from that same envelope. Aggregate all awards to a controller before applying the controller cap. Compare the cap against either the usable envelope or the amount actually distributed. A violation rejects the batch, with no automatic redistribution or policy selection.

These are review constraints. The generic event interface does not decide which products win, carry an unissued entitlement forward, validate parent-chain continuity or generate the next block's accounting inputs. The caller must supply a coherent, authenticated parent for each close.

## Replay and recovery

The optional journal uses a dedicated local file with an exclusive writer lock. A versioned header binds the policy. Each record has a four-byte big-endian length and canonical JSON event bytes, bounded to 16 MiB per frame. The review anchor starts with the policy digest. Each event updates it with SHA-256 over the prior digest, the eight-byte big-endian sequence number and the canonical event bytes.

After successful validation, append and sync the record before advancing memory or exposing a receipt. Save the returned anchor separately. After an uncertain write or sync, the handle refuses further appends. Reopen replays from the beginning and checks the complete stream against the expected anchor, including sequence length. Preserve both copies on disagreement. Truncated records, extra bytes, mismatched policies and stale prefixes are never repaired automatically. An older review stream that assigned different times to one product and round fails replay. Preserve it for reconciliation. Loss or rollback of both the archive and its independent anchor is outside this guarantee.

Use a private directory with one trusted writer, stable local filesystem semantics and no signing material. Reopen work grows with the event history. The journal is a review artifact. It is neither the node WAL nor a source of truth for consensus. A future production integration would need separate authorization, a canonical validated transition, state-root and undo coverage, native checkpoint and WAL tests, and preactivation and Testnet compatibility evidence.

## Focused tests

```sh
cargo test --locked -p wrfcoin-native-chain --lib --features forecast-settlement-preview forecast_settlement::tests -- --test-threads=1
```

[The examples](../native-chain/src/forecast_settlement/tests.rs) exercise synthetic inputs, including deliberate losses, later replay under changed identifiers, stale anchors, altered files, duplicate opportunities, mixed controllers and contribution exhaustion. No example sets a production policy.
