//! Characterization tests for how consensus (`State`) behaves for every
//! ordering of `TaggedKeyUpgrade`, station registration, station owner
//! transfer, and key rotation.
//!
//! Each test pins the expected behavior under the active schedule so changes
//! to refusal or ordering rules turn the affected assertion red.
//!
//! Run:
//!   cargo test -p wrfcoin-shared-protocol --test pq_owner_switch_orderings

use std::sync::Arc;

use wrfcoin_shared_protocol::accounts::authorization::AuthorizationRule;
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, upgrade_current_auth_message_with_domain,
    upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationOwnerActionKind, StationRegistrationPayload, Transaction, TransactionInput,
    TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::config::settings::Config;
use wrfcoin_shared_protocol::consensus::proof_of_publishing::ProofOfPublishing;
use wrfcoin_shared_protocol::crypto::agility::CryptoSuiteId;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, governance_before_launch,
    install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{
    HybridCompositeSigner, SoftwareMlDsa65Signer,
};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;
use wrfcoin_shared_protocol::mempool::pool::Mempool;
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, WeatherStation,
};

const H: u64 = 100;
const GUARD: u64 = H + 1;

fn install_schedule() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 1),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
            (ConsensusFeature::StationOwnerConsent.name().to_string(), 1),
            (ConsensusFeature::StationOwnerActions.name().to_string(), 1),
            (ConsensusFeature::StationOwnerUpgradeGuardV1.name().to_string(), GUARD),
            (ConsensusFeature::StationRegistrationNonce.name().to_string(), GUARD + 1),
            (ConsensusFeature::StationRegistrarKey.name().to_string(), GUARD + 1),
            (ConsensusFeature::StationRegistrarWebV1.name().to_string(), GUARD + 1),
        ])
        .expect("valid schedule"),
    );
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}

fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(k))
}

fn hybrid_signer(seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(key(seed), "TEST_OWNER_SWITCH_ED"));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([seed; 32], "test-owner-switch-mldsa65"));
    HybridCompositeSigner::new(ed, pq).expect("hybrid signer")
}

fn first_upgrade_tx(classical: &PrivateKey, pq_seed: u8) -> (Transaction, HybridCompositeSigner) {
    let signer = hybrid_signer(pq_seed);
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
            txid: hash_string(&format!("tagged-key-upgrade-{account}-0-{pq_seed}")),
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
    tx.data = Some(serde_json::to_string(&payload).expect("serialize upgrade"));
    tx.set_id();
    (tx, signer)
}

fn rotation_tx(
    account: Address,
    current: &HybridCompositeSigner,
    next_seed: u8,
    nonce: u64,
) -> (Transaction, HybridCompositeSigner) {
    let next = hybrid_signer(next_seed);
    let id = ChainIdentity::active();
    let cur_pk = current.tagged_public_key().clone();
    let new_pk = next.tagged_public_key().clone();
    let auth = upgrade_current_auth_message_with_domain(
        &id.chain_id,
        &id.network_id,
        &account,
        nonce,
        cur_pk.suite(),
        &new_pk,
    );
    let pop = upgrade_new_pop_message_with_domain(
        &id.chain_id,
        &id.network_id,
        &account,
        nonce,
        &new_pk,
    );
    let payload = TaggedKeyUpgradePayload {
        account: account.to_hex(),
        nonce,
        new_public_key: new_pk.to_hex(),
        current_auth_public_key: cur_pk.to_hex(),
        current_auth_signature: current.sign_tagged(&auth).expect("auth sign").to_hex(),
        new_key_pop_signature: next.sign_tagged(&pop).expect("pop sign").to_hex(),
    };
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("tagged-key-rotation-{account}-{nonce}-{next_seed}")),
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
    tx.nonce = nonce;
    tx.data = Some(serde_json::to_string(&payload).expect("serialize rotation"));
    tx.set_id();
    (tx, next)
}

fn station_for(station_id: &str, owner: &PrivateKey) -> WeatherStation {
    let payload = StationRegistrationPayload::new(
        station_id,
        &PublicKey::from_private_key(owner).to_address(),
        39.7392,
        -104.9903,
        "Ambient WS-5000",
        DataQualityTier::Gold,
        ContributionProvenanceClass::Real,
    );
    Transaction::station_from_registration(&payload)
}

fn seeded_state(keys: &[&PrivateKey]) -> State {
    let mut state = State::new();
    for k in keys {
        state
            .accounts
            .insert(address_of(k), Account::new(Balance::new(1_000_000)));
    }
    state
}

fn apply_upgrade_tx(state: &mut State, tx: Transaction) {
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx,
            current_block: H,
        })
        .expect("consensus currently accepts TaggedKeyUpgrade");
}

fn apply_register(state: &mut State, station: WeatherStation) {
    state
        .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station,
            block_height: H,
        })
        .expect("consensus currently accepts station registration");
}

