//! Offline review fixture only. Never installs a schedule or constructs a block.
use wrfcoin_shared_protocol::crypto::{
    chain_binding::{
        ChainIdentity, ConsensusFeature, FeatureSchedule, SigningProtocolVersion,
        device_submission_limit_active_with, parse_genesis_activation_schedule,
        resolve_uncut_chain_protocol_with_schedule,
    },
    mainnet,
};

fn proposal() -> String {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("common/staged-mainnet-schedule.json")).unwrap();
    assert_eq!(fixture["purpose"], "review_only");
    assert_eq!(fixture["chain_id"], "111");
    assert_eq!(fixture["network_id"], "mainnet");
    fixture["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(",")
}

fn schedule(raw: &str) -> FeatureSchedule {
    let parsed = parse_genesis_activation_schedule(raw).unwrap();
    assert_eq!(parsed.versions, [(0, SigningProtocolVersion::V2)]);
    assert_eq!(parsed.features.len(), 28);
    FeatureSchedule::from_entries(parsed.features).unwrap()
}

#[test]
fn staged_station_leads_fit_but_current_mainnet_genesis_refuses() {
    use ConsensusFeature::{DeviceSubmissionLimit, LateDataPay, StationSubmitterKey};
    let proposed = proposal();
    let original = proposed
        .replace("2002:device_submission_limit", "2:device_submission_limit")
        .replace("4002:late_data_pay", "2:late_data_pay");
    let old = schedule(&original);
    let new = schedule(&proposed);

    // Reverting just the two heights must recover the complete accepted base.
    mainnet::validate_schedule(&original).unwrap();
    assert_eq!(
        mainnet::station_lead_conflicts(&old),
        [DeviceSubmissionLimit, LateDataPay]
    );
    assert!(mainnet::station_lead_conflicts(&new).is_empty());
    assert_eq!(new.activation_height("paymaster"), None);
    assert_eq!(new.activation_height("transfer_fee_burn"), None);
    assert_eq!(new.activation_height(StationSubmitterKey.name()), Some(2));
    assert_eq!(
        new.activation_height(DeviceSubmissionLimit.name()),
        Some(2_002)
    );
    assert_eq!(new.activation_height(LateDataPay.name()), Some(4_002));
    for h in 1..=4_003 {
        assert_eq!(new.active(StationSubmitterKey, h), h >= 2);
        assert_eq!(old.active(DeviceSubmissionLimit, h), h >= 2);
        assert_eq!(new.active(DeviceSubmissionLimit, h), h >= 2_002);
        for variant in [&old, &new] {
            assert_eq!(
                device_submission_limit_active_with(|f, at| variant.active(f, at), h),
                h >= 2_002
            );
        }
        assert_eq!(old.active(LateDataPay, h), h >= 2);
        assert_eq!(new.active(LateDataPay, h), h >= 4_002);
    }

    let resolve = |raw: &str| {
        resolve_uncut_chain_protocol_with_schedule(
            Some(SigningProtocolVersion::V2),
            &ChainIdentity::new("111", "mainnet"),
            Some(raw),
        )
    };
    assert!(resolve(&original).is_ok());
    assert!(mainnet::validate_schedule(&proposed).is_err());
    assert!(resolve(&proposed).is_err());
}

#[test]
fn staged_each_one_block_shortfall_has_its_own_conflict() {
    use ConsensusFeature::{DeviceSubmissionLimit, LateDataPay};
    let proposed = proposal();
    let early_device = proposed.replace(
        "2002:device_submission_limit",
        "2001:device_submission_limit",
    );
    let early_pay = proposed.replace("4002:late_data_pay", "4001:late_data_pay");
    assert_eq!(
        mainnet::station_lead_conflicts(&schedule(&early_device)),
        [DeviceSubmissionLimit]
    );
    assert_eq!(
        mainnet::station_lead_conflicts(&schedule(&early_pay)),
        [LateDataPay]
    );
}
