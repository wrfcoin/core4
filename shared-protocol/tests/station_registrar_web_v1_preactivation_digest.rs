//! Pre-activation byte-identity proof for `station_registrar_web_v1`.
//!
//! Uses ONLY APIs that existed before `station_registrar_web_v1` (core4 main
//! `7322bab`), so the very same file compiles on that commit and on this
//! branch. It runs a fixed scenario with `station_registrar_key` active at
//! `K` and the website feature NOT scheduled (the live chain-888 situation
//! until the owner signs a schedule): phone and website-shaped registrations,
//! signed by the registrar key, its spare, a wrong key and governance, mined
//! through the per-block slot both extractors use, at heights before, at and
//! after `K`. It hashes every authority answer, every extracted transition
//! (JSON) and the full state (bincode) plus its root into one digest.
//!
//! `GOLDEN` was produced by running this file on main `7322bab`. The branch
//! must reproduce it bit for bit: same transitions, same state bytes, same
//! roots. Any change to pre-activation behaviour changes the digest.
//!
//! Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test station_registrar_web_v1_preactivation_digest -- --nocapture

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationRegistrationPayload, Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::consensus::station_registrar::{
    PHONE_HARDWARE_MODEL, RegistrarBlockSlot, mobile_station_id, select_registrar_registrations,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{FeatureSchedule, install_feature_schedule};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::{
    install_schedule_extension_authority_for_tests, install_station_registrar_pin_for_tests,
};
use wrfcoin_shared_protocol::station_registry::{ContributionProvenanceClass, DataQualityTier};

/// sha256 of the scenario on core4 main `7322bab` (before this feature).
const GOLDEN: &str = "9b206bd8ce7c7a0c6d11f15d8607e79a98db7c7f67b1a934d4d63df9532fc876"; // pragma: allowlist secret -- sha256 test digest, not a key

const GOVERNANCE_ENV: &str = "WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS";
const NONCE_AT: u64 = 1;
const K: u64 = 5;
const GOVERNANCE: u8 = 0x60;
const REGISTRAR: u8 = 0x51;
const SPARE: u8 = 0x52;
const WRONG: u8 = 0x53;
const WEB_MODEL: &str = "personal-weather-station";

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
            ("station_owner_actions".into(), NONCE_AT),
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
    install_station_registrar_pin_for_tests(&genesis_hex(), vec![pk_hex(REGISTRAR), pk_hex(SPARE)]);
}

fn tx_of(tag: &str, payload: &StationRegistrationPayload) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("registrar-digest-input-{tag}")),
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
    tx.timestamp = DateTime::<Utc>::from_timestamp(1_765_000_000, 0).unwrap();
    tx.set_id();
    tx
}

fn payload(
    owner: &PrivateKey,
    id: String,
    model: &str,
    lat: f64,
    lon: f64,
) -> StationRegistrationPayload {
    StationRegistrationPayload::new(
        id,
        addr(owner),
        lat,
        lon,
        model,
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0)
}

fn phone(owner: &PrivateKey) -> StationRegistrationPayload {
    payload(
        owner,
        mobile_station_id(&addr(owner), 0).unwrap(),
        PHONE_HARDWARE_MODEL,
        46.8,
        -92.1,
    )
}

fn web(owner: &PrivateKey, id: &str) -> StationRegistrationPayload {
    payload(owner, id.to_string(), WEB_MODEL, 37.4, -122.1)
}

fn signed(mut p: StationRegistrationPayload, owner: &PrivateKey, signer: u8) -> Transaction {
    p.sign_ownership(owner);
    p.sign(&key(signer));
    let tag = format!("{}-{signer}", p.station_id);
    tx_of(&tag, &p)
}

/// The scenario's transactions, in block order.
fn scenario() -> Vec<Transaction> {
    let (a, b, c, d, e, f) = (
        key(0x91),
        key(0x92),
        key(0x93),
        key(0x94),
        key(0x95),
        key(0x96),
    );
    let mut off_grid = web(&d, "pws-00000000000000d1");
    off_grid.latitude = 37.41;
    vec![
        // Website-shaped, registrar-signed: the class the new feature admits.
        signed(web(&a, "pws-00000000000000a1"), &a, REGISTRAR),
        // A phone, registrar-signed: takes the phone slot from K.
        signed(phone(&b), &b, REGISTRAR),
        // A second website one, by the spare key.
        signed(web(&c, "pws-00000000000000c1"), &c, SPARE),
        // A second phone in the same block: past the slot from K.
        signed(phone(&c), &c, SPARE),
        // Off-grid website one, and a wrong key.
        signed(off_grid, &d, REGISTRAR),
        signed(web(&e, "pws-00000000000000e1"), &e, WRONG),
        // Governance website and phone registrations (the manual batch path).
        signed(web(&f, "pws-00000000000000f1"), &f, GOVERNANCE),
        signed(phone(&e), &e, GOVERNANCE),
        // The same website id under another owner, registrar-signed.
        signed(web(&b, "pws-00000000000000f1"), &b, REGISTRAR),
    ]
}

/// `bincode(State)` in the layout `State` had at `7322bab`. Fields appended
/// to `State` after this proof was written are stripped from the end, each
/// only after asserting it holds its empty encoding (it is empty in every
/// state this scenario builds): `weather_nft_ids` (`nft_mutation_v1`, one empty
/// set, 8 zero bytes) and producer discipline (three empty collections, 24
/// zero bytes). Nothing else is touched, so GOLDEN stays the bytes
/// main produced.
fn state_bytes_as_of_7322bab(state: &State) -> Vec<u8> {
    let mut bytes = bincode::serialize(state).unwrap();
    const APPENDED_EMPTY: [u8; 32] = [0; 32]; // weather_nft_ids + producer_discipline
    assert!(bytes.ends_with(&APPENDED_EMPTY), "an appended State field is not empty");
    bytes.truncate(bytes.len() - APPENDED_EMPTY.len());
    bytes
}

fn digest() -> String {
    install();
    let txs = scenario();
    let mut hasher = Sha256::new();
    for height in [NONCE_AT, K - 1, K, K + 1, 1_000_000] {
        hasher.update(height.to_le_bytes());
        for tx in &txs {
            let authority = tx.station_registration_authority_at_height(height);
            hasher.update(format!("{authority:?}").as_bytes());
        }
        let selection = select_registrar_registrations(&State::new(), height, &txs);
        hasher.update(format!("{selection:?}").as_bytes());
        let mut state = State::new();
        let mut slot = RegistrarBlockSlot::new();
        for tx in &txs {
            if let Some(t) = slot.admit(tx.station_registration_step(height)) {
                hasher.update(serde_json::to_string(&t).unwrap().as_bytes());
                state
                    .apply_transition(t)
                    .expect("extracted steps never fail the block");
            } else {
                hasher.update(b"none");
            }
        }
        state.recalculate_state_root();
        hasher.update(format!("{:?}", state.state_root).as_bytes());
        hasher.update(state_bytes_as_of_7322bab(&state));
    }
    hex::encode(hasher.finalize())
}

#[test]
fn pre_activation_behaviour_matches_main() {
    let got = digest();
    println!("STATION_REGISTRAR_WEB_V1_PREACTIVATION_DIGEST={got}");
    assert_eq!(
        got, GOLDEN,
        "pre-activation behaviour differs from core4 main 7322bab"
    );
}
