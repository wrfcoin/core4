//! Block-construction, peer-replay, and reopened-WAL acceptance tests for
//! `station_owner_upgrade_guard_v1`. Uses real
//! `ProofOfPublishing::create_next_block`, real
//! `verify_launch_state_invariants`, real `Storage::persist_block` with actual
//! WAL transitions, and real `gate_then_load_state` replay.
//!
//! Run:
//!   cargo test --locked -p wrfcoin-native-chain --test owner_protect_block_wal

use std::sync::Arc;
use tokio::sync::RwLock;

use wrfcoin_native_chain::storage::{
    Storage, encode_checkpoint_archive_bytes, gate_then_load_state,
};
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, upgrade_current_auth_message_with_domain,
    upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationRegistrationPayload, Transaction, TransactionInput, TransactionOutput, TransactionType,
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
use wrfcoin_shared_protocol::station_registry::{ContributionProvenanceClass, DataQualityTier};

const H: u64 = 10;

fn install_schedule(guard_height: u64) {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 1),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
            (ConsensusFeature::StationOwnerConsent.name().to_string(), 1),
            (ConsensusFeature::StationOwnerActions.name().to_string(), 1),
            (ConsensusFeature::StationRegistrationNonce.name().to_string(), 1),
            (ConsensusFeature::StationOwnerUpgradeGuardV1.name().to_string(), guard_height),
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
    let ed = Arc::new(FixtureSigner::from_private_key(key(seed), "OP_BLK_ED"));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([seed; 32], "guard-blk-mldsa65"));
    HybridCompositeSigner::new(ed, pq).expect("hybrid signer")
}

fn first_upgrade_tx(classical: &PrivateKey, pq_seed: u8) -> Transaction {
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
            txid: hash_string(&format!("guard-blk-upg-{account}-{pq_seed}")),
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
    tx.data = Some(serde_json::to_string(&payload).expect("serialize"));
    tx.set_id();
    tx
}

fn station_reg_tx(station_id: &str, owner: &PrivateKey, gov: &PrivateKey) -> Transaction {
    let id = ChainIdentity::active();
    let mut payload = StationRegistrationPayload::new(
        station_id,
        &PublicKey::from_private_key(owner).to_address(),
        39.7392,
        -104.9903,
        "Ambient WS-5000",
        DataQualityTier::Gold,
        ContributionProvenanceClass::Real,
    );
    payload.sign_ownership_with_domain(&id.chain_id, &id.network_id, owner);
    Transaction::new_station_registration_with_domain(&id.chain_id, &id.network_id, payload, gov)
}

#[test]
fn step5_governance_before_launch_turns_on_at_h() {
    install_schedule(H);
    assert!(!governance_before_launch(H - 1));
    assert!(governance_before_launch(H));
    assert!(governance_before_launch(H + 1));
}

#[tokio::test]
async fn step4_step5_real_producer_peer_and_reopened_wal_agree_in_both_orders() {
    install_schedule(H);
    let gov = key(0x40);
    let alice = key(0x41);
    let bob = key(0x42);
    let miner = key(0x43);
    let alice_addr = address_of(&alice);
    let bob_addr = address_of(&bob);
    let miner_addr = address_of(&miner).to_hex();

    let mut roots = Vec::new();
    for reverse in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("wrfcoin.redb");
        let mut storage = Storage::open(&db_path, H - 1).expect("open storage");

        let mut chain = Blockchain::default();
        chain.height = H - 1;
        chain.state = State::new();
        for k in [&gov, &alice, &bob, &miner] {
            chain
                .state
                .accounts
                .insert(address_of(k), Account::new(Balance::new(1_000_000)));
        }
        chain.state.recalculate_state_root();
        let parent_chain = chain.clone();

        // Persist a real checkpoint at H - 1 so reopened replay starts here.
        let parent_block = wrfcoin_shared_protocol::blockchain::block::Block::new(
            1,
            chain.tip,
            vec![],
            1_765_000_000,
            H - 1,
        );
        let ckpt = encode_checkpoint_archive_bytes(&chain.state, H - 1).expect("encode checkpoint");
        storage
            .persist_block(parent_block, vec![], Some(ckpt))
            .await
            .expect("persist parent checkpoint");

        let upg = first_upgrade_tx(&alice, 0x51);
        let reg = station_reg_tx("st-order-race", &alice, &gov);
        let neighbor = first_upgrade_tx(&bob, 0x52);

        // Admit via the real parent-checked pool path (in either order).
        let mut mp = Mempool::new(&Config::default());
        let order = if reverse {
            vec![reg.clone(), neighbor.clone(), upg.clone()]
        } else {
            vec![upg.clone(), neighbor.clone(), reg.clone()]
        };
        for tx in order {
            let _ = mp.add_owner_transaction(tx, &parent_chain);
        }

        // Real producer block construction.
        let mut pop = ProofOfPublishing::new(1, 15, 0, 100);
        let chain_lock = Arc::new(RwLock::new(parent_chain.clone()));
        let mp_lock = Arc::new(RwLock::new(mp));
        let block = pop
            .create_next_block(Arc::clone(&chain_lock), mp_lock, &miner_addr)
            .await
            .expect("real producer create_next_block");

        // Peer invariant check on the received block against the parent chain.
        ProofOfPublishing::verify_launch_state_invariants(&parent_chain, &block)
            .expect("peer verify_launch_state_invariants");

        // Reconstruct and apply exact governance-before-launch transitions on peer state.
        let mut peer = parent_chain.state.clone();
        let gov_txs = peer.governance_transitions_for_block(
            &block.transactions,
            block.height,
            block.timestamp.timestamp(),
        );
        let mut wal_transitions = gov_txs.clone();
        peer.apply_transitions_batch_at_height(block.height, gov_txs)
            .expect("peer apply governance transitions");
        for tx in &block.transactions {
            if let Some(payload) = tx.parse_station_registration() {
                let step = StateTransition::ApplyStationRegistrationWithOwnerConsent {
                    station: Transaction::station_from_registration(&payload),
                    block_height: block.height,
                };
                if peer.owner_transition_refusal(&step, block.height).is_none() {
                    wal_transitions.push(step.clone());
                    peer.apply_transitions_batch_at_height(block.height, vec![step])
                        .expect("peer apply allowed registration");
                }
            }
        }
        peer.recalculate_state_root();
        let peer_root = peer.state_root;
        assert!(peer.classical_signing_disabled(&alice_addr, block.height));
        assert!(peer.classical_signing_disabled(&bob_addr, block.height));
        assert!(
            peer.station_registry.get("st-order-race").is_none(),
            "upgrade must win in both body orders"
        );
        roots.push(peer_root);

        // Persist the real block + non-empty WAL transitions and reopen via gated boot.
        storage
            .persist_block(block, wal_transitions, None)
            .await
            .expect("persist block with WAL");
        drop(storage);

        let reopened = Storage::open(&db_path, H - 1).expect("reopen storage");
        let (_, loaded) = gate_then_load_state(&reopened, |_| -> Result<(), String> {
            install_schedule(H);
            Ok(())
        })
        .expect("gated load");
        let replayed = loaded.expect("loaded blockchain").state;
        assert!(replayed.classical_signing_disabled(&alice_addr, H));
        assert!(replayed.classical_signing_disabled(&bob_addr, H));
        assert!(replayed.station_registry.get("st-order-race").is_none());
        assert_eq!(replayed.state_root, peer_root, "reopened WAL root must match peer");
    }

    assert_eq!(roots[0], roots[1], "both body orders must produce identical state root");
}
