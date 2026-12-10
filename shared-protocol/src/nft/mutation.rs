//! `nft_mutation_v1`: computational weather NFTs minted, verified and
//! transferred through blocks.
//!
//! NFT state (`State::nfts`) is part of the consensus state root. Before this
//! feature the only writer was a node-local HTTP API, which no peer ever saw,
//! so it was switched off. This module is the block path: one transaction type
//! ([`TransactionType::NftAction`]) carrying a client-signed [`NftActionPayload`]
//! in `data`, admitted, mined, validated and applied by the same functions on
//! the producer, every syncing peer and WAL replay.
//!
//! Every stage refuses an `NftAction` while [`ConsensusFeature::NftMutationV1`]
//! is inactive at the block's height, so blocks below the activation are
//! exactly what an older binary produces. An older binary does not know the
//! feature name and stops at its activation height instead of applying an
//! `NftAction` as a no-op.
//!
//! ## Determinism
//!
//! - Times are block header timestamps, never a node clock.
//! - Nothing persisted is a float that has to survive a text round trip:
//!   observations are signed and stored as integers (value x 1000),
//!   confidences as basis points, and `avg_confidence` is
//!   `floor(mean bps) / 10000`, which prints and parses back to the same bits.
//! - NFT ids are derived, never chosen ([`weather_nft_id`]).
//!
//! ## Replay
//!
//! Transfer and verify sign `expected_updated_at`, the NFT's `updated_at` when
//! signed. Apply requires it to match and requires `updated_at < block
//! timestamp`, then sets `updated_at` to the block timestamp, so `updated_at`
//! strictly increases per NFT and a signature matches exactly one version of
//! it. A replayed mint collides with the existing id.
//!
//! [`TransactionType::NftAction`]: crate::blockchain::transaction::TransactionType::NftAction
//! [`ConsensusFeature::NftMutationV1`]: crate::crypto::chain_binding::ConsensusFeature::NftMutationV1

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::blockchain::state::{ComputationalNFT, State};
use crate::blockchain::transaction::{Transaction, TransactionType};
use crate::common::types::{Address, NFTId, NFTMetadata};
use crate::crypto::chain_binding::{ConsensusFeature, feature_active};
use crate::crypto::domain_signing::push_length_prefixed;
use crate::crypto::signature::{PublicKey, Signature};
use crate::security::key_registry::SigningRole;

/// Domain tag of every NFT action signature preimage.
pub const NFT_ACTION_DOMAIN_TAG: &[u8] = b"wrfcoin.nft_action.v1";
/// Domain tag of the weather NFT id derivation.
pub const NFT_ID_DOMAIN_TAG: &[u8] = b"wrfcoin.nft_id.v1";
/// Prefix of every derived weather NFT id.
pub const WEATHER_NFT_ID_PREFIX: &str = "wx1-";
/// `metadata.data_type` of an NFT minted through this path. Only the
/// `ApplyNftAction` arm writes it, and only weather NFTs feed the
/// `wrfcoin_nft_mutation_v1` state-root section.
pub const WEATHER_NFT_DATA_TYPE: &str = "weather_nft_v1";
/// Largest `tx.data` accepted for an `NftAction`.
pub const MAX_NFT_ACTION_PAYLOAD_BYTES: usize = 8 * 1024;
/// Most `NftAction` transactions in one block (block validity).
pub const MAX_NFT_ACTIONS_PER_BLOCK: usize = 32;
/// Rolling window, in seconds of block time, for the per-creator mint cap and
/// for how old an observation may be when minted.
pub const MINT_WINDOW_SECS: i64 = 86_400;
/// Most weather NFTs one creator may mint inside [`MINT_WINDOW_SECS`].
pub const MAX_MINTS_PER_CREATOR_PER_WINDOW: usize = 24;
/// An approving verification counts toward `verified` from this confidence.
pub const VERIFIED_MIN_CONFIDENCE_BPS: u16 = 7_000;
/// Upper bound of `confidence_bps`.
pub const MAX_CONFIDENCE_BPS: u16 = 10_000;
/// Longest `model_name`.
pub const MAX_MODEL_NAME_LEN: usize = 64;
/// Most verifications one NFT keeps (one per oracle; bounded state).
pub const MAX_VERIFICATIONS_PER_NFT: usize = 64;

const KIND_MINT_WEATHER: u8 = 1;
const KIND_TRANSFER: u8 = 2;
const KIND_VERIFY: u8 = 3;

