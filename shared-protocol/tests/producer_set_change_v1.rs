//! `producer_set_change_v1`: owner-signed producer-set changes, applied with
//! the feature scheduled at `H` (one process-wide schedule, serial lock).

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::node_bond_registry::{
    NODE_BOND_UNITS, NodeBondRegistration, NodeBondRegistry,
};
use wrfcoin_shared_protocol::consensus::node_share_contracts::{NodeBondAction, NodeBondAuthorization};
use wrfcoin_shared_protocol::consensus::producer_authority::GovernanceProducers;
use wrfcoin_shared_protocol::consensus::producer_set::{
    ProducerMember, ProducerSetChange, ProducerSetChangeEnvelope,
};
use wrfcoin_shared_protocol::consensus::producer_set_tx::{
    PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS, PRODUCER_SET_SIGNING_VERSION, ProducerSetChangePayload, ProducerSetTxError,
    check_outsider_share, governance_context, house_producer_ids, validate_against_state,
    verify_stateless,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, SigningProtocolVersion, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::install_schedule_extension_authority_for_tests;

const H: u64 = 10;
const NAME: &str = "producer_set_change_v1";
const CHAIN: &str = "psc-test";
const NETWORK: &str = "testnet";

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}
fn governance() -> PrivateKey {
    key(0x60)
}

fn install() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        install_feature_schedule(FeatureSchedule::from_entries(vec![(NAME.into(), H)]).unwrap());
        install_schedule_extension_authority_for_tests(
            CHAIN,
            NETWORK,
            &"ab".repeat(32),
            vec![PublicKey::from_private_key(&governance()).to_hex()],
        );
    });
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

fn member(seed: u8, id: &str) -> ProducerMember {
    let pk = PublicKey::from_private_key(&key(seed));
    ProducerMember {
        producer_id: id.into(),
        payout_address: Address([seed; 20]).to_string(),
        public_key: pk.as_bytes().try_into().unwrap(),
    }
}

fn house() -> Vec<ProducerMember> {
    vec![member(1, "house-a"), member(2, "house-b"), member(3, "house-c")]
}

fn genesis_state() -> State {
    let mut s = State::new();
    s.producer_set_history.push(GovernanceProducers::genesis_change(house()));
    s.recalculate_state_root();
    s
}

fn identity() -> ChainIdentity {
    ChainIdentity::new(CHAIN, NETWORK)
}

fn signed(change: ProducerSetChange, signer: &PrivateKey, _at: u64) -> ProducerSetChangePayload {
    ProducerSetChangePayload {
        envelope: ProducerSetChangeEnvelope::sign(change, signer, &identity(), PRODUCER_SET_SIGNING_VERSION),
    }
}

fn apply(state: &mut State, payload: ProducerSetChangePayload, height: u64) -> Result<(), String> {
    state
        .apply_transition(StateTransition::ApplyProducerSetChangeTx { payload, block_height: height })
        .map_err(|e| e.to_string())
}

fn lead(at: u64) -> u64 {
    at + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS
}

/// A bonded attester `identity` bound to a live node bond.
fn bond_attester(state: &mut State, identity: &str, id_byte: u8) {
    let deployment_id = [id_byte; 32];
    let binding = NodeBondAuthorization {
        genesis_hash: [0xAB; 32],
        deployment_id,
        owner_account: Address([0x70; 20]),
        escrow_account: Address([0x71; 20]),
        payout_account: Address([0x72; 20]),
        server_key: [0x73; 32],
        consumer_key: [0x74; 32],
        service_alias: "bonded".into(),
        action: NodeBondAction::Deposit,
        amount_units: NODE_BOND_UNITS,
        expected_nonce: 0,
        effective_epoch: 1,
    };
    let registry = state.node_bond_registry.get_or_insert_with(|| NodeBondRegistry {
        activation_height: 1,
        genesis_hash: [0xAB; 32],
        block_height: 0,
        lifecycle_tx_count: 0,
        sequence: 0,
        registrations: BTreeMap::new(),
        frozen_epochs: BTreeMap::new(),
    });
    registry.registrations.insert(
        deployment_id,
        NodeBondRegistration {
            binding,
            pending_binding: None,
            registered_epoch: 0,
            last_change_epoch: 0,
            exit_effective_height: None,
            principal_units: NODE_BOND_UNITS,
        },
    );
    state.attester_payout_bonds.insert(identity.into(), deployment_id);
}

