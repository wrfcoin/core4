//! After an account upgrades to a hybrid post-quantum key, its old classical
//! key must not keep any authority over the account, and an upgrade must not
//! strand a node bond whose steps only the classical key can sign.
//!
//! - A send-allowlist action or an advisory governance action signed by the
//!   old ed25519 key is refused once the account has upgraded.
//! - A `TaggedKeyUpgrade` is refused while the account owns a node bond.
//!
//! The feature schedule is installed process-wide, so this file owns its
//! process. Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test pq_upgrade_downgrade_lock_paths

use std::collections::BTreeMap;
use std::sync::Arc;

use wrfcoin_shared_protocol::accounts::send_allowlist::{SendAllowlistAction, SignedSendAllowlistAction};
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, upgrade_current_auth_message_with_domain, upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::state::{Account, State, StateError, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::consensus::node_bond_registry::{NodeBondRegistration, NodeBondRegistry};
use wrfcoin_shared_protocol::consensus::node_share_contracts::{NodeBondAction, NodeBondAuthorization};
use wrfcoin_shared_protocol::crypto::agility::CryptoSuiteId;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{HybridCompositeSigner, SoftwareMlDsa65Signer};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;
use wrfcoin_shared_protocol::governance::advisory::{ADVISORY_DEPOSIT, AdvisoryAction, SignedAdvisoryAction};

const H: u64 = 100;

fn install() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 1),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
            (ConsensusFeature::SendAllowlist.name().to_string(), 1),
            (ConsensusFeature::AdvisoryGovernance.name().to_string(), 1),
        ])
        .expect("valid schedule"),
    );
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}

fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(k))
}

fn wrap(tx_type: TransactionType, sender: Address, public_key: &str, nonce: u64, data: String, tag: &str) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("{tag}-{sender}-{nonce}")),
            vout: 0,
            signature: None,
            public_key: Some(public_key.to_string()),
            coinbase_data: None,
        }],
        vec![TransactionOutput { amount: 0, address: sender.to_string(), script: "OP_TRUE".into(), nft_data: None }],
    );
    tx.tx_type = tx_type;
    tx.sender_address = sender;
    tx.nonce = nonce;
    tx.data = Some(data);
    tx.set_id();
    tx
}

fn allowlist_enable(k: &PrivateKey) -> Transaction {
    let action = SendAllowlistAction::Enable { add_delay_blocks: 1_122, allowed: vec![Address([0xEE; 20])] };
    let signed = SignedSendAllowlistAction::sign(&ChainIdentity::active().chain_id, k, action, 0);
    wrap(TransactionType::SendAllowlist, signed.account, &signed.public_key, 0, serde_json::to_string(&signed).unwrap(), "allowlist")
}

fn advisory_propose(k: &PrivateKey) -> Transaction {
    let identity = ChainIdentity::active();
    let action = AdvisoryAction::Propose { title: "A title".into(), summary: "A summary.".into() };
    let signed = SignedAdvisoryAction::sign(&identity.chain_id, &identity.network_id, k, action, 0);
    wrap(TransactionType::AdvisoryGovernance, signed.account, &signed.public_key, 0, serde_json::to_string(&signed).unwrap(), "advisory")
}

fn upgrade(k: &PrivateKey, pq_seed: u8) -> Transaction {
    let ed = Arc::new(FixtureSigner::from_private_key(key(pq_seed), "TEST_LOCK_PATHS_ED"));
    let pq = Arc::new(SoftwareMlDsa65Signer::from_seed([pq_seed; 32], "test-lock-paths-mldsa65"));
    let signer = HybridCompositeSigner::new(ed, pq).unwrap();
    let identity = ChainIdentity::active();
    let account = address_of(k);
    let new_pk = signer.tagged_public_key().clone();
    let auth = upgrade_current_auth_message_with_domain(
        &identity.chain_id, &identity.network_id, &account, 0, CryptoSuiteId::Ed25519, &new_pk,
    );
    let pop = upgrade_new_pop_message_with_domain(&identity.chain_id, &identity.network_id, &account, 0, &new_pk);
    let payload = TaggedKeyUpgradePayload {
        account: account.to_hex(),
        nonce: 0,
        new_public_key: new_pk.to_hex(),
        current_auth_public_key: PublicKey::from_private_key(k).to_hex(),
        current_auth_signature: k.sign(&auth).to_hex(),
        new_key_pop_signature: signer.sign_tagged(&pop).unwrap().to_hex(),
    };
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = TransactionType::TaggedKeyUpgrade;
    tx.sender_address = account;
    tx.data = Some(serde_json::to_string(&payload).unwrap());
    tx.set_id();
    tx
}

