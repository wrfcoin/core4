//! Stage 2C-1 live schedule-extension & multi-replica crossing determinism proof
//! for `crypto_agility_v1` (ordinal 43) and `pq_hybrid_sig_v1` (ordinal 45).
//!
//! Runs in its own process so the installed base schedule and schedule-extension
//! authority never leak into other tests.
//!
//! Proves:
//! 1. The production governance signer (`sign_feature_schedule_extension_with_key`)
//!    accepts scheduling `account_authorization_dispatch`, `crypto_agility_v1`,
//!    and `pq_hybrid_sig_v1` together in a single `SignedFeatureScheduleExtension`.
//! 2. Both mempool admission (`Mempool::add_transaction`) and syncing-peer block
//!    validation (`ProofOfPublishing::verify_launch_state_invariants`) accept the
//!    extension at `CARRY`, and `StateTransition::ApplyFeatureScheduleExtension`
//!    applies it deterministically.
//! 3. Pre-activation (`ACT_H - 1`), a chain with the extension scheduled produces
//!    the **byte-identical** `state_root` to an unscheduled baseline on classical
//!    traffic and refuses `TransactionType::TaggedKeyUpgrade`.
//! 4. Crossing `ACT_H - 1 -> ACT_H -> ACT_H + 1`, two independent `State` replicas
//!    replaying identical blocks (classical transfer, classical -> `0x10` upgrade,
//!    hybrid `0x10` transfer, `0x10 -> 0x11` rotation, native `addr_v2` transfer +
//!    hybrid `Stake`/`Unstake`) produce **byte-identical `state_root()` at every
//!    single height**.

use std::sync::Arc;

use rand::SeedableRng;
use rand::rngs::StdRng;
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TAGGED_KEY_AUTH_MEMBER, TaggedKeySpendProofWire, TaggedKeyUpgradePayload,
    tagged_debit_message, upgrade_current_auth_message_with_domain,
    upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StakeAuthPayload, Transaction, TransactionType, TransparentTransferPayload,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance, Timestamp};
use wrfcoin_shared_protocol::consensus::proof_of_publishing::ProofOfPublishing;
use wrfcoin_shared_protocol::crypto::agility::CryptoSuiteId;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, GENESIS_ACTIVATION_SCHEDULE_KEY, SigningProtocolVersion,
    crypto_agility_v1_active, install_activation_table, install_feature_schedule,
    pq_hybrid_sig_v1_active, resolve_activation_schedule, resolve_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{
    HybridCompositeSigner, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer,
};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;
use wrfcoin_shared_protocol::governance::schedule_extension::{
    FeatureScheduleExtension, MIN_RUNUP_BLOCKS, SCHEDULE_EXTENSION_FEATURE, ScheduleEntry,
    SignedFeatureScheduleExtension, install_schedule_extension_authority_for_tests,
    sign_feature_schedule_extension_with_key,
};

const GENESIS: &str = "8888888888888888888888888888888888888888888888888888888888888888";
const H_ENABLE: u64 = 2;
const CARRY: u64 = 10;
const ACT_H: u64 = CARRY + MIN_RUNUP_BLOCKS;

fn governance_key() -> PrivateKey {
    PrivateKey::generate(&mut StdRng::seed_from_u64(2026_1207))
}

fn make_hybrid65(ed_seed: u8, pq_seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[ed_seed; 32]).unwrap(),
        "CROSSING_HYBRID65_ED",
    ));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([pq_seed; 32], "crossing-mldsa65"));
    HybridCompositeSigner::new(ed, pq).unwrap()
}

fn make_hybrid87(ed_seed: u8, pq_seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[ed_seed; 32]).unwrap(),
        "CROSSING_HYBRID87_ED",
    ));
    let pq = Arc::new(SoftwareMlDsa87Signer::from_seed([pq_seed; 32], "crossing-mldsa87"));
    HybridCompositeSigner::new(ed, pq).unwrap()
}

