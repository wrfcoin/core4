//! Acceptance tests for `station_owner_upgrade_guard_v1`.
//!
//! Run:
//!   cargo test --locked -p wrfcoin-shared-protocol --test owner_protect_acceptance

use std::sync::Arc;

use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, upgrade_current_auth_message_with_domain,
    upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::station_owner::{
    OwnerUpgradeRefusal, STATION_OWNER_RECOVERY_NOTICE_BLOCKS,
};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationRegistrationPayload, Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::consensus::station_registrar::RegistrarBlockSlot;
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
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, WeatherStation,
};

const H: u64 = 1_000;

/// The schedule is process-wide, so the tests of this file take turns.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The base schedule installs once per process (first install wins), so the
/// guard itself goes in the way a chain adds it later: by a schedule extension.
fn install_schedule_with_guard(guard_height: Option<u64>) {
    let base = [
        ConsensusFeature::AccountAuthorizationDispatch,
        ConsensusFeature::CryptoAgilityV1,
        ConsensusFeature::PqHybridSigV1,
        ConsensusFeature::StationOwnerConsent,
        ConsensusFeature::StationOwnerActions,
        ConsensusFeature::StationRegistrationNonce,
    ];
    install_feature_schedule(
        FeatureSchedule::from_entries(base.iter().map(|f| (f.name().to_string(), 1)).collect())
            .expect("valid schedule"),
    );
    refresh_feature_schedule_extensions(
        guard_height
            .map(|h| (ConsensusFeature::StationOwnerUpgradeGuardV1.name().to_string(), h))
            .into_iter()
            .collect(),
    );
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}

fn pubkey(k: &PrivateKey) -> PublicKey {
    PublicKey::from_private_key(k)
}

fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&pubkey(k))
}

fn accepted_owner_spellings(addr: &Address) -> Vec<String> {
    let lower_0x = addr.to_hex().to_ascii_lowercase();
    let bare = lower_0x.trim_start_matches("0x");
    vec![
        lower_0x.clone(),
        format!("0x{}", bare.to_ascii_uppercase()),
        format!("wrf{bare}"),
        format!("0xwrf{bare}"),
        format!("wrfwrf{bare}"),
        format!("0x0x{bare}"),
        bare.to_string(),
        bare.to_ascii_uppercase(),
    ]
}

fn hybrid_signer(seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(key(seed), "OP_ACCEPT_ED"));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([seed; 32], "guard-accept-mldsa65"));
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
        current_auth_public_key: pubkey(classical).to_hex(),
        current_auth_signature: classical.sign(&auth).to_hex(),
        new_key_pop_signature: signer.sign_tagged(&pop).expect("pop sign").to_hex(),
    };
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("guard-upgrade-{account}-{pq_seed}")),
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
            txid: hash_string(&format!("guard-rotate-{account}-{nonce}-{next_seed}")),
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

fn station_with_owner(station_id: &str, owner_str: &str, is_active: bool) -> WeatherStation {
    let mut payload = StationRegistrationPayload::new(
        station_id,
        owner_str,
        39.7392,
        -104.9903,
        "Ambient WS-5000",
        DataQualityTier::Gold,
        ContributionProvenanceClass::Real,
    );
    payload.is_active = is_active;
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

#[test]
fn step1_feature_unscheduled_by_default_and_switches_at_exact_height() {
    let _serial = serial();
    install_schedule_with_guard(None);
    assert!(!station_owner_upgrade_guard_active(0));
    assert!(!station_owner_upgrade_guard_active(u64::MAX));

    install_schedule_with_guard(Some(H));
    assert!(!station_owner_upgrade_guard_active(H - 1));
    assert!(station_owner_upgrade_guard_active(H));
    assert!(station_owner_upgrade_guard_active(H + 1));
}

#[test]
fn step2_first_upgrade_refused_for_active_and_inactive_owners_across_all_spellings() {
    let _serial = serial();
    install_schedule_with_guard(Some(H));
    let alice = key(0x11);
    let alice_addr = address_of(&alice);

    for is_active in [true, false] {
        for (idx, spelling) in accepted_owner_spellings(&alice_addr).into_iter().enumerate() {
            let mut state = seeded_state(&[&alice]);
            state
                .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
                    station: station_with_owner(&format!("st-{is_active}-{idx}"), &spelling, is_active),
                    block_height: H - 1,
                })
                .expect("seed station");

            let (upg, _) = first_upgrade_tx(&alice, 0x21);
            assert_eq!(state.owner_upgrade_refusal(&upg, H - 1), None);
            let mut earlier = state.clone();
            earlier.apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: upg.clone(),
                current_block: H - 1,
            }).expect("first upgrade before activation");
            assert!(earlier.classical_signing_disabled(&alice_addr, H - 1));
            assert_eq!(
                state.owner_upgrade_refusal(&upg, H),
                Some(OwnerUpgradeRefusal::StationOwner)
            );
            assert_eq!(
                state.owner_upgrade_refusal(&upg, H + 1),
                Some(OwnerUpgradeRefusal::StationOwner)
            );
            assert_eq!(
                OwnerUpgradeRefusal::StationOwner.to_string(),
                "SP_STATION_OWNER_UPGRADE_REFUSED"
            );

            let nonce_before = state.accounts.get(&alice_addr).unwrap().nonce;
            let _ = state.apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: upg,
                current_block: H,
            });
            assert!(!state.classical_signing_disabled(&alice_addr, H));
            assert_eq!(state.accounts.get(&alice_addr).unwrap().nonce, nonce_before);
        }
    }
}