/// Whether `nft_mutation_v1` is in force at `height`.
pub fn nft_mutation_v1_active(height: u64) -> bool {
    feature_active(ConsensusFeature::NftMutationV1, height)
}

/// One NFT action, as signed by its actor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NftAction {
    /// Mint a weather NFT for one observation of a station the signer owns.
    MintWeather {
        station_id: String,
        model_name: String,
        observed_at_unix: u64,
        /// The observation: each present value x 1000 as an integer, so it
        /// is signed, stored and replayed with no float anywhere.
        observation: StoredObservation,
        /// Hex ed25519 key of the station owner.
        public_key: String,
        signature: String,
    },
    /// Move an NFT from its current owner (the signer) to `to`.
    Transfer {
        nft_id: String,
        /// Recipient address, hex.
        to: String,
        expected_updated_at: u64,
        public_key: String,
        signature: String,
    },
    /// A registered oracle's verdict on an NFT.
    Verify {
        nft_id: String,
        approve: bool,
        confidence_bps: u16,
        expected_updated_at: u64,
        oracle_id: String,
        signature: String,
    },
}

/// The JSON carried in `Transaction::data` of an `NftAction` transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NftActionPayload {
    pub action: NftAction,
}

impl NftActionPayload {
    /// Parse the carried action. `None` for any other type, oversized or
    /// malformed data.
    pub fn parse(tx: &Transaction) -> Option<NftAction> {
        if tx.tx_type != TransactionType::NftAction {
            return None;
        }
        let data = tx.data.as_deref()?;
        if data.len() > MAX_NFT_ACTION_PAYLOAD_BYTES {
            return None;
        }
        serde_json::from_str::<Self>(data).ok().map(|p| p.action)
    }
}

/// An observation as stored in a weather NFT: each present value x 1000,
/// rounded once. Integers survive every JSON and binary round trip exactly.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredObservation {
    pub temperature_c_x1000: Option<i64>,
    pub humidity_percent_x1000: Option<i64>,
    pub pressure_hpa_x1000: Option<i64>,
    pub wind_speed_ms_x1000: Option<i64>,
    pub precipitation_mm_x1000: Option<i64>,
    pub dewpoint_c_x1000: Option<i64>,
}

/// One oracle's verdict, as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredVerification {
    pub oracle_id: String,
    pub approve: bool,
    pub confidence_bps: u16,
}

