//! `station_registrar_web_v1`: from its activation the pinned registrar key
//! may also register a NEW website-class station inside the compiled website
//! limits; below it nothing changes.
//!
//! This binary installs its own process-wide schedule
//! (`station_registration_nonce` and `station_owner_actions` at 1,
//! `station_registrar_key` at `K` = 5, `station_registrar_web_v1` at `W` = 10),
//! the chain authority for a synthetic genesis, and two synthetic registrar
//! keys pinned for it. Heights `K..W` are "phone registrar only"; `W..` is the
//! website rule. The unscheduled binary is
//! `station_registrar_web_v1_inactive.rs`.
//!
//! Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test station_registrar_web_v1

use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::blockchain::station_owner::StationOwnerActionPayload;
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationOwnerActionKind, StationRegistrationAuthority, StationRegistrationPayload, Transaction,
    TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::consensus::station_registrar::{
    MOBILE_STATION_SLOT, PHONE_HARDWARE_MODEL, PHONE_STATION_CEILING, RegistrarBlockSlot,
    RegistrarSelection, RegistrarStateRefusal, WEB_HARDWARE_MODEL, WEB_STATION_CEILING,
    WEB_STATIONS_PER_OWNER, is_neutral_web_station_id, mobile_station_id, phone_station_count,
    registrar_state_refusal, select_registrar_registrations, station_registrar_web_active,
    web_station_count,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, install_feature_schedule,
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
const W: u64 = 10;
const GOVERNANCE: u8 = 0x60;
const REGISTRAR: u8 = 0x51;
const SPARE: u8 = 0x52;
const WRONG: u8 = 0x53;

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
            ("station_registrar_web_v1".into(), W),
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
            txid: hash_string(&format!("registrar-web-input-{tag}")),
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

/// A neutral website id, distinct per (owner seed, n).
fn web_id(seed: u8, n: u8) -> String {
    format!("pws-{seed:02x}{n:02x}000000000000")
}

/// An unsigned website payload for `owner`, inside every website limit.
fn web(owner: &PrivateKey, id: &str) -> StationRegistrationPayload {
    StationRegistrationPayload::new(
        id.to_string(),
        addr(owner),
        37.4,
        -122.1,
        WEB_HARDWARE_MODEL,
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0)
}

/// An unsigned phone payload for `owner`, inside every phone limit.
fn phone(owner: &PrivateKey) -> StationRegistrationPayload {
    let owner_address = addr(owner);
    let station_id = mobile_station_id(&owner_address, MOBILE_STATION_SLOT).unwrap();
    StationRegistrationPayload::new(
        station_id,
        owner_address,
        46.8,
        -92.1,
        PHONE_HARDWARE_MODEL,
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0)
}

fn signed(mut p: StationRegistrationPayload, owner: &PrivateKey, signer: u8) -> Transaction {
    p.sign_ownership(owner);
    p.sign(&key(signer));
    let tag = format!(
        "{}-{signer}-{}",
        p.station_id,
        serde_json::to_string(&p).unwrap().len()
    );
    tx_of(&tag, &p)
}

fn is_registrar(t: &Option<StateTransition>) -> bool {
    matches!(
        t,
        Some(StateTransition::ApplyStationRegistrarRegistration { .. })
    )
}

fn apply(state: &mut State, tx: &Transaction, height: u64) -> bool {
    match tx.station_registration_step(height) {
        Some(t) => {
            state
                .apply_transition(t)
                .expect("an extracted step never fails the block");
            true
        },
        None => false,
    }
}

fn root(state: &mut State) -> String {
    state.recalculate_state_root();
    format!("{:?}", state.state_root)
}

fn prefilled(id: String, owner_address: String, model: &str) -> WeatherStation {
    WeatherStation {
        station_id: id,
        owner_address,
        location: StationLocation {
            latitude: 0.0,
            longitude: 0.0,
            elevation_meters: None,
        },
        hardware_model: model.into(),
        calibration_date: None,
        is_active: true,
        reputation_score: 0,
        data_quality_tier: DataQualityTier::Unverified,
        provenance_class: ContributionProvenanceClass::Real,
        ring_public_key: None,
    }
}

/// Apply an owner-signed station action (the real deactivation path) for the
/// station `id` owned by `owner`.
fn owner_action(
    state: &mut State,
    owner: &PrivateKey,
    id: &str,
    kind: StationOwnerActionKind,
    height: u64,
) {
    let nonce = state.station_owner_ledger_view(id).owner_nonce;
    let identity = wrfcoin_shared_protocol::crypto::chain_binding::ChainIdentity::active();
    let mut action = StationOwnerActionPayload::new(
        id.to_string(),
        addr(owner),
        PublicKey::from_private_key(owner).to_hex(),
        kind,
        nonce,
        height + 100,
    );
    action.sign_with_domain(&identity.chain_id, &identity.network_id, owner);
    let mut tx = tx_of(&format!("action-{id}-{nonce}"), &web(owner, id));
    tx.data = Some(serde_json::to_string(&action).unwrap());
    tx.set_id();
    let transition = tx
        .station_owner_ledger_transition(height)
        .expect("an owner action extracts");
    state.apply_transition(transition).unwrap();
    assert_eq!(state.station_owner_ledger_view(id).owner_nonce, nonce + 1);
}

#[test]
fn neutral_web_id_format() {
    assert!(is_neutral_web_station_id("pws-0123456789abcdef"));
    for bad in [
        "pws-0123456789ABCDEF",
        "pws-0123456789abcde",
        "pws-0123456789abcdef0",
        "pws-0123456789abcdeg",
        "PWS-0123456789abcdef",
        "mob-0123456789abcdef",
        "pws-",
        "my-backyard-station",
        "",
    ] {
        assert!(!is_neutral_web_station_id(bad), "{bad}");
    }
}

/// The activation crossing: the SAME signed website registration has no
/// authority at `W - 1` (and is not even a registrar step), and is a registrar
/// registration that applies at `W`. Phones are unaffected on both sides.
#[test]
fn web_registration_crosses_the_activation() {
    install();
    assert!(!station_registrar_web_active(W - 1));
    assert!(station_registrar_web_active(W));
    let owner = key(0xC1);
    let id = web_id(0xC1, 0);
    let tx = signed(web(&owner, &id), &owner, REGISTRAR);
    for h in [NONCE_AT, K, W - 1] {
        assert_eq!(
            tx.station_registration_authority_at_height(h),
            None,
            "height {h}"
        );
        assert!(tx.station_registration_step(h).is_none(), "height {h}");
    }
    // Below W a block carrying it ends exactly where it started.
    let mut below = State::new();
    let before = root(&mut below);
    assert!(!apply(&mut below, &tx, W - 1));
    assert_eq!(root(&mut below), before);

    assert_eq!(
        tx.station_registration_authority_at_height(W),
        Some(StationRegistrationAuthority::Registrar)
    );
    let mut state = State::new();
    assert!(apply(&mut state, &tx, W));
    let station = state.station_registry.get(&id).expect("registered");
    assert_eq!(station.owner_address, addr(&owner));
    assert_eq!(station.hardware_model, WEB_HARDWARE_MODEL);
    assert_eq!(station.data_quality_tier, DataQualityTier::Unverified);
    assert_eq!(state.station_owner_ledger_view(&id).owner_nonce, 1);
    assert_eq!(web_station_count(&state), 1);
    assert_eq!(phone_station_count(&state), 0, "phones are counted apart");

    // The spare key works too.
    let other = key(0xC2);
    assert!(is_registrar(
        &signed(web(&other, &web_id(0xC2, 0)), &other, SPARE).station_registration_step(W)
    ));
    // Phones behave the same on both sides of W.
    let phone_owner = key(0xC3);
    let phone_tx = signed(phone(&phone_owner), &phone_owner, REGISTRAR);
    assert!(is_registrar(&phone_tx.station_registration_step(W - 1)));
    assert!(is_registrar(&phone_tx.station_registration_step(W)));
}

/// The apply arm refuses a website-class registrar transition below `W`
/// (never extracted there; a forged one cannot change state).
#[test]
fn apply_arm_refuses_a_forged_web_transition_below_activation() {
    install();
    let owner = key(0xC4);
    let station = prefilled(web_id(0xC4, 0), addr(&owner), WEB_HARDWARE_MODEL);
    let mut state = State::new();
    let forged = StateTransition::ApplyStationRegistrarRegistration {
        station: station.clone(),
        block_height: W - 1,
    };
    assert!(state.apply_transition(forged).is_err());
    assert!(state.station_registry.get(&station.station_id).is_none());
    // A phone transition at the same height is still accepted by the arm.
    let phone_owner = key(0xC5);
    let phone_station = prefilled(
        mobile_station_id(&addr(&phone_owner), 0).unwrap(),
        addr(&phone_owner),
        PHONE_HARDWARE_MODEL,
    );
    assert!(
        state
            .apply_transition(StateTransition::ApplyStationRegistrarRegistration {
                station: phone_station,
                block_height: W - 1,
            })
            .is_ok()
    );
}

#[test]
fn web_rule_refuses_anything_outside_the_website_shape() {
    install();
    let owner = key(0xC6);
    let id = web_id(0xC6, 0);
    type Mutation = fn(&mut StationRegistrationPayload);
    let cases: [(&str, Mutation); 12] = [
        ("gold tier", |p| p.data_quality_tier = DataQualityTier::Gold),
        ("other hardware", |p| {
            p.hardware_model = "davis-vantage".into()
        }),
        ("synthetic", |p| {
            p.provenance_class = ContributionProvenanceClass::Synthetic
        }),
        ("free id", |p| p.station_id = "my-backyard".into()),
        ("uppercase id", |p| {
            p.station_id = "pws-0123456789ABCDEF".into()
        }),
        ("phone id on a website model", |p| {
            p.station_id = mobile_station_id(&p.owner_address, 0).unwrap()
        }),
        ("elevation", |p| p.elevation_meters = Some(180.0)),
        ("off-grid latitude", |p| p.latitude = 37.41),
        ("off-grid longitude", |p| p.longitude = -122.15),
        ("unbound owner address", |p| {
            p.owner_address = "0x00112233445566778899aabbccddeeff00112233".into()
        }),
        ("nonce 1", |p| p.expected_nonce = Some(1)),
        ("v1", |p| {
            p.tx_kind = StationRegistrationPayload::TX_KIND.into();
            p.expected_nonce = None;
        }),
    ];
    for (name, mutate) in cases {
        let mut p = web(&owner, &id);
        mutate(&mut p);
        let tx = signed(p, &owner, REGISTRAR);
        assert!(
            tx.station_registration_step(W).is_none(),
            "{name} must be refused"
        );
    }
    // A wrong key, and a registrar signature re-paired with another proof.
    assert!(
        signed(web(&owner, &id), &owner, WRONG)
            .station_registration_step(W)
            .is_none()
    );
    let thief = key(0xC7);
    let mut p = web(&owner, &id);
    p.sign_ownership(&thief);
    p.sign(&key(REGISTRAR));
    assert!(
        tx_of("re-paired", &p)
            .station_registration_step(W)
            .is_none()
    );
    // A phone model on a pws- id is still the phone rule: refused.
    let mut phone_model = web(&owner, &id);
    phone_model.hardware_model = PHONE_HARDWARE_MODEL.into();
    assert!(
        signed(phone_model, &owner, REGISTRAR)
            .station_registration_step(W)
            .is_none()
    );
    // Control.
    assert!(is_registrar(
        &signed(web(&owner, &id), &owner, REGISTRAR).station_registration_step(W)
    ));
}

/// The CLI self-check (`for_class(.., web = true)`) agrees with consensus at
/// `W`, and the phone-only form refuses every website row.
#[test]
fn offline_web_check_agrees_with_consensus() {
    use wrfcoin_shared_protocol::crypto::domain_signing::{signing_chain_id, signing_network_id};
    install();
    let (chain, network) = (signing_chain_id(), signing_network_id());
    let owner = key(0xC8);
    let id = web_id(0xC8, 0);
    type Mutation = fn(&mut StationRegistrationPayload);
    let shapes: [(&str, Mutation); 5] = [
        ("control", |_| {}),
        ("gold tier", |p| p.data_quality_tier = DataQualityTier::Gold),
        ("free id", |p| p.station_id = "free".into()),
        ("elevation", |p| p.elevation_meters = Some(180.0)),
        ("off-grid latitude", |p| p.latitude = 37.41),
    ];
    let mut accepted = 0;
    for (name, mutate) in shapes {
        for signer in [REGISTRAR, SPARE, WRONG, GOVERNANCE] {
            let mut p = web(&owner, &id);
            mutate(&mut p);
            let tx = signed(p, &owner, signer);
            let consensus = is_registrar(&tx.station_registration_step(W));
            let offline = tx.verify_station_registrar_authorization_for_class(
                &chain,
                &network,
                &genesis_hex(),
                true,
            );
            assert_eq!(offline, consensus, "{name}, signer {signer:#x}");
            accepted += usize::from(offline);
            assert!(
                !tx.verify_station_registrar_authorization_with_domain(
                    &chain,
                    &network,
                    &genesis_hex()
                ),
                "the phone-only check never accepts a website row"
            );
        }
    }
    assert_eq!(
        accepted, 2,
        "only the control, by the online key or the spare"
    );
}

#[test]
fn web_ceiling_is_separate_from_the_phone_ceiling() {
    install();
    let mut state = State::new();
    for n in 0..(WEB_STATION_CEILING as u32 - 1) {
        state
            .apply_station_registration(prefilled(
                format!("pws-{n:016x}"),
                format!("0x{:040x}", n + 1),
                WEB_HARDWARE_MODEL,
            ))
            .unwrap();
    }
    // A full PHONE ceiling does not block websites.
    for n in 0..(PHONE_STATION_CEILING as u32) {
        state
            .apply_station_registration(prefilled(
                format!("mob-prefill-{n}"),
                format!("0x{:040x}", 10_000 + n),
                PHONE_HARDWARE_MODEL,
            ))
            .unwrap();
    }
    assert_eq!(web_station_count(&state), WEB_STATION_CEILING - 1);
    let last = key(0xD0);
    assert!(apply(
        &mut state,
        &signed(web(&last, &web_id(0xD0, 0)), &last, REGISTRAR),
        W
    ));
    assert_eq!(web_station_count(&state), WEB_STATION_CEILING);
    // Over the website ceiling: an inert no-op.
    let over = key(0xD1);
    let before = root(&mut state);
    assert!(apply(
        &mut state,
        &signed(web(&over, &web_id(0xD1, 0)), &over, REGISTRAR),
        W + 1
    ));
    assert_eq!(root(&mut state), before, "over the ceiling changes nothing");
    assert!(state.station_registry.get(&web_id(0xD1, 0)).is_none());
    // A full website ceiling does not block a phone: with the phone ceiling
    // full a phone is refused, and freeing one PHONE slot (the website
    // ceiling still full) lets it apply.
    let phone_owner = key(0xD2);
    let phone_station = prefilled(
        mobile_station_id(&addr(&phone_owner), 0).unwrap(),
        addr(&phone_owner),
        PHONE_HARDWARE_MODEL,
    );
    assert_eq!(
        registrar_state_refusal(&state, &phone_station),
        Some(RegistrarStateRefusal::CeilingReached)
    );
    let mut fewer_phones = state.clone();
    assert!(fewer_phones.station_registry.deactivate("mob-prefill-0"));
    assert_eq!(registrar_state_refusal(&fewer_phones, &phone_station), None);
}

/// One owner may hold at most `WEB_STATIONS_PER_OWNER` website slots, counted
/// on the 20 address bytes (so another presentation of the same address is
/// the same owner). A deactivated one frees a slot; its id is never
/// re-registered through the registrar.
#[test]
fn per_owner_limit_counts_address_bytes_and_frees_on_deactivation() {
    install();
    let owner = key(0xD3);
    let mut state = State::new();
    // One prefilled under another presentation of the same address.
    let upper = format!(
        "0x{}",
        addr(&owner).trim_start_matches("wrf").to_uppercase()
    );
    assert_ne!(upper, addr(&owner));
    state
        .apply_station_registration(prefilled(
            "pws-ffff000000000000".into(),
            upper,
            WEB_HARDWARE_MODEL,
        ))
        .unwrap();
    // Phones of the same owner do not count.
    state
        .apply_station_registration(prefilled(
            mobile_station_id(&addr(&owner), 0).unwrap(),
            addr(&owner),
            PHONE_HARDWARE_MODEL,
        ))
        .unwrap();
    for n in 0..(WEB_STATIONS_PER_OWNER as u8 - 1) {
        assert!(apply(
            &mut state,
            &signed(web(&owner, &web_id(0xD3, n)), &owner, REGISTRAR),
            W + u64::from(n)
        ));
        assert!(
            state.station_registry.get(&web_id(0xD3, n)).is_some(),
            "{n}"
        );
    }
    // The fifth is refused.
    let fifth = web_id(0xD3, 9);
    let fifth_tx = signed(web(&owner, &fifth), &owner, REGISTRAR);
    let before = root(&mut state);
    assert!(apply(&mut state, &fifth_tx, W + 10));
    assert_eq!(root(&mut state), before);
    assert!(state.station_registry.get(&fifth).is_none());
    let station = prefilled(fifth.clone(), addr(&owner), WEB_HARDWARE_MODEL);
    let refusal = registrar_state_refusal(&state, &station);
    assert_eq!(refusal, Some(RegistrarStateRefusal::OwnerLimitReached));
    assert!(refusal.unwrap().may_clear());
    // Another owner is not affected.
    let other = key(0xD4);
    assert!(apply(
        &mut state,
        &signed(web(&other, &web_id(0xD4, 0)), &other, REGISTRAR),
        W + 11
    ));
    assert!(state.station_registry.get(&web_id(0xD4, 0)).is_some());

    // The owner deactivates one: the fifth now applies.
    owner_action(
        &mut state,
        &owner,
        &web_id(0xD3, 0),
        StationOwnerActionKind::Deactivate,
        W + 12,
    );
    assert!(apply(&mut state, &fifth_tx, W + 13));
    assert!(state.station_registry.get(&fifth).is_some());
    // The deactivated id is never registered again through the registrar.
    assert_eq!(
        registrar_state_refusal(
            &state,
            &prefilled(web_id(0xD3, 0), addr(&owner), WEB_HARDWARE_MODEL)
        ),
        Some(RegistrarStateRefusal::AlreadyRegistered)
    );
}

#[test]
fn an_existing_station_id_is_never_taken_over() {
    install();
    let victim = key(0xD5);
    let thief = key(0xD6);
    let id = web_id(0xD5, 0);
    let mut state = State::new();
    // The victim's station is on chain through the governance batch.
    assert!(apply(
        &mut state,
        &signed(web(&victim, &id), &victim, GOVERNANCE),
        W
    ));
    let before = root(&mut state);
    // A registrar registration of the same id under another owner: inert.
    assert!(apply(
        &mut state,
        &signed(web(&thief, &id), &thief, REGISTRAR),
        W + 1
    ));
    assert_eq!(root(&mut state), before);
    assert_eq!(
        state.station_registry.get(&id).unwrap().owner_address,
        addr(&victim)
    );
}

/// One phone AND one website registrar registration per block; a second of
/// either class in the same block yields nothing. Governance is never limited.
#[test]
fn block_slot_is_per_class() {
    install();
    let (w1, w2, p1, p2) = (key(0xE1), key(0xE2), key(0xE3), key(0xE4));
    let txs = [
        signed(web(&w1, &web_id(0xE1, 0)), &w1, REGISTRAR),
        signed(phone(&p1), &p1, REGISTRAR),
        signed(web(&w2, &web_id(0xE2, 0)), &w2, REGISTRAR),
        signed(phone(&p2), &p2, REGISTRAR),
        signed(web(&w2, &web_id(0xE2, 1)), &w2, GOVERNANCE),
    ];
    let mut slot = RegistrarBlockSlot::new();
    let admitted: Vec<bool> = txs
        .iter()
        .map(|tx| slot.admit(tx.station_registration_step(W)).is_some())
        .collect();
    assert_eq!(admitted, vec![true, true, false, false, true]);

    // Below W the website txs never extract, and the phone slot is the old one.
    let mut slot = RegistrarBlockSlot::new();
    let admitted: Vec<bool> = txs
        .iter()
        .map(|tx| slot.admit(tx.station_registration_step(W - 1)).is_some())
        .collect();
    assert_eq!(admitted, vec![false, true, false, false, true]);

    // Producer selection keeps one of each class and defers the rest.
    let selection = select_registrar_registrations(&State::new(), W, &txs);
    assert_eq!(
        selection,
        RegistrarSelection {
            defer: vec![2, 3],
            evict: vec![],
        }
    );
    let selection = select_registrar_registrations(&State::new(), W - 1, &txs);
    assert_eq!(
        selection,
        RegistrarSelection {
            defer: vec![3],
            evict: vec![],
        }
    );
}

/// Producer selection evicts a website registration that can never apply
/// (id already registered) and defers one blocked only by the owner limit.
#[test]
fn selection_evicts_taken_ids_and_defers_owner_limit() {
    install();
    let owner = key(0xE5);
    let mut state = State::new();
    for n in 0..WEB_STATIONS_PER_OWNER as u8 {
        state
            .apply_station_registration(prefilled(
                web_id(0xE5, n),
                addr(&owner),
                WEB_HARDWARE_MODEL,
            ))
            .unwrap();
    }
    let txs = [
        signed(web(&owner, &web_id(0xE5, 0)), &owner, REGISTRAR),
        signed(web(&owner, &web_id(0xE5, 9)), &owner, REGISTRAR),
    ];
    assert_eq!(
        select_registrar_registrations(&state, W, &txs),
        RegistrarSelection {
            defer: vec![1],
            evict: vec![0],
        }
    );
}

#[test]
fn web_feature_is_pinned_like_the_registrar_key() {
    install();
    assert!(ConsensusFeature::StationRegistrarWebV1.schedulable(Some(&genesis_hex())));
    assert!(!ConsensusFeature::StationRegistrarWebV1.schedulable(Some(&"cd".repeat(32))));
    assert!(!ConsensusFeature::StationRegistrarWebV1.schedulable(None));
    assert!(ConsensusFeature::StationRegistrarWebV1.has_behaviour());
    assert_eq!(
        ConsensusFeature::StationRegistrarWebV1.name(),
        "station_registrar_web_v1"
    );
    // Appended last at wire ordinal 46: every earlier ordinal is unchanged
    // (`passkey_station_owner` follows at 47, `weather_contract_v1` at 48,
    // `nft_mutation_v1` at 49).
    let f = ConsensusFeature::StationRegistrarWebV1;
    assert_eq!(ConsensusFeature::ALL.len(), 50);
    assert_eq!(ConsensusFeature::ALL[46], f);
    assert_eq!(bincode::serialize(&f).unwrap(), 46u32.to_le_bytes());
    assert_eq!(ConsensusFeature::parse("station_registrar_web_v1"), Some(f));
    assert!(
        wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES
            .contains(&"station_registrar_web_v1")
    );
}