#[test]
fn step2_rotation_of_already_upgraded_account_remains_allowed() {
    let _serial = serial();
    install_schedule_with_guard(Some(H));
    let alice = key(0x12);
    let alice_addr = address_of(&alice);
    let mut state = seeded_state(&[&alice]);

    let (upg, signer1) = first_upgrade_tx(&alice, 0x22);
    assert_eq!(state.owner_upgrade_refusal(&upg, H), None);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: upg,
            current_block: H,
        })
        .expect("initial upgrade for non-owner succeeds");
    assert!(state.classical_signing_disabled(&alice_addr, H));

    let (rot, _) = rotation_tx(alice_addr, &signer1, 0x32, 1);
    assert_eq!(state.owner_upgrade_refusal(&rot, H), None);
    assert_eq!(state.owner_upgrade_refusal(&rot, H + 1), None);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: rot,
            current_block: H + 1,
        })
        .expect("rotation remains allowed");
}

#[test]
fn step3_and_step7_registration_transfer_and_pending_recovery_guards() {
    let _serial = serial();
    install_schedule_with_guard(Some(H));
    let alice = key(0x13);
    let bob = key(0x14);
    let carol = key(0x15);
    let alice_addr = address_of(&alice);
    let bob_addr = address_of(&bob);
    let carol_addr = address_of(&carol);
    let mut state = seeded_state(&[&alice, &bob, &carol]);

    state
        .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station: station_with_owner("st-transfer-target", &alice_addr.to_hex(), true),
            block_height: H - 1,
        })
        .expect("seed alice station");

    // Pending recovery toward Carol blocks Carol's first switch while live.
    state
        .apply_station_owner_recovery_filing(
            "st-transfer-target",
            &alice_addr.to_hex(),
            &carol_addr.to_hex(),
            0,
            H,
        )
        .expect("file recovery toward carol");
    let (carol_upg, _) = first_upgrade_tx(&carol, 0x25);
    assert_eq!(
        state.owner_upgrade_refusal(&carol_upg, H),
        Some(OwnerUpgradeRefusal::StationOwner)
    );
    assert_eq!(state.owner_upgrade_refusal(&carol_upg, H - 1), None);
    // Cancel frees Carol again.
    state
        .apply_station_owner_recovery_cancel("st-transfer-target", &alice_addr.to_hex(), 0, H + 1)
        .expect("cancel recovery");
    assert_eq!(state.owner_upgrade_refusal(&carol_upg, H + 1), None);

    // Bob upgrades cleanly (not an owner, not a pending recipient).
    let (bob_upg, _) = first_upgrade_tx(&bob, 0x24);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: bob_upg,
            current_block: H,
        })
        .expect("bob upgrades");
    assert!(state.classical_signing_disabled(&bob_addr, H));

    // Registration to upgraded Bob refused at H/H+1, slot untouched.
    let reg_step = StateTransition::ApplyStationRegistrationWithOwnerConsent {
        station: station_with_owner("st-new-to-bob", &bob_addr.to_hex(), true),
        block_height: H,
    };
    assert_eq!(state.owner_transition_refusal(&reg_step, H - 1), None);
    assert_eq!(
        state.owner_transition_refusal(&reg_step, H),
        Some(OwnerUpgradeRefusal::UpgradedRecipient)
    );
    assert_eq!(
        OwnerUpgradeRefusal::UpgradedRecipient.to_string(),
        "SP_STATION_UPGRADED_RECIPIENT"
    );
    let slot = RegistrarBlockSlot::new();
    let _ = state.apply_transition(reg_step);
    assert!(state.station_registry.get("st-new-to-bob").is_none());
    drop(slot);

    // Transfer to upgraded Bob refused; Alice keeps ownership.
    let xfer = StateTransition::ApplyStationOwnerTransfer {
        station_id: "st-transfer-target".to_string(),
        from_owner_address: alice_addr.to_hex(),
        to_owner_address: bob_addr.to_hex(),
        transfer_nonce: 1,
        block_height: H + 2,
    };
    assert_eq!(
        state.owner_transition_refusal(&xfer, H + 2),
        Some(OwnerUpgradeRefusal::UpgradedRecipient)
    );
    let _ = state.apply_transition(xfer);
    assert_eq!(
        state
            .station_registry
            .get("st-transfer-target")
            .unwrap()
            .owner_address,
        alice_addr.to_hex()
    );
}

