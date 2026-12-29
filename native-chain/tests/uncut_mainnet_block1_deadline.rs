//! Regression test for uncut native mainnet (chain 111) boot -> block 1 cut.
//!
//! Before block 1 exists, `schedule_extension_authority()` is `None`, so
//! `refresh_schedule_from_canonical_state` treats pinned-key features such as
//! `bond_admission_key` as unimplemented and installs a clean-halt deadline at
//! height 2. Once block 1 is mined or synced and `reresolve_base_schedule_if_block1`
//! installs the block-1 authority and resolves the schedule cleanly, that
//! provisional pre-block-1 deadline must be cleared so the node does not halt at
//! height 1 — while truly unknown features and non-provisional deadlines remain
//! strictly fail-closed.
//!
//! Own process: the base schedule, authority and deadline are process-wide.

use wrfcoin_native_chain::upgrade::{
    production_refused_at, refresh_schedule_from_canonical_state,
    reresolve_base_schedule_if_block1, tighten_upgrade_deadline, upgrade_deadline,
    UpgradeDeadline,
};
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    base_feature_schedule_is_provisional, install_uncut_chain_protocol,
    resolve_uncut_chain_protocol_with_schedule, ChainIdentity, SigningProtocolVersion,
    GENESIS_ACTIVATION_SCHEDULE_KEY,
    GENESIS_CHAIN_ID_KEY, GENESIS_GOVERNANCE_KEYS_KEY, GENESIS_NETWORK_ID_KEY,
    GENESIS_NODE_CHALLENGE_KEY, GENESIS_NODE_EPOCH_KEY, GENESIS_PROTOCOL_VERSION_KEY,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::mainnet::{ADMISSION_KEYS, PRODUCER_KEYS, REGISTRAR_KEYS};
use wrfcoin_shared_protocol::crypto::protocol_support::PROTOCOL_VERSION;
use wrfcoin_shared_protocol::governance::schedule_extension::schedule_extension_authority;

const MAINNET_111_SCHEDULE: &str = "0:v2,2:account_authorization_dispatch,2:advisory_governance,2:attester_pay_v2,2:bft_finality_v1,2:bond_admission_key,2:crypto_agility_v1,2:device_submission_limit,2:forecaster_key_binding,2:late_data_pay,2:node_share_settlement,2:passkey_bond_payout,2:passkey_p256_auth,2:station_owner_upgrade_guard_v1,2:pq_hybrid_sig_v1,2:reward_gross_outlier_guard,2:schedule_extension,2:security_key_spend,2:send_allowlist,2:station_active_reward_gate,2:station_owner_actions,2:station_owner_consent,2:station_owner_slash_identity,2:station_registrar_key,2:station_registration_nonce,2:station_submitter_key,2:streak_replay_recipient_parity,2:verify_unit_pricing,2:weather_skew_block_time_allowance";

// Public synthetic rehearsal keys (n*B demo points, sorted producers).
const P1: &str = "353c87af007e102ecfc37dc9e12b7fed6ea679f8b83f155dbb5b3faee9c16803"; // pragma: allowlist secret -- synthetic public key
const P2: &str = "71e6dd89d181c3bcd3b1626ccb7df76f0352622e026fcce99360cf9d7a78fb45"; // pragma: allowlist secret -- synthetic public key
const P3: &str = "7e922ada155d34d69da63e8724075221579a51cf76e090e8a214ff70e6abd08e"; // pragma: allowlist secret -- synthetic public key
const GOV: &str = "361ea18435fa428610a7dfdfb0c7b5215d4457603abf688e11a731b6f9d3ea7e"; // pragma: allowlist secret -- synthetic public key
const REG: &str = "72d1bd049568e22d22a9949cdf37ddb1b63bf485b82eec59b7ea2a8bbdf91315"; // pragma: allowlist secret -- synthetic public key
const ADM: &str = "00f19673cd9bd6c42012b2151a4cc72d8557adeb4d553b682ed9df6d8f640c7f"; // pragma: allowlist secret -- synthetic public key

#[test]
fn uncut_mainnet_111_clears_provisional_bond_admission_deadline_after_block1() {
    // 1. Fresh uncut node on native mainnet 111.
    let identity = ChainIdentity::new("111", "mainnet");
    let uncut = resolve_uncut_chain_protocol_with_schedule(
        Some(SigningProtocolVersion::V2),
        &identity,
        Some(MAINNET_111_SCHEDULE),
    )
    .expect("uncut mainnet 111 schedule");
    install_uncut_chain_protocol(uncut);
    assert!(base_feature_schedule_is_provisional());
    assert!(schedule_extension_authority().is_none());

    // Boot-load refresh sees no authority hash yet, so it fails closed at height 2.
    let state = State::default();
    let boot_deadline =
        refresh_schedule_from_canonical_state(&state, "boot load").expect("provisional deadline");
    assert_eq!(boot_deadline.height, 2);
    assert_eq!(boot_deadline.feature, "bond_admission_key");
    assert!(production_refused_at(1).is_none());
    assert!(production_refused_at(2).is_some());

    // 2. Block 1 of chain 111 becomes canonical with all required genesis keys.
    let mut block1 = Block::new(1, Hash::default(), Vec::new(), 1, 1);
    block1.metadata.insert(GENESIS_CHAIN_ID_KEY.into(), "111".into());
    block1.metadata.insert(GENESIS_NETWORK_ID_KEY.into(), "mainnet".into());
    block1.metadata.insert(GENESIS_PROTOCOL_VERSION_KEY.into(), "v2".into());
    block1
        .metadata
        .insert(GENESIS_ACTIVATION_SCHEDULE_KEY.into(), MAINNET_111_SCHEDULE.into());
    block1.metadata.insert(GENESIS_GOVERNANCE_KEYS_KEY.into(), GOV.into());
    block1.metadata.insert(PRODUCER_KEYS.into(), format!("{P1},{P2},{P3}"));
    block1.metadata.insert(REGISTRAR_KEYS.into(), REG.into());
    block1.metadata.insert(ADMISSION_KEYS.into(), ADM.into());
    block1.metadata.insert(GENESIS_NODE_EPOCH_KEY.into(), "512".into());
    block1.metadata.insert(GENESIS_NODE_CHALLENGE_KEY.into(), "512".into());
    let hash = block1.calculate_hash();
    block1.set_hash(hash);

    reresolve_base_schedule_if_block1(&block1);

    assert!(!base_feature_schedule_is_provisional());
    assert!(schedule_extension_authority().is_some());
    assert_eq!(
        upgrade_deadline(),
        None,
        "block 1 resolved bond_admission_key and all pinned features; height-2 halt must clear"
    );
    assert!(production_refused_at(2).is_none());

    // 3. A later truly unknown deadline remains strictly tighten-only.
    let real = UpgradeDeadline {
        feature: "future_unknown_feature".into(),
        height: 500,
        running_protocol_version: PROTOCOL_VERSION,
    };
    assert!(tighten_upgrade_deadline(real.clone(), "extension"));
    assert_eq!(upgrade_deadline(), Some(real));
    assert!(production_refused_at(500).is_some());
}
