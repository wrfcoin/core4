//! `short_schedule_runup_v1` through durable storage: a chain whose extension
//! used the 300-block run-up is restarted (WAL replay) and replayed by
//! `replay_verify`'s core with the same roots. The same chain without the
//! switch refuses that extension when it is first applied.
//!
//! Own process: the base schedule and the authority are process-wide.

mod helpers {
    pub(crate) mod test_env {
        include!("../src/bin/launch_api/test_env.rs");
    }
}

#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/transition_extractor.rs"]
mod transition_extractor;

#[allow(dead_code, unused_imports)]
#[path = "../src/bin/replay_verify/replay_core.rs"]
mod replay_core;

use rand::SeedableRng;
use rand::rngs::StdRng;

use replay_core::{ReplayVerdict, replay_persisted_chain};
use transition_extractor::extract_transitions;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::blockchain::block::{Block, STATE_ROOT_METADATA_KEY};
use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::Transaction;
use wrfcoin_shared_protocol::crypto::chain_binding::{FeatureSchedule, install_feature_schedule};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::{
    FeatureScheduleExtension, GovernanceSignature, SCHEDULE_EXTENSION_FEATURE,
    SHORT_RUNUP_GENESIS_HASH, ScheduleEntry, SignedFeatureScheduleExtension,
    install_schedule_extension_authority_for_tests,
};

const S: u64 = 5;
const CARRY: u64 = 7;
const TIP: u64 = 12;

fn key() -> PrivateKey {
    PrivateKey::generate(&mut StdRng::seed_from_u64(300))
}

fn extension() -> SignedFeatureScheduleExtension {
    let extension = FeatureScheduleExtension {
        chain_id: "888".into(),
        network_id: "testnet".into(),
        genesis_hash: SHORT_RUNUP_GENESIS_HASH.into(),
        sequence: 0,
        entries: vec![ScheduleEntry::new("verify_unit_pricing", CARRY + 300)],
        version_steps: Vec::new(),
        min_protocol_version: 3,
        release_commit: "short-runup".into(),
    };
    let signature = GovernanceSignature {
        signer_pubkey: PublicKey::from_private_key(&key())
            .to_hex()
            .to_ascii_lowercase(),
        signature: key().sign(&extension.preimage()).to_hex(),
    };
    SignedFeatureScheduleExtension {
        extension,
        signatures: vec![signature],
    }
}

#[tokio::test]
async fn a_short_run_up_extension_survives_restart_and_replay() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (SCHEDULE_EXTENSION_FEATURE.to_string(), 2),
            ("short_schedule_runup_v1".to_string(), S),
        ])
        .unwrap(),
    );
    install_schedule_extension_authority_for_tests(
        "888",
        "testnet",
        SHORT_RUNUP_GENESIS_HASH,
        vec![
            PublicKey::from_private_key(&key())
                .to_hex()
                .to_ascii_lowercase(),
        ],
    );
    let carry_it = |height| StateTransition::ApplyFeatureScheduleExtension {
        extension: extension(),
        block_height: height,
    };
    // One block before the activation the same kind of extension is refused.
    let mut early = State::new();
    assert!(
        early
            .apply_transitions_batch_at_height(S - 1, [carry_it(S - 1)])
            .is_err(),
        "below the activation the run-up is 2000"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.redb");
    let mut storage = Storage::open(&path, u64::MAX).expect("open");
    let mut state = State::new();
    storage.persist_genesis_state(&state).await.expect("anchor");
    let mut prev = Hash::default();
    for height in 1..=TIP {
        let txs = if height == CARRY {
            vec![Transaction::new_feature_schedule_extension(&extension())]
        } else {
            Vec::new()
        };
        let mut block = Block::new(1, prev.clone(), txs, 1, height);
        let transitions = extract_transitions(&state, &block, height, block.timestamp.timestamp());
        state
            .apply_transitions_batch_at_height(height, transitions.iter().cloned())
            .unwrap_or_else(|e| panic!("apply height {height}: {e}"));
        state.apply_block_finalization(height);
        block.metadata.insert(
            STATE_ROOT_METADATA_KEY.to_string(),
            state.state_root.to_string(),
        );
        let hash = block.calculate_hash();
        block.set_hash(hash.clone());
        prev = hash;
        storage
            .persist_block(block, transitions, None)
            .await
            .expect("persist");
    }
    assert_eq!(state.feature_schedule_extensions.len(), 1);
    drop(storage);

    let storage = Storage::open(&path, u64::MAX).expect("reopen");
    let loaded = storage
        .load_state()
        .expect("replay the log")
        .expect("state");
    assert_eq!(loaded.height, TIP);
    assert_eq!(
        loaded.state.state_root, state.state_root,
        "same root after a restart"
    );
    assert_eq!(
        loaded.state.feature_schedule_extensions,
        state.feature_schedule_extensions
    );
    match replay_persisted_chain(&storage, None) {
        ReplayVerdict::Verified { last_height, .. } => assert_eq!(last_height, TIP),
        other => panic!("expected Verified, got {other:?}"),
    }
}
