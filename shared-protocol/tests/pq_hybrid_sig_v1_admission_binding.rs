//! A `tagged_key_auth` (hybrid post-quantum) spend proof proves only that its
//! key signed the debit. Admission must not let a key the account never
//! authorized take the account's mempool slots, and the peer-to-peer ingress
//! (which holds chain state) must refuse such a debit outright.
//!
//! The feature schedule is installed process-wide, so this file owns its
//! process. Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test pq_hybrid_sig_v1_admission_binding

use std::sync::Arc;

use wrfcoin_shared_protocol::accounts::tagged_key::{
    TAGGED_KEY_AUTH_MEMBER, TaggedKeySpendProofWire, TaggedKeyUpgradePayload, tagged_debit_message,
    upgrade_current_auth_message_with_domain, upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    Transaction, TransactionInput, TransactionOutput, TransactionType, TransparentTransferPayload,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::config::settings::Config;
use wrfcoin_shared_protocol::crypto::agility::CryptoSuiteId;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{HybridCompositeSigner, SoftwareMlDsa65Signer};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;
use wrfcoin_shared_protocol::mempool::pool::Mempool;
use wrfcoin_shared_protocol::mempool::tagged_spend_admission::tagged_spend_admissible;

const ACT_H: u64 = 1;
const NEXT: u64 = 10;

fn install() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), ACT_H),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), ACT_H),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), ACT_H),
        ])
        .expect("valid schedule"),
    );
}

fn hybrid(ed_seed: u8, pq_seed: u8) -> HybridCompositeSigner {
    let ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[ed_seed; 32]).unwrap(),
        "TEST_ADMISSION_ED",
    ));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([pq_seed; 32], "test-admission-mldsa65"));
    HybridCompositeSigner::new(ed, pq).unwrap()
}

fn payload(from: Address, to: Address, amount: u64) -> TransparentTransferPayload {
    TransparentTransferPayload {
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
        session_key_auth: None,
        sponsorship: None,
    }
}

fn wrap(data: String, from: Address, to: Address, amount: u64, nonce: u64, tag: &str) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(tag),
            vout: 0,
            signature: None,
            public_key: Some(from.to_hex()),
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 0,
            address: from.to_hex(),
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::Transfer;
    tx.sender_address = from;
    tx.recipient_address = Some(to);
    tx.amount = amount;
    tx.nonce = nonce;
    tx.fee = 10_000;
    tx.data = Some(data);
    tx.set_id();
    tx
}

/// A transfer debiting `from`, authorized only by `signer`'s tagged proof.
fn tagged_transfer(signer: &HybridCompositeSigner, from: Address, to: Address, amount: u64, nonce: u64) -> Transaction {
    let p = payload(from, to, amount);
    let msg = tagged_debit_message(signer.tagged_public_key().suite(), &p.authorization_message(nonce));
    let proof = TaggedKeySpendProofWire {
        public_key: signer.tagged_public_key().to_hex(),
        signature: signer.sign_tagged(&msg).unwrap().to_hex(),
    };
    let mut v = serde_json::to_value(&p).unwrap();
    v.as_object_mut()
        .unwrap()
        .insert(TAGGED_KEY_AUTH_MEMBER.to_string(), serde_json::to_value(&proof).unwrap());
    wrap(serde_json::to_string(&v).unwrap(), from, to, amount, nonce, &format!("tagged-{from}-{amount}-{nonce}"))
}

fn classical_transfer(sk: &PrivateKey, to: Address, amount: u64, nonce: u64) -> Transaction {
    let from = Address::from_public_key(&PublicKey::from_private_key(sk));
    let mut p = payload(from, to, amount);
    p.sign_authorization(sk, nonce);
    wrap(serde_json::to_string(&p).unwrap(), from, to, amount, nonce, &format!("classical-{from}-{amount}-{nonce}"))
}

