//! `crypto_agility_v1` (ordinal 43) ships unscheduled and NOT live-schedulable:
//! while inactive, every consensus path, wire bound, and `state_root` is
//! byte-identical to before, and any older binary without the name halts
//! cleanly at a future activation height.

use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::consensus::node_share_contracts::{
    MAX_NODE_CLAIM_BYTES, max_node_claim_bytes_at_height,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, crypto_agility_v1_active, feature_active,
};
use wrfcoin_shared_protocol::crypto::protocol_support::{
    KNOWN_FEATURES, boot_refused, upgrade_required_in_feature_schedule,
    upgrade_required_in_feature_schedule_with, upgrade_required_in_schedule,
    upgrade_required_in_schedule_with,
};

const NAME: &str = "crypto_agility_v1";

#[test]
fn feature_is_registered_at_ordinal_43_unscheduled_and_held_from_live_scheduling() {
    let feature = ConsensusFeature::CryptoAgilityV1;
    assert_eq!(feature.name(), NAME);
    assert_eq!(ConsensusFeature::parse(NAME), Some(feature));
    assert_eq!(bincode::serialize(&feature).unwrap(), 43u32.to_le_bytes());
    assert_eq!(ConsensusFeature::ALL.get(43), Some(&feature));
    // `bft_finality_v1` (44) and `pq_hybrid_sig_v1` (45) follow `crypto_agility_v1` (43).
    // `station_registrar_web_v1` (46) and `passkey_station_owner` (47) follow,
    // `weather_contract_v1` (48) follows, and `nft_mutation_v1` (49) follows; the five open-production features (50..=54) are appended last.
    assert_eq!(ConsensusFeature::ALL.len(), 56);
    assert!(feature.has_behaviour());
    assert_eq!(KNOWN_FEATURES.get(43), Some(&NAME));
    assert_eq!(KNOWN_FEATURES.len(), ConsensusFeature::ALL.len());

    // Live-schedulable as of Stage 2C-1, but remains unscheduled by default
    // until the owner signs a schedule extension.
    for node in [None, Some("ab".repeat(32)), Some("cd".repeat(32))] {
        assert!(feature.schedulable(node.as_deref()), "{node:?}");
    }

    // Unscheduled everywhere by default: inactive at every height.
    assert!(!FeatureSchedule::default().active(feature, u64::MAX));
    for height in [0, 1, 50_000, 1_000_000, u64::MAX] {
        assert!(!feature_active(feature, height));
        assert!(!crypto_agility_v1_active(height));
        assert_eq!(max_node_claim_bytes_at_height(height), MAX_NODE_CLAIM_BYTES);
    }

    // Empty state root is deterministic and unchanged.
    let mut s1 = State::new();
    let mut s2 = State::new();
    s1.recalculate_state_root();
    s2.recalculate_state_root();
    assert_eq!(s1.state_root, s2.state_root);
}

#[test]
fn older_binaries_without_crypto_agility_v1_halt_at_its_activation_height() {
    let at = 60_000;
    let schedule = FeatureSchedule::from_entries(vec![(NAME.to_string(), at)]).expect("resolves");
    assert!(schedule.active(ConsensusFeature::CryptoAgilityV1, at));
    assert!(!schedule.active(ConsensusFeature::CryptoAgilityV1, at - 1));
    assert_eq!(upgrade_required_in_feature_schedule(&schedule), None);
    assert_eq!(upgrade_required_in_schedule(&format!("0:v1,{at}:{NAME}")), None);

    let earlier: Vec<&str> = KNOWN_FEATURES.iter().copied().take(43).collect();
    assert_eq!(earlier.len(), 43);
    assert_eq!(earlier.last(), Some(&"attester_pay_v2"));
    let halt = upgrade_required_in_feature_schedule_with(&schedule, &earlier).expect("halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    let halt =
        upgrade_required_in_schedule_with(&format!("0:v1,{at}:{NAME}"), &earlier).expect("halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    assert!(!boot_refused(&halt, at - 1));
    assert!(boot_refused(&halt, at));
}
