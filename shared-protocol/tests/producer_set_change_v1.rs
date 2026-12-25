//! `producer_set_change_v1`: owner-signed producer-set changes, applied with
//! the feature scheduled at `H` (one process-wide schedule, serial lock).

use std::sync::{Mutex, MutexGuard, OnceLock};

use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::producer_authority::GovernanceProducers;
use wrfcoin_shared_protocol::consensus::producer_set::{
    ProducerMember, ProducerSetChange, ProducerSetChangeEnvelope,
};
use wrfcoin_shared_protocol::consensus::producer_set_tx::{
    ATTESTER_TENURE_SECS, PRODUCER_BOND_MIN_UNITS, PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS,
    PRODUCER_SET_SIGNING_VERSION, ProducerSetChangePayload, ProducerSetTxError, attester_tenure_met,
    check_outsider_share, producer_bond_units, governance_context, house_producer_ids, validate_against_state,
    verify_stateless,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, SigningProtocolVersion, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::install_schedule_extension_authority_for_tests;
use wrfcoin_shared_protocol::security::key_registry::SigningRole;

const H: u64 = 10;
const NAME: &str = "producer_set_change_v1";
const CHAIN: &str = "psc-test";
const NETWORK: &str = "testnet";
/// The carrying blocks' header timestamp in these tests.
const NOW: i64 = 1_800_000_000;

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
        .apply_transition(StateTransition::ApplyProducerSetChangeTx { payload, block_height: height, block_timestamp: NOW })
        .map_err(|e| e.to_string())
}

fn lead(at: u64) -> u64 {
    at + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS
}

/// Seat `identity` as an attester whose first oracle key epoch activated at
/// `since` (unix seconds).
fn seat_attester(state: &mut State, identity: &str, since: i64) {
    state.oracle_set.insert(identity.into());
    let key_hex = PublicKey::from_private_key(&key(0x77)).to_hex();
    state.signing_keys.register_key_epoch(identity, SigningRole::Oracle, 0, key_hex, since).unwrap();
}

#[test]
fn registered_at_ordinal_51_with_behaviour_and_schedulable() {
    let f = ConsensusFeature::ProducerSetChangeV1;
    assert_eq!(f.name(), NAME);
    assert_eq!(ConsensusFeature::ALL[51], f);
    assert_eq!(bincode::serialize(&f).unwrap(), 51u32.to_le_bytes());
    assert_eq!(KNOWN_FEATURES.get(51), Some(&NAME));
    assert!(f.has_behaviour());
    assert!(f.schedulable(None), "the owner signs it");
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
    assert_eq!(validate_against_state(&state, &p, H, NOW, &id, &keys), Err(ProducerSetTxError::NotAGovernanceKey));
    // Signed under a different chain identity: refused.
    let other = ProducerSetChangePayload {
        envelope: ProducerSetChangeEnvelope::sign(
            ProducerSetChange::new(1, lead(H), two_house()),
            &governance(),
            &ChainIdentity::new("other", NETWORK),
            PRODUCER_SET_SIGNING_VERSION,
        ),
    };
    assert_eq!(validate_against_state(&state, &other, H, NOW, &id, &keys), Err(ProducerSetTxError::BadSignature));
    // Signed in the V1 frame: refused (envelopes are verified in the V2 frame).
    let v1 = ProducerSetChangePayload {
        envelope: ProducerSetChangeEnvelope::sign(
            ProducerSetChange::new(1, lead(H), two_house()),
            &governance(),
            &id,
            SigningProtocolVersion::V1,
        ),
    };
    assert_eq!(validate_against_state(&state, &v1, H, NOW, &id, &keys), Err(ProducerSetTxError::BadSignature));
    // Tampered after signing.
    let mut tampered = signed(ProducerSetChange::new(1, lead(H), two_house()), &governance(), H);
    tampered.envelope.change.members.push(member(4, "house-d"));
    assert_eq!(validate_against_state(&state, &tampered, H, NOW, &id, &keys), Err(ProducerSetTxError::BadSignature));
    // Run-up shorter than one epoch.
    let p = signed(ProducerSetChange::new(1, lead(H) - 1, two_house()), &governance(), H);
    assert!(matches!(validate_against_state(&state, &p, H, NOW, &id, &keys), Err(ProducerSetTxError::LeadTooShort { .. })));
    // One outsider among three seats is one third: refused.
    let p = signed(
        ProducerSetChange::new(1, lead(H), vec![member(1, "house-a"), member(2, "house-b"), member(7, "outsider")]),
        &governance(),
        H,
    );
    assert_eq!(
        validate_against_state(&state, &p, H, NOW, &id, &keys),
        Err(ProducerSetTxError::OutsiderShare { outsiders: 1, members: 3 })
    );
    // One outsider among four, not a seated attester: refused on tenure.
    let mut four = house();
    four.push(member(7, "outsider"));
    let p = signed(ProducerSetChange::new(1, lead(H), four), &governance(), H);
    assert_eq!(
        validate_against_state(&state, &p, H, NOW, &id, &keys),
        Err(ProducerSetTxError::OutsiderTenure { producer_id: "outsider".into() })
    );
}