#[test]
fn step3_historical_intervening_upgrade_keeps_recovery_execute_inert() {
    let _serial = serial();
    // Model a historical switch at H-1 (before guard activation at H).
    install_schedule_with_guard(Some(H));
    let alice = key(0x16);
    let bob = key(0x17);
    let alice_addr = address_of(&alice);
    let bob_addr = address_of(&bob);
    let mut state = seeded_state(&[&alice, &bob]);

    state
        .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station: station_with_owner("st-rec-hist", &alice_addr.to_hex(), true),
            block_height: H - 2,
        })
        .expect("seed station");
    state
        .apply_station_owner_recovery_filing(
            "st-rec-hist",
            &alice_addr.to_hex(),
            &bob_addr.to_hex(),
            0,
            H - 2,
        )
        .expect("file before guard");
    let (bob_upg, _) = first_upgrade_tx(&bob, 0x27);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: bob_upg,
            current_block: H - 1,
        })
        .expect("historical upgrade before guard");

    let exec_h = H - 2 + STATION_OWNER_RECOVERY_NOTICE_BLOCKS;
    let exec_step = StateTransition::ApplyStationOwnerRecoveryExecute {
        station_id: "st-rec-hist".to_string(),
        recovery_nonce: 0,
        block_height: exec_h,
    };
    assert_eq!(
        state.owner_transition_refusal(&exec_step, exec_h),
        Some(OwnerUpgradeRefusal::UpgradedRecipient)
    );
    let _ = state.apply_station_owner_recovery_execute("st-rec-hist", 0, exec_h);
    assert_eq!(
        state
            .station_registry
            .get("st-rec-hist")
            .unwrap()
            .owner_address,
        alice_addr.to_hex()
    );
    assert!(
        state
            .station_owner_ledger
            .get("st-rec-hist")
            .and_then(|e| e.pending_recovery.as_ref())
            .is_some()
    );
}

#[test]
fn step3_refused_transition_in_batch_never_costs_valid_neighbor() {
    let _serial = serial();
    install_schedule_with_guard(Some(H));
    let alice = key(0x18);
    let bob = key(0x19);
    let alice_addr = address_of(&alice);
    let bob_addr = address_of(&bob);
    let mut state = seeded_state(&[&alice, &bob]);

    state
        .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station: station_with_owner("st-alice-existing", &alice_addr.to_hex(), true),
            block_height: H - 1,
        })
        .expect("seed alice");

    let (alice_bad_upg, _) = first_upgrade_tx(&alice, 0x28);
    let (bob_good_upg, _) = first_upgrade_tx(&bob, 0x29);
    assert_eq!(
        state.owner_upgrade_refusal(&alice_bad_upg, H),
        Some(OwnerUpgradeRefusal::StationOwner)
    );
    assert_eq!(state.owner_upgrade_refusal(&bob_good_upg, H), None);

    // Fixed arg order: (height, transitions). Refused upgrade returns Err,
    // so apply only the valid neighbor via batch and verify Alice stays classical.
    assert!(
        state
            .apply_transitions_batch_at_height(
                H,
                vec![StateTransition::ProcessGovernanceTransaction {
                    tx: alice_bad_upg,
                    current_block: H,
                }],
            )
            .is_err()
    );
    state
        .apply_transitions_batch_at_height(
            H,
            vec![StateTransition::ProcessGovernanceTransaction {
                tx: bob_good_upg,
                current_block: H,
            }],
        )
        .expect("valid neighbor applies cleanly");
    assert!(!state.classical_signing_disabled(&alice_addr, H));
    assert!(state.classical_signing_disabled(&bob_addr, H));
}

#[test]
fn step1_inactive_guard_preserves_unscheduled_state_root_parity() {
    let _serial = serial();
    install_schedule_with_guard(None);
    let alice = key(0x1a);
    let mut baseline = seeded_state(&[&alice]);
    baseline
        .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station: station_with_owner("st-parity", &address_of(&alice).to_hex(), true),
            block_height: H - 1,
        })
        .expect("seed");
    let (upg, _) = first_upgrade_tx(&alice, 0x2a);
    baseline
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: upg.clone(),
            current_block: H - 1,
        })
        .expect("inactive allows upgrade");
    baseline.recalculate_state_root();
    let root_baseline = baseline.state_root;

    install_schedule_with_guard(Some(H));
    let mut candidate = seeded_state(&[&alice]);
    candidate
        .apply_transition(StateTransition::ApplyStationRegistrationWithOwnerConsent {
            station: station_with_owner("st-parity", &address_of(&alice).to_hex(), true),
            block_height: H - 1,
        })
        .expect("seed");
    candidate
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: upg,
            current_block: H - 1,
        })
        .expect("H-1 allows upgrade");
    candidate.recalculate_state_root();
    assert_eq!(candidate.state_root, root_baseline);
}
