//! Consensus inputs for a fresh native mainnet. Only block one declares these.
use super::chain_binding::*;
use crate::blockchain::block::Block;

pub const PRODUCER_KEYS: &str = "genesis_producer_keys";

/// Bootstrap only, before the block-one authority can be installed. Reopened
/// databases use the durable header, never the writer's cut-time input.
static CUT_GOVERNANCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn pin_cut_governance(key: String) -> Result<(), String> {
    if !valid_key(&key) { return Err("invalid mainnet governance key".into()); }
    if CUT_GOVERNANCE.get_or_init(|| key.clone()) != &key {
        return Err("conflicting mainnet governance key".into());
    }
    Ok(())
}

pub(crate) fn cut_governance() -> Option<&'static String> { CUT_GOVERNANCE.get() }

pub(crate) fn valid_key(value: &str) -> bool {
    let Some(bytes): Option<[u8; 32]> = hex::decode(value).ok().and_then(|v| v.try_into().ok()) else {
        return false;
    };
    hex::encode(bytes) == value && ed25519_dalek::VerifyingKey::from_bytes(&bytes).is_ok_and(|key| !key.is_weak())
}

pub fn producer_keys(state: &crate::blockchain::state::State) -> Option<String> {
    let initial = state.producer_set_history.first()?;
    let mut ids: Vec<_> = initial.members.iter().map(|p| p.producer_id.as_str()).collect();
    ids.sort_unstable();
    if ids != PRODUCER_IDS { return None; }
    let mut keys: Vec<_> = initial.members.iter().map(|p| hex::encode(p.public_key)).collect();
    keys.sort();
    Some(keys.join(","))
}

pub const REGISTRAR_KEYS: &str = "station_registrar_keys";
pub const ADMISSION_KEYS: &str = "bond_admission_keys";
pub const PRODUCER_IDS: [&str; 3] = ["mango-mini", "n5-node-a", "producer-standby"];

const FEATURES: &[&str] = &[
    "account_authorization_dispatch",
    "advisory_governance",
    "attester_pay_v2",
    "bft_finality_v1",
    "bond_admission_key",
    "crypto_agility_v1",
    "device_submission_limit",
    "forecaster_key_binding",
    "late_data_pay",
    "node_share_settlement",
    "passkey_bond_payout",
    "passkey_p256_auth",
    "pq_hybrid_sig_v1",
    "reward_gross_outlier_guard",
    "schedule_extension",
    "security_key_spend",
    "send_allowlist",
    "station_active_reward_gate",
    "station_owner_actions",
    "station_owner_consent",
    "station_owner_slash_identity",
    "station_owner_upgrade_guard_v1",
    "station_registrar_key",
    "station_registration_nonce",
    "station_submitter_key",
    "streak_replay_recipient_parity",
    "verify_unit_pricing",
    "weather_skew_block_time_allowance",
];

pub const CHAIN_ID: &str = "111";

pub fn matches(chain: &str, network: &str) -> bool {
    chain == CHAIN_ID && network == "mainnet"
}

/// Neither half of the native mainnet identity may select another policy.
pub fn validate_identity(chain: &str, network: &str) -> Result<(), String> {
    if (network == "mainnet") != (chain == CHAIN_ID) {
        return Err(format!("mainnet requires the exact chain ID {CHAIN_ID} and network mainnet"));
    }
    Ok(())
}

/// Compare a proposed cut with both station lead rules used by extension
/// admission. Genesis validity and historical replay still use the recorded
/// schedule. Report each conflict independently, even if both apply.
pub fn station_lead_conflicts(schedule: &FeatureSchedule) -> Vec<ConsensusFeature> {
    use ConsensusFeature::{DeviceSubmissionLimit, LateDataPay, StationSubmitterKey};

    let keys = schedule.activation_height(StationSubmitterKey.name());
    let limit = schedule.activation_height(DeviceSubmissionLimit.name());
    let pay = schedule.activation_height(LateDataPay.name());
    let mut conflicts = Vec::new();
    if limit.is_some_and(|height| !device_submission_limit_schedule_allowed(height, keys)) {
        conflicts.push(DeviceSubmissionLimit);
    }
    if pay.is_some_and(|height| !late_data_pay_schedule_allowed(height, limit)) {
        conflicts.push(LateDataPay);
    }
    conflicts
}

pub fn validate_schedule(raw: &str) -> Result<(), String> {
    let mut parsed = parse_genesis_activation_schedule(raw).map_err(|e| e.to_string())?;
    // The optional sponsor pair is one decision. Comparing sorted lists
    // rejects a missing counterpart, duplicates and mixed heights.
    let mut expected: Vec<_> = FEATURES.iter().copied().map(|name| (name, 2)).collect();
    if parsed.features.iter().any(|(name, _)| matches!(name.as_str(), "paymaster" | "transfer_fee_burn")) {
        expected.extend([("paymaster", 2), ("transfer_fee_burn", 2)]);
    }
    expected.sort_unstable();
    parsed.features.sort();
    if parsed.versions != [(0, SigningProtocolVersion::V2)]
        || !parsed.features.iter().map(|(name, h)| (name.as_str(), *h))
            .eq(expected)
        || parsed.features.iter().any(|(name, _)| !ConsensusFeature::parse(name).is_some_and(|f| f.has_behaviour()))
    {
        return Err("mainnet requires 0:v2 and the complete height-2 feature set".into());
    }
    Ok(())
}

pub fn validate_genesis(block: &Block) -> Result<(), String> {
    let read = |name: &str| block.metadata.get(name).map(String::as_str).unwrap_or_default();
    if block.height != 1 || !matches(read(GENESIS_CHAIN_ID_KEY), read(GENESIS_NETWORK_ID_KEY)) {
        return Err("expected the native mainnet block-one identity".into());
    }
    if read(GENESIS_PROTOCOL_VERSION_KEY) != "v2"
        || read(GENESIS_NODE_EPOCH_KEY) != "512" || read(GENESIS_NODE_CHALLENGE_KEY) != "512"
        || ["gamification_operator_pubkeys", GENESIS_FAUCET_ADDRESS_KEY, GENESIS_FAUCET_ALLOCATION_KEY,
            GENESIS_FLAT_REWARD_KEY, GENESIS_FLAT_REWARD_UNITS_KEY]
            .iter().any(|key| block.metadata.contains_key(*key))
    {
        return Err("mainnet requires V2, 512-block node timing and no faucet or flat tier".into());
    }
    validate_schedule(read(GENESIS_ACTIVATION_SCHEDULE_KEY))?;
    if cut_governance().is_some_and(|key| key != read(GENESIS_GOVERNANCE_KEYS_KEY)) {
        return Err("block-one governance differs from pinned genesis".into());
    }
    let producers: Vec<_> = read(PRODUCER_KEYS).split(',').collect();
    if producers.len() != 3 || producers.windows(2).any(|w| w[0] >= w[1]) {
        return Err("mainnet requires three canonical producer keys".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for key in producers.into_iter().chain([GENESIS_GOVERNANCE_KEYS_KEY, REGISTRAR_KEYS, ADMISSION_KEYS].map(read)) {
        if !valid_key(key) || !seen.insert(key) {
            return Err("invalid or reused mainnet producer or service key".into());
        }
    }
    Ok(())
}
