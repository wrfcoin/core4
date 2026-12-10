// Shared fixture for the `nft_mutation_v1` tests: a station owned by Alice,
// one registered oracle, and signed actions.
#![allow(dead_code)]

use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::crypto::chain_binding::ChainIdentity;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::nft::mutation::{NftAction, StoredObservation, signing_message};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

pub const STATION: &str = "PWS-NFT-1";
pub const IDLE_STATION: &str = "PWS-NFT-IDLE";
pub const MODEL: &str = "davis-vp2";

pub fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte seed")
}
pub fn alice() -> PrivateKey {
    key(0xA1)
}
pub fn bob() -> PrivateKey {
    key(0xB2)
}
pub fn mallory() -> PrivateKey {
    key(0xEE)
}
pub fn oracle() -> PrivateKey {
    key(0x0C)
}
pub fn pk_hex(k: &PrivateKey) -> String {
    PublicKey::from_private_key(k).to_hex()
}
pub fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(k))
}
pub fn oracle_id() -> String {
    pk_hex(&oracle())
}
pub fn chain_id() -> String {
    ChainIdentity::active().chain_id.clone()
}

pub fn station(id: &str, owner: &PrivateKey, active: bool) -> WeatherStation {
    WeatherStation {
        station_id: id.to_string(),
        owner_address: address_of(owner).to_string(),
        location: StationLocation { latitude: 46.7, longitude: -92.1, elevation_meters: Some(215.0) },
        hardware_model: "nft-fixture".to_string(),
        calibration_date: None,
        is_active: active,
        reputation_score: 50,
        data_quality_tier: DataQualityTier::Gold,
        provenance_class: ContributionProvenanceClass::Real,
        ring_public_key: None,
    }
}

/// Genesis transitions: Alice's active station, an inactive one, one oracle
/// (quorum 1).
pub fn genesis_transitions() -> Vec<StateTransition> {
    vec![
        StateTransition::ApplyOracleRegistration {
            oracle_set: vec![oracle_id()],
            oracle_quorum: 1,
            identity: oracle_id(),
            public_key: oracle_id(),
            epoch: 1,
            activated_at: 0,
        },
        StateTransition::ApplyStationRegistration { station: station(STATION, &alice(), true) },
        StateTransition::ApplyStationRegistration { station: station(IDLE_STATION, &alice(), false) },
    ]
}

pub fn genesis_state() -> State {
    let mut state = State::new();
    state.apply_transitions_batch_at_height(1, genesis_transitions()).expect("fixture genesis");
    state
}

pub fn observation() -> StoredObservation {
    StoredObservation {
        temperature_c_x1000: Some(4_500),
        humidity_percent_x1000: Some(81_000),
        pressure_hpa_x1000: Some(1_013_250),
        ..StoredObservation::default()
    }
}

pub fn sign_into(action: &mut NftAction, signer: &PrivateKey) {
    let message = signing_message(&chain_id(), action);
    let sig = signer.sign(&message).to_hex();
    match action {
        NftAction::MintWeather { signature, .. }
        | NftAction::Transfer { signature, .. }
        | NftAction::Verify { signature, .. } => *signature = sig,
    }
}

pub fn mint_by(signer: &PrivateKey, station_id: &str, observed_at_unix: u64) -> NftAction {
    let mut action = NftAction::MintWeather {
        station_id: station_id.to_string(),
        model_name: MODEL.to_string(),
        observed_at_unix,
        observation: observation(),
        public_key: pk_hex(signer),
        signature: String::new(),
    };
    sign_into(&mut action, signer);
    action
}

pub fn transfer_by(signer: &PrivateKey, nft_id: &str, to: &PrivateKey, expected_updated_at: u64) -> NftAction {
    let mut action = NftAction::Transfer {
        nft_id: nft_id.to_string(),
        to: address_of(to).to_string(),
        expected_updated_at,
        public_key: pk_hex(signer),
        signature: String::new(),
    };
    sign_into(&mut action, signer);
    action
}

pub fn verify_by(signer: &PrivateKey, nft_id: &str, approve: bool, confidence_bps: u16, expected_updated_at: u64) -> NftAction {
    let mut action = NftAction::Verify {
        nft_id: nft_id.to_string(),
        approve,
        confidence_bps,
        expected_updated_at,
        oracle_id: pk_hex(signer),
        signature: String::new(),
    };
    sign_into(&mut action, signer);
    action
}

pub fn apply(state: &mut State, action: NftAction, block_height: u64, block_timestamp: i64) -> Result<(), String> {
    state
        .apply_transitions_batch_at_height(
            block_height,
            vec![StateTransition::ApplyNftAction { action, block_height, block_timestamp }],
        )
        .map_err(|e| e.to_string())
}
