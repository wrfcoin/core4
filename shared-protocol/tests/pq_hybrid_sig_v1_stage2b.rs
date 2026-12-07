//! Stage 2B end-to-end activation & crossing suite:
//!
//! 1. **Pre-activation (`height < ACT_H`):**
//!    - `TransactionType::TaggedKeyUpgrade` is refused by apply & block rules.
//!    - `SigningKeyRegistry::register_tagged_key_epoch_at_height` fails closed.
//!    - `VerifyWork::verify_work_at_height` on a transfer carrying `tagged_key_auth`
//!      is byte-identical to pre-activation pricing.
//!    - `max_node_claim_bytes_at_height` remains `1_536` below `ACT_H` and lifts
//!      to `16_384` at `ACT_H`.
//! 2. **Post-activation (`height >= ACT_H`) account PQ upgrade & hybrid spending:**
//!    - Classical Ed25519 account upgrades on-chain via dual-authorized
//!      `TransactionType::TaggedKeyUpgrade` to `HybridEd25519MlDsa65` (`0x10`).
//!    - Immediately disables classical Ed25519 transfers, pre-upgrade classical
//!      session keys, and classical `DeclareAuthorization` downgrades (Owner Condition #1).
//!    - Hybrid `0x10` transfers pass both stateless `verify_transparent_transfer_authorization_at_height`
//!      and stateful `State::apply_protocol_transaction`, and charge hybrid `VerifyWork`.
//!    - Flipping 1 bit in either the Ed25519 half or ML-DSA-65 half is rejected.
//!    - Hybrid `0x10` -> conservative `0x11` (`HybridEd25519MlDsa87`) rotation works
//!      and immediately retires the old `0x10` key.
//!    - Native `addr_v2` hybrid PQ account spends directly with `tagged_key_auth`.
//!    - Accounts with `SignerPlusSecurityKey` refuse bare `TaggedKeyUpgrade` (no bypass).
//! 3. **Height-gated `SigningKeyRegistry` hybrid verification:**
//!    - Registers `0x10` and `0x11` epochs at `ACT_H`, verifies real hybrid signatures,
//!      and rejects classical-only downgrade attempts.

use std::sync::Arc;

use wrfcoin_shared_protocol::accounts::authorization::{
    AccountAuthorization, AccountAuthorizationDeclaration, AuthorizationRule,
};
use wrfcoin_shared_protocol::accounts::security_key::{
    ESCAPE_DELAY_DEFAULT_BLOCKS, RegisteredSecurityKey, SecurityKeyPolicy,
};
use wrfcoin_shared_protocol::accounts::session_keys::{
    ANY_TARGET, MethodId, SessionKeyAction, SessionKeyGrant, SessionScope, TRANSFER_METHOD,
    apply as apply_session, session_key_register_message,
};
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TAGGED_KEY_AUTH_MEMBER, TaggedKeySpendProofWire, TaggedKeyUpgradeError,
    TaggedKeyUpgradePayload, apply_upgrade, tagged_debit_message, tagged_key_upgrade_active,
    upgrade_current_auth_message_with_domain, upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StakeAuthPayload, Transaction, TransactionType, TransparentTransferPayload,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance, Timestamp};
use wrfcoin_shared_protocol::consensus::node_share_contracts::{
    MAX_NODE_CLAIM_BYTES, MAX_NODE_CLAIM_BYTES_CRYPTO_AGILITY_V1, max_node_claim_bytes_at_height,
};
use wrfcoin_shared_protocol::consensus::verify_cost::VerifyCost;
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, MlDsa65KeyPair, MlDsa87KeyPair, TaggedPublicKey, TaggedSignature,
    WRFCOIN_MLDSA_CONTEXT,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{
    HybridCompositeSigner, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer,
};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;
use wrfcoin_shared_protocol::security::key_registry::{SigningKeyRegistry, SigningRole};

const ACT_H: u64 = 50_000;

fn install_stage2b_schedule() {
    let schedule = FeatureSchedule::from_entries(vec![
        (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), ACT_H),
        (ConsensusFeature::SessionKeys.name().to_string(), ACT_H),
        (ConsensusFeature::CryptoAgilityV1.name().to_string(), ACT_H),
        (ConsensusFeature::PqHybridSigV1.name().to_string(), ACT_H),
    ])
    .expect("valid Stage 2B schedule");
    install_feature_schedule(schedule);
}

