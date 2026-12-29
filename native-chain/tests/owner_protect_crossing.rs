//! The owner upgrade guard goes live by a signed schedule extension while the
//! chain runs. A node that restarts through the gated boot path, with or
//! without a recent checkpoint, must end with the state of the node that never
//! stopped: a refused switch, an honest neighbor and a refused registration.

use std::sync::Arc;

use wrfcoin_native_chain::storage::{Storage, gate_then_load_state};
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, upgrade_current_auth_message_with_domain,
    upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationRegistrationPayload, Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::crypto::agility::CryptoSuiteId;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, install_feature_schedule,
    refresh_feature_schedule_extensions,
    station_owner_upgrade_guard_active,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{
    HybridCompositeSigner, SoftwareMlDsa65Signer,
};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;
use wrfcoin_shared_protocol::governance::schedule_extension::{
    FeatureScheduleExtension, ScheduleEntry, SignedFeatureScheduleExtension,
    install_schedule_extension_authority_for_tests, sign_feature_schedule_extension_with_key,
};
use wrfcoin_shared_protocol::station_registry::{ContributionProvenanceClass, DataQualityTier};

const CARRY: u64 = 10;
const H: u64 = CARRY + 2_000;

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}

fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(k))
}

fn install_base_schedule() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::ScheduleExtension.name().to_string(), 1),
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 1),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
            (ConsensusFeature::StationOwnerConsent.name().to_string(), 1),
            (ConsensusFeature::StationOwnerActions.name().to_string(), 1),
            (ConsensusFeature::StationRegistrationNonce.name().to_string(), 1),
        ])
        .expect("valid base schedule"),
    );
}

fn first_upgrade_tx(classical: &PrivateKey, pq_seed: u8) -> Transaction {
    let ed = Arc::new(FixtureSigner::from_private_key(key(pq_seed), "CROSS_ED"));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([pq_seed; 32], "cross-mldsa65"));
    let signer = HybridCompositeSigner::new(ed, pq).expect("hybrid signer");
    let id = ChainIdentity::active();
    let account = address_of(classical);
    let new_pk = signer.tagged_public_key().clone();
    let auth = upgrade_current_auth_message_with_domain(
        &id.chain_id,
        &id.network_id,
        &account,
        0,
        CryptoSuiteId::Ed25519,
        &new_pk,
    );
    let pop = upgrade_new_pop_message_with_domain(
        &id.chain_id,
        &id.network_id,
        &account,
        0,
        &new_pk,
    );
    let payload = TaggedKeyUpgradePayload {
        account: account.to_hex(),
        nonce: 0,
        new_public_key: new_pk.to_hex(),
        current_auth_public_key: PublicKey::from_private_key(classical).to_hex(),
        current_auth_signature: classical.sign(&auth).to_hex(),
        new_key_pop_signature: signer.sign_tagged(&pop).expect("pop sign").to_hex(),
    };
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("cross-upg-{account}-{pq_seed}")),
            vout: 0,
            signature: None,
            public_key: Some(account.to_string()),
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            address: account.to_string(),
            amount: 0,
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::TaggedKeyUpgrade;
    tx.sender_address = account;
    tx.nonce = 0;
    tx.data = Some(serde_json::to_string(&payload).expect("json"));
    tx.set_id();
    tx
}

const GENESIS: &str = "4242424242424242424242424242424242424242424242424242424242424242";

fn boot_gate(gov: &PrivateKey) {
    install_base_schedule();
    let id = ChainIdentity::active();
    install_schedule_extension_authority_for_tests(
        &id.chain_id,
        &id.network_id,
        GENESIS,
        vec![PublicKey::from_private_key(gov).to_hex().to_ascii_lowercase()],
    );
}

fn registration(name: &str, owner: &Address, block_height: u64) -> StateTransition {
    StateTransition::ApplyStationRegistrationWithOwnerConsent {
        station: Transaction::station_from_registration(&StationRegistrationPayload::new(
            name,
            &owner.to_hex(),
            39.7,
            -104.9,
            "WS-5000",
            DataQualityTier::Gold,
            ContributionProvenanceClass::Real,
        )),
        block_height,
    }
}

