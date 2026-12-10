//! Audit-event `details` across every codec that carries it.
//!
//! The checkpoint is the only positional one, and the only one whose encoding
//! of `details` changes: JSON text instead of a value it could write and never
//! read back. The write-ahead log, join snapshots and JSON keep the value
//! itself, and a record without details is byte-identical everywhere.

use super::*;
use wrfcoin_shared_protocol::blockchain::state::audit_details_codec::with_positional_codec;
use wrfcoin_shared_protocol::blockchain::state_snapshot::{
    decode_snapshot_value, encode_snapshot_value,
};

fn record(details: Option<serde_json::Value>) -> AuditEventRecord {
    AuditEventRecord {
        event_id: 7,
        block_height: 3,
        timestamp: 1_717_171_717,
        kind: AuditEventKind::GovernanceProposalExecuted,
        subject_id: Some("proposal-7".to_string()),
        actor_id: Some("operator-1".to_string()),
        details,
    }
}

fn sample_details() -> serde_json::Value {
    serde_json::json!({
        "source": "codec-test",
        "nested": { "station_id": "station-42", "counts": [1, 2, 3], "ok": true, "none": null },
    })
}

fn state_with(details: Option<serde_json::Value>) -> State {
    let mut state = State::new();
    state.create_account(addr(41), Balance(5));
    state.audit_events.push(record(details));
    state.recalculate_state_root();
    state
}

/// The fault this fixes: a state holding an audit event with details now
/// encodes as a checkpoint and reads back with the details intact.
#[test]
fn a_checkpoint_with_audit_details_reads_back() {
    let state = state_with(Some(sample_details()));
    let bytes = encode_state_checkpoint(&state).expect("the checkpoint encodes");
    let decoded = decode_state_checkpoint(&bytes, 5).expect("and reads back");
    assert_eq!(decoded.audit_events, state.audit_events);
    assert_eq!(decoded.state_root, state.state_root);
}

/// The same through the storage API a node uses: periodic checkpoint written,
/// node restarted from it.
#[tokio::test]
async fn a_node_restarts_from_a_checkpoint_that_holds_audit_details() {
    let path = temp_db_path();
    let user = addr(42);
    {
        let mut storage = Storage::open(&path, 5).unwrap();
        let mut blockchain = Blockchain::default();
        blockchain.state.create_account(user, Balance(0));
        for height in 1..=5u64 {
            let mut transitions = vec![StateTransition::ApplyReward {
                address: user,
                amount: Balance(10),
                reason: "block".to_string(),
            }];
            if height == 2 {
                transitions.push(json_bearing_transition());
            }
            for transition in &transitions {
                blockchain.apply_state_transition(transition.clone()).unwrap();
            }
            let mut block = Block::new(3, blockchain.tip, vec![], 1, height);
            let hash = block.calculate_hash();
            block.set_hash(hash);
            blockchain.add_block(block.clone()).unwrap();
            let checkpoint = storage
                .checkpoint_state_bytes(block.height, &blockchain.state)
                .expect("a state with audit details must checkpoint");
            assert_eq!(checkpoint.is_some(), height == 5);
            storage.persist_block(block, transitions, checkpoint).await.unwrap();
        }
    }
    let storage = Storage::open(&path, 5).unwrap();
    let (height, checkpointed) =
        storage.load_checkpoint_at_or_before(5).unwrap().expect("the checkpoint was written");
    assert_eq!(height, 5);
    assert!(checkpointed.audit_events[0].details.is_some(), "details are in the checkpoint");
    let restarted = storage.load_state().expect("the node restarts").expect("history present");
    assert_eq!(restarted.height, 5);
    assert!(restarted.state.audit_events[0].details.is_some());
    let _ = std::fs::remove_file(&path);
}

/// A record without details is the same bytes in the positional scope as
/// outside it, so every checkpoint that loads today is unchanged. With
/// details the two differ: that is the fix, and it proves the scope is live.
#[test]
fn positional_bytes_are_unchanged_without_details() {
    let none = record(None);
    assert_eq!(
        with_positional_codec(|| bincode::serialize(&none)).unwrap(),
        bincode::serialize(&none).unwrap(),
        "a record with no details must encode to the same bytes as before"
    );
    let plain_state = state_with(None);
    assert_eq!(
        with_positional_codec(|| bincode::serialize(&plain_state)).unwrap(),
        bincode::serialize(&plain_state).unwrap(),
        "a state with no details must encode to the same bytes as before"
    );

    let some = record(Some(sample_details()));
    assert_ne!(
        with_positional_codec(|| bincode::serialize(&some)).unwrap(),
        bincode::serialize(&some).unwrap(),
        "vacuity guard: with details the positional encoding is the JSON text"
    );
    let text_form: AuditEventRecord =
        with_positional_codec(|| bincode::deserialize(&with_positional_codec(|| bincode::serialize(&some)).unwrap()))
            .expect("the positional form reads back");
    assert_eq!(text_form, some);
}

/// The scope ends with the call, on the same thread, even after a panic.
#[test]
fn the_positional_scope_does_not_leak() {
    let some = record(Some(sample_details()));
    let outside = bincode::serialize(&some).unwrap();
    let _ = with_positional_codec(|| bincode::serialize(&some)).unwrap();
    assert_eq!(bincode::serialize(&some).unwrap(), outside, "the mode is restored on return");
    let unwound = std::panic::catch_unwind(|| with_positional_codec(|| panic!("inside the scope")));
    assert!(unwound.is_err());
    assert_eq!(bincode::serialize(&some).unwrap(), outside, "and on unwind");
}

