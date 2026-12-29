//! `short_schedule_runup_v1` ON: 300 blocks on chain 888 from its activation,
//! 2,000 everywhere else and before. Every decision is a function of the
//! extension, the carrying height and the parent state's schedule.

use rand::SeedableRng;
use rand::rngs::StdRng;

use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::crypto::chain_binding::ConsensusFeature;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::{
    FeatureScheduleExtension, GovernanceSignature, MIN_RUNUP_BLOCKS, SCHEDULE_EXTENSION_FEATURE,
    SHORT_RUNUP_BLOCKS, SHORT_RUNUP_GENESIS_HASH, ScheduleEntry, ScheduleExtensionContext,
    SignedFeatureScheduleExtension, check_admission_policy, latest_carrying_height,
    min_runup_blocks,
};

const OTHER: &str = "abababababababababababababababababababababababababababababababab";
const SWITCH: &str = "short_schedule_runup_v1";
/// The height the switch activates in the on-chain cases.
const S: u64 = 5_000;

fn key() -> PrivateKey {
    PrivateKey::generate(&mut StdRng::seed_from_u64(300))
}

fn allow() -> Vec<String> {
    vec![
        PublicKey::from_private_key(&key())
            .to_hex()
            .to_ascii_lowercase(),
    ]
}

fn signed(
    chain: &str,
    genesis: &str,
    sequence: u64,
    entries: &[(&str, u64)],
) -> SignedFeatureScheduleExtension {
    let extension = FeatureScheduleExtension {
        chain_id: chain.into(),
        network_id: if chain == "111" { "mainnet" } else { "testnet" }.into(),
        genesis_hash: genesis.into(),
        sequence,
        entries: entries
            .iter()
            .map(|(n, h)| ScheduleEntry::new(*n, *h))
            .collect(),
        version_steps: Vec::new(),
        min_protocol_version: 3,
        release_commit: "short-runup".into(),
    };
    let signature = GovernanceSignature {
        signer_pubkey: allow()[0].clone(),
        signature: key().sign(&extension.preimage()).to_hex(),
    };
    SignedFeatureScheduleExtension {
        extension,
        signatures: vec![signature],
    }
}

fn gate() -> Vec<(String, u64)> {
    vec![(SCHEDULE_EXTENSION_FEATURE.to_string(), 2)]
}

fn apply(
    state: &mut State,
    extension: &SignedFeatureScheduleExtension,
    carry: u64,
    base: &[(String, u64)],
) -> Result<(), String> {
    let allow = allow();
    let context = ScheduleExtensionContext {
        chain_id: &extension.extension.chain_id,
        network_id: &extension.extension.network_id,
        genesis_hash: &extension.extension.genesis_hash,
        allowlist: &allow,
    };
    state
        .apply_feature_schedule_extension_with(extension, carry, &context, base)
        .map_err(|e| e.to_string())
}

/// A state whose applied extensions schedule the switch at `S`, carried the
/// long way (2,000 blocks ahead).
fn switched(chain: &str, genesis: &str) -> State {
    let mut state = State::new();
    apply(
        &mut state,
        &signed(chain, genesis, 0, &[(SWITCH, S)]),
        S - MIN_RUNUP_BLOCKS,
        &gate(),
    )
    .expect("the switch itself schedules with the long run-up");
    state
}

fn try_at(parent: &State, chain: &str, genesis: &str, carry: u64, offset: u64) -> bool {
    let mut state = parent.clone();
    let extension = signed(
        chain,
        genesis,
        1,
        &[("verify_unit_pricing", carry + offset)],
    );
    apply(&mut state, &extension, carry, &gate()).is_ok()
}

#[test]
fn boundaries_on_888_from_the_activation() {
    let state = switched("888", SHORT_RUNUP_GENESIS_HASH);
    for carry in [S, S + 1, S + 10_000] {
        // The first extension after the switch must not precede it (append order).
        assert!(
            !try_at(&state, "888", SHORT_RUNUP_GENESIS_HASH, carry, 299),
            "299 at {carry}"
        );
        assert!(
            try_at(&state, "888", SHORT_RUNUP_GENESIS_HASH, carry, 300),
            "300 at {carry}"
        );
        assert!(
            try_at(&state, "888", SHORT_RUNUP_GENESIS_HASH, carry, 301),
            "301 at {carry}"
        );
    }
}

#[test]
fn just_before_the_activation_the_long_run_up_applies() {
    let state = switched("888", SHORT_RUNUP_GENESIS_HASH);
    for carry in [S - 1, S - 300] {
        assert!(
            !try_at(&state, "888", SHORT_RUNUP_GENESIS_HASH, carry, 300),
            "300 at {carry}"
        );
        assert!(!try_at(
            &state,
            "888",
            SHORT_RUNUP_GENESIS_HASH,
            carry,
            1_999
        ));
        assert!(try_at(
            &state,
            "888",
            SHORT_RUNUP_GENESIS_HASH,
            carry,
            2_000
        ));
    }
}

#[test]
fn every_other_chain_keeps_2000_even_with_the_switch_applied() {
    for (chain, genesis) in [
        ("111", OTHER),
        ("888", OTHER),
        ("777", SHORT_RUNUP_GENESIS_HASH),
    ] {
        let state = switched(chain, genesis);
        assert!(
            !try_at(&state, chain, genesis, S + 10, 300),
            "{chain} {genesis}"
        );
        assert!(!try_at(&state, chain, genesis, S + 10, 1_999));
        assert!(try_at(&state, chain, genesis, S + 10, 2_000));
    }
}