/// `metadata.properties` of a weather NFT.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeatherNftProperties {
    pub station_id: String,
    pub model_name: String,
    pub observed_at_unix: u64,
    pub observation: StoredObservation,
    /// Sorted by `oracle_id`, at most one per oracle.
    pub verifications: Vec<StoredVerification>,
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum NftActionError {
    #[error("malformed NFT action: {0}")]
    Malformed(&'static str),
    #[error("signature does not verify")]
    BadSignature,
    #[error("nft_mutation_v1 is not active at height {0}")]
    Inactive(u64),
    #[error("station is not registered")]
    UnknownStation,
    #[error("signer is not the station owner")]
    NotStationOwner,
    #[error("station is inactive, frozen or owner-deactivated")]
    StationSuspended,
    #[error("observation time is outside the mint window")]
    ObservationOutsideWindow,
    #[error("creator reached the mint cap for the window")]
    MintCapReached,
    #[error("NFT already exists")]
    AlreadyExists,
    #[error("NFT not found")]
    NotFound,
    #[error("NFT is not a weather NFT")]
    NotWeatherNft,
    #[error("signer is not the NFT owner")]
    NotOwner,
    #[error("NFT changed since this action was signed")]
    StaleVersion,
    #[error("NFT already changed in this block")]
    ChangedThisBlock,
    #[error("oracle is not registered")]
    UnknownOracle,
    #[error("oracle already verified this NFT")]
    AlreadyVerified,
    #[error("oracle may not verify its own NFT")]
    SelfVerification,
    #[error("NFT holds the most verifications allowed")]
    VerificationCap,
}

/// The derived id of a weather NFT: one per (chain, station, model, time).
pub fn weather_nft_id(chain_id: &str, station_id: &str, model_name: &str, observed_at_unix: u64) -> String {
    let mut buf = Vec::new();
    push_length_prefixed(&mut buf, NFT_ID_DOMAIN_TAG);
    push_length_prefixed(&mut buf, chain_id.as_bytes());
    push_length_prefixed(&mut buf, station_id.as_bytes());
    push_length_prefixed(&mut buf, model_name.as_bytes());
    buf.extend_from_slice(&observed_at_unix.to_le_bytes());
    let digest = Sha256::digest(&buf);
    format!("{WEATHER_NFT_ID_PREFIX}{}", &hex::encode(digest)[..40])
}

/// Canonical JSON bytes of a value: compact, object keys sorted
/// at every depth (independent of serde_json's `preserve_order`).
pub fn canonical_json(value: &serde_json::Value) -> Vec<u8> {
    fn sorted(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for key in keys {
                    out.insert(key.clone(), sorted(&map[key]));
                }
                serde_json::Value::Object(out)
            },
            serde_json::Value::Array(items) => serde_json::Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    // Without `preserve_order` the map is already sorted; with it, `sorted`
    // inserted the keys in order. Either way the bytes are canonical.
    serde_json::to_vec(&sorted(value)).unwrap_or_default()
}

/// The bytes an action's signer signs.
pub fn signing_message(chain_id: &str, action: &NftAction) -> Vec<u8> {
    let mut buf = Vec::new();
    push_length_prefixed(&mut buf, NFT_ACTION_DOMAIN_TAG);
    push_length_prefixed(&mut buf, chain_id.as_bytes());
    match action {
        NftAction::MintWeather { station_id, model_name, observed_at_unix, observation, public_key, .. } => {
            buf.push(KIND_MINT_WEATHER);
            push_length_prefixed(&mut buf, station_id.as_bytes());
            push_length_prefixed(&mut buf, model_name.as_bytes());
            buf.extend_from_slice(&observed_at_unix.to_le_bytes());
            for value in observation.values() {
                match value {
                    Some(v) => {
                        buf.push(1);
                        buf.extend_from_slice(&v.to_le_bytes());
                    },
                    None => buf.push(0),
                }
            }
            push_length_prefixed(&mut buf, public_key.trim().to_ascii_lowercase().as_bytes());
        },
        NftAction::Transfer { nft_id, to, expected_updated_at, public_key, .. } => {
            buf.push(KIND_TRANSFER);
            push_length_prefixed(&mut buf, nft_id.as_bytes());
            push_length_prefixed(&mut buf, to.trim().to_ascii_lowercase().as_bytes());
            buf.extend_from_slice(&expected_updated_at.to_le_bytes());
            push_length_prefixed(&mut buf, public_key.trim().to_ascii_lowercase().as_bytes());
        },
        NftAction::Verify { nft_id, approve, confidence_bps, expected_updated_at, oracle_id, .. } => {
            buf.push(KIND_VERIFY);
            push_length_prefixed(&mut buf, nft_id.as_bytes());
            buf.push(u8::from(*approve));
            buf.extend_from_slice(&confidence_bps.to_le_bytes());
            buf.extend_from_slice(&expected_updated_at.to_le_bytes());
            push_length_prefixed(&mut buf, oracle_id.as_bytes());
        },
    }
    buf
}

impl StoredObservation {
    /// The six values in signing order.
    pub fn values(&self) -> [Option<i64>; 6] {
        [
            self.temperature_c_x1000,
            self.humidity_percent_x1000,
            self.pressure_hpa_x1000,
            self.wind_speed_ms_x1000,
            self.precipitation_mm_x1000,
            self.dewpoint_c_x1000,
        ]
    }

    /// Physical bounds (x 1000) of each value, in [`Self::values`] order.
    const BOUNDS: [(i64, i64); 6] = [
        (-100_000, 70_000),
        (0, 100_000),
        (300_000, 1_100_000),
        (0, 150_000),
        (0, 2_000_000),
        (-100_000, 70_000),
    ];

    /// At least one value present and every present value inside its bounds.
    pub fn validate(&self) -> Result<(), NftActionError> {
        if self.values().iter().all(Option::is_none) {
            return Err(NftActionError::Malformed("observation has no values"));
        }
        for (value, (min, max)) in self.values().iter().zip(Self::BOUNDS) {
            if let Some(v) = value {
                if *v < min || *v > max {
                    return Err(NftActionError::Malformed("observation value out of range"));
                }
            }
        }
        Ok(())
    }
}

fn valid_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_MODEL_NAME_LEN
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn valid_nft_id(id: &str) -> bool {
    id.len() == WEATHER_NFT_ID_PREFIX.len() + 40
        && id.starts_with(WEATHER_NFT_ID_PREFIX)
        && id[WEATHER_NFT_ID_PREFIX.len()..].chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn ed25519_signer(public_key: &str, signature: &str, message: &[u8]) -> Result<Address, NftActionError> {
    let pk = PublicKey::from_hex(public_key.trim()).map_err(|_| NftActionError::Malformed("public_key"))?;
    let sig = Signature::from_hex(signature.trim()).map_err(|_| NftActionError::Malformed("signature"))?;
    if !pk.verify(message, &sig) {
        return Err(NftActionError::BadSignature);
    }
    Ok(Address::from_public_key(&pk))
}

/// The state-free half of [`apply`]: shape, bounds and (for mint and
/// transfer) the ed25519 signature. Run by admission and by the shared block
/// classifier so a producer never packs, and a peer never accepts, a forged
/// action. An oracle's verify signature needs its registered key and is
/// checked in [`apply`].
pub fn verify_stateless(action: &NftAction, chain_id: &str) -> Result<(), NftActionError> {
    let message = signing_message(chain_id, action);
    match action {
        NftAction::MintWeather { station_id, model_name, observation, public_key, signature, .. } => {
            crate::station_registry::validate_station_id(station_id)
                .map_err(|_| NftActionError::Malformed("station_id"))?;
            if !valid_model_name(model_name) {
                return Err(NftActionError::Malformed("model_name"));
            }
            observation.validate()?;
            ed25519_signer(public_key, signature, &message)?;
        },
        NftAction::Transfer { nft_id, to, public_key, signature, .. } => {
            if !valid_nft_id(nft_id) {
                return Err(NftActionError::Malformed("nft_id"));
            }
            let to: Address = to.trim().parse().map_err(|_| NftActionError::Malformed("to"))?;
            let from = ed25519_signer(public_key, signature, &message)?;
            if from == to {
                return Err(NftActionError::Malformed("transfer to self"));
            }
        },
        NftAction::Verify { nft_id, confidence_bps, oracle_id, signature, .. } => {
            if !valid_nft_id(nft_id) {
                return Err(NftActionError::Malformed("nft_id"));
            }
            if *confidence_bps > MAX_CONFIDENCE_BPS {
                return Err(NftActionError::Malformed("confidence_bps"));
            }
            if oracle_id.trim().is_empty() || oracle_id.trim() != oracle_id {
                return Err(NftActionError::Malformed("oracle_id"));
            }
            Signature::from_hex(signature.trim()).map_err(|_| NftActionError::Malformed("signature"))?;
        },
    }
    Ok(())
}

/// The mempool bucket identity of an action (admission fairness only), or
/// `None` for the unauthenticated lane. Only an identity admission has
/// verified a signature for may name a bucket: a mint or transfer is signed by
/// the key whose address is the bucket. A verify's signature is checked only
/// at apply (it needs the oracle's registered key), so naming the oracle's
/// bucket would let anyone fill it with unverifiable verdicts.
pub fn admission_identity(action: &NftAction) -> Option<String> {
    match action {
        NftAction::MintWeather { public_key, .. } | NftAction::Transfer { public_key, .. } => {
            PublicKey::from_hex(public_key.trim())
                .ok()
                .map(|pk| format!("account:{}", Address::from_public_key(&pk).to_hex()))
        },
        NftAction::Verify { .. } => None,
    }
}

/// Whether `id` names a weather NFT: one minted by an applied `NftAction`.
/// Only `State::weather_nft_ids` says so; legacy NFT data can carry any id,
/// data type or properties.
pub fn is_weather_nft(state: &State, id: &str) -> bool {
    state.weather_nft_ids.contains(id)
}

fn weather_properties(nft: &ComputationalNFT) -> Result<WeatherNftProperties, NftActionError> {
    serde_json::from_value(nft.metadata.properties.clone())
        .map_err(|_| NftActionError::Malformed("stored weather NFT properties"))
}

fn block_time(block_timestamp: i64) -> u64 {
    block_timestamp.max(0) as u64
}

/// Apply one action at `block_height` / `block_timestamp` (the block header's
/// own values). Refuses below the activation. Mutates nothing on error.
pub fn apply(
    state: &mut State,
    action: &NftAction,
    block_height: u64,
    block_timestamp: i64,
    chain_id: &str,
) -> Result<(), NftActionError> {
    if !nft_mutation_v1_active(block_height) {
        return Err(NftActionError::Inactive(block_height));
    }
    verify_stateless(action, chain_id)?;
    let now = block_time(block_timestamp);
    match action {
        NftAction::MintWeather { station_id, model_name, observed_at_unix, observation, public_key, .. } => {
            let station = state.station_registry.get(station_id).ok_or(NftActionError::UnknownStation)?;
            let owner: Address = station
                .owner_address
                .trim()
                .parse()
                .map_err(|_| NftActionError::NotStationOwner)?;
            let pk = PublicKey::from_hex(public_key.trim()).map_err(|_| NftActionError::Malformed("public_key"))?;
            let signer = Address::from_public_key(&pk);
            if signer != owner {
                return Err(NftActionError::NotStationOwner);
            }
            let suspended = !station.is_active
                || state.station_owner_ledger.get(station_id).is_some_and(|entry| entry.suspends_rewards());
            if suspended {
                return Err(NftActionError::StationSuspended);
            }
            let observed = i64::try_from(*observed_at_unix).map_err(|_| NftActionError::ObservationOutsideWindow)?;
            if observed > block_timestamp || observed < block_timestamp.saturating_sub(MINT_WINDOW_SECS) {
                return Err(NftActionError::ObservationOutsideWindow);
            }
            let window_start = block_time(block_timestamp.saturating_sub(MINT_WINDOW_SECS));
            let recent = state
                .weather_nft_ids
                .iter()
                .filter_map(|id| state.nfts.get(&NFTId::new(id.clone())))
                .filter(|n| n.creator == signer && n.created_at > window_start)
                .count();
            if recent >= MAX_MINTS_PER_CREATOR_PER_WINDOW {
                return Err(NftActionError::MintCapReached);
            }
            let id = weather_nft_id(chain_id, station_id, model_name, *observed_at_unix);
            let nft_id = NFTId::new(id);
            if state.nfts.contains_key(&nft_id) || state.weather_nft_ids.contains(&nft_id.0) {
                return Err(NftActionError::AlreadyExists);
            }
            let properties = WeatherNftProperties {
                station_id: station_id.clone(),
                model_name: model_name.clone(),
                observed_at_unix: *observed_at_unix,
                observation: observation.clone(),
                verifications: Vec::new(),
            };
            let properties = serde_json::to_value(&properties)
                .map_err(|_| NftActionError::Malformed("weather NFT properties"))?;
            let nft = ComputationalNFT {
                id: nft_id.clone(),
                owner: signer,
                creator: signer,
                metadata: NFTMetadata {
                    name: format!("Weather NFT {station_id} {model_name} @{observed_at_unix}"),
                    description: None,
                    data_type: WEATHER_NFT_DATA_TYPE.to_string(),
                    region: None,
                    accuracy: None,
                    creation_time: crate::common::types::Timestamp::new(*observed_at_unix),
                    creator: signer,
                    metadata_uri: None,
                    properties,
                },
                price: None,
                verified: false,
                verification_count: 0,
                avg_confidence: None,
                created_at: now,
                updated_at: now,
            };
            state.weather_nft_ids.insert(nft_id.0.clone());
            state.nfts.insert(nft_id, nft);
        },
        NftAction::Transfer { nft_id, to, expected_updated_at, public_key, .. } => {
            let to: Address = to.trim().parse().map_err(|_| NftActionError::Malformed("to"))?;
            let pk = PublicKey::from_hex(public_key.trim()).map_err(|_| NftActionError::Malformed("public_key"))?;
            let signer = Address::from_public_key(&pk);
            if !is_weather_nft(state, nft_id) {
                return Err(NftActionError::NotWeatherNft);
            }
            let nft = state.nfts.get_mut(&NFTId::new(nft_id.clone())).ok_or(NftActionError::NotFound)?;
            weather_properties(nft)?;
            check_version(nft, *expected_updated_at, now)?;
            if nft.owner != signer {
                return Err(NftActionError::NotOwner);
            }
            nft.owner = to;
            nft.updated_at = now;
        },
        NftAction::Verify { nft_id, approve, confidence_bps, expected_updated_at, oracle_id, signature } => {
            if !state.oracle_set.contains(oracle_id) {
                return Err(NftActionError::UnknownOracle);
            }
            let message = signing_message(chain_id, action);
            if !state.signing_keys.verify_signature_for_identity_role(
                oracle_id,
                SigningRole::Oracle,
                block_timestamp,
                &message,
                signature.trim(),
            ) {
                return Err(NftActionError::BadSignature);
            }
            // Every address the oracle can sign as at this block: the key
            // that just verified (whichever active epoch it is, after any
            // rotation) and the identity's own key.
            let oracle_addresses: Vec<Address> = state
                .signing_keys
                .active_keys_at(oracle_id, SigningRole::Oracle, block_timestamp)
                .into_iter()
                .map(|(_epoch, key_hex)| key_hex)
                .chain(std::iter::once(oracle_id.clone()))
                .filter_map(|key_hex| PublicKey::from_hex(key_hex.trim()).ok())
                .map(|pk| Address::from_public_key(&pk))
                .collect();
            let quorum = state.oracle_quorum.max(1);
            if !is_weather_nft(state, nft_id) {
                return Err(NftActionError::NotWeatherNft);
            }
            let nft = state.nfts.get_mut(&NFTId::new(nft_id.clone())).ok_or(NftActionError::NotFound)?;
            let mut properties = weather_properties(nft)?;
            check_version(nft, *expected_updated_at, now)?;
            // An oracle that owns or made the NFT, under any of its keys,
            // does not verify it.
            if oracle_addresses.iter().any(|a| *a == nft.owner || *a == nft.creator) {
                return Err(NftActionError::SelfVerification);
            }
            let slot = match properties.verifications.binary_search_by(|v| v.oracle_id.as_str().cmp(oracle_id)) {
                Ok(_) => return Err(NftActionError::AlreadyVerified),
                Err(slot) => slot,
            };
            if properties.verifications.len() >= MAX_VERIFICATIONS_PER_NFT {
                return Err(NftActionError::VerificationCap);
            }
            properties.verifications.insert(
                slot,
                StoredVerification { oracle_id: oracle_id.clone(), approve: *approve, confidence_bps: *confidence_bps },
            );
            let count = properties.verifications.len();
            let sum: u64 = properties.verifications.iter().map(|v| u64::from(v.confidence_bps)).sum();
            let approvals = properties
                .verifications
                .iter()
                .filter(|v| v.approve && v.confidence_bps >= VERIFIED_MIN_CONFIDENCE_BPS)
                .count();
            let value = serde_json::to_value(&properties)
                .map_err(|_| NftActionError::Malformed("weather NFT properties"))?;
            nft.metadata.properties = value;
            nft.verification_count = u32::try_from(count).unwrap_or(u32::MAX);
            // determinism-ok: integer mean (count >= 1, just inserted), exact u64->f64 (< 2^53), then one correctly rounded IEEE division; identical on amd64 and arm64. The legacy f64 field is part of the existing state root.
            nft.avg_confidence = Some((sum / count as u64) as f64 / 10_000.0);
            nft.verified = approvals >= quorum;
            nft.updated_at = now;
        },
    }
    Ok(())
}

fn check_version(nft: &ComputationalNFT, expected_updated_at: u64, now: u64) -> Result<(), NftActionError> {
    if nft.updated_at != expected_updated_at {
        return Err(NftActionError::StaleVersion);
    }
    if nft.updated_at >= now {
        return Err(NftActionError::ChangedThisBlock);
    }
    Ok(())
}

/// Canonical bytes of the `wrfcoin_nft_mutation_v1` state-root section, or
/// `None` while `State::weather_nft_ids` is empty (then the section is absent
/// from the pre-image, so every root before the activation is unchanged,
/// whatever legacy NFTs the state holds). Covers what the legacy `nfts`
/// section leaves out: the full metadata and the price, for exactly the ids in
/// the set, in id order.
pub fn state_root_section(state: &State) -> Option<Vec<u8>> {
    if state.weather_nft_ids.is_empty() {
        return None;
    }
    let mut buf = Vec::new();
    buf.extend_from_slice(b"wrfcoin_nft_mutation_v1");
    buf.extend_from_slice(&(state.weather_nft_ids.len() as u64).to_le_bytes());
    for id in &state.weather_nft_ids {
        push_length_prefixed(&mut buf, id.as_bytes());
        let Some(nft) = state.nfts.get(&NFTId::new(id.clone())) else {
            // Unreachable (a mint writes both); still deterministic.
            buf.push(0);
            continue;
        };
        buf.push(1);
        // The metadata as JSON with `properties` set from the value itself,
        // so the bytes never depend on which serde codec scope is active.
        let mut metadata = serde_json::to_value(&nft.metadata).unwrap_or(serde_json::Value::Null);
        if let serde_json::Value::Object(map) = &mut metadata {
            map.insert("properties".to_string(), nft.metadata.properties.clone());
        }
        push_length_prefixed(&mut buf, &canonical_json(&metadata));
        match nft.price {
            Some(price) => {
                buf.push(1);
                buf.extend_from_slice(&price.into_inner().to_le_bytes());
            },
            None => buf.push(0),
        }
    }
    Some(buf)
}