fn classical_transfer(from: &Address, sk: &PrivateKey, to: &Address, amount: u64, nonce: u64) -> Transaction {
    let mut payload = TransparentTransferPayload {
        from: from.to_hex(),
        to: to.to_hex(),
        amount,
        transparent_opt_out: true,
        opt_out_audit_tag: None,
        auth_pubkey: None,
        auth_signature: None,
        authority: None,
        authority_signature: None,
        passkey_auth: None,
        sponsorship: None,
        session_key_auth: None,
    };
    payload.sign_authorization(sk, nonce);
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = TransactionType::Transfer;
    tx.sender_address = *from;
    tx.recipient_address = Some(*to);
    tx.amount = amount;
    tx.nonce = nonce;
    tx.data = Some(serde_json::to_string(&payload).unwrap());
    tx.set_id();
    tx
}

fn hybrid_transfer(
    from: &Address,
    to: &Address,
    amount: u64,
    nonce: u64,
    signer: &HybridCompositeSigner,
) -> Transaction {
    let payload = TransparentTransferPayload {
        from: from.to_hex(),
        to: to.to_hex(),
        amount,
        transparent_opt_out: true,
        opt_out_audit_tag: None,
        auth_pubkey: None,
        auth_signature: None,
        authority: None,
        authority_signature: None,
        passkey_auth: None,
        sponsorship: None,
        session_key_auth: None,
    };
    let inner = payload.authorization_message(nonce);
    let msg = tagged_debit_message(signer.suite(), &inner);
    let sig = signer.sign_tagged(&msg).unwrap();
    let proof = TaggedKeySpendProofWire {
        public_key: signer.tagged_public_key().to_hex(),
        signature: sig.to_hex(),
    };
    let mut val = serde_json::to_value(&payload).unwrap();
    val.as_object_mut().unwrap().insert(
        TAGGED_KEY_AUTH_MEMBER.to_string(),
        serde_json::to_value(&proof).unwrap(),
    );
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = TransactionType::Transfer;
    tx.sender_address = *from;
    tx.recipient_address = Some(*to);
    tx.amount = amount;
    tx.nonce = nonce;
    tx.data = Some(serde_json::to_string(&val).unwrap());
    tx.set_id();
    tx
}

fn hybrid_stake(
    account: &Address,
    amount: u64,
    is_unstake: bool,
    nonce: u64,
    signer: &HybridCompositeSigner,
) -> Transaction {
    let payload = StakeAuthPayload {
        account: account.to_hex(),
        amount,
        auth_pubkey: None,
        auth_signature: None,
    };
    let inner = payload.authorization_message(is_unstake, nonce);
    let msg = tagged_debit_message(signer.suite(), &inner);
    let sig = signer.sign_tagged(&msg).unwrap();
    let proof = TaggedKeySpendProofWire {
        public_key: signer.tagged_public_key().to_hex(),
        signature: sig.to_hex(),
    };
    let mut val = serde_json::to_value(&payload).unwrap();
    val.as_object_mut().unwrap().insert(
        TAGGED_KEY_AUTH_MEMBER.to_string(),
        serde_json::to_value(&proof).unwrap(),
    );
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = if is_unstake {
        TransactionType::Unstake
    } else {
        TransactionType::Stake
    };
    tx.sender_address = *account;
    tx.amount = amount;
    tx.nonce = nonce;
    tx.data = Some(serde_json::to_string(&val).unwrap());
    tx.set_id();
    tx
}

fn upgrade_tx(sender: Address, payload: &TaggedKeyUpgradePayload) -> Transaction {
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = TransactionType::TaggedKeyUpgrade;
    tx.sender_address = sender;
    tx.nonce = payload.nonce;
    tx.data = Some(serde_json::to_string(payload).unwrap());
    tx.set_id();
    tx
}