#[test]
fn admission_names_the_switch_only_on_888() {
    let feature = ConsensusFeature::ShortScheduleRunupV1;
    assert!(feature.schedulable(Some(SHORT_RUNUP_GENESIS_HASH)));
    assert!(!feature.schedulable(Some(OTHER)));
    assert!(!feature.schedulable(None));
    let on_888 = signed("888", SHORT_RUNUP_GENESIS_HASH, 0, &[(SWITCH, S)]).extension;
    check_admission_policy(&on_888, Some(SHORT_RUNUP_GENESIS_HASH)).expect("admitted on 888");
    let on_111 = signed("111", OTHER, 0, &[(SWITCH, S)]).extension;
    assert!(check_admission_policy(&on_111, Some(OTHER)).is_err());
}

#[test]
fn the_extension_that_carries_the_switch_waits_2000_for_every_entry() {
    let mut state = State::new();
    let carry = 10_000;
    let short = signed("888", SHORT_RUNUP_GENESIS_HASH, 0, &[(SWITCH, carry + 300)]);
    assert!(apply(&mut state, &short, carry, &gate()).is_err());
    let mixed = signed(
        "888",
        SHORT_RUNUP_GENESIS_HASH,
        0,
        &[
            (SWITCH, carry + 2_000),
            ("verify_unit_pricing", carry + 2_000),
        ],
    );
    apply(&mut state, &mixed, carry, &gate()).expect("both at the long run-up");
}

/// A reorg at the switch's own activation: the switch was carried 2,000 blocks
/// earlier, so both branches hold it and judge by the carrying height alone.
#[test]
fn branches_around_the_activation_agree() {
    let common = switched("888", SHORT_RUNUP_GENESIS_HASH);
    let short = signed(
        "888",
        SHORT_RUNUP_GENESIS_HASH,
        1,
        &[("verify_unit_pricing", S + 300)],
    );
    // Branch A carries it at S (accepted); branch B at S - 1 (refused).
    let mut a = common.clone();
    let mut b = common.clone();
    apply(&mut a, &short, S, &gate()).expect("at the activation");
    assert!(
        apply(&mut b, &short, S - 1, &gate()).is_err(),
        "one block earlier"
    );
    // Reorging from A to B and back reproduces the same states.
    b.recalculate_state_root();
    let mut again = common.clone();
    again.recalculate_state_root();
    assert_eq!(
        b.state_root, again.state_root,
        "a refused extension leaves no trace"
    );
    let mut a2 = common.clone();
    apply(&mut a2, &short, S, &gate()).expect("same decision on replay");
    a.recalculate_state_root();
    a2.recalculate_state_root();
    assert_eq!(a.state_root, a2.state_root);
}

/// Restart: a state read back from disk bytes judges the same way.
#[test]
fn a_restored_state_judges_the_same() {
    let state = switched("888", SHORT_RUNUP_GENESIS_HASH);
    let bytes = bincode::serialize(&state).expect("encode");
    let restored: State = bincode::deserialize(&bytes).expect("decode");
    assert!(try_at(&restored, "888", SHORT_RUNUP_GENESIS_HASH, S, 300));
    assert!(!try_at(
        &restored,
        "888",
        SHORT_RUNUP_GENESIS_HASH,
        S - 1,
        300
    ));
}

#[test]
fn the_reported_deadline_matches_the_window() {
    let g = SHORT_RUNUP_GENESIS_HASH;
    for activation in [S - 500, S + 299, S + 300, S + 2_299, S + 10_000] {
        let latest = latest_carrying_height("888", g, activation, Some(S));
        let ok = |c: u64| c + min_runup_blocks("888", g, c, Some(S)) <= activation;
        assert!(ok(latest), "{activation}: {latest} must be carriable");
        assert!(
            !ok(latest + 1) || latest + 1 == S && !ok(S),
            "{activation}: {latest} is the last"
        );
    }
    assert_eq!(
        latest_carrying_height("111", OTHER, S + 10_000, Some(S)),
        S + 8_000
    );
    assert_eq!(SHORT_RUNUP_BLOCKS, 300);
    assert_eq!(MIN_RUNUP_BLOCKS, 2_000);
}

#[test]
fn signed_station_owner_guard_is_admitted_on_888_and_crosses_at_the_recorded_height() {
    use wrfcoin_shared_protocol::crypto::chain_binding::FeatureSchedule;
    let name = "station_owner_upgrade_guard_v1";
    let feature = ConsensusFeature::StationOwnerUpgradeGuardV1;
    assert_eq!(ConsensusFeature::parse(name), Some(feature));
    assert!(feature.has_behaviour());
    assert!(!feature.schedulable(None));
    let genesis = SHORT_RUNUP_GENESIS_HASH;
    let extension = signed("888", genesis, 0, &[(name, S)]);
    check_admission_policy(&extension.extension, Some(genesis)).unwrap();
    assert!(check_admission_policy(&extension.extension, Some(OTHER)).is_err());
    let mut state = State::new();
    let mut invalid = extension.clone();
    invalid.extension.entries[0].activation_height += 1;
    assert!(apply(&mut state, &invalid, S - MIN_RUNUP_BLOCKS, &gate()).is_err());
    assert!(apply(&mut state, &extension, S - MIN_RUNUP_BLOCKS + 1, &gate()).is_err());
    apply(&mut state, &extension, S - MIN_RUNUP_BLOCKS, &gate()).unwrap();
    let schedule = FeatureSchedule::from_entries(state.feature_schedule_extension_entries()).unwrap();
    assert!(!schedule.active(feature, S - 1));
    assert!(schedule.active(feature, S));
    assert!(!FeatureSchedule::default().active(feature, u64::MAX));
}