#[test]
fn owner_admission_requires_the_candidate_parent_and_checks_the_boundary() {
    use wrfcoin_shared_protocol::crypto::chain_binding::station_owner_upgrade_guard_active;
    install_schedule();
    assert!(!station_owner_upgrade_guard_active(H));
    assert!(station_owner_upgrade_guard_active(H + 1));
    let alice = key(0x71);
    let (upgrade, _) = first_upgrade_tx(&alice, 0x72);
    let mut parent = Blockchain::default();
    parent.state = seeded_state(&[&alice]);
    let mut inactive = station_for("inactive", &alice);
    inactive.is_active = false;
    apply_register(&mut parent.state, inactive);
    parent.height = H - 1;
    let fresh = || Mempool::new(&Config::default());
    fresh().add_owner_transaction(upgrade.clone(), &parent).unwrap();
    parent.height = H;
    let mut pool = fresh();
    let missing = pool.add_transaction_with_signing_keys_at_height(
        upgrade.clone(), None, Some(H),
    ).unwrap_err();
    assert_eq!(missing.to_string(), "SP_OWNER_PARENT_REQUIRED");
    let refused = pool.add_owner_transaction(upgrade.clone(), &parent).unwrap_err();
    assert_eq!(refused.to_string(), "SP_STATION_OWNER_UPGRADE_REFUSED");
    assert_eq!(pool.size(), 0);
    // The same height with a different parent state must be checked afresh.
    parent.state = seeded_state(&[&alice]);
    pool.add_owner_transaction(upgrade.clone(), &parent).unwrap();
    assert_eq!(pool.size(), 1);
    apply_upgrade_tx(&mut parent.state, upgrade.clone());
    let payload = StationRegistrationPayload::new(
        "recipient", &PublicKey::from_private_key(&alice).to_address(), 0., 0.,
        "fixture", DataQualityTier::Gold, ContributionProvenanceClass::Real,
    );
    let mut registration = upgrade;
    registration.tx_type = TransactionType::StationRegistration;
    registration.data = Some(serde_json::to_string(&payload).unwrap());
    registration.set_id();
    let mut pool = fresh();
    assert_eq!(pool.add_transaction(registration.clone()).unwrap_err().to_string(),
        "SP_OWNER_PARENT_REQUIRED");
    assert_eq!(pool.add_owner_transaction(registration.clone(), &parent).unwrap_err().to_string(),
        "SP_STATION_UPGRADED_RECIPIENT");
    assert_eq!(pool.size(), 0);
    parent.height = u64::MAX;
    assert_eq!(pool.add_owner_transaction(registration, &parent).unwrap_err().to_string(),
        "SP_OWNER_HEIGHT_OVERFLOW");
}

#[test]
fn upgrade_then_register_succeeds_and_owner_action_is_refused_as_noop() {
    install_schedule();
    let alice = key(0x11);
    let mut state = seeded_state(&[&alice]);
    let (upg, _) = first_upgrade_tx(&alice, 0x21);

    apply_upgrade_tx(&mut state, upg);
    assert!(state.classical_signing_disabled(&address_of(&alice), H));

    apply_register(&mut state, station_for("st-upg-then-reg", &alice));
    assert!(state.station_registry.get("st-upg-then-reg").is_some());

    // Subsequent classical owner action is an inert no-op after upgrade.
    state
        .apply_transition(StateTransition::ApplyStationOwnerAction {
            station_id: "st-upg-then-reg".to_string(),
            owner_address: PublicKey::from_private_key(&alice).to_address(),
            action: StationOwnerActionKind::ReportStolen,
            action_nonce: 0,
            block_height: H,
        })
        .expect("refusal is logged as inert no-op, not an error");
    assert!(
        state
            .station_owner_ledger
            .get("st-upg-then-reg")
            .and_then(|e| e.frozen.as_ref())
            .is_none(),
        "upgraded owner cannot freeze station via classical owner action"
    );
}

#[test]
fn register_then_upgrade_succeeds_and_blocks_subsequent_owner_transfer() {
    install_schedule();
    let alice = key(0x12);
    let bob = key(0x13);
    let mut state = seeded_state(&[&alice, &bob]);

    apply_register(&mut state, station_for("st-reg-then-upg", &alice));
    let (upg, _) = first_upgrade_tx(&alice, 0x22);
    apply_upgrade_tx(&mut state, upg);
    assert!(state.classical_signing_disabled(&address_of(&alice), H));

    // Consensus does NOT block first TaggedKeyUpgrade for a station owner;
    // the HTTP route (#490) is currently the only refusal.
    let before_owner = state
        .station_registry
        .get("st-reg-then-upg")
        .unwrap()
        .owner_address
        .clone();
    state
        .apply_transition(StateTransition::ApplyStationOwnerTransfer {
            station_id: "st-reg-then-upg".to_string(),
            from_owner_address: PublicKey::from_private_key(&alice).to_address(),
            to_owner_address: PublicKey::from_private_key(&bob).to_address(),
            transfer_nonce: 0,
            block_height: H,
        })
        .expect("refusal is logged as inert no-op, not an error");
    assert_eq!(
        state
            .station_registry
            .get("st-reg-then-upg")
            .unwrap()
            .owner_address,
        before_owner,
        "upgraded owner cannot transfer station away via classical transfer"
    );
}

/// Narrow characterization: manually permutes two transitions on one state
/// pair at `H`. Proves commutativity for this pair only — does NOT test real
/// block construction, transaction body ordering, extractor ordering, metadata,
/// selection, or WAL replay (see `both_block_body_orders_through_pop_block_and_replay`).
#[test]
fn manual_transition_order_commutativity_for_upgrade_and_register() {
    install_schedule();
    let alice = key(0x14);
    let (upg, _) = first_upgrade_tx(&alice, 0x24);
    let station = station_for("st-same-block", &alice);

    // Order A: governance before launch (producer stage_block_on order).
    let mut gov_first = seeded_state(&[&alice]);
    gov_first
        .apply_transitions_batch_at_height(
            H,
            vec![
                StateTransition::ProcessGovernanceTransaction {
                    tx: upg.clone(),
                    current_block: H,
                },
                StateTransition::ApplyStationRegistrationWithOwnerConsent {
                    station: station.clone(),
                    block_height: H,
                },
            ],
        )
        .expect("gov-first batch applies");

    // Order B: launch before governance (applier order when
    // governance_before_launch(H) is false).
    assert!(
        !governance_before_launch(H),
        "characterizes default schedule without ForecastLateScoreV2"
    );
    let mut launch_first = seeded_state(&[&alice]);
    launch_first
        .apply_transitions_batch_at_height(
            H,
            vec![
                StateTransition::ApplyStationRegistrationWithOwnerConsent {
                    station,
                    block_height: H,
                },
                StateTransition::ProcessGovernanceTransaction {
                    tx: upg,
                    current_block: H,
                },
            ],
        )
        .expect("launch-first batch applies");

    assert!(gov_first.classical_signing_disabled(&address_of(&alice), H));
    assert!(launch_first.classical_signing_disabled(&address_of(&alice), H));
    assert!(gov_first.station_registry.get("st-same-block").is_some());
    assert!(launch_first.station_registry.get("st-same-block").is_some());
    assert_eq!(gov_first.state_root, launch_first.state_root);
}