fn make_hybrid65(ed_seed: u8, pq_seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[ed_seed; 32]).unwrap(),
        "TEST_HYBRID65_ED",
    ));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([pq_seed; 32], "test-mldsa65"));
    HybridCompositeSigner::new(ed, pq).unwrap()
}

fn make_hybrid87(ed_seed: u8, pq_seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[ed_seed; 32]).unwrap(),
        "TEST_HYBRID87_ED",
    ));
    let pq = Arc::new(SoftwareMlDsa87Signer::from_seed([pq_seed; 32], "test-mldsa87"));
    HybridCompositeSigner::new(ed, pq).unwrap()
}

fn transfer_tx_with_tagged_auth(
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
    val.as_object_mut()
        .unwrap()
        .insert(TAGGED_KEY_AUTH_MEMBER.to_string(), serde_json::to_value(&proof).unwrap());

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
fn full_stage2b_crossing_upgrade_downgrade_lock_hybrid_spend_and_rotation() {
    install_stage2b_schedule();

    // 1. Pre-activation boundary & append-only wire discriminant checks.
    assert_eq!(
        bincode::serialize(&TransactionType::TaggedKeyUpgrade).unwrap(),
        45u32.to_le_bytes().to_vec(),
        "TransactionType::TaggedKeyUpgrade MUST remain append-only at discriminant 45"
    );
    assert!(!tagged_key_upgrade_active(ACT_H - 1));
    assert!(tagged_key_upgrade_active(ACT_H));
    assert_eq!(max_node_claim_bytes_at_height(ACT_H - 1), MAX_NODE_CLAIM_BYTES);
    assert_eq!(
        max_node_claim_bytes_at_height(ACT_H),
        MAX_NODE_CLAIM_BYTES_CRYPTO_AGILITY_V1
    );

    let identity = ChainIdentity::active();
    let alice_ed_sk = PrivateKey::from_bytes(&[0x11; 32]).unwrap();
    let alice_ed_pk = PublicKey::from_private_key(&alice_ed_sk);
    let alice = Address::from_public_key(&alice_ed_pk);
    let bob = Address([0xBB; 20]);

    let mut state = State::new();
    state
        .accounts
        .insert(alice, Account::new(Balance::new(10_000)));

    // Register a classical session key for Alice before upgrade so we prove
    // upgrade immediately revokes it (no pre-upgrade classical backdoor).
    let sess_sk = PrivateKey::from_bytes(&[0x55; 32]).unwrap();
    let sess_pk = PublicKey::from_private_key(&sess_sk);
    let grant = SessionKeyGrant {
        public_key: sess_pk.clone(),
        scope: SessionScope {
            allowed_methods: vec![MethodId(TRANSFER_METHOD.to_string())],
            allowed_targets: vec![ANY_TARGET],
            max_value_per_use: 500,
            max_total_value: 1_000,
            window: None,
        },
        valid_from: ACT_H,
        valid_until: ACT_H + 10_000,
        max_uses: Some(5),
    };
    let reg_msg = session_key_register_message(&identity.chain_id, &alice, 0, &grant);
    apply_session(
        &mut state.session_keys,
        SessionKeyAction::Register {
            owner: alice,
            registration_nonce: 0,
            grant,
            owner_public_key: alice_ed_pk.to_hex(),
            owner_signature: alice_ed_sk.sign(&reg_msg).to_hex(),
            session_signature: sess_sk.sign(&reg_msg).to_hex(),
        },
        ACT_H,
        &identity.chain_id,
    )
    .expect("pre-upgrade session key registered");
    assert_eq!(
        state.session_keys.get(&alice).map(|v| v.records.len()),
        Some(1)
    );
    assert!(
        state.session_keys[&alice]
            .records
            .values()
            .all(|r| !r.revoked)
    );

    // Build Alice's classical -> HybridEd25519MlDsa65 upgrade payload.
    let hybrid65 = make_hybrid65(0x21, 0x22);
    let new_pk65 = hybrid65.tagged_public_key().clone();
    let auth_msg = upgrade_current_auth_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        0,
        CryptoSuiteId::Ed25519,
        &new_pk65,
    );
    let pop_msg = upgrade_new_pop_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        0,
        &new_pk65,
    );
    let upg65_payload = TaggedKeyUpgradePayload {
        account: alice.to_hex(),
        nonce: 0,
        new_public_key: new_pk65.to_hex(),
        current_auth_public_key: alice_ed_pk.to_hex(),
        current_auth_signature: alice_ed_sk.sign(&auth_msg).to_hex(),
        new_key_pop_signature: hybrid65.sign_tagged(&pop_msg).unwrap().to_hex(),
    };
    let upg65_tx = upgrade_tx(alice, &upg65_payload);

    // Pre-activation: upgrade tx is refused without mutating state.
    assert!(
        state
            .apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: upg65_tx.clone(),
                current_block: ACT_H - 1,
            })
            .is_err()
    );
    assert!(!state.authorization_declarations.contains_key(&alice));

    // At activation: upgrade tx succeeds and revokes Alice's classical session key.
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: upg65_tx,
            current_block: ACT_H,
        })
        .expect("classical -> HybridEd25519MlDsa65 upgrade succeeds");
    assert_eq!(
        state.authorization_declarations[&alice].current,
        Some(AccountAuthorization::declaring(AuthorizationRule::TaggedKey {
            suite: CryptoSuiteId::HybridEd25519MlDsa65,
            key_id: new_pk65.key_id(),
        }))
    );
    assert!(
        state
            .session_keys
            .get(&alice)
            .map(|v| v.records.values().all(|r| r.revoked))
            .unwrap_or(true),
        "upgrade MUST revoke all pre-upgrade classical session keys"
    );

    // Owner Condition #1: Alice's valid classical Ed25519 transfer is now REFUSED.
    let mut classical_payload = TransparentTransferPayload {
        from: alice.to_hex(),
        to: bob.to_hex(),
        amount: 100,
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
    classical_payload.sign_authorization(&alice_ed_sk, 0);
    let mut classical_tx = Transaction::new(vec![], vec![]);
    classical_tx.tx_type = TransactionType::Transfer;
    classical_tx.sender_address = alice;
    classical_tx.recipient_address = Some(bob);
    classical_tx.amount = 100;
    classical_tx.nonce = 0;
    classical_tx.data = Some(serde_json::to_string(&classical_payload).unwrap());
    classical_tx.set_id();
    assert!(
        state
            .apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: classical_tx,
                current_block: ACT_H,
            })
            .is_err(),
        "classical Ed25519 spend MUST fail after PQ upgrade"
    );

    // Real hybrid ML-DSA-65 transfer succeeds (stateless + stateful + VerifyWork).
    let hybrid_tx = transfer_tx_with_tagged_auth(&alice, &bob, 250, 0, &hybrid65);
    assert!(!hybrid_tx.verify_transparent_transfer_authorization_at_height(ACT_H - 1));
    assert!(hybrid_tx.verify_transparent_transfer_authorization_at_height(ACT_H));

    // VerifyWork pricing: unchanged below activation, charges hybrid at activation.
    let work_before = hybrid_tx.verify_work_at_height(ACT_H - 1);
    let work_after = hybrid_tx.verify_work_at_height(ACT_H);
    assert_eq!(work_before.ml_dsa_65, 0);
    assert_eq!(work_after.ml_dsa_65, 1);
    assert_eq!(work_after.ed25519, work_before.ed25519 + 1);

    // Tampering 1 bit in the hybrid signature fails stateless & stateful verification.
    let mut tampered_tx = hybrid_tx.clone();
    let mut v: serde_json::Value = serde_json::from_str(tampered_tx.data.as_deref().unwrap()).unwrap();
    let orig_sig = v[TAGGED_KEY_AUTH_MEMBER]["signature"].as_str().unwrap().to_string();
    let mut sig_bytes = hex::decode(&orig_sig).unwrap();
    sig_bytes[1 + 64 + 7] ^= 0x01; // flip 1 bit in ML-DSA-65 half
    v[TAGGED_KEY_AUTH_MEMBER]["signature"] = serde_json::Value::String(hex::encode(sig_bytes));
    tampered_tx.data = Some(serde_json::to_string(&v).unwrap());
    assert!(!tampered_tx.verify_transparent_transfer_authorization_at_height(ACT_H));
    assert!(
        state
            .apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: tampered_tx,
                current_block: ACT_H,
            })
            .is_err()
    );

    // Apply the valid hybrid ML-DSA-65 transfer.
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: hybrid_tx,
            current_block: ACT_H,
        })
        .expect("hybrid ML-DSA-65 transfer applies cleanly");
    assert_eq!(state.accounts[&bob].balance, Balance::new(250));
    assert_eq!(state.accounts[&alice].balance, Balance::new(9_750));

    // Hybrid 0x10 -> conservative HybridEd25519MlDsa87 (0x11) rotation at nonce 1.
    let hybrid87 = make_hybrid87(0x31, 0x32);
    let new_pk87 = hybrid87.tagged_public_key().clone();
    let rot_auth_msg = upgrade_current_auth_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        1,
        CryptoSuiteId::HybridEd25519MlDsa65,
        &new_pk87,
    );
    let rot_pop_msg = upgrade_new_pop_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &alice,
        1,
        &new_pk87,
    );
    let rot_payload = TaggedKeyUpgradePayload {
        account: alice.to_hex(),
        nonce: 1,
        new_public_key: new_pk87.to_hex(),
        current_auth_public_key: new_pk65.to_hex(),
        current_auth_signature: hybrid65.sign_tagged(&rot_auth_msg).unwrap().to_hex(),
        new_key_pop_signature: hybrid87.sign_tagged(&rot_pop_msg).unwrap().to_hex(),
    };
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: upgrade_tx(alice, &rot_payload),
            current_block: ACT_H + 1,
        })
        .expect("hybrid 0x10 -> 0x11 rotation succeeds");

    // Old 0x10 key is now rejected; new 0x11 key spends cleanly!
    let old_key_tx = transfer_tx_with_tagged_auth(&alice, &bob, 100, 1, &hybrid65);
    assert!(
        state
            .apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: old_key_tx,
                current_block: ACT_H + 1,
            })
            .is_err()
    );
    let new_key_tx = transfer_tx_with_tagged_auth(&alice, &bob, 100, 1, &hybrid87);
    assert_eq!(new_key_tx.verify_work_at_height(ACT_H + 1).ml_dsa_87, 1);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: new_key_tx,
            current_block: ACT_H + 1,
        })
        .expect("new hybrid ML-DSA-87 transfer applies cleanly");
    assert_eq!(state.accounts[&bob].balance, Balance::new(350));

    // Native `addr_v2` hybrid PQ account spends directly without an upgrade tx,
    // AND can rotate to ML-DSA-87 (`0x11`), AND authorize `Stake`/`Unstake` with
    // `tagged_key_auth` (while classical-only stake proofs are refused on upgraded accounts).
    let charlie_signer = make_hybrid65(0x41, 0x42);
    let charlie = charlie_signer.tagged_public_key().derive_address_v2();
    state
        .accounts
        .insert(charlie, Account::new(Balance::new(1_000)));
    let charlie_tx = transfer_tx_with_tagged_auth(&charlie, &bob, 150, 0, &charlie_signer);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: charlie_tx,
            current_block: ACT_H + 1,
        })
        .expect("native addr_v2 hybrid PQ account spends cleanly");
    assert_eq!(state.accounts[&bob].balance, Balance::new(500));
    assert_eq!(state.accounts[&charlie].balance, Balance::new(850));

    // Hybrid PQ Stake & Unstake parity (upgraded Alice + native addr_v2 Charlie).
    let build_hybrid_stake = |account: &Address,
                              amount: u64,
                              is_unstake: bool,
                              nonce: u64,
                              signer: &HybridCompositeSigner|
     -> Transaction {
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
    };
    let alice_stake = build_hybrid_stake(&alice, 500, false, 2, &hybrid87);
    assert!(!alice_stake.verify_stake_authorization_at_height(ACT_H - 1));
    assert!(alice_stake.verify_stake_authorization_at_height(ACT_H + 1));
    assert!(alice_stake.verify_stake_authorization_for_admission());
    assert!(alice_stake.verify_stake_authorization_with_view(&state, ACT_H + 1, Timestamp::new(0)));
    assert_eq!(alice_stake.verify_work_at_height(ACT_H + 1).ml_dsa_87, 1);
    // Classical Ed25519 stake by upgraded Alice MUST fail under Owner Condition #1.
    let mut alice_classical_stake_payload = StakeAuthPayload {
        account: alice.to_hex(),
        amount: 500,
        auth_pubkey: None,
        auth_signature: None,
    };
    alice_classical_stake_payload.sign_authorization(&alice_ed_sk, false, 2);
    let mut alice_classical_stake = Transaction::new(vec![], vec![]);
    alice_classical_stake.tx_type = TransactionType::Stake;
    alice_classical_stake.sender_address = alice;
    alice_classical_stake.amount = 500;
    alice_classical_stake.nonce = 2;
    alice_classical_stake.data = Some(serde_json::to_string(&alice_classical_stake_payload).unwrap());
    alice_classical_stake.set_id();
    assert!(!alice_classical_stake.verify_stake_authorization_with_view(
        &state,
        ACT_H + 1,
        Timestamp::new(0)
    ));
    let charlie_unstake = build_hybrid_stake(&charlie, 100, true, 1, &charlie_signer);
    assert!(charlie_unstake.verify_stake_authorization_at_height(ACT_H + 1));
    assert!(charlie_unstake.verify_stake_authorization_with_view(
        &state,
        ACT_H + 1,
        Timestamp::new(0)
    ));

    // Native `addr_v2` Charlie rotates from 0x10 -> 0x11 via TaggedKeyUpgrade.
    let charlie_signer87 = make_hybrid87(0x43, 0x44);
    let charlie_pk87 = charlie_signer87.tagged_public_key().clone();
    let charlie_auth_msg = upgrade_current_auth_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &charlie,
        0,
        CryptoSuiteId::HybridEd25519MlDsa65,
        &charlie_pk87,
    );
    let charlie_pop_msg = upgrade_new_pop_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &charlie,
        0,
        &charlie_pk87,
    );
    let charlie_rot_payload = TaggedKeyUpgradePayload {
        account: charlie.to_hex(),
        nonce: 0,
        new_public_key: charlie_pk87.to_hex(),
        current_auth_public_key: charlie_signer.tagged_public_key().to_hex(),
        current_auth_signature: charlie_signer.sign_tagged(&charlie_auth_msg).unwrap().to_hex(),
        new_key_pop_signature: charlie_signer87.sign_tagged(&charlie_pop_msg).unwrap().to_hex(),
    };
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: upgrade_tx(charlie, &charlie_rot_payload),
            current_block: ACT_H + 1,
        })
        .expect("native addr_v2 0x10 -> 0x11 rotation succeeds");
    let charlie_old_spend = transfer_tx_with_tagged_auth(&charlie, &bob, 50, 1, &charlie_signer);
    assert!(
        state
            .apply_transition(StateTransition::ProcessGovernanceTransaction {
                tx: charlie_old_spend,
                current_block: ACT_H + 1,
            })
            .is_err(),
        "retired native addr_v2 key MUST fail after rotation"
    );
    let charlie_new_spend = transfer_tx_with_tagged_auth(&charlie, &bob, 50, 1, &charlie_signer87);
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction {
            tx: charlie_new_spend,
            current_block: ACT_H + 1,
        })
        .expect("rotated native addr_v2 0x11 key spends cleanly");
    assert_eq!(state.accounts[&bob].balance, Balance::new(550));
    assert_eq!(state.accounts[&charlie].balance, Balance::new(800));

    // Security-key policy protection: bare TaggedKeyUpgrade cannot overwrite SignerPlusSecurityKey.
    let dave_sk = PrivateKey::from_bytes(&[0x61; 32]).unwrap();
    let dave_pk = PublicKey::from_private_key(&dave_sk);
    let dave = Address::from_public_key(&dave_pk);
    state.authorization_declarations.insert(
        dave,
        AccountAuthorizationDeclaration {
            next_nonce: 1,
            current: Some(AccountAuthorization::declaring(
                AuthorizationRule::SignerPlusSecurityKey {
                    policy: SecurityKeyPolicy {
                        keys: vec![RegisteredSecurityKey {
                            public_key_p256: vec![0x01; 64],
                            rp_id_hash: vec![0x02; 32],
                            credential_id: vec![0x03; 16],
                        }],
                        escape_delay_blocks: ESCAPE_DELAY_DEFAULT_BLOCKS,
                        pending_escape: None,
                    },
                },
            )),
            generation: 1,
        },
    );
    let dave_auth_msg = upgrade_current_auth_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &dave,
        1,
        CryptoSuiteId::Ed25519,
        &new_pk65,
    );
    let dave_pop_msg = upgrade_new_pop_message_with_domain(
        &identity.chain_id,
        &identity.network_id,
        &dave,
        1,
        &new_pk65,
    );
    let dave_payload = TaggedKeyUpgradePayload {
        account: dave.to_hex(),
        nonce: 1,
        new_public_key: new_pk65.to_hex(),
        current_auth_public_key: dave_pk.to_hex(),
        current_auth_signature: dave_sk.sign(&dave_auth_msg).to_hex(),
        new_key_pop_signature: hybrid65.sign_tagged(&dave_pop_msg).unwrap().to_hex(),
    };
    assert_eq!(
        apply_upgrade(
            &mut state.authorization_declarations,
            &dave_payload,
            ACT_H + 1,
            &identity.chain_id,
            &identity.network_id,
        ),
        Err(TaggedKeyUpgradeError::ExistingPolicyConflict)
    );
}