#[test]
fn a_tagged_proof_from_an_unauthorized_key_neither_takes_the_account_slot_nor_passes_state_admission() {
    install();
    let owner_sk = PrivateKey::from_bytes(&[0x61; 32]).unwrap();
    let owner = Address::from_public_key(&PublicKey::from_private_key(&owner_sk));
    let to = Address([0xCC; 20]);
    let other_key = hybrid(0x71, 0x72);

    let mut state = State::new();
    state.accounts.insert(owner, Account::new(Balance::new(1_000_000)));

    let foreign_debit = tagged_transfer(&other_key, owner, to, 5, 0);
    // The pool's stateless check accepts the proof: the key did sign.
    assert!(foreign_debit.verify_transparent_transfer_authorization_for_admission());

    // 1. Chain-state admission (the gossip ingress) refuses it.
    assert!(
        !tagged_spend_admissible(&state, &foreign_debit, NEXT),
        "a key the account never authorized must not pass state admission"
    );

    // 2. In the pool it counts against its own key, not the account.
    let mut config = Config::default();
    config.mempool_max_txs_per_sender = 1;
    let mut pool = Mempool::new(&config);
    pool.add_transaction_with_signing_keys_at_height(foreign_debit.clone(), None, Some(NEXT - 1))
        .expect("stateless admission takes the foreign-key debit (its own key's slot)");
    pool.add_transaction_with_signing_keys_at_height(
        classical_transfer(&owner_sk, to, 7, 0),
        None,
        Some(NEXT - 1),
    )
    .expect("the account's own transfer still has the account's slot");
    // And that key is capped like any other identity.
    let second = tagged_transfer(&other_key, owner, to, 6, 0);
    let err = pool
        .add_transaction_with_signing_keys_at_height(second, None, Some(NEXT - 1))
        .expect_err("that key's own bucket is capped");
    assert!(err.to_string().contains("per-sender"), "{err}");

    // 3. The honest tagged debits still pass state admission.
    // 3a. A native addr_v2 account spending with its own key.
    let native = hybrid(0x81, 0x82);
    let native_addr = native.tagged_public_key().derive_address_v2();
    let native_spend = tagged_transfer(&native, native_addr, to, 5, 0);
    assert!(tagged_spend_admissible(&state, &native_spend, NEXT));
    // 3b. A classical account after an on-chain upgrade to a hybrid key.
    let upgraded = hybrid(0x91, 0x92);
    let identity = ChainIdentity::active();
    let owner_pk = PublicKey::from_private_key(&owner_sk);
    let new_pk = upgraded.tagged_public_key().clone();
    let auth = upgrade_current_auth_message_with_domain(
        &identity.chain_id, &identity.network_id, &owner, 0, CryptoSuiteId::Ed25519, &new_pk,
    );
    let pop = upgrade_new_pop_message_with_domain(&identity.chain_id, &identity.network_id, &owner, 0, &new_pk);
    let upgrade = TaggedKeyUpgradePayload {
        account: owner.to_hex(),
        nonce: 0,
        new_public_key: new_pk.to_hex(),
        current_auth_public_key: owner_pk.to_hex(),
        current_auth_signature: owner_sk.sign(&auth).to_hex(),
        new_key_pop_signature: upgraded.sign_tagged(&pop).unwrap().to_hex(),
    };
    let mut upgrade_tx = Transaction::new(vec![], vec![]);
    upgrade_tx.tx_type = TransactionType::TaggedKeyUpgrade;
    upgrade_tx.sender_address = owner;
    upgrade_tx.data = Some(serde_json::to_string(&upgrade).unwrap());
    upgrade_tx.set_id();
    state
        .apply_transition(StateTransition::ProcessGovernanceTransaction { tx: upgrade_tx, current_block: NEXT - 1 })
        .expect("upgrade applies");
    let owner_spend = tagged_transfer(&upgraded, owner, to, 5, 0);
    assert!(tagged_spend_admissible(&state, &owner_spend, NEXT), "the account's own upgraded key passes");
    // The other key still does not, after the upgrade either.
    assert!(!tagged_spend_admissible(&state, &foreign_debit, NEXT));
    // And nothing tagged passes before the proof is in force.
    assert!(!tagged_spend_admissible(&state, &owner_spend, 0));
}