/// `checkpoint_every` 0: only the genesis anchor, so the replay itself meets
/// the extension row in the log and crosses H. 1,000: the newest checkpoint
/// (2,000) sits just below H and already holds the extension.
async fn crossing(checkpoint_every: u64) {
    let gov = key(0x60);
    let alice = key(0x61); // owns a station: her switch is refused at H
    let bob = key(0x62); // owns nothing: succeeds at H
    let carol = key(0x63); // switches at H: cannot receive a station at H+1
    let (alice_addr, bob_addr, carol_addr) = (address_of(&alice), address_of(&bob), address_of(&carol));
    refresh_feature_schedule_extensions(Vec::new());
    boot_gate(&gov);
    let id = ChainIdentity::active();
    let ext = FeatureScheduleExtension {
        chain_id: id.chain_id.clone(),
        network_id: id.network_id.clone(),
        genesis_hash: GENESIS.to_string(),
        sequence: 0,
        entries: vec![ScheduleEntry::new(ConsensusFeature::StationOwnerUpgradeGuardV1.name(), H)],
        version_steps: vec![],
        min_protocol_version: 3,
        release_commit: "crossing-test".to_string(),
    };
    let sig = sign_feature_schedule_extension_with_key(&ext, &gov).expect("sign ext");
    let signed = SignedFeatureScheduleExtension { extension: ext, signatures: vec![sig] };
    let alice_bad = first_upgrade_tx(&alice, 0x71);
    let bob_good = first_upgrade_tx(&bob, 0x72);
    let carol_good = first_upgrade_tx(&carol, 0x73);
    let steps_at = |height: u64| match height {
        h if h == CARRY - 1 => vec![registration("st-cross-alice", &alice_addr, h)],
        h if h == CARRY => vec![StateTransition::ApplyFeatureScheduleExtension {
            extension: signed.clone(),
            block_height: h,
        }],
        h if h == H => vec![
            StateTransition::ProcessGovernanceTransaction { tx: bob_good.clone(), current_block: h },
            StateTransition::ProcessGovernanceTransaction { tx: carol_good.clone(), current_block: h },
        ],
        _ => vec![],
    };

    let mut live = State::new();
    for k in [&gov, &alice, &bob, &carol] {
        live.accounts.insert(address_of(k), Account::new(Balance::new(1_000_000)));
    }
    live.recalculate_state_root();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("wrfcoin.redb");
    let interval = if checkpoint_every == 0 { u64::MAX } else { checkpoint_every };
    let mut storage = Storage::open(&path, interval).expect("open storage");
    storage.persist_genesis_state(&live).await.expect("genesis anchor");
    let mut prev = Default::default();
    for height in 1..=H + 1 {
        if height == H {
            assert!(!station_owner_upgrade_guard_active(H - 1) && station_owner_upgrade_guard_active(H));
            assert!(live.owner_upgrade_refusal(&alice_bad, H - 1).is_none());
            assert!(live.owner_upgrade_refusal(&alice_bad, H).is_some());
            let mut refused = live.clone();
            assert!(
                refused
                    .apply_transitions_batch_at_height(H, vec![StateTransition::ProcessGovernanceTransaction {
                        tx: alice_bad.clone(),
                        current_block: H,
                    }])
                    .is_err()
            );
        }
        if height == H + 1 {
            let bad = registration("st-cross-carol", &carol_addr, height);
            assert!(live.owner_transition_refusal(&bad, height).is_some());
        }
        live.apply_transitions_batch_at_height(height, steps_at(height))
            .unwrap_or_else(|e| panic!("live node applies {height}: {e}"));
        live.apply_block_finalization(height);
        live.refresh_effective_feature_schedule();
        let checkpoint = if checkpoint_every != 0 && height % checkpoint_every == 0 {
            storage.checkpoint_state_bytes(height, &live).expect("encode checkpoint")
        } else {
            None
        };
        let mut block = Block::new(1, prev, vec![], 1, height);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        prev = hash;
        storage.persist_block(block, steps_at(height), checkpoint).await.expect("persist block");
    }
    drop(storage);

    // A fresh process: nothing in the schedule overlay until boot restores it.
    let reopened = Storage::open(&path, interval).expect("reopen");
    refresh_feature_schedule_extensions(Vec::new());
    let ((), loaded) = gate_then_load_state(&reopened, |_| -> Result<(), String> {
        boot_gate(&gov);
        Ok(())
    })
    .expect("gated boot");
    let chain = loaded.expect("a stored chain");
    assert_eq!(chain.height, H + 1);
    let state = chain.state;
    assert_eq!(state.state_root, live.state_root);
    assert_eq!(state.station_owner_ledger, live.station_owner_ledger);
    assert!(station_owner_upgrade_guard_active(H) && !station_owner_upgrade_guard_active(H - 1));
    assert!(state.owner_upgrade_refusal(&alice_bad, H + 2).is_some());
    assert!(!state.classical_signing_disabled(&alice_addr, H + 1));
    assert!(state.classical_signing_disabled(&bob_addr, H + 1));
    assert!(state.classical_signing_disabled(&carol_addr, H + 1));
}

/// One test, two restarts: the schedule overlay is process-wide.
#[tokio::test]
async fn crossing_h_after_a_restart_matches_the_node_that_never_stopped() {
    crossing(0).await;
    crossing(1_000).await;
}