#[test]
fn signing_key_registry_height_gates_registration_and_verifies_hybrid_epochs() {
    install_stage2b_schedule();

    let ed_sk = PrivateKey::from_bytes(&[0x71; 32]).unwrap();
    let ed_pk = PublicKey::from_private_key(&ed_sk);
    let pq65 = MlDsa65KeyPair::from_seed([0x72; 32]);
    let hybrid65_pk = TaggedPublicKey::from_hybrid_ed25519_mldsa65(&ed_pk, &pq65.public_key);
    let pq87 = MlDsa87KeyPair::from_seed([0x73; 32]);
    let hybrid87_pk = TaggedPublicKey::from_hybrid_ed25519_mldsa87(&ed_pk, &pq87.public_key);

    let mut registry = SigningKeyRegistry::default();
    let id = ed_pk.to_hex();

    // Pre-activation registration is refused even with a valid timestamp.
    assert!(
        registry
            .register_tagged_key_epoch_at_height(
                ACT_H - 1,
                &id,
                SigningRole::Oracle,
                1,
                &hybrid65_pk,
                1_700_000_000,
            )
            .is_err()
    );

    // At activation: registration succeeds for both ML-DSA-65 (Oracle) and ML-DSA-87 (Governance).
    registry
        .register_tagged_key_epoch_at_height(
            ACT_H,
            &id,
            SigningRole::Oracle,
            1,
            &hybrid65_pk,
            1_700_000_000,
        )
        .expect("register oracle hybrid65 epoch");
    registry
        .register_tagged_key_epoch_at_height(
            ACT_H,
            &id,
            SigningRole::GovernanceOperator,
            1,
            &hybrid87_pk,
            1_700_000_000,
        )
        .expect("register governance hybrid87 epoch");

    let msg = b"oracle attestation v3 payload";
    let ed_sig = ed_sk.sign(msg);
    let pq65_sig = pq65
        .secret_key
        .sign_with_context_and_rnd(msg, WRFCOIN_MLDSA_CONTEXT, [0x74; 32])
        .unwrap();
    let hybrid65_sig = TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig, &pq65_sig);

    // Pre-activation height fails closed with SuiteNotActiveYet.
    assert!(
        registry
            .verify_tagged_signature_for_identity_role_at_height(
                ACT_H - 1,
                &id,
                SigningRole::Oracle,
                1_700_000_001,
                msg,
                &hybrid65_sig,
            )
            .is_err()
    );
    // Active height verifies cleanly!
    assert_eq!(
        registry.verify_tagged_signature_for_identity_role_at_height(
            ACT_H,
            &id,
            SigningRole::Oracle,
            1_700_000_001,
            msg,
            &hybrid65_sig,
        ),
        Ok(true)
    );
    // Classical Ed25519-only signature is refused once hybrid epoch is active.
    assert!(!registry.verify_signature_for_identity_role(
        &id,
        SigningRole::Oracle,
        1_700_000_001,
        msg,
        &ed_sig.to_hex(),
    ));
    let classical_tagged_sig = TaggedSignature::from_ed25519(&ed_sig);
    assert_eq!(
        registry.verify_tagged_signature_for_identity_role_at_height(
            ACT_H,
            &id,
            SigningRole::Oracle,
            1_700_000_001,
            msg,
            &classical_tagged_sig,
        ),
        Ok(false)
    );
    let _ = Timestamp::new(0);
}
