//! #3565 split (owner 2026-11-23): `late_data_pay` is schedulable, with its
//! curve unchanged, only at least `LATE_DATA_PAY_DEVICE_LIMIT_LEAD_BLOCKS`
//! (2,000) blocks after `device_submission_limit`. ADMISSION POLICY
//! (`check_admission_policy`), the same shape as the limit's own
//! submitter-key lead. The pay curve still reads only its own flag.
//!
//! Own test binary: nothing here installs a schedule, so the node's effective
//! schedule names neither feature.

use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, LATE_DATA_PAY_DEVICE_LIMIT_LEAD_BLOCKS, late_data_pay_schedule_allowed,
};
use wrfcoin_shared_protocol::governance::schedule_extension::{
    FeatureScheduleExtension, ScheduleEntry, ScheduleExtensionError, check_admission_policy,
    check_late_data_pay_dependency,
};

const LEAD: u64 = LATE_DATA_PAY_DEVICE_LIMIT_LEAD_BLOCKS;

fn extension(entries: &[(&str, u64)]) -> FeatureScheduleExtension {
    let mut entries: Vec<ScheduleEntry> = entries
        .iter()
        .map(|(f, h)| ScheduleEntry::new(*f, *h))
        .collect();
    entries
        .sort_by(|a, b| (a.activation_height, &a.feature).cmp(&(b.activation_height, &b.feature)));
    FeatureScheduleExtension {
        chain_id: "888".into(),
        network_id: "testnet".into(),
        genesis_hash: "ab".repeat(32),
        sequence: 0,
        entries,
        version_steps: Vec::new(),
        min_protocol_version: 1,
        release_commit: "cd".repeat(20),
    }
}

fn too_early(result: Result<(), ScheduleExtensionError>) -> Option<(u64, Option<u64>)> {
    match result {
        Err(ScheduleExtensionError::LateDataPayTooEarly {
            activation_height,
            device_limit_activation,
        }) => Some((activation_height, device_limit_activation)),
        _ => None,
    }
}

#[test]
fn the_lead_rule() {
    assert_eq!(LEAD, 2_000);
    assert!(
        !late_data_pay_schedule_allowed(60_000, None),
        "the limit must be scheduled"
    );
    assert!(!late_data_pay_schedule_allowed(46_999, Some(45_000)));
    assert!(late_data_pay_schedule_allowed(47_000, Some(45_000)));
    assert!(
        !late_data_pay_schedule_allowed(47_000, Some(u64::MAX)),
        "no overflow"
    );
    assert!(
        !late_data_pay_schedule_allowed(45_000, Some(45_000)),
        "not in the same block"
    );
}

#[test]
fn schedulable_on_every_chain_instance() {
    for node in [None, Some("ab".repeat(32)), Some("cd".repeat(32))] {
        assert!(
            ConsensusFeature::LateDataPay.schedulable(node.as_deref()),
            "{node:?}"
        );
    }
    // The name and wire ordinal are unchanged.
    let f = ConsensusFeature::LateDataPay;
    assert_eq!(f.name(), "late_data_pay");
    assert_eq!(ConsensusFeature::ALL.get(35), Some(&f));
    assert!(f.has_behaviour());
}

#[test]
fn the_dependency_check() {
    // Nothing relevant named: admitted.
    assert!(
        check_late_data_pay_dependency(&extension(&[("transfer_fee_burn", 9)]), None, None).is_ok()
    );
    // Both in one extension, far enough apart: admitted; too close: refused.
    assert!(
        check_late_data_pay_dependency(
            &extension(&[
                ("device_submission_limit", 45_000),
                ("late_data_pay", 47_000)
            ]),
            None,
            None
        )
        .is_ok()
    );
    assert_eq!(
        too_early(check_late_data_pay_dependency(
            &extension(&[
                ("device_submission_limit", 45_001),
                ("late_data_pay", 47_000)
            ]),
            None,
            None
        )),
        Some((47_000, Some(45_001)))
    );
    // Late-data pay alone, the limit never scheduled: refused.
    assert_eq!(
        too_early(check_late_data_pay_dependency(
            &extension(&[("late_data_pay", 47_000)]),
            None,
            None
        )),
        Some((47_000, None))
    );
    // Late-data pay alone, the limit already scheduled on the node: the node's height counts.
    assert!(
        check_late_data_pay_dependency(
            &extension(&[("late_data_pay", 47_000)]),
            Some(45_000),
            None
        )
        .is_ok()
    );
    assert_eq!(
        too_early(check_late_data_pay_dependency(
            &extension(&[("late_data_pay", 46_999)]),
            Some(45_000),
            None
        )),
        Some((46_999, Some(45_000)))
    );
    // The limit alone: fine with no late-data pay scheduled; checked against a scheduled one.
    assert!(
        check_late_data_pay_dependency(
            &extension(&[("device_submission_limit", 45_000)]),
            None,
            None
        )
        .is_ok()
    );
    assert!(
        check_late_data_pay_dependency(
            &extension(&[("device_submission_limit", 45_000)]),
            None,
            Some(47_000)
        )
        .is_ok()
    );
    assert_eq!(
        too_early(check_late_data_pay_dependency(
            &extension(&[("device_submission_limit", 45_001)]),
            None,
            Some(47_000)
        )),
        Some((47_000, Some(45_001)))
    );
}

#[test]
fn admission_policy_runs_the_dependency_check() {
    // This process schedules nothing, so the node's schedule names neither.
    assert_eq!(
        too_early(check_admission_policy(
            &extension(&[("late_data_pay", 47_000)]),
            None
        )),
        Some((47_000, None))
    );
    assert!(
        check_admission_policy(
            &extension(&[
                ("station_submitter_key", 43_000),
                ("device_submission_limit", 45_000),
                ("late_data_pay", 47_000),
            ]),
            None
        )
        .is_ok()
    );
    // The limit's own lead still applies first.
    assert!(matches!(
        check_admission_policy(
            &extension(&[
                ("station_submitter_key", 44_000),
                ("device_submission_limit", 45_000),
                ("late_data_pay", 47_000)
            ]),
            None
        ),
        Err(ScheduleExtensionError::DeviceSubmissionLimitTooEarly { .. })
    ));
    // The message names both features.
    let err = check_admission_policy(&extension(&[("late_data_pay", 47_000)]), None).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("late_data_pay") && text.contains("device_submission_limit"),
        "{text}"
    );
}
