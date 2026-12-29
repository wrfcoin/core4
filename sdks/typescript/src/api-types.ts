// Generated from docs/api/launch-api.openapi.yaml by scripts/generate_sdk_types.py. Do not edit.

export interface Account {
  readonly address: string;
  readonly balance: string;
  readonly nonce: string;
  readonly stake_required: string;
  readonly stake_locked: string;
  readonly spendable_balance: string;
  readonly earned_balance_total: string;
  readonly contribution_rewards: ContributionRewards;
}

export interface AddressTransaction {
  readonly event_id: string;
  readonly tx_id: string;
  readonly tx_type: string;
  /** Not the payer of a transfer; that is the from field. */
  readonly sender: string;
  readonly block_height: number;
  readonly direction: 'sent' | 'received' | 'self' | 'unknown';
  /** Null unless this is a transfer, like to, counterparty, amount_base_units, nonce and kind. */
  readonly from: string | null;
  readonly to: string | null;
  readonly counterparty: string | null;
  readonly amount_base_units: string | null;
  /** The number of the paying account that this transfer used. */
  readonly nonce: string | null;
  readonly kind: 'transfer' | null;
  readonly settlement: 'included';
}

export interface AddressTransactions {
  readonly address: string;
  readonly transactions: ReadonlyArray<AddressTransaction>;
  readonly limit: number;
  readonly offset: number;
  readonly total_in_window: number;
  /** The oldest block this node still keeps for this list. */
  readonly window_start_height: number | null;
  readonly window_limited: boolean;
  /** Paid rewards. Their fields are not described here. */
  readonly credit_events: ReadonlyArray<Readonly<Record<string, unknown>>>;
  readonly credit_records_examined: number;
  readonly credit_scan_limit: number;
  readonly credit_limit: number;
  readonly credit_next_cursor: string | null;
  readonly credit_order: string;
}

export interface Block {
  readonly height: number;
  readonly timestamp: string;
  readonly hash: string;
  readonly prev_block_hash: string;
  readonly tx_count: number;
  readonly difficulty: number;
  readonly version: number;
  readonly nonce: number;
  readonly metadata: Readonly<Record<string, unknown>>;
  /** 32 bytes; all zero for an unsigned block */
  readonly producer_pubkey: ReadonlyArray<number>;
  /** 64 bytes, or empty for an unsigned block */
  readonly producer_sig: ReadonlyArray<number>;
  readonly transactions: ReadonlyArray<BlockTransaction>;
}

export interface BlockList {
  readonly blocks: ReadonlyArray<BlockSummary>;
  readonly chain_height: number;
  readonly returned: number;
}

export interface BlockSummary {
  readonly height: number;
  readonly timestamp: string;
  readonly hash: string;
  readonly prev_block_hash: string;
  readonly tx_count: number;
}

export interface BlockTransaction {
  readonly type: string;
  readonly sender: string;
  readonly payload?: Readonly<Record<string, unknown>>;
  readonly payload_error?: string;
}

export interface ContributionRewards {
  readonly real_paid: string;
  readonly real_pending: string;
  readonly synthetic_paid: string;
  readonly unclassified_paid: string;
  readonly real_decision_count: number;
  readonly synthetic_decision_count: number;
  readonly unclassified_decision_count: number;
}

export interface ContributionStatus {
  readonly commit_id: string;
  readonly station_id: string | null;
  readonly contribution_type: string | null;
  readonly committed_at: number | null;
  readonly commit_expires_at: number | null;
  readonly reveal_expires_at: number | null;
  readonly revealed_at: number | null;
  readonly compute_receipt?: Readonly<Record<string, unknown>>;
  readonly provenance_class: string | null;
  readonly reward_amount: string | null;
  readonly reward_finalized: boolean;
  readonly reward_status: string;
  readonly approvals: number;
  readonly rejections: number;
  readonly has_quorum: boolean;
  readonly oracle_quorum: number;
  readonly status: string;
}

export interface ContributionStatusList {
  readonly total: number;
  readonly offset: number;
  readonly limit: number;
  readonly items: ReadonlyArray<ContributionStatus>;
}

export interface ForecastBucket {
  readonly observed_at_height: number;
  readonly bucket_id: string;
  readonly station_id: string;
  readonly variable: string;
  readonly lead_hours: number;
  readonly hour: number;
  readonly closes_at: number;
  readonly observations: Readonly<Record<string, unknown>>;
  readonly forecasts: ReadonlyArray<ForecastBucketEntry>;
}

export interface ForecastBucketEntry {
  readonly commit_id: string;
  readonly record: ForecastRecord;
}

