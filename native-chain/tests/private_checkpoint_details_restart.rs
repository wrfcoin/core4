//! PRIVATE, never pushed. A node whose state holds an advisory proposal AND an
//! audit event with details must write a checkpoint it can restart from.
//!
//! Before the audit-details adapter the two together were the worst case: an
//! advisory proposal makes the checkpoint encoder take the full current layout
//! and return without reading its own bytes back, so the write succeeds; the
//! audit details then make those bytes unreadable, and the node cannot start.
//!
//! The control cases pin down the cause: an advisory proposal alone has always
//! round-tripped, so a failure here is about the details.
//!
//! The forecast late-score cases do the same for format 18: a non-empty
//! `forecast_late_score` state also takes the full current layout, so it is
//! checked together with audit details on both write paths.
//!
//! The station-submitter cases do the same for format 19 (#182): a non-empty
//! `station_submitters` state takes the full current layout, which returns
//! before any truncate-and-read-back, so audit details there must be written
//! inside the positional codec scope too.
//!
//! Own process: the feature schedule overlay is process-wide.

use std::path::PathBuf;

use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;
use wrfcoin_shared_protocol::blockchain::station_owner::StationSubmitter;
use wrfcoin_shared_protocol::blockchain::state::{
    AuditEventKind, AuditEventRecord, State, StateTransition,
};
use wrfcoin_shared_protocol::blockchain::transaction::{
    SubmitterClass, Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    refresh_feature_schedule_extensions, ChainIdentity,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::advisory::{AdvisoryAction, SignedAdvisoryAction};

const WRF: u128 = 100_000_000;
/// Height the advisory feature is switched on at, for this process only.
const ADVISORY_ON: u64 = 10;
/// Checkpoint interval and the height the checkpoint lands on.
const CHECKPOINT: u64 = 12;

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}

fn address_of(key: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(key))
}

fn enable_advisory_governance() {
    refresh_feature_schedule_extensions(vec![("advisory_governance".to_string(), ADVISORY_ON)]);
}

fn advisory_propose_tx(key: &PrivateKey) -> Transaction {
    let identity = ChainIdentity::active();
    let signed = SignedAdvisoryAction::sign(
        &identity.chain_id,
        &identity.network_id,
        key,
        AdvisoryAction::Propose { title: "A title".into(), summary: "A summary".into() },
        0,
    );
    let sender = address_of(key);
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("adv-0-{sender}")),
            vout: 0,
            signature: None,
            public_key: Some(signed.public_key.clone()),
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 0,
            address: sender.to_string(),
            script: "OP_TRUE".into(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::AdvisoryGovernance;
    tx.sender_address = sender;
    tx.nonce = 0;
    tx.data = Some(serde_json::to_string(&signed).unwrap());
    tx.set_id();
    tx
}

/// The transitions of an advisory proposal, produced by the real sink.
fn advisory_proposal_transitions(state: &State) -> Vec<StateTransition> {
    let transitions = state.governance_transitions_for_block(
        &[advisory_propose_tx(&key(0x11))],
        ADVISORY_ON,
        1_800_000_000,
    );
    assert!(!transitions.is_empty(), "the advisory proposal was refused");
    transitions
}

fn details() -> serde_json::Value {
    serde_json::json!({ "quality_band": "low", "streak": 3, "nested": { "ids": [1, 2] } })
}

fn audit_event_with_details() -> StateTransition {
    StateTransition::RecordAuditEvent {
        event: AuditEventRecord {
            event_id: 0,
            block_height: ADVISORY_ON + 1,
            timestamp: 1_800_000_001,
            kind: AuditEventKind::QualityChallengeTriggered,
            subject_id: Some("subject".into()),
            actor_id: None,
            details: Some(details()),
        },
    }
}

/// Put one pending forecast in the forecast late-score state, as a forecast
/// commit does, and re-root the state. The checkpoint at `CHECKPOINT` is the
/// last block, so a restart anchors on it and replays nothing after it.
fn add_pending_forecast(state: &mut State) {
    state
        .forecast_late_score
        .note_commit("forecast-commit-1", address_of(&key(0x22)), CHECKPOINT, CHECKPOINT + 3);
    state.recalculate_state_root();
}

