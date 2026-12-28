//! On-chain producer-set changes (`producer_set_change_v1`).
//!
//! A [`TransactionType::ProducerSetChange`] carries a
//! [`ProducerSetChangeEnvelope`]: a full replacement producer set, signed by
//! one of the chain's governance keys (the keys block 1 records, the same
//! keys that sign feature-schedule extensions). Applied, it appends to
//! `State::producer_set_history` through the existing fail-closed
//! [`validate_candidate_change`], so add, remove and key rotation are one
//! mechanism and the set in force at a height is still "the change with the
//! greatest `effective_height <= H`".
//!
//! Rules on top of the existing shape checks (owner rules 2026-11-09):
//! - **Owner-signed.** The envelope's authorizer must be a governance key of
//!   this chain, and its signature is over the change's domain-separated
//!   preimage in the chain-bound V2 frame ([`PRODUCER_SET_SIGNING_VERSION`]):
//!   the chain id and network id are part of what is signed.
//! - **Run-up.** `effective_height >= carrying height + `[`PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS`]
//!   (one 512-block epoch), so every node holds the change before it bites.
//! - **Outsiders hold under one third of the seats**, so under one third of
//!   the turns. A *house* producer is one whose `producer_id` is in the
//!   genesis set (the epoch-0 change); every other member is an outsider.
//! - **Outsider entry policy**, for every outsider in the change:
//!   - *Tenure*: its `producer_id` is a seated attester identity whose first
//!     oracle key epoch was activated at least [`ATTESTER_TENURE_SECS`] (90
//!     days) before the carrying block's header timestamp.
//!   - *Producer bond*: it holds a producer bond of at least
//!     [`PRODUCER_BOND_MIN_UNITS`] (10x the node bond). No producer bond exists
//!     in this release ([`producer_bond_units`] is always `None`), so **every
//!     outsider seat is refused** until the release that adds producer bonds.
//!   - *Hardware key*: not checkable on chain. The owner's signature on the
//!     change is the attestation that each member key is held in a hardware
//!     key (YubiKey); the owner checks it before signing.
//!
//! Replay: a change applies at most once, because its `epoch` must exceed the
//! last applied one. Inactive (`producer_set_change_v1` not in force at the
//! carrying height), admission, the block classifier and apply all refuse it.
//!
//! [`TransactionType::ProducerSetChange`]: crate::blockchain::transaction::TransactionType::ProducerSetChange

use std::collections::BTreeSet;

use crate::blockchain::state::State;
use crate::blockchain::transaction::{Transaction, TransactionType};
use crate::consensus::producer_set::{
    ProducerSetChange, ProducerSetChangeEnvelope, validate_candidate_change,
    validate_producer_set_history,
};
use crate::crypto::chain_binding::{ChainIdentity, ConsensusFeature, SigningProtocolVersion, feature_active};

/// The signing frame a producer-set envelope is verified under: always the
/// chain-bound V2 frame (chain id and network id in the preimage), whatever
/// version the chain's blocks are signed at.
pub const PRODUCER_SET_SIGNING_VERSION: SigningProtocolVersion = SigningProtocolVersion::V2;

/// Minimum run-up between the carrying block and the change's
/// `effective_height`: one node epoch.
pub const PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS: u64 = 512;

/// At most one producer-set change per block.
pub const MAX_PRODUCER_SET_CHANGES_PER_BLOCK: usize = 1;

/// Upper bound on the members of one change (the design keeps N at 5 to 7).
pub const MAX_PRODUCER_SET_MEMBERS: usize = 16;

/// Whether `producer_set_change_v1` is in force at `height`.
pub fn producer_set_change_v1_active(height: u64) -> bool {
    feature_active(ConsensusFeature::ProducerSetChangeV1, height)
}

/// The transaction payload (JSON in `tx.data`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerSetChangePayload {
    pub envelope: ProducerSetChangeEnvelope,
}

impl ProducerSetChangePayload {
    /// The payload of a `ProducerSetChange` transaction; `None` for any other
    /// type or a malformed body.
    pub fn parse(tx: &Transaction) -> Option<Self> {
        if tx.tx_type != TransactionType::ProducerSetChange {
            return None;
        }
        serde_json::from_str(tx.data.as_deref()?).ok()
    }
}