#[test]
fn registered_at_ordinal_51_with_behaviour_and_held() {
    let f = ConsensusFeature::ProducerSetChangeV1;
    assert_eq!(f.name(), NAME);
    assert_eq!(ConsensusFeature::ALL[51], f);
    assert_eq!(bincode::serialize(&f).unwrap(), 51u32.to_le_bytes());
    assert_eq!(KNOWN_FEATURES.get(51), Some(&NAME));
    assert!(f.has_behaviour());
    assert!(!FeatureSchedule::default().active(f, u64::MAX));
}

#[test]
fn inactive_every_change_is_refused_and_state_is_untouched() {
    let _g = install();
    let mut state = genesis_state();
    let root = state.state_root;
    let at = H - 1;
    let change = ProducerSetChange::new(1, lead(at), vec![member(1, "house-a"), member(2, "house-b")]);
    let payload = signed(change, &governance(), at);
    let (id, keys) = governance_context().unwrap();
    assert_eq!(verify_stateless(&payload, at, &id, &keys), Err(ProducerSetTxError::Inactive));
    assert!(apply(&mut state, payload, at).is_err());
    assert_eq!(state.producer_set_history.len(), 1);
    state.recalculate_state_root();
    assert_eq!(state.state_root, root);
}

#[test]
fn owner_signed_removal_and_rotation_apply_once() {
    let _g = install();
    let mut state = genesis_state();
    // Remove house-c, rotate house-b's key (same id and payout).
    let mut rotated = member(2, "house-b");
    rotated.public_key = PublicKey::from_private_key(&key(9)).as_bytes().try_into().unwrap();
    let change = ProducerSetChange::new(1, lead(H), vec![member(1, "house-a"), rotated.clone()]);
    let payload = signed(change.clone(), &governance(), H);
    apply(&mut state, payload.clone(), H).expect("owner-signed change applies");
    assert_eq!(state.producer_set_history.last(), Some(&change));
    // Replay of the same signed change is refused (epoch must increase).
    let err = apply(&mut state, payload, H).unwrap_err();
    assert!(err.contains("SP_PRODUCER_SET_INVALID"), "{err}");
    assert_eq!(state.producer_set_history.len(), 2);
}

