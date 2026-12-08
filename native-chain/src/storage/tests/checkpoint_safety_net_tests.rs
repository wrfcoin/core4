//! A checkpoint that does not read back must never replace one that does.
//!
//! The states here hold an audit event whose subject is
//! [`FORCED_UNREADABLE_CHECKPOINT_SUBJECT`]: in test builds the checkpoint
//! read-back refuses such a state. It stands in for "a state this binary
//! cannot checkpoint", whatever the cause. The event also carries `details`, so
//! a restart shows the state was rebuilt from the write-ahead log.

use super::*;

/// Persist blocks `from..=to` on `blockchain` through `storage`, one reward
/// transition each. At `audit_at` the block also records an audit event with
/// details and the unreadable-checkpoint marker, which the state then carries
/// from that height on.
async fn extend_chain(
    storage: &mut Storage,
    blockchain: &mut Blockchain,
    user: Address,
    from: u64,
    to: u64,
    audit_at: Option<u64>,
) {
    for height in from..=to {
        let mut transitions = vec![StateTransition::ApplyReward {
            address: user,
            amount: Balance(10),
            reason: "block".to_string(),
        }];
        if audit_at == Some(height) {
            transitions.push(unreadable_marker_transition());
        }
        for transition in &transitions {
            blockchain
                .apply_state_transition(transition.clone())
                .expect("transition applies");
        }
        let mut block = Block::new(3, blockchain.tip, vec![], 1, height);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        blockchain.add_block(block.clone()).expect("block extends the chain");

        let checkpoint = storage
            .checkpoint_state_bytes(block.height, &blockchain.state)
            .expect("asking for checkpoint bytes must not fail the block");
        storage
            .persist_block(block, transitions, checkpoint)
            .await
            .unwrap_or_else(|e| panic!("block {height} must be persisted: {e}"));
    }
}

fn details_survived(state: &State) -> bool {
    state.audit_events.len() == 1 && state.audit_events[0].details.is_some()
}

/// The premise: this state cannot be checkpointed, and the reason given for it
/// carries none of the state's content.
#[test]
fn a_marked_state_does_not_pass_the_checkpoint_read_back() {
    let mut blockchain = Blockchain::default();
    blockchain
        .apply_state_transition(unreadable_marker_transition())
        .expect("audit event applies");
    let reason = encode_verified_checkpoint(&blockchain.state, 5)
        .expect_err("a marked state must not pass the checkpoint read-back");
    assert!(
        !reason.contains("station-42") && !reason.contains("wal-regression"),
        "the reason must not quote state content: {reason}"
    );

    let plain = Blockchain::default();
    encode_verified_checkpoint(&plain.state, 5).expect("an unmarked state reads back");
}

/// At a checkpoint height, a state that cannot be checkpointed must not stop
/// the block being persisted. The block and its transitions are written, no
/// checkpoint is written, and the previous checkpoint and the write-ahead log
/// stay, so a restart rebuilds the full state from them.
#[tokio::test]
async fn an_uncheckpointable_state_still_persists_its_block_and_keeps_the_previous_checkpoint() {
    let path = temp_db_path();
    let user = addr(31);
    {
        let mut storage = Storage::open(&path, 5).unwrap();
        let mut blockchain = Blockchain::default();
        blockchain.state.create_account(user, Balance(0));
        // Checkpoint at 5 is written normally; the audit event arrives at 7;
        // the checkpoint due at 10 cannot be written.
        let skipped_before =
            wrfcoin_shared_protocol::monitoring::CORE_METRICS.checkpoints_skipped_total.get();
        extend_chain(&mut storage, &mut blockchain, user, 1, 12, Some(7)).await;
        assert!(details_survived(&blockchain.state), "vacuity guard: the live state holds the event");
        // The counter is process-wide and other tests may skip checkpoints
        // too, so it is compared as "moved by at least this test's one skip".
        assert!(
            wrfcoin_shared_protocol::monitoring::CORE_METRICS.checkpoints_skipped_total.get()
                > skipped_before,
            "the skipped checkpoint at height 10 must be counted"
        );
        // The figures the log line and the gauge are fed from, read from this
        // database: checkpoint 5 is the last good one, and the log holds every
        // transition since (blocks 6..=12, plus the audit event at 7) and the
        // reorg window below it (blocks 1..=5).
        let backlog = checkpoint_backlog(&storage.db, storage.encryption.as_ref())
            .expect("backlog figures are readable");
        assert_eq!(backlog.last_good_height, 5);
        assert_eq!(backlog.wal_entries, 8 + 5);
    }

    let storage = Storage::open(&path, 5).unwrap();
    let (checkpoint_height, _) = storage
        .load_checkpoint_at_or_before(12)
        .unwrap()
        .expect("a checkpoint is still stored");
    assert_eq!(checkpoint_height, 5, "the last checkpoint that reads back is kept");

    let restarted = storage
        .load_state()
        .expect("the node restarts from the kept checkpoint and the log")
        .expect("history is present");
    assert_eq!(restarted.height, 12, "every block was persisted, the one at height 10 included");
    assert_eq!(
        restarted.state.get_account(&user).unwrap().balance,
        Balance(120),
        "the log replay covers every block after the kept checkpoint"
    );
    assert!(details_survived(&restarted.state), "and restores the audit event from the log");
    let _ = std::fs::remove_file(&path);
}