#[tokio::test]
async fn both_block_body_orders_through_pop_block_and_replay() {
    install_schedule();
    let alice = key(0x19);
    let gov = key(0x1A);
    let miner = key(0x1B);
    let gov_env = "WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS";
    std::env::set_var(gov_env, PublicKey::from_private_key(&gov).to_hex());

    let mut reg_payload = StationRegistrationPayload::new(
        "st-pop-body-order",
        &PublicKey::from_private_key(&alice).to_address(),
        39.7392,
        -104.9903,
        "Ambient WS-5000",
        DataQualityTier::Gold,
        ContributionProvenanceClass::Real,
    );
    reg_payload.sign_ownership(&alice);
    reg_payload.sign(&gov);
    let mut reg_tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string("pop-body-order-reg"),
            vout: 0,
            signature: None,
            public_key: None,
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 1,
            address: PublicKey::from_private_key(&alice).to_address(),
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    reg_tx.tx_type = TransactionType::StationRegistration;
    reg_tx.data = Some(serde_json::to_string(&reg_payload).expect("serialize reg"));
    reg_tx.set_id();

    let (upg_tx, _) = first_upgrade_tx(&alice, 0x29);

    let seed_chain = Blockchain::default();
    let mut base_chain = seed_chain.clone();
    base_chain
        .state
        .accounts
        .insert(address_of(&alice), Account::new(Balance::new(1_000_000)));
    let chain_rw = Arc::new(tokio::sync::RwLock::new(base_chain.clone()));
    let mempool = Arc::new(tokio::sync::RwLock::new(Mempool::new(&Config::default())));
    {
        let mut mp = mempool.write().await;
        mp.add_transaction_with_signing_keys_at_height(upg_tx.clone(), None, Some(0))
            .expect("mempool admits TaggedKeyUpgrade at height 0 -> 1");
        mp.add_owner_transaction(reg_tx.clone(), &base_chain)
            .expect("mempool admits StationRegistration");
    }

    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.declare_no_genesis_oracles();
    let miner_hex = address_of(&miner).to_hex();
    let produced = pop
        .create_next_block(chain_rw.clone(), mempool, &miner_hex)
        .await
        .expect("producer mines block containing upgrade and registration");
    let produced_root = chain_rw.read().await.state.state_root;
    let produced_owner = chain_rw
        .read()
        .await
        .state
        .station_registry
        .get("st-pop-body-order")
        .expect("producer registered station")
        .owner_address
        .clone();
    let produced_decl = chain_rw
        .read()
        .await
        .state
        .authorization_declarations
        .get(&address_of(&alice))
        .expect("producer applied upgrade")
        .clone();

    // Replay BOTH body orders with cached governance_transitions stripped so
    // extraction must read `block.transactions` directly.
    let mut blk_upg_first = produced.clone();
    blk_upg_first.metadata.remove("governance_transitions");
    blk_upg_first.transactions.sort_by_key(|t| match t.tx_type {
        TransactionType::TaggedKeyUpgrade => 0,
        TransactionType::StationRegistration => 1,
        _ => 2,
    });

    let mut blk_reg_first = produced;
    blk_reg_first.metadata.remove("governance_transitions");
    blk_reg_first.transactions.sort_by_key(|t| match t.tx_type {
        TransactionType::StationRegistration => 0,
        TransactionType::TaggedKeyUpgrade => 1,
        _ => 2,
    });

    let mut replay_upg_first = base_chain.clone();
    pop.replay_received_block_for_test_support(&mut replay_upg_first, &mut blk_upg_first)
        .expect("replay [upgrade, register] succeeds with matching committed root");

    let mut replay_reg_first = base_chain;
    pop.replay_received_block_for_test_support(&mut replay_reg_first, &mut blk_reg_first)
        .expect("replay [register, upgrade] succeeds with matching committed root");

    for (label, replay) in [
        ("upgrade_first", &replay_upg_first),
        ("register_first", &replay_reg_first),
    ] {
        assert_eq!(
            replay
                .state
                .station_registry
                .get("st-pop-body-order")
                .map(|s| s.owner_address.clone()),
            Some(produced_owner.clone()),
            "{label}: owner matches producer"
        );
        assert_eq!(
            replay
                .state
                .authorization_declarations
                .get(&address_of(&alice)),
            Some(&produced_decl),
            "{label}: declaration matches producer"
        );
        assert_eq!(
            replay.state.state_root, produced_root,
            "{label}: finalized state_root matches producer"
        );
    }

    std::env::remove_var(gov_env);
}

#[test]
fn transfer_to_upgraded_account_succeeds_and_new_owner_cannot_act() {
    install_schedule();
    let alice = key(0x15);
    let bob = key(0x16);
    let charlie = key(0x1C);
    let mut state = seeded_state(&[&alice, &bob, &charlie]);

    apply_register(&mut state, station_for("st-transfer-to-upg", &alice));
    let (bob_upg, _) = first_upgrade_tx(&bob, 0x26);
    apply_upgrade_tx(&mut state, bob_upg);
    assert!(state.classical_signing_disabled(&address_of(&bob), H));

    let bob_addr = PublicKey::from_private_key(&bob).to_address();
    state
        .apply_transition(StateTransition::ApplyStationOwnerTransfer {
            station_id: "st-transfer-to-upg".to_string(),
            from_owner_address: PublicKey::from_private_key(&alice).to_address(),
            to_owner_address: bob_addr.clone(),
            transfer_nonce: 0,
            block_height: H,
        })
        .expect("transfer to upgraded recipient currently succeeds");
    assert_eq!(
        state
            .station_registry
            .get("st-transfer-to-upg")
            .unwrap()
            .owner_address,
        bob_addr
    );
    // Transfer consumed nonce 0, so the next owner action MUST use nonce 1.
    assert_eq!(state.station_owner_ledger["st-transfer-to-upg"].owner_nonce, 1);

    // Bob now owns the station but cannot execute classical owner actions even
    // with the correct next nonce (1).
    state
        .apply_transition(StateTransition::ApplyStationOwnerAction {
            station_id: "st-transfer-to-upg".to_string(),
            owner_address: bob_addr,
            action: StationOwnerActionKind::ReportStolen,
            action_nonce: 1,
            block_height: H,
        })
        .expect("refusal is logged as inert no-op, not an error");
    assert!(
        state
            .station_owner_ledger
            .get("st-transfer-to-upg")
            .and_then(|e| e.frozen.as_ref())
            .is_none(),
        "upgraded recipient cannot invoke classical owner action"
    );
    assert_eq!(state.station_owner_ledger["st-transfer-to-upg"].owner_nonce, 1);

    // Control: an otherwise identical classical recipient (not upgraded) CAN
    // freeze the station using nonce 1 after the transfer.
    apply_register(&mut state, station_for("st-transfer-to-classical", &alice));
    let charlie_addr = PublicKey::from_private_key(&charlie).to_address();
    state
        .apply_transition(StateTransition::ApplyStationOwnerTransfer {
            station_id: "st-transfer-to-classical".to_string(),
            from_owner_address: PublicKey::from_private_key(&alice).to_address(),
            to_owner_address: charlie_addr.clone(),
            transfer_nonce: 0,
            block_height: H,
        })
        .expect("transfer to classical recipient succeeds");
    assert_eq!(
        state.station_owner_ledger["st-transfer-to-classical"].owner_nonce,
        1
    );
    state
        .apply_transition(StateTransition::ApplyStationOwnerAction {
            station_id: "st-transfer-to-classical".to_string(),
            owner_address: charlie_addr,
            action: StationOwnerActionKind::ReportStolen,
            action_nonce: 1,
            block_height: H,
        })
        .expect("classical recipient action succeeds");
    assert!(
        state
            .station_owner_ledger
            .get("st-transfer-to-classical")
            .and_then(|e| e.frozen.as_ref())
            .is_some(),
        "control: classical recipient freezes the station at nonce 1"
    );
    assert_eq!(
        state.station_owner_ledger["st-transfer-to-classical"].owner_nonce,
        2
    );
}

