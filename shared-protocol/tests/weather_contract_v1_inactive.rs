//! `weather_contract_v1` (appended last, execution-layer proof of concept) is
//! registered, unscheduled, behaviourless (`has_behaviour = false`, so a
//! genesis schedule naming it fails closed) and not live-schedulable, so no
//! chain can turn it on with this binary. Older binaries halt cleanly at an
//! activation height naming it.

use wrfcoin_shared_protocol::crypto::chain_binding::{
    ActivationScheduleError, ActivationTableError, ConsensusFeature, FeatureSchedule,
    GENESIS_ACTIVATION_SCHEDULE_KEY, feature_active, weather_contract_v1_active,
};
use wrfcoin_shared_protocol::crypto::protocol_support::{
    KNOWN_FEATURES, boot_refused, upgrade_required_in_schedule, upgrade_required_in_schedule_with,
};

const NAME: &str = "weather_contract_v1";

#[test]
fn feature_is_registered_last_unscheduled_and_fail_closed() {
    let feature = ConsensusFeature::WeatherContractV1;
    assert_eq!(feature.name(), NAME);
    assert_eq!(ConsensusFeature::parse(NAME), Some(feature));
    // The wire ordinal is its position in `ALL`, not hard-coded here: a
    // sibling feature may take the next ordinal first and this one moves on
    // rebase. It is appended last, so no earlier ordinal changes.
    let ordinal = ConsensusFeature::ALL
        .iter()
        .position(|f| *f == feature)
        .expect("registered");
    assert_eq!(
        bincode::serialize(&feature).unwrap(),
        (ordinal as u32).to_le_bytes()
    );
    // Only features appended after it follow it.
    const APPENDED_AFTER: &[ConsensusFeature] = &[
        ConsensusFeature::NftMutationV1,
        ConsensusFeature::StateRootCheckV1,
        ConsensusFeature::ProducerSetChangeV1,
        ConsensusFeature::ProducerTurnOrderV1,
        ConsensusFeature::ProducerEquivocationV1,
        ConsensusFeature::AttesterEquivocationV1,
        ConsensusFeature::ShortScheduleRunupV1,
        ConsensusFeature::StationOwnerUpgradeGuardV1,
    ];
    assert_eq!(&ConsensusFeature::ALL[ordinal + 1..], APPENDED_AFTER);
    // Every earlier ordinal is where it was.
    for (ordinal, earlier) in ConsensusFeature::ALL.iter().enumerate().take(ordinal) {
        assert_eq!(
            bincode::serialize(earlier).unwrap(),
            (ordinal as u32).to_le_bytes(),
            "{earlier}"
        );
    }
    assert!(
        !feature.has_behaviour(),
        "proof of concept: nothing reads the gate yet"
    );
    assert_eq!(KNOWN_FEATURES.get(ordinal), Some(&NAME));
    assert_eq!(KNOWN_FEATURES.len(), ConsensusFeature::ALL.len());

    // Never live-schedulable with this binary, on any chain.
    for node in [None, Some("ab".repeat(32)), Some("cd".repeat(32))] {
        assert!(!feature.schedulable(node.as_deref()), "{node:?}");
    }

    assert!(!FeatureSchedule::default().active(feature, u64::MAX));
    for height in [0, 1, 52_000, 1_000_000, u64::MAX] {
        assert!(!feature_active(feature, height));
        assert!(!weather_contract_v1_active(height));
    }

    // A genesis schedule naming it is refused while has_behaviour is false.
    let err = FeatureSchedule::from_genesis_metadata(vec![(
        GENESIS_ACTIVATION_SCHEDULE_KEY,
        "0:v1,60000:weather_contract_v1",
    )])
    .expect_err("behaviourless feature must be refused at genesis resolution");
    assert_eq!(
        err,
        ActivationScheduleError::Invalid(ActivationTableError::FeatureWithoutBehaviour {
            feature: NAME.into()
        })
    );
}

#[test]
fn older_binaries_without_weather_contract_v1_halt_at_its_activation_height() {
    let at = 90_000;
    assert_eq!(
        upgrade_required_in_schedule(&format!("0:v1,{at}:{NAME}")),
        None
    );
    // A binary that knows every feature except this one.
    let earlier: Vec<&str> = KNOWN_FEATURES.iter().copied().filter(|f| *f != NAME).collect();
    assert!(!earlier.contains(&NAME));
    let halt =
        upgrade_required_in_schedule_with(&format!("0:v1,{at}:{NAME}"), &earlier).expect("halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    assert!(!boot_refused(&halt, at - 1));
    assert!(boot_refused(&halt, at));
}
