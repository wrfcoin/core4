//! `state_root_check_v1`: the post-state commitment at signing version 1.
//!
//! One process-wide schedule for this binary (`state_root_check_v1` at H = 10),
//! so every test takes the serial lock. The signing version stays V1 at every
//! height (no activation table is installed), which is chain 888's case.

use std::sync::{Mutex, MutexGuard, OnceLock};

use wrfcoin_shared_protocol::blockchain::block::{
    Block, STATE_ROOT_METADATA_KEY, state_root_commitment_required,
};
use wrfcoin_shared_protocol::blockchain::state::{State, StateError};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, SigningProtocolVersion, feature_active,
    install_feature_schedule, protocol_version_at,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES;

const H: u64 = 10;
const NAME: &str = "state_root_check_v1";

fn install() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        install_feature_schedule(FeatureSchedule::from_entries(vec![(NAME.into(), H)]).unwrap());
    });
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

/// The root a fresh state reaches after finalizing `height`: what an honest
/// producer commits for an empty block on an empty state.
fn honest_root(height: u64) -> String {
    let mut s = State::new();
    s.apply_block_finalization(height);
    s.state_root.to_string()
}

fn block_at(height: u64, root: Option<String>) -> Block {
    let mut b = Block::new(1, Hash::default(), Vec::new(), 1, height);
    if let Some(root) = root {
        b.metadata.insert(STATE_ROOT_METADATA_KEY.to_string(), root);
    }
    b
}

fn check(height: u64, root: Option<String>) -> Result<(), StateError> {
    let block = block_at(height, root);
    State::new().apply_block_finalization_checked_at(protocol_version_at(height), &block)
}

#[test]
fn registered_at_ordinal_50_with_behaviour_held_and_unscheduled_by_default() {
    let f = ConsensusFeature::StateRootCheckV1;
    assert_eq!(f.name(), NAME);
    assert_eq!(ConsensusFeature::parse(NAME), Some(f));
    assert_eq!(ConsensusFeature::ALL[50], f);
    assert_eq!(bincode::serialize(&f).unwrap(), 50u32.to_le_bytes());
    assert_eq!(KNOWN_FEATURES.get(50), Some(&NAME));
    assert!(f.has_behaviour());
    // Held until the whole open-production set is wired (one release).
    for node in [None, Some("ab".repeat(32))] {
        assert!(!f.schedulable(node.as_deref()), "{node:?}");
    }
    assert!(!FeatureSchedule::default().active(f, u64::MAX));
}

#[test]
fn below_activation_v1_reads_no_commitment() {
    let _g = install();
    assert_eq!(protocol_version_at(H - 1), SigningProtocolVersion::V1);
    assert!(!feature_active(ConsensusFeature::StateRootCheckV1, H - 1));
    assert!(!state_root_commitment_required(H - 1));
    // Missing, wrong and right commitments all pass: nothing is read.
    check(H - 1, None).expect("no commitment needed below H");
    check(H - 1, Some("ab".repeat(32))).expect("a wrong commitment is not read below H");
    check(H - 1, Some(honest_root(H - 1))).expect("right commitment below H");
}

#[test]
fn from_activation_v1_requires_and_compares_the_commitment() {
    let _g = install();
    for height in [H, H + 1, H + 500] {
        assert_eq!(protocol_version_at(height), SigningProtocolVersion::V1);
        assert!(state_root_commitment_required(height));
        check(height, Some(honest_root(height))).expect("matching commitment passes");
        assert!(
            matches!(check(height, None), Err(StateError::MissingStateRootCommitment { height: h }) if h == height),
            "missing commitment at {height}"
        );
        assert!(
            matches!(check(height, Some("ab".repeat(32))), Err(StateError::StateRootMismatch { height: h, .. }) if h == height),
            "wrong commitment at {height}"
        );
    }
}

#[test]
fn finalization_effects_match_the_unchecked_sink_on_both_sides() {
    let _g = install();
    for height in [H - 1, H] {
        let mut unchecked = State::new();
        unchecked.apply_block_finalization(height);
        let mut checked = State::new();
        checked
            .apply_block_finalization_checked_at(
                protocol_version_at(height),
                &block_at(height, Some(honest_root(height))),
            )
            .unwrap();
        assert_eq!(checked.state_root, unchecked.state_root, "{height}");
    }
}
