//! `station_registrar_web_v1` UNSCHEDULED, with `station_registrar_key`
//! active and registrar keys pinned (chain 888 today): a registrar-signed
//! website registration has no authority at any height, the forged
//! transition is refused by the apply arm, and the phone path is unchanged.
//! The bit-for-bit comparison with main is
//! `station_registrar_web_v1_preactivation_digest.rs`.
//!
//! Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test station_registrar_web_v1_inactive

use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationRegistrationAuthority, StationRegistrationPayload, Transaction, TransactionInput,
    TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::consensus::station_registrar::{
    MOBILE_STATION_SLOT, PHONE_HARDWARE_MODEL, WEB_HARDWARE_MODEL, mobile_station_id,
    registrar_shape_refusal, registrar_shape_refusal_at, station_registrar_web_active,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, feature_scheduled, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::{
    install_schedule_extension_authority_for_tests, install_station_registrar_pin_for_tests,
};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

const GOVERNANCE_ENV: &str = "WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS";
const NONCE_AT: u64 = 1;
const K: u64 = 5;
const GOVERNANCE: u8 = 0x60;
const REGISTRAR: u8 = 0x51;

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}
fn pk_hex(seed: u8) -> String {
    PublicKey::from_private_key(&key(seed)).to_hex()
}
fn addr(k: &PrivateKey) -> String {
    PublicKey::from_private_key(k).to_address()
}
fn genesis_hex() -> String {
    hex::encode([9u8; 32])
}

fn install() {
    std::env::set_var(GOVERNANCE_ENV, pk_hex(GOVERNANCE));
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            ("station_registration_nonce".into(), NONCE_AT),
            ("station_registrar_key".into(), K),
        ])
        .unwrap(),
    );
    install_schedule_extension_authority_for_tests(
        "777",
        "testnet",
        &genesis_hex(),
        vec![pk_hex(GOVERNANCE)],
    );
    install_station_registrar_pin_for_tests(&genesis_hex(), vec![pk_hex(REGISTRAR)]);
}

fn tx_of(tag: &str, payload: &StationRegistrationPayload) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("registrar-web-inactive-{tag}")),
            vout: 0,
            signature: None,
            public_key: None,
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 0,
            address: payload.owner_address.clone(),
            script: String::new(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::StationRegistration;
    tx.fee = 0;
    tx.data = Some(serde_json::to_string(payload).unwrap());
    tx.set_id();
    tx
}

fn signed(mut p: StationRegistrationPayload, owner: &PrivateKey, signer: u8) -> Transaction {
    p.sign_ownership(owner);
    p.sign(&key(signer));
    tx_of(&format!("{}-{signer}", p.station_id), &p)
}

fn web(owner: &PrivateKey) -> StationRegistrationPayload {
    StationRegistrationPayload::new(
        "pws-0123456789abcdef",
        addr(owner),
        37.4,
        -122.1,
        WEB_HARDWARE_MODEL,
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0)
}

#[test]
fn unscheduled_web_feature_changes_nothing() {
    install();
    assert!(!feature_scheduled(ConsensusFeature::StationRegistrarWebV1));
    let owner = key(0xF1);
    let tx = signed(web(&owner), &owner, REGISTRAR);
    for h in [0, NONCE_AT, K, K + 1, 1_000_000, u64::MAX] {
        assert!(!station_registrar_web_active(h), "{h}");
        assert_eq!(tx.station_registration_authority_at_height(h), None, "{h}");
        assert!(tx.station_registration_step(h).is_none(), "{h}");
    }
    // The rule at a height with the website feature off IS the phone rule.
    let p = {
        let mut p = web(&owner);
        p.sign_ownership(&owner);
        p
    };
    assert_eq!(
        registrar_shape_refusal_at(&p, false, false),
        registrar_shape_refusal(&p, false)
    );
    assert!(registrar_shape_refusal_at(&p, false, true).is_none());

    // The same website payload signed by governance: the manual batch path,
    // unchanged.
    let gov = signed(web(&owner), &owner, GOVERNANCE);
    assert_eq!(
        gov.station_registration_authority_at_height(K),
        Some(StationRegistrationAuthority::Governance)
    );

    // A forged website registrar transition never changes state.
    let mut state = State::new();
    let forged = StateTransition::ApplyStationRegistrarRegistration {
        station: WeatherStation {
            station_id: "pws-0123456789abcdef".into(),
            owner_address: addr(&owner),
            location: StationLocation {
                latitude: 37.4,
                longitude: -122.1,
                elevation_meters: None,
            },
            hardware_model: WEB_HARDWARE_MODEL.into(),
            calibration_date: None,
            is_active: true,
            reputation_score: 0,
            data_quality_tier: DataQualityTier::Unverified,
            provenance_class: ContributionProvenanceClass::Real,
            ring_public_key: None,
        },
        block_height: K + 1,
    };
    assert!(state.apply_transition(forged).is_err());
    assert_eq!(state.station_registry.len(), 0);

    // Phones still register through the registrar exactly as before.
    let phone_owner = key(0xF2);
    let phone = StationRegistrationPayload::new(
        mobile_station_id(&addr(&phone_owner), MOBILE_STATION_SLOT).unwrap(),
        addr(&phone_owner),
        46.8,
        -92.1,
        PHONE_HARDWARE_MODEL,
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0);
    assert_eq!(
        signed(phone, &phone_owner, REGISTRAR).station_registration_authority_at_height(K),
        Some(StationRegistrationAuthority::Registrar)
    );
}
