"""Generated from docs/api/launch-api.openapi.yaml by scripts/generate_sdk_types.py. Do not edit."""

from __future__ import annotations

from typing import Any, Literal, NotRequired, TypedDict


class Account(TypedDict):
    address: str
    balance: str
    nonce: str
    stake_required: str
    stake_locked: str
    spendable_balance: str
    earned_balance_total: str
    contribution_rewards: ContributionRewards


AddressTransaction = TypedDict(
    "AddressTransaction",
    {
        "event_id": "str",
        "tx_id": "str",
        "tx_type": "str",
        "sender": "str",
        "block_height": "int",
        "direction": "Literal['sent', 'received', 'self', 'unknown']",
        "from": "str | None",
        "to": "str | None",
        "counterparty": "str | None",
        "amount_base_units": "str | None",
        "nonce": "str | None",
        "kind": "Literal['transfer'] | None",
        "settlement": "Literal['included']",
    },
)


class AddressTransactions(TypedDict):
    address: str
    transactions: list[AddressTransaction]
    limit: int
    offset: int
    total_in_window: int
    # The oldest block this node still keeps for this list.
    window_start_height: int | None
    window_limited: bool
    # Paid rewards. Their fields are not described here.
    credit_events: list[dict[str, Any]]
    credit_records_examined: int
    credit_scan_limit: int
    credit_limit: int
    credit_next_cursor: str | None
    credit_order: str


class Block(TypedDict):
    height: int
    timestamp: str
    hash: str
    prev_block_hash: str
    tx_count: int
    difficulty: int
    version: int
    nonce: int
    metadata: dict[str, Any]
    # 32 bytes; all zero for an unsigned block
    producer_pubkey: list[int]
    # 64 bytes, or empty for an unsigned block
    producer_sig: list[int]
    transactions: list[BlockTransaction]


class BlockList(TypedDict):
    blocks: list[BlockSummary]
    chain_height: int
    returned: int


class BlockSummary(TypedDict):
    height: int
    timestamp: str
    hash: str
    prev_block_hash: str
    tx_count: int


class BlockTransaction(TypedDict):
    type: str
    sender: str
    payload: NotRequired[dict[str, Any]]
    payload_error: NotRequired[str]


class ContributionRewards(TypedDict):
    real_paid: str
    real_pending: str
    synthetic_paid: str
    unclassified_paid: str
    real_decision_count: int
    synthetic_decision_count: int
    unclassified_decision_count: int


class ContributionStatus(TypedDict):
    commit_id: str
    station_id: str | None
    contribution_type: str | None
    committed_at: int | None
    commit_expires_at: int | None
    reveal_expires_at: int | None
    revealed_at: int | None
    compute_receipt: NotRequired[dict[str, Any]]
    provenance_class: str | None
    reward_amount: str | None
    reward_finalized: bool
    reward_status: str
    approvals: int
    rejections: int
    has_quorum: bool
    oracle_quorum: int
    status: str


class ContributionStatusList(TypedDict):
    total: int
    offset: int
    limit: int
    items: list[ContributionStatus]


class ForecastBucket(TypedDict):
    observed_at_height: int
    bucket_id: str
    station_id: str
    variable: str
    lead_hours: int
    hour: int
    closes_at: int
    observations: dict[str, Any]
    forecasts: list[ForecastBucketEntry]


class ForecastBucketEntry(TypedDict):
    commit_id: str
    record: ForecastRecord


class ForecastRecord(TypedDict):
    # The 20 address bytes
    forecaster: list[int]
    station_id: str
    variable: str
    # 0.01 degree C for temperature_c; Pa for pressure
    value: int
    lead_hours: int
    commit_height: int
    commit_time: int
    target: int
    reveal_height: int
    # Millionths; null until scored
    skill: int | None


class ForecastRecordView(TypedDict):
    observed_at_height: int
    commit_id: str
    bucket_id: str | None
    scored: bool
    record: ForecastRecord


class ForecastStatus(TypedDict):
    in_force_next_height: bool
    observed_at_height: int
    chain_id: str
    network_id: str
    oracle_set: list[str]
    oracle_quorum: int
    pending_forecasts: int
    records: int
    open_buckets: int
    limits: dict[str, Any]


class NetworkInfo(TypedDict):
    network_id: str
    chain_id: str
    # 0x-prefixed hex, or unknown while the node has not resolved it
    genesis_hash: str
    chain_height: int
    sync_status: str
    peer_count: int
    local_peer_id: str | None
    node_version: str
    node_build: str | None
    # Sorted list of release-relevant Cargo features compiled into this binary. Older nodes do not send it.
    compiled_features: NotRequired[list[str]]
    disclaimer_url: str
    transfer_fee: TransferFee
    weather_work: NotRequired[dict[str, Any]]
    supply_base_units: NotRequired[dict[str, Any]]


class Observation(TypedDict):
    commit_id: str
    station_id: str
    height: int
    observed_at: int
    values: ObservationValues
    display_values: ObservationDisplayValues
    # True when a phone sent zeros for everything it cannot measure. values.temperature_c is then null.
    phone_filler: bool
    provenance_class: str | None
    attestation: dict[str, Any] | None


class ObservationDisplayValues(TypedDict):
    # Above 0 and at most 100 when it comes from the station's own field name
    humidity_percent: float | None
    # As the station recorded it; not checked
    dewpoint_c: float | None


class ObservationList(TypedDict):
    items: list[Observation]
    limit: int
    next_after: int
    next_offset: int
    has_more: bool
    chain_height: int
    state_tip: str
    scanned_transactions: int


class ObservationValues(TypedDict):
    temperature_c: float | None
    humidity_percent: float | None
    pressure_hpa: float | None
    wind_speed_ms: float | None
    precipitation_mm: float | None
    dewpoint_c: float | None


class StationRegistration(TypedDict):
    station_id: str
    owner_address: str
    provenance_class: str
    is_active: bool
    elevation_meters: float | None
    observed_at_height: int
    settled_height: int
    state_root_hex: str


class TransactionStatus(TypedDict):
    tx_id: str
    status: Literal['pending', 'included', 'unknown']
    window_limited: bool
    tx_type: NotRequired[str]
    block_height: NotRequired[int]
    block_evidence: NotRequired[dict[str, Any] | None]


TransferAccepted = TypedDict(
    "TransferAccepted",
    {
        "accepted": "bool",
        "tx_id": "str",
        "tx_type": "str",
        "from": "str",
        "to": "str",
        "amount": "str",
        "privacy_mode": "str",
        "transparent_opt_out": "bool",
        "sponsored": "bool",
        "fee": "str",
        "fee_burned": "bool",
        "fee_paid_by": "str | None",
        "default_privacy_mode": "str",
        "transparent_mode_note": "str",
    },
)


class TransferFee(TypedDict):
    feature: str
    active: bool
    scheduled: bool
    next_height: int
    base_units: str
    wrf: str
    burned: bool
    sponsorable: bool