#[test]
fn outsider_entry_policy_tenure_then_a_producer_bond_no_outsider_seated_in_this_release() {
    let _g = install();
    let (id, keys) = governance_context().unwrap();
    let mut four = house();
    four.push(member(7, "outsider"));
    let change = || signed(ProducerSetChange::new(1, lead(H), four.clone()), &governance(), H);

    // Attester for one second less than 90 days: tenure refused.
    let mut short = genesis_state();
    seat_attester(&mut short, "outsider", NOW - ATTESTER_TENURE_SECS + 1);
    assert!(!attester_tenure_met(&short, "outsider", NOW));
    assert_eq!(
        validate_against_state(&short, &change(), H, NOW, &id, &keys),
        Err(ProducerSetTxError::OutsiderTenure { producer_id: "outsider".into() })
    );
    // Key registered but no longer in the attester set: refused on tenure.
    let mut unseated = genesis_state();
    seat_attester(&mut unseated, "outsider", NOW - ATTESTER_TENURE_SECS);
    unseated.oracle_set.remove("outsider");
    assert!(!attester_tenure_met(&unseated, "outsider", NOW));

    // Exactly 90 days: tenure met, but no producer bond exists in this
    // release, so the seat is still refused (owner Q1: producer bond first).
    let mut long = genesis_state();
    seat_attester(&mut long, "outsider", NOW - ATTESTER_TENURE_SECS);
    assert!(attester_tenure_met(&long, "outsider", NOW));
    assert_eq!(producer_bond_units(&long, "outsider"), None);
    assert_eq!(PRODUCER_BOND_MIN_UNITS, 10 * wrfcoin_shared_protocol::consensus::node_bond_registry::NODE_BOND_UNITS);
    assert_eq!(
        validate_against_state(&long, &change(), H, NOW, &id, &keys),
        Err(ProducerSetTxError::OutsiderBond { producer_id: "outsider".into() })
    );
    let err = apply(&mut long, change(), H).unwrap_err();
    assert!(err.contains("SP_PRODUCER_SET_OUTSIDER_BOND"), "{err}");
    assert_eq!(long.producer_set_history.len(), 1, "nothing appended");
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

#[test]
fn relay_gate_opens_at_the_first_eligible_height() {
    use wrfcoin_shared_protocol::consensus::producer_set_tx::producer_set_change_transaction;
    use wrfcoin_shared_protocol::mempool::feature_gated_kind_inactive;
    let _g = install();
    let tx = producer_set_change_transaction(
        signed(ProducerSetChange::new(1, lead(H), house()), &governance(), H).envelope,
    );
    // `next_height` is the relaying node's tip + 1.
    assert!(feature_gated_kind_inactive(&tx, H - 1), "a node at tip H - 2 does not relay it");
    assert!(!feature_gated_kind_inactive(&tx, H), "a node at tip H - 1 relays it (first eligible block)");
    assert!(!feature_gated_kind_inactive(&tx, H + 1));
    let mut transfer = tx.clone();
    transfer.tx_type = wrfcoin_shared_protocol::blockchain::transaction::TransactionType::Transfer;
    assert!(!feature_gated_kind_inactive(&transfer, H - 1), "ungated kinds are untouched");
}

#[test]
fn verify_stateless_rejects_malformed_member_sets_before_apply() {
    let _g = install();
    let (id, keys) = governance_context().unwrap();

    // Empty member set.
    let empty = signed(ProducerSetChange::new(1, lead(H), vec![]), &governance(), H);
    assert!(matches!(verify_stateless(&empty, H, &id, &keys), Err(ProducerSetTxError::Invalid(_))));

    // Blank/whitespace-padded producer_id.
    for bad_id in ["", "   ", " house-a "] {
        let p = signed(ProducerSetChange::new(1, lead(H), vec![member(1, bad_id)]), &governance(), H);
        assert!(
            matches!(verify_stateless(&p, H, &id, &keys), Err(ProducerSetTxError::Invalid(_))),
            "bad producer_id {bad_id:?} must fail verify_stateless"
        );
    }

    // Duplicate producer_id.
    let dup_id = signed(
        ProducerSetChange::new(1, lead(H), vec![member(1, "same"), member(2, "same")]),
        &governance(),
        H,
    );
    assert!(matches!(verify_stateless(&dup_id, H, &id, &keys), Err(ProducerSetTxError::Invalid(_))));

    // Duplicate public_key.
    let mut dup_key_member = member(2, "house-b");
    dup_key_member.public_key = member(1, "house-a").public_key;
    let dup_key = signed(
        ProducerSetChange::new(1, lead(H), vec![member(1, "house-a"), dup_key_member]),
        &governance(),
        H,
    );
    assert!(matches!(verify_stateless(&dup_key, H, &id, &keys), Err(ProducerSetTxError::Invalid(_))));
}