#[test]
fn upgraded_station_owner_can_rotate_to_second_hybrid_key() {
    install_schedule();
    let alice = key(0x17);
    let account = address_of(&alice);
    let mut state = seeded_state(&[&alice]);

    apply_register(&mut state, station_for("st-rotate", &alice));
    let (upg, first_signer) = first_upgrade_tx(&alice, 0x27);
    apply_upgrade_tx(&mut state, upg);

    let (rot, second_signer) = rotation_tx(account, &first_signer, 0x28, 1);
    apply_upgrade_tx(&mut state, rot);

    let decl = state
        .authorization_declarations
        .get(&account)
        .expect("declaration exists");
    assert_eq!(decl.next_nonce, 2);
    assert_eq!(decl.generation, 2);
    match decl.current.as_ref().and_then(|c| c.declared.as_ref()) {
        Some(AuthorizationRule::TaggedKey { suite, key_id }) => {
            assert_eq!(*suite, second_signer.tagged_public_key().suite());
            assert_eq!(*key_id, second_signer.tagged_public_key().key_id());
        },
        other => panic!("expected rotated TaggedKey rule, got {other:?}"),
    }
}

#[test]
fn first_switch_refused_for_all_owner_spellings_without_consuming_state() {
    use wrfcoin_shared_protocol::accounts::session_keys::{SessionKeyGrant, SessionKeyRecord, SessionScope};
    use wrfcoin_shared_protocol::crypto::chain_binding::station_owner_upgrade_guard_active;
    install_schedule();
    assert!(!station_owner_upgrade_guard_active(H));
    assert!(station_owner_upgrade_guard_active(GUARD));
    let alice = key(41);
    let bob = key(42);
    let account = address_of(&alice);
    let hex = hex::encode(account.as_bytes());
    let (tx, _) = first_upgrade_tx(&alice, 43);
    let (other, _) = first_upgrade_tx(&bob, 44);
    let session = key(45);
    for spelling in [hex.clone(), format!("0x{hex}"), format!("wrf{}", hex.to_uppercase()), format!("0xwrf{hex}")] {
        for active in [true, false] {
            let mut state = seeded_state(&[&alice, &bob]);
            let mut station = station_for("guard-owner", &alice);
            station.owner_address = spelling.clone();
            station.is_active = active;
            apply_register(&mut state, station);
            state.session_keys.entry(account).or_default().records.insert(
                address_of(&session), SessionKeyRecord {
                    owner: account, registration_nonce: 0, uses_so_far: 0,
                    cumulative_value_used: 0, revoked: false, window_index: 0, window_value_used: 0,
                    grant: SessionKeyGrant {
                        public_key: PublicKey::from_private_key(&session),
                        scope: SessionScope {
                            allowed_methods: vec![], allowed_targets: vec![address_of(&bob)],
                            max_value_per_use: 1, max_total_value: 1, window: None,
                        },
                        valid_from: H, valid_until: GUARD + 10, max_uses: Some(1),
                    },
                },
            );
            state.recalculate_state_root();
            let before = state.clone();
            let refused = Some(OwnerUpgradeRefusal::StationOwner);
            assert_eq!(state.owner_upgrade_refusal(&tx, H), None);
            let mut legacy = state.clone();
            apply_upgrade_tx(&mut legacy, tx.clone());
            assert!(legacy.classical_signing_disabled(&account, H));
            assert!(legacy.session_keys[&account].records[&address_of(&session)].revoked);
            let step = StateTransition::ProcessGovernanceTransaction { tx: tx.clone(), current_block: GUARD };
            assert_eq!(state.owner_upgrade_refusal(&tx, GUARD), refused);
            assert_eq!(state.owner_transition_refusal(&step, GUARD), refused);
            let error = state.apply_transition(step).unwrap_err();
            assert!(error.to_string().contains("SP_STATION_OWNER_UPGRADE_REFUSED"));
            assert_eq!(state.authorization_declarations, before.authorization_declarations);
            assert_eq!(state.session_keys, before.session_keys);
            state.recalculate_state_root();
            assert_eq!(state.state_root, before.state_root);
            let body = [tx.clone(), other.clone()];
            let metric = wrfcoin_shared_protocol::monitoring::CORE_METRICS
                .tx_dropped_total.with_label_values(&["station_owner_upgrade"]);
            let count = metric.get();
            assert_eq!(state.governance_dropped_indices_for_block(&body, GUARD, 1), vec![0]);
            assert!(metric.get() > count);
            let kept = state.governance_transitions_for_block(&body, GUARD, 1);
            state.apply_transitions_batch_at_height(GUARD, kept).unwrap();
            assert!(!state.classical_signing_disabled(&account, GUARD));
            assert!(state.classical_signing_disabled(&address_of(&bob), GUARD));
        }
    }
}

