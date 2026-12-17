//! `producer_turn_order_v1`: the turn rule with the feature scheduled at `H`
//! (one process-wide schedule, serial lock).

use std::sync::{Mutex, MutexGuard, OnceLock};

use chrono::{DateTime, Utc};
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::consensus::producer_authority::GovernanceProducers;
use wrfcoin_shared_protocol::consensus::producer_set::{ProducerMember, ProducerSetChange};
use wrfcoin_shared_protocol::consensus::producer_turns::{
    TURN_FALLBACK_STEP_SECS, TURN_MIN_SPACING_SECS, TurnError, check_producer_turn,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{ConsensusFeature, FeatureSchedule, install_feature_schedule};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES;

const H: u64 = 30;
const NAME: &str = "producer_turn_order_v1";
/// The parent's header timestamp, in milliseconds (deliberately not on a second).
const PARENT: i64 = 1_765_000_000_250;

fn install() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        install_feature_schedule(FeatureSchedule::from_entries(vec![(NAME.into(), H)]).unwrap());
    });
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

fn pk(k: u8) -> [u8; 32] {
    let sk = wrfcoin_shared_protocol::crypto::signature::PrivateKey::from_bytes(&[k; 32]).unwrap();
    wrfcoin_shared_protocol::crypto::signature::PublicKey::from_private_key(&sk).as_bytes().try_into().unwrap()
}
fn member(id: &str, k: u8) -> ProducerMember {
    ProducerMember {
        producer_id: id.into(),
        payout_address: wrfcoin_shared_protocol::common::types::Address([k; 20]).to_string(),
        public_key: pk(k),
    }
}
fn history() -> Vec<ProducerSetChange> {
    // Out of order on purpose: the roster is a, b, c.
    vec![GovernanceProducers::genesis_change(vec![member("c", 3), member("a", 1), member("b", 2)])]
}
fn block(height: u64, key: u8, timestamp_millis: i64) -> Block {
    let mut b = Block::new(1, Hash::default(), Vec::new(), 1, height);
    b.producer_pubkey = pk(key);
    b.timestamp = DateTime::<Utc>::from_timestamp_millis(timestamp_millis).unwrap();
    b
}
/// `after_parent` in whole seconds.
fn check(height: u64, key: u8, after_parent: i64) -> Result<(), TurnError> {
    check_ms(height, key, after_parent * 1_000)
}
fn check_ms(height: u64, key: u8, after_parent_millis: i64) -> Result<(), TurnError> {
    check_producer_turn(&block(height, key, PARENT + after_parent_millis), &history(), Some(PARENT))
}

#[test]
fn registered_at_ordinal_52_with_behaviour_and_schedulable() {
    let f = ConsensusFeature::ProducerTurnOrderV1;
    assert_eq!(f.name(), NAME);
    assert_eq!(ConsensusFeature::ALL[52], f);
    assert_eq!(bincode::serialize(&f).unwrap(), 52u32.to_le_bytes());
    assert_eq!(KNOWN_FEATURES.get(52), Some(&NAME));
    assert!(f.has_behaviour());
    assert!(f.schedulable(None), "the owner signs it");
    assert!(!FeatureSchedule::default().active(f, u64::MAX));
}

#[test]
fn inactive_any_member_may_produce_at_any_time() {
    let _g = install();
    for key in [1, 2, 3] {
        assert_eq!(check(H - 1, key, 1), Ok(()));
        assert_eq!(check_producer_turn(&block(H - 1, key, PARENT + 1_000), &history(), None), Ok(()));
    }
    // Even a non-member passes this gate below H (the authority gate refuses it).
    assert_eq!(check(H - 1, 9, 1), Ok(()));
}

#[test]
fn primary_waits_the_spacing_and_fallbacks_wait_one_step_per_rank() {
    let _g = install();
    // H = 30: 30 mod 3 = 0 -> a (key 1) primary, b rank 1, c rank 2.
    let s = TURN_MIN_SPACING_SECS;
    let step = TURN_FALLBACK_STEP_SECS;
    for (key, rank) in [(1u8, 0i64), (2, 1), (3, 2)] {
        let earliest = s + rank * step;
        assert_eq!(
            check(H, key, earliest - 1),
            Err(TurnError::TooEarly {
                rank: rank as u64,
                earliest_millis: PARENT + earliest * 1_000,
                timestamp_millis: PARENT + earliest * 1_000 - 1_000
            }),
            "key {key} one second early"
        );
        // One millisecond early is still early: the interval is compared at
        // the header's millisecond precision, not floored to seconds.
        assert!(check_ms(H, key, earliest * 1_000 - 1).is_err(), "key {key} 1 ms early");
        assert_eq!(check(H, key, earliest), Ok(()), "key {key} on time");
        assert_eq!(check(H, key, earliest + 500), Ok(()), "key {key} late");
    }
    // H + 1 -> b primary, c rank 1, a rank 2.
    assert_eq!(check(H + 1, 2, s), Ok(()));
    assert!(check(H + 1, 1, s + step).is_err());
    assert_eq!(check(H + 1, 1, s + 2 * step), Ok(()));
}

/// Seconds floored separately would let these through: the parent at
/// x.250 s and the block at (x + 60).100 s are 60 s apart as floored seconds
/// but only 59.85 s apart in fact.
#[test]
fn the_interval_is_not_floored_to_seconds() {
    let _g = install();
    assert!(check_ms(H, 1, 59_850).is_err());
    assert!(check_ms(H, 1, 59_999).is_err());
    assert_eq!(check_ms(H, 1, 60_000), Ok(()));
}

#[test]
fn non_members_unknown_parents_and_unseeded_chains() {
    let _g = install();
    assert_eq!(check(H, 9, 10_000), Err(TurnError::NotAMember));
    assert_eq!(check_producer_turn(&block(H, 1, PARENT + 60_000), &history(), None), Err(TurnError::ParentUnknown));
    // A chain that never seeded a producer set is not gated (as the authority gate).
    assert_eq!(check_producer_turn(&block(H, 9, PARENT + 1_000), &[], Some(PARENT)), Ok(()));
}

#[test]
fn a_set_change_moves_the_roster_at_its_effective_height() {
    let _g = install();
    let mut h = history();
    // From H + 10 the set is a and d: d takes c's place in the rotation.
    h.push(ProducerSetChange::new(1, H + 10, vec![member("a", 1), member("d", 4)]));
    let at = |height: u64, key: u8, after: i64| check_producer_turn(&block(height, key, PARENT + after * 1_000), &h, Some(PARENT));
    assert_eq!(at(H + 9, 3, TURN_MIN_SPACING_SECS + 2 * TURN_FALLBACK_STEP_SECS), Ok(())); // c still seated
    assert_eq!(at(H + 10, 3, 10_000), Err(TurnError::NotAMember));
    // H + 10 = 40, 40 mod 2 = 0 -> a primary, d rank 1.
    assert_eq!(at(H + 10, 1, TURN_MIN_SPACING_SECS), Ok(()));
    assert!(at(H + 10, 4, TURN_MIN_SPACING_SECS).is_err());
    assert_eq!(at(H + 10, 4, TURN_MIN_SPACING_SECS + TURN_FALLBACK_STEP_SECS), Ok(()));
}