#[test]
fn refusals_signer_chain_lead_and_outsiders() {
    let _g = install();
    let (id, keys) = governance_context().unwrap();
    let state = genesis_state();
    let two_house = || vec![member(1, "house-a"), member(2, "house-b")];

    // Not a governance key.
    let p = signed(ProducerSetChange::new(1, lead(H), two_house()), &key(0x61), H);
    assert_eq!(validate_against_state(&state, &p, H, &id, &keys), Err(ProducerSetTxError::NotAGovernanceKey));
    // Signed under a different chain identity: refused.
    let other = ProducerSetChangePayload {
        envelope: ProducerSetChangeEnvelope::sign(
            ProducerSetChange::new(1, lead(H), two_house()),
            &governance(),
            &ChainIdentity::new("other", NETWORK),
            PRODUCER_SET_SIGNING_VERSION,
        ),
    };
    assert_eq!(validate_against_state(&state, &other, H, &id, &keys), Err(ProducerSetTxError::BadSignature));
    // Signed in the V1 frame: refused (envelopes are verified in the V2 frame).
    let v1 = ProducerSetChangePayload {
        envelope: ProducerSetChangeEnvelope::sign(
            ProducerSetChange::new(1, lead(H), two_house()),
            &governance(),
            &id,
            SigningProtocolVersion::V1,
        ),
    };
    assert_eq!(validate_against_state(&state, &v1, H, &id, &keys), Err(ProducerSetTxError::BadSignature));
    // Tampered after signing.
    let mut tampered = signed(ProducerSetChange::new(1, lead(H), two_house()), &governance(), H);
    tampered.envelope.change.members.push(member(4, "house-d"));
    assert_eq!(validate_against_state(&state, &tampered, H, &id, &keys), Err(ProducerSetTxError::BadSignature));
    // Run-up shorter than one epoch.
    let p = signed(ProducerSetChange::new(1, lead(H) - 1, two_house()), &governance(), H);
    assert!(matches!(validate_against_state(&state, &p, H, &id, &keys), Err(ProducerSetTxError::LeadTooShort { .. })));
    // One outsider among three seats is one third: refused.
    let p = signed(
        ProducerSetChange::new(1, lead(H), vec![member(1, "house-a"), member(2, "house-b"), member(7, "outsider")]),
        &governance(),
        H,
    );
    assert_eq!(
        validate_against_state(&state, &p, H, &id, &keys),
        Err(ProducerSetTxError::OutsiderShare { outsiders: 1, members: 3 })
    );
    // One outsider among four, but not a bonded attester: refused.
    let mut four = house();
    four.push(member(7, "outsider"));
    let p = signed(ProducerSetChange::new(1, lead(H), four), &governance(), H);
    assert_eq!(
        validate_against_state(&state, &p, H, &id, &keys),
        Err(ProducerSetTxError::OutsiderUnbonded { producer_id: "outsider".into() })
    );
}

#[test]
fn a_bonded_attester_takes_a_fourth_seat_but_not_a_fifth() {
    let _g = install();
    let mut state = genesis_state();
    bond_attester(&mut state, "outsider-1", 0x41);
    bond_attester(&mut state, "outsider-2", 0x42);
    let mut four = house();
    four.push(member(7, "outsider-1"));
    apply(&mut state, signed(ProducerSetChange::new(1, lead(H), four.clone()), &governance(), H), H)
        .expect("3 house + 1 bonded outsider");
    let mut five = four;
    five.push(member(8, "outsider-2"));
    let err = apply(&mut state, signed(ProducerSetChange::new(2, lead(H) + 1, five), &governance(), H), H).unwrap_err();
    assert!(err.contains("SP_PRODUCER_SET_OUTSIDER_SHARE"), "2 of 5 is not under one third: {err}");
    // An exiting bond no longer qualifies.
    let mut state2 = genesis_state();
    bond_attester(&mut state2, "outsider-1", 0x41);
    let id = state2.attester_payout_bonds["outsider-1"];
    state2.node_bond_registry.as_mut().unwrap().registrations.get_mut(&id).unwrap().exit_effective_height = Some(99);
    let mut four = house();
    four.push(member(7, "outsider-1"));
    let err = apply(&mut state2, signed(ProducerSetChange::new(1, lead(H), four), &governance(), H), H).unwrap_err();
    assert!(err.contains("SP_PRODUCER_SET_OUTSIDER_UNBONDED"), "{err}");
}

#[test]
fn outsider_share_rule_is_strictly_under_one_third() {
    let house_ids = house_producer_ids(&genesis_state().producer_set_history).unwrap();
    let set = |outsiders: usize, house_n: usize| {
        let mut m: Vec<_> = house().into_iter().take(house_n).collect();
        for i in 0..outsiders {
            m.push(member(20 + i as u8, &format!("o{i}")));
        }
        ProducerSetChange::new(1, 1, m)
    };
    assert!(check_outsider_share(&set(0, 3), &house_ids).is_ok());
    assert!(check_outsider_share(&set(1, 3), &house_ids).is_ok()); // 1/4
    assert!(check_outsider_share(&set(1, 2), &house_ids).is_err()); // 1/3
    assert!(check_outsider_share(&set(2, 3), &house_ids).is_err()); // 2/5
}