#[test]
fn existing_upgraded_owner_can_rotate_after_guard_activation() {
    install_schedule();
    let alice = key(46);
    let account = address_of(&alice);
    let mut state = seeded_state(&[&alice]);
    apply_register(&mut state, station_for("guard-rotation", &alice));
    let (first, signer) = first_upgrade_tx(&alice, 47);
    apply_upgrade_tx(&mut state, first);
    let (tx, _) = rotation_tx(account, &signer, 48, 1);
    assert_eq!(state.owner_upgrade_refusal(&tx, GUARD), None);
    state.apply_transition(StateTransition::ProcessGovernanceTransaction { tx, current_block: GUARD }).unwrap();
    assert_eq!(state.authorization_declarations[&account].generation, 2);
}

use wrfcoin_shared_protocol::blockchain::station_owner::{
    OwnerUpgradeRefusal, StationOwnerLedgerRefusal, StationOwnerRecoveryExecutePayload,
    StationOwnerRecoveryFilingPayload, StationOwnerTransferPayload, StationOwnerTxRejection,
    StationRegistrationRefusal, STATION_OWNER_RECOVERY_NOTICE_BLOCKS,
};

fn owner_envelope(payload: &impl serde::Serialize) -> Transaction {
    Transaction::canonical_station_owner_tx(&serde_json::to_string(payload).unwrap(), 1_765_000_000).unwrap()
}

fn assert_inert(state: &State, step: StateTransition, h: u64) {
    assert_eq!(state.owner_transition_refusal(&step, h), Some(OwnerUpgradeRefusal::UpgradedRecipient));
    let mut after = state.clone();
    after.apply_transition(step).expect("an owner refusal cannot fail peer replay");
    assert_eq!(after.station_registry.len(), state.station_registry.len());
    assert_eq!(after.station_counts, state.station_counts);
    assert_eq!(after.station_owner_ledger, state.station_owner_ledger);
    assert_eq!(after.station_submitters, state.station_submitters);
    assert_eq!(after.state_root, state.state_root);
}

#[test]
fn all_registration_forms_refuse_before_nonce_and_counts() {
    use wrfcoin_shared_protocol::consensus::station_registrar::{PHONE_HARDWARE_MODEL, WEB_HARDWARE_MODEL};
    install_schedule();
    let owner = key(51);
    let base = seeded_state(&[&owner]);
    let mut guarded = base.clone();
    apply_upgrade_tx(&mut guarded, first_upgrade_tx(&owner, 52).0);
    let mut station = station_for("guard-reg", &owner);
    station.owner_address = address_of(&owner).to_checksum();
    let v2 = GUARD + 1;
    assert_eq!(guarded.precheck_station_registration_v2(&station, 0, v2),
        Err(StationRegistrationRefusal::UpgradedRecipient));
    let mut cases = vec![
        (GUARD, StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station: station.clone(), block_height: GUARD,
        }),
        (v2, StateTransition::ApplyStationRegistrationV2 {
            station: station.clone(), expected_nonce: 0, block_height: v2,
        }),
    ];
    for model in [PHONE_HARDWARE_MODEL, WEB_HARDWARE_MODEL] {
        station.hardware_model = model.into();
        cases.push((v2, StateTransition::ApplyStationRegistrarRegistration {
            station: station.clone(), block_height: v2,
        }));
    }
    for (h, step) in cases {
        let mut control = base.clone();
        control.apply_transition(step.clone()).unwrap();
        assert!(control.station_registry.get("guard-reg").is_some());
        assert_inert(&guarded, step, h);
    }
    guarded.open_emission_block(GUARD);
    guarded.apply_station_registration(station).unwrap();
    assert!(guarded.station_registry.get("guard-reg").is_none());
}

#[test]
fn transfer_and_filing_check_real_declarations_before_scratch_or_write() {
    use wrfcoin_shared_protocol::blockchain::transaction::SubmitterClass;
    install_schedule();
    let from = key(53);
    let to = key(54);
    let a = PublicKey::from_private_key(&from);
    let b = PublicKey::from_private_key(&to);
    let id = ChainIdentity::active();
    let name = "guard-transfer";
    let mut state = seeded_state(&[&from, &to]);
    apply_register(&mut state, station_for(name, &from));
    state.apply_station_submitter_key(name, &a.to_address(), 0,
        Some((PublicKey::from_private_key(&key(55)).to_hex(), SubmitterClass::Device)), H).unwrap();
    let mut transfer = StationOwnerTransferPayload::new(
        name, a.to_address(), a.to_hex(), b.to_address(), b.to_hex(), 1, GUARD + 10,
    );
    transfer.sign_as_owner_with_domain(&id.chain_id, &id.network_id, &from);
    transfer.countersign_with_domain(&id.chain_id, &id.network_id, &to);
    let tx = owner_envelope(&transfer);
    let step = tx.station_owner_ledger_transition(GUARD).unwrap();
    state.precheck_station_owner_tx(&tx, GUARD, &id.chain_id, &id.network_id).unwrap();
    let mut control = state.clone();
    control.apply_transition(step.clone()).unwrap();
    assert_eq!(control.station_registry.get(name).unwrap().owner_address, b.to_address());
    assert!(control.station_submitter(name).is_none());
    apply_upgrade_tx(&mut state, first_upgrade_tx(&to, 56).0);
    assert_eq!(state.owner_upgrade_refusal(&tx, H), None);
    assert_eq!(state.owner_upgrade_refusal(&tx, GUARD), Some(OwnerUpgradeRefusal::UpgradedRecipient));
    assert_eq!(state.precheck_station_owner_tx(&tx, GUARD, &id.chain_id, &id.network_id),
        Err(StationOwnerTxRejection::Ledger(StationOwnerLedgerRefusal::UpgradedRecipient)));
    assert_inert(&state, step, GUARD);
    let filing = StationOwnerRecoveryFilingPayload::new(name, a.to_address(), b.to_address(), b.to_hex(), 1);
    assert_eq!(state.owner_upgrade_refusal(&owner_envelope(&filing), GUARD),
        Some(OwnerUpgradeRefusal::UpgradedRecipient));
    assert_inert(&state, StateTransition::ApplyStationOwnerRecoveryFiling {
        station_id: name.into(), from_owner_address: a.to_address(), to_owner_address: b.to_address(),
        recovery_nonce: 1, block_height: GUARD,
    }, GUARD);
    assert_eq!(state.apply_station_owner_recovery_filing(name, &a.to_address(), &b.to_address(), 1, GUARD),
        Err(StationOwnerLedgerRefusal::UpgradedRecipient));
}