export interface ForecastRecord {
  /** The 20 address bytes */
  readonly forecaster: ReadonlyArray<number>;
  readonly station_id: string;
  readonly variable: string;
  /** 0.01 degree C for temperature_c; Pa for pressure */
  readonly value: number;
  readonly lead_hours: number;
  readonly commit_height: number;
  readonly commit_time: number;
  readonly target: number;
  readonly reveal_height: number;
  /** Millionths; null until scored */
  readonly skill: number | null;
}

export interface ForecastRecordView {
  readonly observed_at_height: number;
  readonly commit_id: string;
  readonly bucket_id: string | null;
  readonly scored: boolean;
  readonly record: ForecastRecord;
}

export interface ForecastStatus {
  readonly in_force_next_height: boolean;
  readonly observed_at_height: number;
  readonly chain_id: string;
  readonly network_id: string;
  readonly oracle_set: ReadonlyArray<string>;
  readonly oracle_quorum: number;
  readonly pending_forecasts: number;
  readonly records: number;
  readonly open_buckets: number;
  readonly limits: Readonly<Record<string, unknown>>;
}

export interface NetworkInfo {
  readonly network_id: string;
  readonly chain_id: string;
  /** 0x-prefixed hex, or unknown while the node has not resolved it */
  readonly genesis_hash: string;
  readonly chain_height: number;
  readonly sync_status: string;
  readonly peer_count: number;
  readonly local_peer_id: string | null;
  readonly node_version: string;
  readonly node_build: string | null;
  /** Sorted list of release-relevant Cargo features compiled into this binary. Older nodes do not send it. */
  readonly compiled_features?: ReadonlyArray<string>;
  readonly disclaimer_url: string;
  readonly transfer_fee: TransferFee;
  readonly weather_work?: Readonly<Record<string, unknown>>;
  readonly supply_base_units?: Readonly<Record<string, unknown>>;
}

export interface Observation {
  readonly commit_id: string;
  readonly station_id: string;
  readonly height: number;
  readonly observed_at: number;
  readonly values: ObservationValues;
  readonly display_values: ObservationDisplayValues;
  /** True when a phone sent zeros for everything it cannot measure. values.temperature_c is then null. */
  readonly phone_filler: boolean;
  readonly provenance_class: string | null;
  readonly attestation: Readonly<Record<string, unknown>> | null;
}

export interface ObservationDisplayValues {
  /** Above 0 and at most 100 when it comes from the station's own field name */
  readonly humidity_percent: number | null;
  /** As the station recorded it; not checked */
  readonly dewpoint_c: number | null;
}

export interface ObservationList {
  readonly items: ReadonlyArray<Observation>;
  readonly limit: number;
  readonly next_after: number;
  readonly next_offset: number;
  readonly has_more: boolean;
  readonly chain_height: number;
  readonly state_tip: string;
  readonly scanned_transactions: number;
}

export interface ObservationValues {
  readonly temperature_c: number | null;
  readonly humidity_percent: number | null;
  readonly pressure_hpa: number | null;
  readonly wind_speed_ms: number | null;
  readonly precipitation_mm: number | null;
  readonly dewpoint_c: number | null;
}

export interface StationRegistration {
  readonly station_id: string;
  readonly owner_address: string;
  readonly provenance_class: string;
  readonly is_active: boolean;
  readonly elevation_meters: number | null;
  readonly observed_at_height: number;
  readonly settled_height: number;
  readonly state_root_hex: string;
}

export interface TransactionStatus {
  readonly tx_id: string;
  readonly status: 'pending' | 'included' | 'unknown';
  readonly window_limited: boolean;
  readonly tx_type?: string;
  readonly block_height?: number;
  readonly block_evidence?: Readonly<Record<string, unknown>> | null;
}

export interface TransferAccepted {
  readonly accepted: boolean;
  readonly tx_id: string;
  readonly tx_type: string;
  readonly from: string;
  readonly to: string;
  readonly amount: string;
  readonly privacy_mode: string;
  readonly transparent_opt_out: boolean;
  readonly sponsored: boolean;
  readonly fee: string;
  readonly fee_burned: boolean;
  readonly fee_paid_by: string | null;
  readonly default_privacy_mode: string;
  readonly transparent_mode_note: string;
}

export interface TransferFee {
  readonly feature: string;
  readonly active: boolean;
  readonly scheduled: boolean;
  readonly next_height: number;
  readonly base_units: string;
  readonly wrf: string;
  readonly burned: boolean;
  readonly sponsorable: boolean;
}
