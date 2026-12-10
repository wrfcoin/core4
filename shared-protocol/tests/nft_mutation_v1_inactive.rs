//! `nft_mutation_v1` shipped unscheduled: registration, the halt of older
//! binaries, and refusal of every `NftAction` while it is inactive.

#[path = "common/nft_mutation_fixture.rs"]
mod fixture;

use fixture::*;
use wrfcoin_shared_protocol::blockchain::transaction::TransactionType;
use wrfcoin_shared_protocol::crypto::chain_binding::{ConsensusFeature, FeatureSchedule, feature_active};
use wrfcoin_shared_protocol::crypto::protocol_support::{
    KNOWN_FEATURES, boot_refused, upgrade_required_in_feature_schedule,
    upgrade_required_in_feature_schedule_with,
};
use wrfcoin_shared_protocol::nft::mutation::{nft_mutation_v1_active, state_root_section};

const NAME: &str = "nft_mutation_v1";

/// The ordinal is not hard-coded: another unscheduled feature may take the
/// next free slot first, and this one then moves on rebase. What must hold is
/// that it is APPENDED (after every feature an earlier release knew) and that
/// its wire ordinal is its position.
fn ordinal() -> usize {
    ConsensusFeature::ALL.iter().position(|f| *f == ConsensusFeature::NftMutationV1).expect("registered")
}

#[test]
fn feature_is_registered_appended_unscheduled_and_held() {
    let feature = ConsensusFeature::NftMutationV1;
    let at = ordinal();
    assert_eq!(feature.name(), NAME);
    assert_eq!(ConsensusFeature::parse(NAME), Some(feature));
    assert!(at > ConsensusFeature::ALL.iter().position(|f| *f == ConsensusFeature::PqHybridSigV1).unwrap());
    assert_eq!(bincode::serialize(&feature).unwrap(), (at as u32).to_le_bytes());
    assert!(feature.has_behaviour());
    assert_eq!(KNOWN_FEATURES.get(at), Some(&NAME));
    assert_eq!(KNOWN_FEATURES.len(), ConsensusFeature::ALL.len());
    for node in [None, Some("ab".repeat(32)), Some("cd".repeat(32))] {
        assert!(!feature.schedulable(node.as_deref()), "held on {node:?}");
    }
    assert!(!FeatureSchedule::default().active(feature, u64::MAX));
    for height in [0, 1, 50_000, u64::MAX] {
        assert!(!feature_active(feature, height));
        assert!(!nft_mutation_v1_active(height));
    }
}

#[test]
fn nft_action_is_appended_after_every_earlier_tx_type() {
    let index = |t: TransactionType| u32::from_le_bytes(bincode::serialize(&t).unwrap().try_into().unwrap());
    // TaggedKeyUpgrade (45) is the last type an earlier release knew.
    assert_eq!(index(TransactionType::TaggedKeyUpgrade), 45);
    assert!(index(TransactionType::NftAction) > 45);
}

#[test]
fn older_binaries_halt_at_its_activation_height() {
    let at = 90_000;
    let schedule = FeatureSchedule::from_entries(vec![(NAME.to_string(), at)]).expect("resolves");
    assert!(schedule.active(ConsensusFeature::NftMutationV1, at));
    assert!(!schedule.active(ConsensusFeature::NftMutationV1, at - 1));
    assert_eq!(upgrade_required_in_feature_schedule(&schedule), None, "this binary follows it");

    let earlier: Vec<&str> = KNOWN_FEATURES.iter().copied().take(ordinal()).collect();
    assert!(!earlier.contains(&NAME));
    let halt = upgrade_required_in_feature_schedule_with(&schedule, &earlier).expect("an older binary halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    assert!(!boot_refused(&halt, at - 1));
    assert!(boot_refused(&halt, at));
}

#[test]
fn every_action_is_refused_while_inactive_and_state_is_untouched() {
    let mut state = genesis_state();
    let root = state.state_root;
    let material = state.state_root_material();
    let id = wrfcoin_shared_protocol::nft::mutation::weather_nft_id(&chain_id(), STATION, MODEL, 1_765_299_940);
    for (what, action) in [
        ("mint", mint_by(&alice(), STATION, 1_765_299_940)),
        ("transfer", transfer_by(&alice(), &id, &bob(), 1_765_300_000)),
        ("verify", verify_by(&oracle(), &id, true, 9_000, 1_765_300_000)),
    ] {
        for height in [1, 2, 1_000_000] {
            assert!(apply(&mut state, action.clone(), height, 1_765_300_000).is_err(), "{what} at {height}");
        }
    }
    assert!(state.nfts.is_empty());
    assert!(state_root_section(&state).is_none());
    assert_eq!(state.state_root, root);
    assert_eq!(state.state_root_material(), material);
}

#[test]
fn only_signature_checked_identities_name_a_mempool_bucket() {
    use wrfcoin_shared_protocol::nft::mutation::admission_identity;
    let mint = mint_by(&alice(), STATION, 1_765_299_940);
    assert_eq!(admission_identity(&mint), Some(format!("account:{}", address_of(&alice()).to_hex())));
    // Anyone can claim an oracle id in a verify; its signature is only checked
    // at apply, so it must not land in that oracle's attestation bucket.
    assert_eq!(admission_identity(&verify_by(&mallory(), "wx1-00", true, 9_000, 1)), None);
}