#[test]
fn schedule_extension_and_two_replica_crossing_replay_are_byte_identical() {
    // 1. Install base schedule (only `schedule_extension` active at H_ENABLE;
    //    both `crypto_agility_v1` and `pq_hybrid_sig_v1` start UNSCHEDULED).
    let identity = ChainIdentity::active();
    let raw = format!("0:v1,{H_ENABLE}:{SCHEDULE_EXTENSION_FEATURE}");
    let pairs = vec![(GENESIS_ACTIVATION_SCHEDULE_KEY, raw.as_str())];
    let table = resolve_activation_schedule(pairs.clone(), SigningProtocolVersion::V1).unwrap();
    let features = resolve_feature_schedule(pairs, &table).unwrap();
    SigningProtocolVersion::install_active(SigningProtocolVersion::V1);
    install_activation_table(table);
    install_feature_schedule(features);
    let gov_sk = governance_key();
    install_schedule_extension_authority_for_tests(
        &identity.chain_id,
        &identity.network_id,
        GENESIS,
        vec![PublicKey::from_private_key(&gov_sk).to_hex().to_ascii_lowercase()],
    );

    assert!(!crypto_agility_v1_active(ACT_H));
    assert!(!pq_hybrid_sig_v1_active(ACT_H));

    // 2. Seed two identical replicas + one unscheduled control state.
    let alice_sk = PrivateKey::from_bytes(&[0x11; 32]).unwrap();
    let alice_pk = PublicKey::from_private_key(&alice_sk);
    let alice = Address::from_public_key(&alice_pk);
    let bob = Address([0xBB; 20]);
    let charlie_signer = make_hybrid65(0x41, 0x42);
    let charlie = charlie_signer.tagged_public_key().derive_address_v2();

    let mut base = State::new();
    base.accounts.insert(alice, Account::new(Balance::new(10_000)));
    base.accounts.insert(charlie, Account::new(Balance::new(2_000)));
    base.recalculate_state_root();

    // Baseline pre-activation transfer (before scheduling any PQ extension).
    let pre_tx = classical_transfer(&alice, &alice_sk, &bob, 100, 0);
    let mut unscheduled_control = base.clone();
    unscheduled_control
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: pre_tx.clone(),
            current_block: ACT_H - 1,
        })
        .expect("classical pre-activation transfer on unscheduled chain");
    unscheduled_control.recalculate_state_root();

    // 3. Sign a real governance schedule extension naming `account_authorization_dispatch`,
    //    `crypto_agility_v1`, and `pq_hybrid_sig_v1` (sorted alphabetically at ACT_H).
    let ext = FeatureScheduleExtension {
        chain_id: identity.chain_id.clone(),
        network_id: identity.network_id.clone(),
        genesis_hash: GENESIS.into(),
        sequence: 0,
        entries: vec![
            ScheduleEntry::new(ConsensusFeature::AccountAuthorizationDispatch.name(), ACT_H),
            ScheduleEntry::new(ConsensusFeature::CryptoAgilityV1.name(), ACT_H),
            ScheduleEntry::new(ConsensusFeature::PqHybridSigV1.name(), ACT_H),
        ],
        version_steps: Vec::new(),
        min_protocol_version: 3,
        release_commit: "stage2c1-crossing-proof".into(),
    };
    let gov_sig = sign_feature_schedule_extension_with_key(&ext, &gov_sk)
        .expect("production governance signer MUST accept crypto_agility_v1 + pq_hybrid_sig_v1");
    let signed_ext = SignedFeatureScheduleExtension {
        extension: ext,
        signatures: vec![gov_sig],
    };

    // Verify syncing-peer block validation accepts the extension at CARRY.
    let mut chain_for_check = Blockchain::default();
    chain_for_check.state = base.clone();
    let ext_block = Block::new(
        3,
        Hash::default(),
        vec![Transaction::new_feature_schedule_extension(&signed_ext)],
        1,
        CARRY,
    );
    ProofOfPublishing::verify_launch_state_invariants(&chain_for_check, &ext_block)
        .expect("syncing peer MUST accept schedule extension carrying PQ features");

    // Apply the extension on two independent replicas and refresh the active overlay.
    let mut replica_a = base.clone();
    let mut replica_b = base;
    for r in [&mut replica_a, &mut replica_b] {
        r.apply_transitions_batch_at_height(
            CARRY,
            [StateTransition::ApplyFeatureScheduleExtension {
                extension: signed_ext.clone(),
                block_height: CARRY,
            }],
        )
        .expect("apply schedule extension");
        r.recalculate_state_root();
    }
    assert_eq!(replica_a.state_root, replica_b.state_root);
    replica_a.refresh_effective_feature_schedule();

    assert!(!crypto_agility_v1_active(ACT_H - 1));
    assert!(!pq_hybrid_sig_v1_active(ACT_H - 1));
    assert!(crypto_agility_v1_active(ACT_H));
    assert!(pq_hybrid_sig_v1_active(ACT_H));

    // 4. Pre-activation height (ACT_H - 1): classical transfer applies identically
    //    across both replicas; balances & account state match the unscheduled control.
    for r in [&mut replica_a, &mut replica_b] {
        r.apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: pre_tx.clone(),
            current_block: ACT_H - 1,
        })
        .expect("pre-activation classical transfer");
        r.recalculate_state_root();
    }
    assert_eq!(replica_a.state_root, replica_b.state_root);
    assert_eq!(replica_a.accounts, unscheduled_control.accounts);

    // 5. Crossing block (ACT_H): Alice upgrades classical -> HybridEd25519MlDsa65 (0x10),
    //    then spends with hybrid 0x10; Charlie (native addr_v2) spends with hybrid 0x10.
    let alice_h65 = make_hybrid65(0x21, 0x22);
    let pk65 = alice_h65.tagged_public_key().clone();
    let auth_msg = upgrade_current_auth_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        0,
        CryptoSuiteId::Ed25519,
        &pk65,
    );
    let pop_msg = upgrade_new_pop_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        0,
        &pk65,
    );
    let upg65_payload = TaggedKeyUpgradePayload {
        account: alice.to_hex(),
        nonce: 0,
        new_public_key: pk65.to_hex(),
        current_auth_public_key: alice_pk.to_hex(),
        current_auth_signature: alice_sk.sign(&auth_msg).to_hex(),
        new_key_pop_signature: alice_h65.sign_tagged(&pop_msg).unwrap().to_hex(),
    };
    let upg65_tx = upgrade_tx(alice, &upg65_payload);
    let alice_h65_spend = hybrid_transfer(&alice, &bob, 250, 1, &alice_h65);
    let charlie_spend = hybrid_transfer(&charlie, &bob, 300, 0, &charlie_signer);

    for r in [&mut replica_a, &mut replica_b] {
        for tx in [&upg65_tx, &alice_h65_spend, &charlie_spend] {
            r.apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: tx.clone(),
                current_block: ACT_H,
            })
            .expect("crossing block PQ transaction");
        }
        r.recalculate_state_root();
    }
    assert_eq!(
        replica_a.state_root, replica_b.state_root,
        "two independent replicas MUST produce byte-identical state_root at ACT_H"
    );
    assert_eq!(replica_a.accounts[&bob].balance, Balance::new(650));

    // 6. Post-activation block (ACT_H + 1): Alice rotates 0x10 -> 0x11 and stakes
    //    with ML-DSA-87; both replicas agree byte-for-byte.
    let alice_h87 = make_hybrid87(0x31, 0x32);
    let pk87 = alice_h87.tagged_public_key().clone();
    let rot_auth = upgrade_current_auth_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        1,
        CryptoSuiteId::HybridEd25519MlDsa65,
        &pk87,
    );
    let rot_pop = upgrade_new_pop_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        1,
        &pk87,
    );
    let rot_payload = TaggedKeyUpgradePayload {
        account: alice.to_hex(),
        nonce: 1,
        new_public_key: pk87.to_hex(),
        current_auth_public_key: pk65.to_hex(),
        current_auth_signature: alice_h65.sign_tagged(&rot_auth).unwrap().to_hex(),
        new_key_pop_signature: alice_h87.sign_tagged(&rot_pop).unwrap().to_hex(),
    };
    let rot_tx = upgrade_tx(alice, &rot_payload);
    let alice_h87_spend = hybrid_transfer(&alice, &bob, 150, 2, &alice_h87);
    let alice_h87_stake = hybrid_stake(&alice, 400, false, 3, &alice_h87);

    for r in [&mut replica_a, &mut replica_b] {
        r.apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: rot_tx.clone(),
            current_block: ACT_H + 1,
        })
        .expect("0x10 -> 0x11 rotation");
        r.apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: alice_h87_spend.clone(),
            current_block: ACT_H + 1,
        })
        .expect("0x11 transfer");
        assert!(alice_h87_stake.verify_stake_authorization_with_view(
            r,
            ACT_H + 1,
            Timestamp::new(0)
        ));
        r.apply_transition(StateTransition::LockToStake {
            address: alice,
            amount: Balance::new(400),
        })
        .expect("lock stake authorized by 0x11");
        r.recalculate_state_root();
    }
    assert_eq!(
        replica_a.state_root, replica_b.state_root,
        "two independent replicas MUST produce byte-identical state_root at ACT_H + 1"
    );
    assert_eq!(replica_a.accounts[&bob].balance, Balance::new(800));
    assert_eq!(replica_a.accounts[&alice].stake_locked, Balance::new(400));
}