/// Write-ahead log: the transition is stored as JSON, with details as a JSON
/// object, exactly as before.
#[test]
fn the_wal_entry_keeps_details_as_a_json_value() {
    let entry = WalEntry { block_height: 3, transition: json_bearing_transition() };
    let encoded = encode_wal_entry(&entry).expect("encode");
    let expected_json = serde_json::to_vec(&entry.transition).unwrap();
    assert!(
        encoded.windows(expected_json.len()).any(|window| window == expected_json.as_slice()),
        "the WAL payload carries the transition's ordinary JSON"
    );
    let as_value: serde_json::Value = serde_json::from_slice(&expected_json).unwrap();
    assert!(
        as_value["RecordAuditEvent"]["event"]["details"].is_object(),
        "details stay a JSON object in the log, not a string: {as_value}"
    );
    let decoded = decode_wal_entry(&encoded, 3).expect("decode");
    assert_transition_matches(&decoded.transition, &entry.transition);
}

/// Join snapshot (canonical CBOR): details stay a structured value, so the
/// snapshot bytes of a state with details do not change.
#[test]
fn the_snapshot_codec_keeps_details_as_a_structured_value() {
    let some = record(Some(sample_details()));
    let bytes = encode_snapshot_value(&some).expect("snapshot encode");
    let generic: serde_json::Value = decode_snapshot_value(&bytes).expect("decode as a generic value");
    assert!(
        generic["details"].is_object(),
        "details must be a map in the snapshot, not text: {generic}"
    );
    let back: AuditEventRecord = decode_snapshot_value(&bytes).expect("snapshot decode");
    assert_eq!(back, some);
    // And the positional scope does not reach this codec even if a caller
    // were inside it: the snapshot is never produced there, but the bytes
    // must not depend on it silently either.
    assert_ne!(
        with_positional_codec(|| encode_snapshot_value(&some)).unwrap(),
        bytes,
        "documented limit: a snapshot encoded INSIDE the positional scope would differ, so \
         no snapshot path may run inside it"
    );
}

/// JSON (API responses, block metadata, P2P JSON): unchanged shape.
#[test]
fn json_keeps_details_as_a_json_value() {
    let some = record(Some(sample_details()));
    let json = serde_json::to_value(&some).unwrap();
    assert_eq!(json["details"], sample_details());
    assert_eq!(serde_json::from_value::<AuditEventRecord>(json).unwrap(), some);
    let none_json = serde_json::to_value(record(None)).unwrap();
    assert!(none_json["details"].is_null());
}

/// The audit log is not state-root material: adding details to a record does
/// not move the root, so this change cannot affect consensus.
#[test]
fn audit_details_do_not_move_the_state_root() {
    assert_eq!(
        state_with(None).state_root,
        state_with(Some(sample_details())).state_root,
        "details are outside the state root"
    );
    let mut without_log = State::new();
    without_log.create_account(addr(41), Balance(5));
    without_log.recalculate_state_root();
    assert_eq!(
        without_log.state_root,
        state_with(None).state_root,
        "and so is the audit log as a whole"
    );
}

/// Each of the three places that run the checkpoint's positional codec must do
/// so inside the scope. One test per place, so a call site that loses its
/// scope fails by name instead of as a vague round-trip error.
mod every_call_site_enters_the_scope {
    use super::*;

    /// The JSON text the positional form stores for `sample_details()`.
    fn details_text() -> Vec<u8> {
        sample_details().to_string().into_bytes()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    /// Encoder (`migrations::encode_compatible`): the checkpoint bytes hold the
    /// details as their JSON text. Outside the scope they would hold the
    /// value's own structure and that text would not appear.
    #[test]
    fn the_checkpoint_encoder() {
        let state = state_with(Some(sample_details()));
        let checkpoint = encode_state_checkpoint(&state).expect("encode");
        assert!(
            contains(&checkpoint, &details_text()),
            "the checkpoint must hold the details as JSON text"
        );
        assert!(
            !contains(&bincode::serialize(&state).unwrap(), &details_text()),
            "vacuity guard: without the scope the text form is absent"
        );
    }

    /// Current-layout decoder (`bounded_state_decode`).
    #[test]
    fn the_current_layout_decoder() {
        let state = state_with(Some(sample_details()));
        let positional = with_positional_codec(|| bincode::serialize(&state)).unwrap();
        let decoded = bounded_state_decode(&positional, true).expect("decode positional bytes");
        assert_eq!(decoded.audit_events, state.audit_events);
    }

    /// Strict decoder used for the current and every frozen layout
    /// (`migrations::decode_exact`). The encoder runs it on its own output, so
    /// an encode that succeeds for a state with details proves it is scoped;
    /// the frozen layouts that share the audit record type decode through the
    /// same function.
    #[test]
    fn the_strict_layout_decoder() {
        let state = state_with(Some(sample_details()));
        migrations::encode_compatible(&state)
            .expect("the encoder's own strict re-decode must accept audit details");
    }
}