fn process(state: &mut State, tx: Transaction) -> Result<(), StateError> {
    state.apply_transition(StateTransition::ProcessGovernanceTransaction { tx, current_block: H })
}

fn bond_registry(owner: Address) -> NodeBondRegistry {
    let binding = NodeBondAuthorization {
        genesis_hash: [1; 32],
        deployment_id: [2; 32],
        owner_account: owner,
        escrow_account: Address([3; 20]),
        payout_account: owner,
        server_key: [4; 32],
        consumer_key: [5; 32],
        service_alias: "node".into(),
        action: NodeBondAction::Deposit,
        amount_units: 0,
        expected_nonce: 0,
        effective_epoch: 0,
    };
    let mut registrations = BTreeMap::new();
    registrations.insert(
        [2; 32],
        NodeBondRegistration {
            binding,
            pending_binding: None,
            registered_epoch: 0,
            last_change_epoch: 0,
            exit_effective_height: None,
            principal_units: 0,
        },
    );
    NodeBondRegistry {
        activation_height: 1,
        genesis_hash: [1; 32],
        block_height: H,
        lifecycle_tx_count: 0,
        sequence: 0,
        registrations,
        frozen_epochs: BTreeMap::new(),
    }
}

#[test]
fn the_old_classical_key_loses_its_authority_and_a_bonded_account_cannot_upgrade() {
    install();
    let owner = key(0x31);
    let other = key(0x32);
    let funds = Balance::new(u128::from(ADVISORY_DEPOSIT) * 10);
    let mut state = State::new();
    state.accounts.insert(address_of(&owner), Account::new(funds));
    state.accounts.insert(address_of(&other), Account::new(funds));

    // Controls: an account that has not upgraded keeps using its key.
    // (Advisory first: an allowlist in force refuses the advisory deposit.)
    process(&mut state, advisory_propose(&other)).expect("advisory action of a classical account applies");
    process(&mut state, allowlist_enable(&other)).expect("allowlist action of a classical account applies");

    // While the owner owns a node bond the upgrade is refused.
    state.node_bond_registry = Some(bond_registry(address_of(&owner)));
    assert!(state.owns_node_bond(&address_of(&owner)));
    let err = process(&mut state, upgrade(&owner, 0x41)).expect_err("a bonded account must not upgrade");
    assert!(format!("{err:?}").contains("node bond"), "{err:?}");
    assert!(!state.authorization_declarations.contains_key(&address_of(&owner)));

    // Bond gone: the upgrade applies.
    state.node_bond_registry = None;
    process(&mut state, upgrade(&owner, 0x41)).expect("an unbonded account upgrades");
    assert!(state.classical_signing_disabled(&address_of(&owner), H));

    // The old ed25519 key can no longer act for the account.
    let err = process(&mut state, allowlist_enable(&owner)).expect_err("old key must not enable an allowlist");
    assert!(format!("{err:?}").contains("upgraded to a tagged key"), "{err:?}");
    assert!(!state.send_allowlists.contains_key(&address_of(&owner)));
    let before = state.accounts[&address_of(&owner)].clone();
    let err = process(&mut state, advisory_propose(&owner)).expect_err("old key must not propose");
    assert!(format!("{err:?}").contains("upgraded to a tagged key"), "{err:?}");
    let after = &state.accounts[&address_of(&owner)];
    assert_eq!((after.nonce, after.balance), (before.nonce, before.balance), "no deposit, no nonce taken");
}