#[test]
fn recovery_execution_rechecks_after_intervening_switch() {
    install_schedule();
    let from = key(57);
    let to = key(58);
    let a = PublicKey::from_private_key(&from).to_address();
    let b = PublicKey::from_private_key(&to).to_address();
    let name = "guard-recovery";
    let mut state = seeded_state(&[&from, &to]);
    // A pre-guard filing and switch are still possible on historical schedules.
    state.apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
        station: station_for(name, &from), block_height: H - 3,
    }).unwrap();
    state.apply_station_owner_action(name, &a, StationOwnerActionKind::ReportStolen, 0, H - 2).unwrap();
    state.apply_station_owner_recovery_filing(name, &a, &b, 1, H - 1).unwrap();
    let h = H - 1 + STATION_OWNER_RECOVERY_NOTICE_BLOCKS;
    let tx = owner_envelope(&StationOwnerRecoveryExecutePayload::new(name, 1));
    let step = tx.station_owner_ledger_transition(h).unwrap();
    let id = ChainIdentity::active();
    state.precheck_station_owner_tx(&tx, h, &id.chain_id, &id.network_id).unwrap();
    let mut control = state.clone();
    control.apply_transition(step.clone()).unwrap();
    assert_eq!(control.station_registry.get(name).unwrap().owner_address, b);
    assert_eq!(control.station_owner_ledger[name].owner_nonce, 2);
    assert!(control.station_owner_ledger[name].frozen.is_none());
    let (historical, signer) = first_upgrade_tx(&to, 59);
    apply_upgrade_tx(&mut state, historical);
    // A pre-guard upgraded recipient can rotate, but cannot become classical
    // again or execute a now-incompatible transfer of ownership.
    let (rotation, _) = rotation_tx(address_of(&to), &signer, 60, 1);
    assert_eq!(state.owner_upgrade_refusal(&rotation, GUARD), None);
    state.apply_transition(StateTransition::ProcessGovernanceTransaction {
        tx: rotation, current_block: GUARD,
    }).unwrap();
    assert_eq!(state.owner_upgrade_refusal(&tx, h), Some(OwnerUpgradeRefusal::UpgradedRecipient));
    assert_eq!(state.precheck_station_owner_tx(&tx, h, &id.chain_id, &id.network_id),
        Err(StationOwnerTxRejection::Ledger(StationOwnerLedgerRefusal::UpgradedRecipient)));
    assert_inert(&state, step, h);
    assert_eq!(state.apply_station_owner_recovery_execute(name, 1, h),
        Err(StationOwnerLedgerRefusal::UpgradedRecipient));
    assert_eq!(state.station_registry.get(name).unwrap().owner_address, a);
    assert!(state.station_owner_ledger[name].pending_recovery.is_some());
}

#[test]
fn active_wal_rejects_stale_owner_heights_before_any_write() {
    install_schedule();
    let alice = key(60);
    let station = station_for("guard-wal", &alice);
    let good = StateTransition::ApplyStationRegistrationWithOwnerConsent {
        station: station.clone(), block_height: GUARD,
    };
    let legacy = StateTransition::ApplyStationRegistration { station: station.clone() };
    let mut old = seeded_state(&[&alice]);
    old.apply_transitions_batch_at_height(H, [legacy.clone()]).unwrap();
    assert!(old.station_registry.get("guard-wal").is_some());
    let stale = [
        legacy,
        StateTransition::ApplyStationRegistrationWithOwnerConsent { station, block_height: H },
        StateTransition::ProcessGovernanceTransaction { tx: first_upgrade_tx(&alice, 61).0, current_block: H },
    ];
    for bad in stale {
        // Native WAL v2 stores transition JSON inside its binary frame.
        let bytes = serde_json::to_vec(&bad).unwrap();
        let decoded: StateTransition = serde_json::from_slice(&bytes).unwrap();
        for deferred in [true, false] {
            let mut state = seeded_state(&[&alice]);
            let steps = [good.clone(), decoded.clone()];
            let result = if deferred {
                state.apply_transitions_batch_at_height_deferring_root(GUARD, steps)
            } else {
                state.apply_transitions_batch_at_height(GUARD, steps)
            };
            assert!(result.is_err());
            assert!(state.station_registry.get("guard-wal").is_none());
            assert!(state.authorization_declarations.is_empty());
        }
    }
}