/// The shutdown checkpoint follows the same rule: if the state does not read
/// back, nothing is replaced or pruned, and the call does not fail.
#[tokio::test]
async fn an_unreadable_shutdown_checkpoint_replaces_nothing() {
    let path = temp_db_path();
    let user = addr(32);
    {
        let mut storage = Storage::open(&path, 5).unwrap();
        let mut blockchain = Blockchain::default();
        blockchain.state.create_account(user, Balance(0));
        extend_chain(&mut storage, &mut blockchain, user, 1, 7, Some(7)).await;
        storage
            .force_checkpoint(&blockchain.state, 7)
            .await
            .expect("a shutdown checkpoint that cannot be written must not fail shutdown");
    }

    let storage = Storage::open(&path, 5).unwrap();
    let (checkpoint_height, _) = storage
        .load_checkpoint_at_or_before(7)
        .unwrap()
        .expect("a checkpoint is still stored");
    assert_eq!(checkpoint_height, 5, "the previous checkpoint was not replaced");
    let restarted = storage.load_state().expect("the node restarts").expect("history is present");
    assert_eq!(restarted.height, 7);
    assert_eq!(restarted.state.get_account(&user).unwrap().balance, Balance(70));
    assert!(details_survived(&restarted.state), "the log for heights 6 and 7 was not pruned");
    let _ = std::fs::remove_file(&path);
}

/// A caller that reaches a checkpoint height without having asked for
/// checkpoint bytes is still told so. Only a checkpoint this module declined
/// is skipped.
#[tokio::test]
async fn a_checkpoint_height_without_bytes_is_still_an_error_unless_it_was_declined() {
    let path = temp_db_path();
    let mut storage = Storage::open(&path, 5).unwrap();
    let mut blockchain = Blockchain::default();
    let user = addr(33);
    blockchain.state.create_account(user, Balance(0));
    extend_chain(&mut storage, &mut blockchain, user, 1, 4, None).await;

    let mut block = Block::new(3, blockchain.tip, vec![], 1, 5);
    let hash = block.calculate_hash();
    block.set_hash(hash);
    let error = storage
        .persist_block(block, vec![], None)
        .await
        .expect_err("height 5 is a checkpoint height and no bytes were supplied");
    assert!(
        error.to_string().contains("missing checkpoint state bytes"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_file(&path);
}

/// The stored row for the checkpoint at `height`, decrypted.
fn stored_checkpoint_row(storage: &Storage, height: u64) -> Vec<u8> {
    let read_txn = storage.db.begin_read().unwrap();
    let table = read_txn.open_table(CHECKPOINTS_TABLE).unwrap();
    let row = table.get(height).unwrap().expect("a checkpoint row at this height");
    decrypt_value(storage.encryption.as_ref(), row.value()).unwrap()
}

/// A startup migration rewrites the stored checkpoint in the new format. If
/// the rewritten bytes do not decode, the node's only checkpoint must stay as
/// it was: overwriting it would leave nothing to restart from.
#[tokio::test]
async fn an_unreadable_migrated_checkpoint_never_replaces_the_stored_one() {
    let path = temp_db_path();
    let user = addr(34);
    let mut storage = Storage::open(&path, 5).unwrap();
    let mut blockchain = Blockchain::default();
    blockchain.state.create_account(user, Balance(0));
    extend_chain(&mut storage, &mut blockchain, user, 1, 5, None).await;
    let stored = stored_checkpoint_row(&storage, 5);

    // Same envelope header, body cut short: a migration result that does not
    // decode.
    let mut unreadable = stored.clone();
    unreadable.truncate(unreadable.len() - 16);
    assert!(decode_state_checkpoint(&unreadable, 5).is_err(), "vacuity guard: the bytes are unreadable");
    storage.pending_migrations.lock().unwrap().push(MigratedCheckpoint {
        height: 5,
        from_version: 14,
        bytes: unreadable,
    });
    let written = storage.commit_migrated_checkpoints().expect("an unreadable migration is not an error");
    assert!(written.is_empty(), "nothing is reported as written: {written:?}");
    assert_eq!(stored_checkpoint_row(&storage, 5), stored, "the stored checkpoint is untouched");
    drop(storage);

    let storage = Storage::open(&path, 5).unwrap();
    let restarted = storage.load_state().expect("the node restarts").expect("history is present");
    assert_eq!(restarted.height, 5);
    assert_eq!(restarted.state.get_account(&user).unwrap().balance, Balance(50));
    let _ = std::fs::remove_file(&path);
}

/// The other half: a migration result that decodes is still written.
#[tokio::test]
async fn a_readable_migrated_checkpoint_is_written() {
    let path = temp_db_path();
    let user = addr(35);
    let mut storage = Storage::open(&path, 5).unwrap();
    let mut blockchain = Blockchain::default();
    blockchain.state.create_account(user, Balance(0));
    extend_chain(&mut storage, &mut blockchain, user, 1, 5, None).await;
    let stored = stored_checkpoint_row(&storage, 5);
    storage.pending_migrations.lock().unwrap().push(MigratedCheckpoint {
        height: 5,
        from_version: 14,
        bytes: stored.clone(),
    });
    let written = storage.commit_migrated_checkpoints().expect("commit");
    assert_eq!(written, vec![(5, 14)]);
    assert_eq!(stored_checkpoint_row(&storage, 5), stored);
    let _ = std::fs::remove_file(&path);
}

/// An audit event with details and the unreadable-checkpoint marker as its
/// subject.
fn unreadable_marker_transition() -> StateTransition {
    StateTransition::RecordAuditEvent {
        event: AuditEventRecord {
            event_id: 0,
            block_height: 1,
            timestamp: 1_717_171_717,
            kind: AuditEventKind::GovernanceProposalExecuted,
            subject_id: Some(FORCED_UNREADABLE_CHECKPOINT_SUBJECT.to_string()),
            actor_id: Some("operator-1".to_string()),
            details: Some(serde_json::json!({
                "source": "wal-regression",
                // determinism-ok: test fixture payload (audit details JSON), never consensus arithmetic
                "nested": { "station_id": "station-42", "temperatures": [21.25, 22.5] }
            })),
        },
    }
}