/// Put one approved submitter key in the station submitter state, as an
/// owner approval does once `station_submitter_key` is in force, and re-root
/// the state. Non-empty = the checkpoint is format 19, the full current layout.
fn add_station_submitter(state: &mut State) {
    state.station_submitters.keys.insert(
        "station-1".into(),
        StationSubmitter { pubkey: "ab".repeat(32), class: SubmitterClass::Relay, set_at_height: CHECKPOINT },
    );
    state.recalculate_state_root();
}

fn db_path(name: &str) -> PathBuf {
    let path = std::env::temp_dir()
        .join(format!("private-ckpt-details-{name}-{}.redb", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

struct Built {
    path: PathBuf,
    state: State,
}

/// Run a chain to `CHECKPOINT` through the storage API a node uses. The
/// advisory proposal goes in at `ADVISORY_ON`, the audit event one block
/// later; the periodic checkpoint is written at `CHECKPOINT`.
async fn run_chain(name: &str, with_advisory: bool, with_details: bool) -> Built {
    run_chain_with(name, with_advisory, with_details, false).await
}

/// [`run_chain`], optionally with a pending forecast in the forecast
/// late-score state at `CHECKPOINT` (format 18: the full current layout).
async fn run_chain_with(
    name: &str,
    with_advisory: bool,
    with_details: bool,
    with_forecast: bool,
) -> Built {
    run_chain_full(name, with_advisory, with_details, with_forecast, false).await
}

/// [`run_chain_with`], optionally with an approved submitter key in the
/// station submitter state at `CHECKPOINT` (format 19: the full current layout).
async fn run_chain_full(
    name: &str,
    with_advisory: bool,
    with_details: bool,
    with_forecast: bool,
    with_submitter: bool,
) -> Built {
    enable_advisory_governance();
    let path = db_path(name);
    let mut storage = Storage::open(&path, CHECKPOINT).unwrap();
    let mut blockchain = Blockchain::default();
    blockchain.state.create_account(address_of(&key(0x11)), Balance::new(10_000 * WRF));
    for height in 1..=CHECKPOINT {
        let mut transitions = Vec::new();
        if with_advisory && height == ADVISORY_ON {
            transitions.extend(advisory_proposal_transitions(&blockchain.state));
        }
        if with_details && height == ADVISORY_ON + 1 {
            transitions.push(audit_event_with_details());
        }
        for transition in &transitions {
            blockchain.apply_state_transition(transition.clone()).unwrap();
        }
        if with_forecast && height == CHECKPOINT {
            add_pending_forecast(&mut blockchain.state);
        }
        if with_submitter && height == CHECKPOINT {
            add_station_submitter(&mut blockchain.state);
        }
        let mut block = Block::new(3, blockchain.tip, vec![], 1, height);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        blockchain.add_block(block.clone()).unwrap();
        let checkpoint = storage
            .checkpoint_state_bytes(block.height, &blockchain.state)
            .unwrap_or_else(|e| panic!("{name}: the checkpoint did not encode: {e}"));
        assert_eq!(checkpoint.is_some(), height == CHECKPOINT);
        storage
            .persist_block(block, transitions, checkpoint)
            .await
            .unwrap_or_else(|e| panic!("{name}: block {height} was not persisted: {e}"));
    }
    assert_eq!(blockchain.state.advisory_proposals.len(), usize::from(with_advisory));
    assert_eq!(!blockchain.state.forecast_late_score.is_empty(), with_forecast);
    assert_eq!(!blockchain.state.station_submitters.is_empty(), with_submitter);
    assert_eq!(blockchain.state.audit_events().iter().filter(|e| e.details.is_some()).count(), usize::from(with_details));
    Built { path, state: blockchain.state }
}

/// Reopen the database as a starting node does and check what it loads.
fn assert_restart_loads(name: &str, built: &Built) {
    let storage = Storage::open(&built.path, CHECKPOINT).unwrap();
    let (height, checkpointed) = storage
        .load_checkpoint_at_or_before(CHECKPOINT)
        .unwrap_or_else(|e| panic!("{name}: the checkpoint is unreadable: {e}"))
        .unwrap_or_else(|| panic!("{name}: no checkpoint was written"));
    assert_eq!(height, CHECKPOINT, "{name}: the restart must anchor on the new checkpoint");
    assert_eq!(checkpointed.audit_events(), built.state.audit_events(), "{name}: audit log");
    assert_eq!(checkpointed.advisory_proposals, built.state.advisory_proposals, "{name}");
    assert_eq!(checkpointed.forecast_late_score, built.state.forecast_late_score, "{name}: forecast state");
    assert_eq!(checkpointed.station_submitters, built.state.station_submitters, "{name}: submitter state");

    let restarted = storage
        .load_state()
        .unwrap_or_else(|e| panic!("{name}: the node does not restart: {e}"))
        .unwrap_or_else(|| panic!("{name}: restart found no chain"));
    assert_eq!(restarted.height, CHECKPOINT, "{name}");
    assert_eq!(restarted.state.state_root, built.state.state_root, "{name}: state root");
    assert_eq!(restarted.state.audit_events(), built.state.audit_events(), "{name}: audit log");
    assert_eq!(restarted.state.advisory_proposals, built.state.advisory_proposals, "{name}");
    assert_eq!(restarted.state.forecast_late_score, built.state.forecast_late_score, "{name}: forecast state");
    assert_eq!(restarted.state.station_submitters, built.state.station_submitters, "{name}: submitter state");
    let _ = std::fs::remove_file(&built.path);
}

/// The case this file exists for.
#[tokio::test]
async fn a_node_with_an_advisory_proposal_and_audit_details_restarts_from_its_checkpoint() {
    let built = run_chain("both", true, true).await;
    assert_restart_loads("both", &built);
}

/// Audit details without an advisory proposal: the encoder takes the older
/// layouts and reads its own bytes back.
#[tokio::test]
async fn a_node_with_audit_details_alone_restarts_from_its_checkpoint() {
    let built = run_chain("details-only", false, true).await;
    assert_restart_loads("details-only", &built);
}

/// Control: an advisory proposal alone never depended on the adapter.
#[tokio::test]
async fn a_node_with_an_advisory_proposal_alone_restarts_from_its_checkpoint() {
    let built = run_chain("advisory-only", true, false).await;
    assert_restart_loads("advisory-only", &built);
}

/// The shutdown checkpoint takes a different write path; same requirement.
#[tokio::test]
async fn a_shutdown_checkpoint_with_an_advisory_proposal_and_audit_details_reads_back() {
    enable_advisory_governance();
    let mut state = State::new();
    state.create_account(address_of(&key(0x11)), Balance::new(10_000 * WRF));
    let transitions = advisory_proposal_transitions(&state);
    state.apply_transitions_batch(transitions).unwrap();
    state.apply_transition(audit_event_with_details()).unwrap();
    state.recalculate_state_root();

    let path = db_path("shutdown");
    let storage = Storage::open(&path, 1_000_000).unwrap();
    storage.force_checkpoint(&state, 7).await.expect("the shutdown checkpoint is written");
    drop(storage);
    let storage = Storage::open(&path, 1_000_000).unwrap();
    let (height, loaded) = storage
        .load_checkpoint_at_or_before(7)
        .expect("the shutdown checkpoint reads back")
        .expect("and is present");
    assert_eq!(height, 7);
    assert_eq!(loaded.audit_events(), state.audit_events());
    assert_eq!(loaded.advisory_proposals, state.advisory_proposals);
    let _ = std::fs::remove_file(&path);
}

/// Format 18: a non-empty forecast late-score state with audit details.
#[tokio::test]
async fn a_node_with_forecast_late_score_state_and_audit_details_restarts_from_its_checkpoint() {
    let built = run_chain_with("forecast-and-details", false, true, true).await;
    assert_restart_loads("forecast-and-details", &built);
}

/// Format 18 with everything: forecast state, an advisory proposal and audit
/// details.
#[tokio::test]
async fn a_node_with_forecast_state_an_advisory_proposal_and_audit_details_restarts() {
    let built = run_chain_with("forecast-advisory-details", true, true, true).await;
    assert_restart_loads("forecast-advisory-details", &built);
}

/// Control: forecast state alone.
#[tokio::test]
async fn a_node_with_forecast_late_score_state_alone_restarts_from_its_checkpoint() {
    let built = run_chain_with("forecast-only", false, false, true).await;
    assert_restart_loads("forecast-only", &built);
}

/// The shutdown checkpoint with forecast state and audit details.
#[tokio::test]
async fn a_shutdown_checkpoint_with_forecast_state_and_audit_details_reads_back() {
    let mut state = State::new();
    state.create_account(address_of(&key(0x11)), Balance::new(10_000 * WRF));
    state.apply_transition(audit_event_with_details()).unwrap();
    add_pending_forecast(&mut state);
    assert!(!state.forecast_late_score.is_empty(), "vacuity guard: format 18 layout");

    let path = db_path("shutdown-forecast");
    let storage = Storage::open(&path, 1_000_000).unwrap();
    storage.force_checkpoint(&state, 7).await.expect("the shutdown checkpoint is written");
    drop(storage);
    let storage = Storage::open(&path, 1_000_000).unwrap();
    let (height, loaded) = storage
        .load_checkpoint_at_or_before(7)
        .expect("the shutdown checkpoint reads back")
        .expect("and is present");
    assert_eq!(height, 7);
    assert_eq!(loaded.audit_events(), state.audit_events());
    assert_eq!(loaded.forecast_late_score, state.forecast_late_score);
    let _ = std::fs::remove_file(&path);
}

/// Format 19 with everything: an approved submitter key, an advisory proposal
/// and audit details. The case the r4.3 cut (main with #182) needs.
#[tokio::test]
async fn a_node_with_a_submitter_key_an_advisory_proposal_and_audit_details_restarts() {
    let built = run_chain_full("submitter-advisory-details", true, true, false, true).await;
    assert_restart_loads("submitter-advisory-details", &built);
}

/// Format 19: an approved submitter key with audit details.
#[tokio::test]
async fn a_node_with_a_submitter_key_and_audit_details_restarts_from_its_checkpoint() {
    let built = run_chain_full("submitter-and-details", false, true, false, true).await;
    assert_restart_loads("submitter-and-details", &built);
}

/// Control: a submitter key alone.
#[tokio::test]
async fn a_node_with_a_submitter_key_alone_restarts_from_its_checkpoint() {
    let built = run_chain_full("submitter-only", false, false, false, true).await;
    assert_restart_loads("submitter-only", &built);
}

/// The shutdown checkpoint with a submitter key, an advisory proposal and
/// audit details.
#[tokio::test]
async fn a_shutdown_checkpoint_with_a_submitter_key_and_audit_details_reads_back() {
    enable_advisory_governance();
    let mut state = State::new();
    state.create_account(address_of(&key(0x11)), Balance::new(10_000 * WRF));
    let transitions = advisory_proposal_transitions(&state);
    state.apply_transitions_batch(transitions).unwrap();
    state.apply_transition(audit_event_with_details()).unwrap();
    add_station_submitter(&mut state);
    assert!(!state.station_submitters.is_empty(), "vacuity guard: format 19 layout");

    let path = db_path("shutdown-submitter");
    let storage = Storage::open(&path, 1_000_000).unwrap();
    storage.force_checkpoint(&state, 7).await.expect("the shutdown checkpoint is written");
    drop(storage);
    let storage = Storage::open(&path, 1_000_000).unwrap();
    let (height, loaded) = storage
        .load_checkpoint_at_or_before(7)
        .expect("the shutdown checkpoint reads back")
        .expect("and is present");
    assert_eq!(height, 7);
    assert_eq!(loaded.audit_events(), state.audit_events());
    assert_eq!(loaded.advisory_proposals, state.advisory_proposals);
    assert_eq!(loaded.station_submitters, state.station_submitters);
    let _ = std::fs::remove_file(&path);
}