#[test]
fn guard_without_consent_keeps_legacy_bytes_until_activation() {
    // Isolate a schedule without the separate owner-consent feature.
    const CHILD: &str = "OWNER_GUARD_NO_CONSENT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact").arg(std::thread::current().name().unwrap())
            .arg("--nocapture").env(CHILD, "1").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stderr).contains("guard-only fixture completed"));
        return;
    }
    install_feature_schedule(FeatureSchedule::from_entries(vec![
        (ConsensusFeature::AccountAuthorizationDispatch.name().into(), 1),
        (ConsensusFeature::CryptoAgilityV1.name().into(), 1),
        (ConsensusFeature::PqHybridSigV1.name().into(), 1),
        (ConsensusFeature::StationOwnerUpgradeGuardV1.name().into(), GUARD),
    ]).unwrap());
    let alice = key(62);
    let mut state = seeded_state(&[&alice]);
    apply_upgrade_tx(&mut state, first_upgrade_tx(&alice, 63).0);
    let payload = StationRegistrationPayload::new(
        "guard-legacy", &PublicKey::from_private_key(&alice).to_address(), 0., 0., "fixture",
        DataQualityTier::Gold, ContributionProvenanceClass::Real,
    );
    let old = StateTransition::ApplyStationRegistration {
        station: Transaction::station_from_registration(&payload),
    };
    let before = Transaction::station_registration_transition(&payload, H);
    assert_eq!(serde_json::to_vec(&before).unwrap(), serde_json::to_vec(&old).unwrap());
    assert_eq!(bincode::serialize(&before).unwrap(), bincode::serialize(&old).unwrap());
    let mut reference = state.clone();
    reference.apply_transition(old).unwrap();
    let mut replay = state.clone();
    replay.apply_transitions_batch_at_height(H, [before]).unwrap();
    assert_eq!(reference.state_root, replay.state_root);
    assert!(replay.station_registry.get("guard-legacy").is_some());
    let after = Transaction::station_registration_transition(&payload, GUARD);
    assert!(matches!(&after, StateTransition::ApplyStationRegistrationWithOwnerConsent {
        block_height: GUARD, ..
    }));
    state.apply_transitions_batch_at_height(GUARD, [after]).unwrap();
    assert!(state.station_registry.get("guard-legacy").is_none());
    eprintln!("guard-only fixture completed");
}

#[test]
fn active_alias_check_matches_owner_binding_for_preexisting_declarations() {
    install_schedule();
    let alice = key(64);
    let mut state = seeded_state(&[&alice]);
    apply_upgrade_tx(&mut state, first_upgrade_tx(&alice, 65).0);
    let public = PublicKey::from_private_key(&alice);
    let spelling = format!("0x{}", public.to_address());
    assert!(wrfcoin_shared_protocol::blockchain::transaction::owner_address_bound_to_pubkey(
        &spelling, &public.to_hex(),
    ));
    assert!(state.refuse_classical_owner_after_upgrade(&spelling, H).is_ok());
    assert_eq!(state.refuse_classical_owner_after_upgrade(&spelling, GUARD),
        Err(StationOwnerLedgerRefusal::ClassicalOwnerKeyDisabledByUpgrade));
}

#[test]
fn guarded_owner_index_tracks_transfer_recovery_and_fork_replacement() {
    use wrfcoin_shared_protocol::blockchain::chain::ReorgPlan;
    use wrfcoin_shared_protocol::consensus::station_registrar::owner_address_bytes;
    install_schedule();
    let (a, b, c) = (key(80), key(81), key(82));
    let mut chain = Blockchain::default();
    chain.state = seeded_state(&[&a, &b, &c]);
    let check = |state: &State| {
        for account in [address_of(&a), address_of(&b), address_of(&c)] {
            let scan = state.station_registry.entries().any(|(_, station)| {
                owner_address_bytes(&station.owner_address).as_ref() == Some(account.as_bytes())
            });
            let pending = state.station_owner_ledger.values().any(|row| {
                row.pending_recovery.as_ref().is_some_and(|p| p.recovery_nonce == row.owner_nonce
                    && owner_address_bytes(&p.to_owner_address).as_ref() == Some(account.as_bytes()))
            });
            assert_eq!(state.first_owner_upgrade_refusal(&account, GUARD).is_some(), scan || pending);
        }
    };
    check(&chain.state);
    let station = "guard-index";
    chain.state.apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
        station: station_for(station, &a), block_height: GUARD,
    }).unwrap();
    check(&chain.state);
    chain.height = GUARD;
    let fork = chain.state.clone();
    let addr = |k: &PrivateKey| PublicKey::from_private_key(k).to_address();
    chain.state.apply_transition(StateTransition::ApplyStationOwnerTransfer {
        station_id: station.into(), from_owner_address: addr(&a), to_owner_address: addr(&b),
        transfer_nonce: 0, block_height: GUARD,
    }).unwrap();
    check(&chain.state);
    assert_eq!(chain.state.station_registry.get(station).unwrap().owner_address, addr(&b));
    chain.state.apply_station_owner_recovery_filing(station, &addr(&b), &addr(&c), 1, GUARD).unwrap();
    let h = GUARD + STATION_OWNER_RECOVERY_NOTICE_BLOCKS;
    assert!(chain.state.apply_station_owner_recovery_execute(station, 1, h - 1).is_err());
    check(&chain.state);
    chain.state.apply_station_owner_recovery_execute(station, 1, h).unwrap();
    assert_eq!(chain.state.station_registry.get(station).unwrap().owner_address, addr(&c));
    check(&chain.state);
    check(&fork);
    chain.execute_reorg(&ReorgPlan {
        fork_height: GUARD, fork_hash: Default::default(),
        blocks_to_revert: 0, blocks_to_apply: vec![],
    }, fork).unwrap();
    check(&chain.state);
    assert_eq!(chain.state.station_registry.get(station).unwrap().owner_address, addr(&a));
}

#[test]
fn guarded_owner_index_pool_rejects_before_proof_and_rechecks_after_transfer() {
    install_schedule();
    let (a, b) = (key(83), key(84));
    let mut parent = Blockchain::default();
    parent.height = GUARD - 1;
    parent.state = seeded_state(&[&a, &b]);
    apply_register(&mut parent.state, station_for("pool-index", &a));
    let mut pool = Mempool::new(&Config::default());
    let (tx, _) = first_upgrade_tx(&a, 85);
    let mut bad = tx.clone();
    let mut payload = bad.parse_tagged_key_upgrade_payload().unwrap();
    payload.new_key_pop_signature.clear();
    bad.data = Some(serde_json::to_string(&payload).unwrap());
    bad.set_id();
    for _ in 0..32 {
        let err = pool.add_owner_transaction(bad.clone(), &parent).unwrap_err();
        assert_eq!(err.to_string(), "SP_STATION_OWNER_UPGRADE_REFUSED");
    }
    assert_eq!(pool.size(), 0);
    parent.state.apply_station_owner_transfer(
        "pool-index", &address_of(&a).to_hex(), &address_of(&b).to_hex(), 0,
    ).unwrap();
    let err = pool.add_owner_transaction(bad, &parent).unwrap_err();
    assert_eq!(err.to_string(), "SP_TAGGED_KEY_UPGRADE_AUTHORIZATION");
    pool.add_owner_transaction(tx, &parent).unwrap();
}