/// Build the carrying transaction for a signed change.
///
/// Shaped like the schedule-extension carrier: one input whose txid
/// fingerprints the signed envelope (so two different signed changes are two
/// mempool entries) and one zero-value output naming the epoch. It carries NO
/// funds; the apply arm reads only the signed payload.
pub fn producer_set_change_transaction(envelope: ProducerSetChangeEnvelope) -> Transaction {
    use crate::blockchain::transaction::{TransactionInput, TransactionOutput};
    let mut material = envelope.change.producer_set_hash().as_bytes().to_vec();
    material.extend_from_slice(&envelope.authorizer_pubkey);
    material.extend_from_slice(&envelope.signature);
    let fingerprint = crate::crypto::hash::hash_bytes(&material);
    let input = TransactionInput {
        txid: crate::crypto::hash::hash_bytes(format!("producer_set_change:{}", fingerprint.to_hex()).as_bytes()),
        vout: 0,
        signature: None,
        public_key: None,
        coinbase_data: None,
    };
    let output = TransactionOutput {
        amount: 0,
        address: format!("producer_set_change:{}", envelope.change.epoch),
        script: String::new(),
        nft_data: None,
    };
    let mut tx = Transaction::new(vec![input], vec![output]);
    tx.tx_type = TransactionType::ProducerSetChange;
    tx.data = Some(
        serde_json::to_string(&ProducerSetChangePayload { envelope })
            .expect("a producer-set payload serializes"), // panic-ok: plain structs of strings, bytes and integers
    );
    tx.set_id();
    tx
}

/// Why a producer-set change was refused. Stable codes for logs and routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProducerSetTxError {
    Inactive,
    NoGovernanceAuthority,
    BadSignature,
    NotAGovernanceKey,
    TooManyMembers,
    LeadTooShort { effective_height: u64, earliest: u64 },
    Invalid(String),
    NoGenesisSet,
    OutsiderShare { outsiders: usize, members: usize },
    OutsiderTenure { producer_id: String },
    OutsiderBond { producer_id: String },
}

impl ProducerSetTxError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Inactive => "SP_PRODUCER_SET_CHANGE_INACTIVE",
            Self::NoGovernanceAuthority => "SP_PRODUCER_SET_NO_AUTHORITY",
            Self::BadSignature => "SP_PRODUCER_SET_SIGNATURE",
            Self::NotAGovernanceKey => "SP_PRODUCER_SET_NOT_GOVERNANCE",
            Self::TooManyMembers => "SP_PRODUCER_SET_TOO_MANY",
            Self::LeadTooShort { .. } => "SP_PRODUCER_SET_LEAD",
            Self::Invalid(_) => "SP_PRODUCER_SET_INVALID",
            Self::NoGenesisSet => "SP_PRODUCER_SET_NO_GENESIS_SET",
            Self::OutsiderShare { .. } => "SP_PRODUCER_SET_OUTSIDER_SHARE",
            Self::OutsiderTenure { .. } => "SP_PRODUCER_SET_OUTSIDER_TENURE",
            Self::OutsiderBond { .. } => "SP_PRODUCER_SET_OUTSIDER_BOND",
        }
    }
}

impl std::fmt::Display for ProducerSetTxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {self:?}", self.code())
    }
}

/// The chain identity and governance keys producer-set changes are verified
/// against: the installed schedule-extension authority (block 1's recorded
/// governance keys). `None` when boot installed none: every change refuses.
pub fn governance_context() -> Option<(ChainIdentity, Vec<String>)> {
    let authority = crate::governance::schedule_extension::schedule_extension_authority()?;
    let c = authority.context();
    Some((
        ChainIdentity::new(c.chain_id, c.network_id),
        c.allowlist.iter().map(|k| k.trim().to_ascii_lowercase()).collect(),
    ))
}

