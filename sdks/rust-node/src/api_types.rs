//! Generated from docs/api/launch-api.openapi.yaml by scripts/generate_sdk_types.py. Do not edit.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub address: String,
    pub balance: String,
    pub nonce: String,
    pub stake_required: String,
    pub stake_locked: String,
    pub spendable_balance: String,
    pub earned_balance_total: String,
    pub contribution_rewards: ContributionRewards,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddressTransaction {
    pub event_id: String,
    pub tx_id: String,
    pub tx_type: String,
    /// Not the payer of a transfer; that is the from field.
    pub sender: String,
    pub block_height: u64,
    /// One of: sent, received, self, unknown
    pub direction: String,
    /// Null unless this is a transfer, like to, counterparty, amount_base_units, nonce and kind.
    pub from: Option<String>,
    pub to: Option<String>,
    pub counterparty: Option<String>,
    pub amount_base_units: Option<String>,
    /// The number of the paying account that this transfer used.
    pub nonce: Option<String>,
    /// One of: transfer
    pub kind: Option<String>,
    /// One of: included
    pub settlement: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddressTransactions {
    pub address: String,
    pub transactions: Vec<AddressTransaction>,
    pub limit: u64,
    pub offset: u64,
    pub total_in_window: u64,
    /// The oldest block this node still keeps for this list.
    pub window_start_height: Option<u64>,
    pub window_limited: bool,
    /// Paid rewards. Their fields are not described here.
    pub credit_events: Vec<serde_json::Value>,
    pub credit_records_examined: u64,
    pub credit_scan_limit: u64,
    pub credit_limit: u64,
    pub credit_next_cursor: Option<String>,
    pub credit_order: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub height: u64,
    pub timestamp: String,
    pub hash: String,
    pub prev_block_hash: String,
    pub tx_count: u64,
    pub difficulty: u64,
    pub version: u64,
    pub nonce: u64,
    pub metadata: serde_json::Value,
    /// 32 bytes; all zero for an unsigned block
    pub producer_pubkey: Vec<u64>,
    /// 64 bytes, or empty for an unsigned block
    pub producer_sig: Vec<u64>,
    pub transactions: Vec<BlockTransaction>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockList {
    pub blocks: Vec<BlockSummary>,
    pub chain_height: u64,
    pub returned: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockSummary {
    pub height: u64,
    pub timestamp: String,
    pub hash: String,
    pub prev_block_hash: String,
    pub tx_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockTransaction {
    #[serde(rename = "type")]
    pub kind: String,
    pub sender: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContributionRewards {
    pub real_paid: String,
    pub real_pending: String,
    pub synthetic_paid: String,
    pub unclassified_paid: String,
    pub real_decision_count: u64,
    pub synthetic_decision_count: u64,
    pub unclassified_decision_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContributionStatus {
    pub commit_id: String,
    pub station_id: Option<String>,
    pub contribution_type: Option<String>,
    pub committed_at: Option<u64>,
    pub commit_expires_at: Option<u64>,
    pub reveal_expires_at: Option<u64>,
    pub revealed_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_receipt: Option<serde_json::Value>,
    pub provenance_class: Option<String>,
    pub reward_amount: Option<String>,
    pub reward_finalized: bool,
    pub reward_status: String,
    pub approvals: u64,
    pub rejections: u64,
    pub has_quorum: bool,
    pub oracle_quorum: u64,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContributionStatusList {
    pub total: u64,
    pub offset: u64,
    pub limit: u64,
    pub items: Vec<ContributionStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForecastBucket {
    pub observed_at_height: u64,
    pub bucket_id: String,
    pub station_id: String,
    pub variable: String,
    pub lead_hours: u64,
    pub hour: u64,
    pub closes_at: u64,
    pub observations: serde_json::Value,
    pub forecasts: Vec<ForecastBucketEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForecastBucketEntry {
    pub commit_id: String,
    pub record: ForecastRecord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForecastRecord {
    /// The 20 address bytes
    pub forecaster: Vec<u64>,
    pub station_id: String,
    pub variable: String,
    /// 0.01 degree C for temperature_c; Pa for pressure
    pub value: i64,
    pub lead_hours: u64,
    pub commit_height: u64,
    pub commit_time: u64,
    pub target: u64,
    pub reveal_height: u64,
    /// Millionths; null until scored
    pub skill: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForecastRecordView {
    pub observed_at_height: u64,
    pub commit_id: String,
    pub bucket_id: Option<String>,
    pub scored: bool,
    pub record: ForecastRecord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForecastStatus {
    pub in_force_next_height: bool,
    pub observed_at_height: u64,
    pub chain_id: String,
    pub network_id: String,
    pub oracle_set: Vec<String>,
    pub oracle_quorum: u64,
    pub pending_forecasts: u64,
    pub records: u64,
    pub open_buckets: u64,
    pub limits: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub network_id: String,
    pub chain_id: String,
    /// 0x-prefixed hex, or unknown while the node has not resolved it
    pub genesis_hash: String,
    pub chain_height: u64,
    pub sync_status: String,
    pub peer_count: u64,
    pub local_peer_id: Option<String>,
    pub node_version: String,
    pub node_build: Option<String>,
    /// Sorted list of release-relevant Cargo features compiled into this binary. Older nodes do not send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiled_features: Option<Vec<String>>,
    pub disclaimer_url: String,
    pub transfer_fee: TransferFee,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather_work: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_base_units: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub commit_id: String,
    pub station_id: String,
    pub height: u64,
    pub observed_at: u64,
    pub values: ObservationValues,
    pub display_values: ObservationDisplayValues,
    /// True when a phone sent zeros for everything it cannot measure. values.temperature_c is then null.
    pub phone_filler: bool,
    pub provenance_class: Option<String>,
    pub attestation: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationDisplayValues {
    /// Above 0 and at most 100 when it comes from the station's own field name
    pub humidity_percent: Option<f64>,
    /// As the station recorded it; not checked
    pub dewpoint_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationList {
    pub items: Vec<Observation>,
    pub limit: u64,
    pub next_after: u64,
    pub next_offset: u64,
    pub has_more: bool,
    pub chain_height: u64,
    pub state_tip: String,
    pub scanned_transactions: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationValues {
    pub temperature_c: Option<f64>,
    pub humidity_percent: Option<f64>,
    pub pressure_hpa: Option<f64>,
    pub wind_speed_ms: Option<f64>,
    pub precipitation_mm: Option<f64>,
    pub dewpoint_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationRegistration {
    pub station_id: String,
    pub owner_address: String,
    pub provenance_class: String,
    pub is_active: bool,
    pub elevation_meters: Option<f64>,
    pub observed_at_height: u64,
    pub settled_height: u64,
    pub state_root_hex: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransactionStatus {
    pub tx_id: String,
    /// One of: pending, included, unknown
    pub status: String,
    pub window_limited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_height: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_evidence: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferAccepted {
    pub accepted: bool,
    pub tx_id: String,
    pub tx_type: String,
    pub from: String,
    pub to: String,
    pub amount: String,
    pub privacy_mode: String,
    pub transparent_opt_out: bool,
    pub sponsored: bool,
    pub fee: String,
    pub fee_burned: bool,
    pub fee_paid_by: Option<String>,
    pub default_privacy_mode: String,
    pub transparent_mode_note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferFee {
    pub feature: String,
    pub active: bool,
    pub scheduled: bool,
    pub next_height: u64,
    pub base_units: String,
    pub wrf: String,
    pub burned: bool,
    pub sponsorable: bool,
}