#[test]
fn pending_recipient_blocks_first_switch_until_last_live_row_is_voided() {
    use wrfcoin_shared_protocol::blockchain::station_owner::{StationOwnerLedger, StationOwnerLedgerEntry};
    use std::collections::BTreeMap;
    install_schedule();
    let (a, b) = (key(90), key(91));
    let source = PublicKey::from_private_key(&a).to_address();
    let target = address_of(&b);
    let (upgrade, _) = first_upgrade_tx(&b, 92);
    let mut parent = Blockchain::default();
    parent.height = GUARD;
    parent.state = seeded_state(&[&a, &b]);
    let mut pool = Mempool::new(&Config::default());
    let held = |s: &State| s.first_owner_upgrade_refusal(&target, GUARD);
    let refusal = Some(OwnerUpgradeRefusal::StationOwner);
    assert_eq!(held(&parent.state), None); // prime both empty indexes
    for (name, recipient) in [
        ("one", target.to_hex()),
        ("two", format!("0xwrf{}", hex::encode_upper(target.as_bytes()))),
    ] {
        apply_register(&mut parent.state, station_for(name, &a));
        parent.state.apply_station_owner_recovery_filing(name, &source, &recipient, 0, GUARD).unwrap();
        assert_eq!(held(&parent.state), refusal);
    }
    assert_eq!(parent.state.owner_upgrade_refusal(&upgrade, H), None);
    assert_eq!(parent.state.owner_upgrade_refusal(&upgrade, GUARD), refusal);
    let err = pool.add_owner_transaction(upgrade.clone(), &parent).unwrap_err();
    assert_eq!(err.to_string(), "SP_STATION_OWNER_UPGRADE_REFUSED");
    let refused = StateTransition::ProcessGovernanceTransaction {
        tx: upgrade.clone(), current_block: GUARD + 1,
    };
    parent.state.recalculate_state_root();
    let before = parent.state.clone();
    let error = parent.state.apply_transition(refused.clone()).unwrap_err();
    assert!(error.to_string().contains("SP_STATION_OWNER_UPGRADE_REFUSED"));
    parent.state.recalculate_state_root();
    assert_eq!(before.state_root, parent.state.state_root);
    assert_eq!(before.station_owner_ledger, parent.state.station_owner_ledger);
    assert_eq!(before.authorization_declarations, parent.state.authorization_declarations);

    let bytes = bincode::serialize(&before.station_owner_ledger).unwrap();
    let map: BTreeMap<String, StationOwnerLedgerEntry> = bincode::deserialize(&bytes).unwrap();
    assert_eq!(bytes, bincode::serialize(&map).unwrap());
    assert_eq!(serde_json::to_vec(&before.station_owner_ledger).unwrap(), serde_json::to_vec(&map).unwrap());
    let restored: StationOwnerLedger = bincode::deserialize(&bytes).unwrap();
    assert_eq!(restored, before.station_owner_ledger);
    parent.state.station_owner_ledger = restored;
    assert_eq!(held(&parent.state), refusal);
    parent.state.apply_station_owner_recovery_cancel("one", &source, 0, GUARD + 1).unwrap();
    assert_eq!(held(&parent.state), refusal); // two remains
    let mut stale = parent.state.clone();
    stale.station_owner_ledger.get_mut("two").unwrap().owner_nonce += 1;
    assert_eq!(held(&stale), None);
    assert_eq!(held(&parent.state), refusal);
    parent.state.apply_transition(StateTransition::ApplyStationRegistrationV2 {
        station: station_for("two", &a), expected_nonce: 0, block_height: GUARD + 1,
    }).unwrap();
    assert_eq!(held(&parent.state), None);
    assert_eq!(held(&before), refusal);
    parent.height += 1;
    pool.add_owner_transaction(upgrade.clone(), &parent).unwrap();
    parent.state.apply_transition(StateTransition::ProcessGovernanceTransaction {
        tx: upgrade, current_block: GUARD + 2,
    }).unwrap();
    assert!(parent.state.classical_signing_disabled(&target, GUARD + 2));
}

#[test]
fn pending_recipient_execution_moves_hold_to_owner_until_transfer() {
    install_schedule();
    let (a, b, c) = (key(93), key(94), key(95));
    let mut state = seeded_state(&[&a, &b, &c]);
    let name = "recovery-fixture";
    let from = PublicKey::from_private_key(&a).to_address();
    let to = PublicKey::from_private_key(&b).to_address();
    apply_register(&mut state, station_for(name, &a));
    state.apply_station_owner_action(name, &from, StationOwnerActionKind::ReportStolen, 0, GUARD).unwrap();
    state.apply_station_owner_recovery_filing(name, &from, &to, 1, GUARD).unwrap();
    let h = GUARD + STATION_OWNER_RECOVERY_NOTICE_BLOCKS;
    let blocked = |s: &State| s.first_owner_upgrade_refusal(&address_of(&b), h).is_some();
    assert!(blocked(&state));
    assert!(state.apply_station_owner_recovery_cancel(name, &from, 1, h).is_err());
    assert!(state.apply_station_owner_recovery_execute(name, 1, h - 1).is_err());
    assert!(blocked(&state));
    assert!(state.station_owner_ledger[name].frozen.is_some());
    assert_eq!(state.station_owner_ledger[name].owner_nonce, 1);
    state.apply_station_owner_recovery_execute(name, 1, h).unwrap();
    assert!(blocked(&state));
    assert!(state.station_owner_ledger[name].pending_recovery.is_none());
    assert!(state.station_owner_ledger[name].frozen.is_none());
    assert_eq!(state.station_owner_ledger[name].owner_nonce, 2);
    state.apply_transition(StateTransition::ApplyStationOwnerTransfer {
        station_id: name.into(), from_owner_address: to,
        to_owner_address: PublicKey::from_private_key(&c).to_address(),
        transfer_nonce: 2, block_height: h + 1,
    }).unwrap();
    assert!(!blocked(&state));
    assert!(state.first_owner_upgrade_refusal(&address_of(&c), h + 1).is_some());
}