/// State-free checks: feature in force at `height`, member bound, signature
/// by one of `governance_keys` under `identity` in the V2 frame, and the
/// run-up. Admission and the block classifier run this.
pub fn verify_stateless(
    payload: &ProducerSetChangePayload,
    height: u64,
    identity: &ChainIdentity,
    governance_keys: &[String],
) -> Result<(), ProducerSetTxError> {
    if !producer_set_change_v1_active(height) {
        return Err(ProducerSetTxError::Inactive);
    }
    let change = &payload.envelope.change;
    if change.members.len() > MAX_PRODUCER_SET_MEMBERS {
        return Err(ProducerSetTxError::TooManyMembers);
    }
    validate_producer_set_history(std::slice::from_ref(change))
        .map_err(|e| ProducerSetTxError::Invalid(format!("{e:?}")))?;
    let key = payload
        .envelope
        .verify(identity, PRODUCER_SET_SIGNING_VERSION)
        .map_err(|_| ProducerSetTxError::BadSignature)?;
    if !governance_keys.iter().any(|k| *k == key.to_hex().to_ascii_lowercase()) {
        return Err(ProducerSetTxError::NotAGovernanceKey);
    }
    let earliest = height.saturating_add(PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS);
    if change.effective_height < earliest {
        return Err(ProducerSetTxError::LeadTooShort { effective_height: change.effective_height, earliest });
    }
    Ok(())
}

/// The house producer ids: the members of the genesis (first) change.
pub fn house_producer_ids(history: &[ProducerSetChange]) -> Option<BTreeSet<String>> {
    history.first().map(|genesis| genesis.members.iter().map(|m| m.producer_id.clone()).collect())
}

/// Outsiders (members not in the genesis set) must hold strictly under one
/// third of the seats: `3 * outsiders < members`.
pub fn check_outsider_share(change: &ProducerSetChange, house: &BTreeSet<String>) -> Result<(), ProducerSetTxError> {
    let outsiders = change.members.iter().filter(|m| !house.contains(&m.producer_id)).count();
    let members = change.members.len();
    if outsiders.saturating_mul(3) >= members && outsiders > 0 {
        return Err(ProducerSetTxError::OutsiderShare { outsiders, members });
    }
    Ok(())
}

/// Minimum attester tenure for an outside producer: 90 days, in seconds.
pub const ATTESTER_TENURE_SECS: i64 = 90 * 86_400;

/// Minimum producer bond for an outside producer: 10x the node bond.
pub const PRODUCER_BOND_MIN_UNITS: u64 = 10 * crate::consensus::node_bond_registry::NODE_BOND_UNITS;

/// The producer bond (in base units) held for `producer_id`. No producer bond
/// type exists in this release, so this is always `None` and no outsider can
/// meet [`PRODUCER_BOND_MIN_UNITS`]. The release that adds producer bonds
/// replaces this (and binds the bond to the seat for as long as it is held).
pub fn producer_bond_units(_state: &State, _producer_id: &str) -> Option<u64> {
    None
}

/// Whether `identity` is a seated attester whose first oracle key epoch was
/// activated at least [`ATTESTER_TENURE_SECS`] before `block_timestamp`.
pub fn attester_tenure_met(state: &State, identity: &str, block_timestamp: i64) -> bool {
    state.oracle_set.contains(identity)
        && state
            .signing_keys
            .earliest_activation(identity, crate::security::key_registry::SigningRole::Oracle)
            .is_some_and(|since| block_timestamp.saturating_sub(since) >= ATTESTER_TENURE_SECS)
}

/// Every check against the parent state: the state-free ones, the existing
/// history rules (future-dated, monotonic, well-formed members), the outsider
/// share and the outsider entry policy (tenure, then producer bond), judged
/// at the carrying block's height and header timestamp.
pub fn validate_against_state(
    state: &State,
    payload: &ProducerSetChangePayload,
    height: u64,
    block_timestamp: i64,
    identity: &ChainIdentity,
    governance_keys: &[String],
) -> Result<ProducerSetChange, ProducerSetTxError> {
    verify_stateless(payload, height, identity, governance_keys)?;
    let change = &payload.envelope.change;
    validate_candidate_change(&state.producer_set_history, change, height)
        .map_err(|e| ProducerSetTxError::Invalid(format!("{e:?}")))?;
    let house = house_producer_ids(&state.producer_set_history).ok_or(ProducerSetTxError::NoGenesisSet)?;
    check_outsider_share(change, &house)?;
    for m in change.members.iter().filter(|m| !house.contains(&m.producer_id)) {
        if !attester_tenure_met(state, &m.producer_id, block_timestamp) {
            return Err(ProducerSetTxError::OutsiderTenure { producer_id: m.producer_id.clone() });
        }
        if !producer_bond_units(state, &m.producer_id).is_some_and(|units| units >= PRODUCER_BOND_MIN_UNITS) {
            return Err(ProducerSetTxError::OutsiderBond { producer_id: m.producer_id.clone() });
        }
    }
    Ok(change.clone())
}
