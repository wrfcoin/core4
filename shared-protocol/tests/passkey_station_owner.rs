//! `passkey_station_owner`: a passkey (WebAuthn P-256) wallet owns a station
//! and earns through an approved relay/device key.
//!
//! This binary owns its process-wide schedule: the owner features and
//! `station_submitter_key` from genesis, `device_submission_limit` from 1
//! (in force from 2,000), and `passkey_station_owner` from `H = 4,000`.
//! Covers:
//! - the feature is registered, unscheduled by default and not live-schedulable;
//! - below `H` a passkey-owned registration and a passkey-signed
//!   `set_submitter_key` are inert, exactly as on a binary without the feature;
//! - from `H` both are accepted, and the approved relay key's commits count
//!   (`device_submission_limit`), so the station earns; rewards still pay the
//!   registered owner, which is the passkey address;
//! - refusals: another rp_id, another passkey, another tag (an ownership proof
//!   replayed as an action and back), a governance signature that does not bind
//!   the passkey, a replayed action;
//! - ed25519 registrations are unchanged, even if they carry an `owner_passkey`
//!   member, and their JSON never gains one;
//! - the P-256 verification is priced only from `H`.
//!
//! Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test passkey_station_owner

use wrfcoin_shared_protocol::accounts::passkey::PasskeyAuthorization;
use wrfcoin_shared_protocol::accounts::passkey::test_support::SoftwareAuthenticator;
use wrfcoin_shared_protocol::accounts::passkey_station::test_support::{
    authorize, station_owner_authenticator,
};
use wrfcoin_shared_protocol::accounts::passkey_station::{
    PASSKEY_STATION_ACTION_DOMAIN, PASSKEY_STATION_OWNER_DOMAIN,
};
use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::blockchain::station_owner::{
    StationOwnerActionRefusal, StationSubmitterKeyPayload,
};
use wrfcoin_shared_protocol::blockchain::transaction::{
    CommitPayload, CommitSignerClass, StationRegistrationAuthority, StationRegistrationPayload,
    SubmitterClass, Transaction, TransactionInput, TransactionOutput, TransactionType,
    station_ownership_message_with_domain,
};
use wrfcoin_shared_protocol::consensus::verify_cost::block_verify_work_at_height;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, feature_active, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::domain_signing::{signing_chain_id, signing_network_id};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

const GOVERNANCE_ENV: &str = "WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS";
/// `passkey_station_owner` activation in this process.
const H: u64 = 4_000;
/// Below `H`, above the ownership-binding height (3,000) and the 2,000-block
/// `device_submission_limit` lead.
const BELOW: u64 = 3_500;
const T0: i64 = 1_762_646_400;
const STATION: &str = "st-passkey-1";

fn schedule() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            ("station_owner_consent".to_string(), 1),
            ("station_owner_actions".to_string(), 1),
            ("station_registration_nonce".to_string(), 1),
            ("device_submission_limit".to_string(), 1),
            ("station_submitter_key".to_string(), 0),
            ("passkey_station_owner".to_string(), H),
        ])
        .unwrap(),
    );
    std::env::set_var(GOVERNANCE_ENV, PublicKey::from_private_key(&gov()).to_hex());
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}
fn gov() -> PrivateKey {
    key(0x60)
}
fn chain() -> (String, String) {
    (signing_chain_id(), signing_network_id())
}
fn owner_pk() -> SoftwareAuthenticator {
    station_owner_authenticator(&[0x31; 32])
}
fn owner_address(auth: &SoftwareAuthenticator) -> String {
    auth.account().to_hex()
}

fn tx_of(tag: &str, data: String) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("passkey-input-{tag}")),
            vout: 0,
            signature: None,
            public_key: None,
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 1,
            address: format!("wrf-{tag}"),
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::StationRegistration;
    tx.data = Some(data);
    tx.set_id();
    tx
}

fn payload(owner: &str) -> StationRegistrationPayload {
    StationRegistrationPayload::new(
        STATION,
        owner,
        // A 0.1-degree grid point, not a real station.
        45.0,
        -93.0,
        "test-real-station",
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0)
}

/// The passkey's ownership proof for `p` (or under `domain` for the
/// wrong-tag cases).
fn ownership_proof(auth: &SoftwareAuthenticator, p: &StationRegistrationPayload, domain: &[u8]) -> PasskeyAuthorization {
    let (c, n) = chain();
    let message = station_ownership_message_with_domain(&c, &n, &p.station_id, &p.owner_address);
    authorize(auth, domain, &message)
}

/// A governance-signed passkey-owned registration.
fn passkey_registration(auth: &SoftwareAuthenticator, tag: &str) -> Transaction {
    let (c, n) = chain();
    let mut p = payload(&owner_address(auth));
    let proof = ownership_proof(auth, &p, PASSKEY_STATION_OWNER_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &proof, &gov(), false));
    tx_of(tag, p.to_json_with_owner_passkey(&proof).unwrap())
}

fn authority(tx: &Transaction, height: u64) -> Option<StationRegistrationAuthority> {
    tx.station_registration_authority_at_height(height)
}

#[test]
fn feature_is_registered_unscheduled_and_not_live_schedulable() {
    let f = ConsensusFeature::PasskeyStationOwner;
    assert_eq!(f.name(), "passkey_station_owner");
    assert_eq!(ConsensusFeature::parse("passkey_station_owner"), Some(f));
    assert_eq!(bincode::serialize(&f).unwrap(), 47u32.to_le_bytes(), "appended at ordinal 47");
    assert_eq!(ConsensusFeature::ALL.get(47), Some(&f));
    // `weather_contract_v1` (48), `nft_mutation_v1` (49) and the five open-production features (50..=54) are appended after it.
    assert_eq!(ConsensusFeature::ALL.len(), 56);
    assert!(KNOWN_FEATURES.contains(&"passkey_station_owner"));
    assert!(f.has_behaviour());
    assert!(!f.schedulable(None), "not live-schedulable in this slice");
    assert!(!FeatureSchedule::default().active(f, u64::MAX), "unscheduled by default");
}

#[test]
fn a_passkey_owned_registration_is_accepted_only_from_activation() {
    schedule();
    assert!(!feature_active(ConsensusFeature::PasskeyStationOwner, H - 1));
    assert!(feature_active(ConsensusFeature::PasskeyStationOwner, H));
    let auth = owner_pk();
    let tx = passkey_registration(&auth, "ok");
    assert_eq!(authority(&tx, BELOW), None, "inert below activation");
    assert_eq!(authority(&tx, H - 1), None, "inert below activation");
    assert_eq!(authority(&tx, H), Some(StationRegistrationAuthority::Governance));
    // The ONE step every extractor uses agrees.
    assert!(tx.station_registration_step(BELOW).is_none());
    assert!(tx.station_registration_step(H).is_some());
    // The same payload via the legacy (no-height) verifier stays ed25519-only.
    assert!(!tx.verify_station_registration_authorization());
}

#[test]
fn passkey_registration_refusals() {
    schedule();
    let (c, n) = chain();
    let auth = owner_pk();
    let owner = owner_address(&auth);

    // A credential for another relying party: refused even though it derives
    // its own address.
    let foreign = SoftwareAuthenticator::new(&[0x31; 32], "example.org");
    let mut p = payload(&foreign.account().to_hex());
    let proof = ownership_proof(&foreign, &p, PASSKEY_STATION_OWNER_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &proof, &gov(), false));
    assert_eq!(authority(&tx_of("rp", p.to_json_with_owner_passkey(&proof).unwrap()), H), None, "rp_id pinned");

    // An assertion under the owner-ACTION tag is not an ownership proof.
    let mut p = payload(&owner);
    let proof = ownership_proof(&auth, &p, PASSKEY_STATION_ACTION_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &proof, &gov(), false));
    assert_eq!(authority(&tx_of("tag", p.to_json_with_owner_passkey(&proof).unwrap()), H), None, "wrong tag");

    // Another passkey cannot prove ownership of this owner address.
    let other = station_owner_authenticator(&[0x32; 32]);
    let mut p = payload(&owner);
    let proof = ownership_proof(&other, &p, PASSKEY_STATION_OWNER_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &proof, &gov(), false));
    assert_eq!(authority(&tx_of("other", p.to_json_with_owner_passkey(&proof).unwrap()), H), None, "not the owner");

    // Governance signed for one passkey; the member swapped for another
    // (valid for the same owner address is impossible, so swap in a proof
    // from a second passkey for its own address with the same owner field):
    // the preimage binds the passkey key, so the signature fails.
    let mut p = payload(&owner);
    let good = ownership_proof(&auth, &p, PASSKEY_STATION_OWNER_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &good, &gov(), false));
    let mut tampered = good.clone();
    tampered.public_key_p256 = other.key.public_key().to_raw_xy().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(authority(&tx_of("swap", p.to_json_with_owner_passkey(&tampered).unwrap()), H), None);

    // A governance signature over the ed25519-style preimage (no passkey tail)
    // does not authorize a passkey registration.
    let mut p = payload(&owner);
    let proof = ownership_proof(&auth, &p, PASSKEY_STATION_OWNER_DOMAIN);
    p.sign_with_domain(&c, &n, &gov());
    assert_eq!(authority(&tx_of("legacy-gov", p.to_json_with_owner_passkey(&proof).unwrap()), H), None);

    // A non-governance signer.
    let mut p = payload(&owner);
    let proof = ownership_proof(&auth, &p, PASSKEY_STATION_OWNER_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &proof, &key(0x61), false));
    assert_eq!(authority(&tx_of("not-gov", p.to_json_with_owner_passkey(&proof).unwrap()), H), None);

    // No owner proof at all.
    let mut p = payload(&owner);
    let proof = ownership_proof(&auth, &p, PASSKEY_STATION_OWNER_DOMAIN);
    assert!(p.sign_passkey_owned_with_domain(&c, &n, &proof, &gov(), false));
    assert_eq!(authority(&tx_of("none", serde_json::to_string(&p).unwrap()), H), None);
}

#[test]
fn ed25519_registrations_are_unchanged_even_with_a_passkey_member() {
    schedule();
    let owner = key(0x41);
    let mut p = payload(&PublicKey::from_private_key(&owner).to_address());
    p.sign_ownership(&owner);
    p.sign(&gov());
    let json = serde_json::to_string(&p).unwrap();
    assert!(!json.contains("owner_passkey"), "an ed25519 payload never gains the member");
    let plain = tx_of("ed", json);
    // A stray passkey member (valid for some other passkey) is ignored: the
    // ed25519 proof wins at every height.
    let stray = ownership_proof(&owner_pk(), &p, PASSKEY_STATION_OWNER_DOMAIN);
    let with_member = tx_of("ed-member", p.to_json_with_owner_passkey(&stray).unwrap());
    for h in [BELOW, H - 1, H, H + 1] {
        assert_eq!(authority(&plain, h), Some(StationRegistrationAuthority::Governance), "{h}");
        assert_eq!(authority(&with_member, h), Some(StationRegistrationAuthority::Governance), "{h}");
    }
    assert!(with_member.station_registration_owner_passkey().is_none());
}

#[test]
fn the_passkey_verification_is_priced_only_from_activation() {
    schedule();
    let tx = passkey_registration(&owner_pk(), "price");
    let plain = tx_of("price-plain", serde_json::to_string(&payload("wrf00")).unwrap());
    let below = block_verify_work_at_height([&tx], H - 1).ecdsa;
    assert_eq!(below, block_verify_work_at_height([&plain], H - 1).ecdsa, "below H: same price as without");
    assert_eq!(block_verify_work_at_height([&tx], H).ecdsa, below + 1, "from H: one P-256 verification");
}

// ─── The relay key: approve with the passkey, then its commits count ────────

fn station(owner: &str) -> WeatherStation {
    WeatherStation {
        station_id: STATION.to_string(),
        owner_address: owner.to_string(),
        location: StationLocation { latitude: 45.0, longitude: -93.0, elevation_meters: None },
        hardware_model: "test-station".to_string(),
        calibration_date: None,
        is_active: true,
        reputation_score: 0,
        data_quality_tier: DataQualityTier::Unverified,
        provenance_class: ContributionProvenanceClass::Real,
        ring_public_key: None,
    }
}

fn set_relay_payload(
    auth: &SoftwareAuthenticator,
    owner: &str,
    relay: &PrivateKey,
    nonce: u64,
    domain: &[u8],
) -> StationSubmitterKeyPayload {
    let (c, n) = chain();
    let unsigned = StationSubmitterKeyPayload::new(
        STATION,
        owner,
        "",
        Some((PublicKey::from_private_key(relay).to_hex(), SubmitterClass::Relay)),
        nonce,
        6_000,
    );
    let message = unsigned.message_with_domain(&c, &n).unwrap();
    let approval = authorize(auth, domain, &message);
    unsigned.with_owner_passkey(approval)
}

fn step(state: &mut State, tag: &str, p: &StationSubmitterKeyPayload, height: u64) -> bool {
    match tx_of(tag, serde_json::to_string(p).unwrap()).station_owner_ledger_transition(height) {
        Some(t) => {
            state.apply_transition(t).expect("an extracted owner step never fails");
            true
        },
        None => false,
    }
}

fn commit(signer: &PrivateKey, tag: &str) -> CommitPayload {
    let data = serde_json::json!({ "temperature_c": 12.5, "tag": tag });
    let commit_id = Transaction::compute_commit_id(&data, &format!("nonce-{tag}"), STATION, T0, "weather");
    let mut payload = CommitPayload {
        commit_id,
        station_id: STATION.to_string(),
        timestamp: T0,
        contribution_type: "weather".to_string(),
        auth_pubkey: None,
        auth_signature: None,
    };
    payload.sign_authorization(signer);
    payload
}

fn try_commit(state: &mut State, signer: &PrivateKey, tag: &str, height: u64) -> bool {
    state
        .apply_transition(StateTransition::RegisterCommit { payload: commit(signer, tag), block_height: height })
        .is_ok()
}

#[test]
fn a_passkey_owner_approves_its_relay_key_and_the_relay_commits_count() {
    schedule();
    let (c, n) = chain();
    let auth = owner_pk();
    let owner = owner_address(&auth);
    let relay = key(0x51);
    let mut state = State::new();
    state.register_weather_station(station(&owner)).unwrap();

    // Without an approved key nobody can commit for the passkey-owned station
    // (the passkey cannot sign readings): this is why it earned nothing.
    assert!(!try_commit(&mut state, &relay, "pre", BELOW));

    // Below activation the passkey-signed approval is inert.
    let approve = set_relay_payload(&auth, &owner, &relay, 0, PASSKEY_STATION_ACTION_DOMAIN);
    assert!(!step(&mut state, "below", &approve, BELOW));
    assert_eq!(
        approve.verify_stateless_with_domain(&c, &n, BELOW),
        Err(StationOwnerActionRefusal::OwnerKeyNotBound),
        "below activation it is read as an ed25519 action with no key"
    );
    assert!(!try_commit(&mut state, &relay, "still-no", H));

    // From activation: accepted, and the relay's commits count.
    assert_eq!(approve.verify_stateless_with_domain(&c, &n, H), Ok(()));
    assert!(step(&mut state, "approve", &approve, H));
    assert_eq!(state.station_submitter(STATION).map(|s| s.class), Some(SubmitterClass::Relay));
    assert!(try_commit(&mut state, &relay, "reading-1", H + 1));
    assert_eq!(
        state.station_submitters.commit_signers.get(&commit(&relay, "reading-1").commit_id).map(|r| r.class),
        Some(CommitSignerClass::Relay)
    );
    // Rewards pay the registered owner, which is the passkey address.
    assert_eq!(state.station_registry.get(STATION).map(|s| s.owner_address.clone()), Some(owner.clone()));

    // Replaying the same approval does not apply twice (owner nonce moved on).
    let nonce_after = state.station_owner_ledger.get(STATION).map(|e| e.owner_nonce);
    step(&mut state, "replay", &approve, H + 2);
    assert_eq!(state.station_owner_ledger.get(STATION).map(|e| e.owner_nonce), nonce_after);
}

#[test]
fn passkey_owner_action_refusals() {
    schedule();
    let (c, n) = chain();
    let auth = owner_pk();
    let owner = owner_address(&auth);
    let relay = key(0x52);

    // An ownership-proof tag is not an action approval.
    let wrong_tag = set_relay_payload(&auth, &owner, &relay, 0, PASSKEY_STATION_OWNER_DOMAIN);
    assert_eq!(
        wrong_tag.verify_stateless_with_domain(&c, &n, H),
        Err(StationOwnerActionRefusal::MissingOrBadOwnerSignature)
    );
    // Another passkey cannot act for this owner.
    let other = set_relay_payload(&station_owner_authenticator(&[0x33; 32]), &owner, &relay, 0, PASSKEY_STATION_ACTION_DOMAIN);
    assert_eq!(other.verify_stateless_with_domain(&c, &n, H), Err(StationOwnerActionRefusal::OwnerKeyNotBound));
    // Another relying party.
    let foreign = SoftwareAuthenticator::new(&[0x31; 32], "example.org");
    let foreign_owner = foreign.account().to_hex();
    let p = set_relay_payload(&foreign, &foreign_owner, &relay, 0, PASSKEY_STATION_ACTION_DOMAIN);
    assert_eq!(p.verify_stateless_with_domain(&c, &n, H), Err(StationOwnerActionRefusal::OwnerKeyNotBound));
    // A tampered submitter key after signing.
    let mut swapped = set_relay_payload(&auth, &owner, &relay, 0, PASSKEY_STATION_ACTION_DOMAIN);
    swapped.submitter_pubkey = Some(PublicKey::from_private_key(&key(0x53)).to_hex());
    assert_eq!(
        swapped.verify_stateless_with_domain(&c, &n, H),
        Err(StationOwnerActionRefusal::MissingOrBadOwnerSignature)
    );
    // Expired.
    let ok = set_relay_payload(&auth, &owner, &relay, 0, PASSKEY_STATION_ACTION_DOMAIN);
    assert_eq!(ok.verify_stateless_with_domain(&c, &n, 6_001), Err(StationOwnerActionRefusal::Expired));
    // An ed25519 key present alongside: the passkey is ignored (ed25519 rules).
    let mut both = ok.clone();
    both.owner_pubkey = PublicKey::from_private_key(&key(0x54)).to_hex();
    assert_eq!(both.verify_stateless_with_domain(&c, &n, H), Err(StationOwnerActionRefusal::OwnerKeyNotBound));
}

// ─── A repeated `owner_passkey` member: the pre-activation verdict is main's ─

/// `json` with one more `owner_passkey` member appended (a repeated member
/// when `json` already carries one).
fn with_repeated_member(json: &str, member: &str) -> String {
    let body = json.strip_suffix('}').expect("a JSON object");
    format!("{body},\"owner_passkey\":{member}}}")
}

/// The extractor and admission verdicts of one owner-action JSON at `height`,
/// against a state holding the station for `owner`.
fn owner_action_verdict(owner: &str, tag: &str, json: String, height: u64) -> (String, String) {
    let mut state = State::new();
    state.register_weather_station(station(owner)).unwrap();
    let tx = tx_of(tag, json);
    let (c, n) = chain();
    (
        format!("{:?}", tx.station_owner_ledger_transition(height)),
        format!("{:?}", state.precheck_station_owner_tx(&tx, height, &c, &n).map(|_| ())),
    )
}

/// A binary without `passkey_station_owner` does not know the `owner_passkey`
/// member, so its parser ignores it however often it appears. Below
/// activation this binary must reach the same verdict: a payload with the
/// member repeated is judged exactly as the same payload without the member.
#[test]
fn a_repeated_owner_passkey_member_gets_the_legacy_verdict_below_activation() {
    schedule();
    let (c, n) = chain();
    let relay = key(0x55);

    // An ed25519-signed approval, which the legacy rule accepts.
    let ed_owner = key(0x56);
    let ed_owner_address = PublicKey::from_private_key(&ed_owner).to_address();
    let mut p = StationSubmitterKeyPayload::new(
        STATION,
        &ed_owner_address,
        &PublicKey::from_private_key(&ed_owner).to_hex(),
        Some((PublicKey::from_private_key(&relay).to_hex(), SubmitterClass::Relay)),
        0,
        6_000,
    );
    p.sign_with_domain(&c, &n, &ed_owner);
    let plain = serde_json::to_string(&p).unwrap();
    let repeated = with_repeated_member(&with_repeated_member(&plain, "1"), "2");
    let legacy = owner_action_verdict(&ed_owner_address, "ed-plain", plain.clone(), BELOW);
    assert!(legacy.0.starts_with("Some(ApplyStationSubmitterKey"), "legacy accepts it: {legacy:?}");
    assert_eq!(legacy.1, "Ok(())");
    assert_eq!(owner_action_verdict(&ed_owner_address, "ed-rep", repeated.clone(), BELOW), legacy);
    // From activation the repeated member is not a passkey proof, and an
    // ed25519 proof always wins: still accepted.
    assert_eq!(
        owner_action_verdict(&ed_owner_address, "ed-rep-h", repeated, H),
        owner_action_verdict(&ed_owner_address, "ed-plain-h", plain, H)
    );

    // A passkey-signed approval with its member repeated: below activation,
    // the verdict of the same payload with no member at all.
    let auth = owner_pk();
    let owner = owner_address(&auth);
    let approve = set_relay_payload(&auth, &owner, &relay, 0, PASSKEY_STATION_ACTION_DOMAIN);
    let approval_json = serde_json::to_string(approve.owner_passkey.as_ref().unwrap()).unwrap();
    let json = serde_json::to_string(&approve).unwrap();
    let mut no_member = approve.clone();
    no_member.owner_passkey = None;
    let legacy = owner_action_verdict(&owner, "pk-plain", serde_json::to_string(&no_member).unwrap(), BELOW);
    assert_eq!(
        owner_action_verdict(&owner, "pk-rep", with_repeated_member(&json, &approval_json), BELOW),
        legacy
    );
    assert_eq!(owner_action_verdict(&owner, "pk-one", json, BELOW), legacy);

    // A registration with its member repeated: same authority as without it.
    let mut reg = payload(&ed_owner_address);
    reg.sign_ownership_with_domain(&c, &n, &ed_owner);
    let reg_json = serde_json::to_string(&reg).unwrap();
    for h in [BELOW, H] {
        assert_eq!(
            authority(&tx_of("reg-rep", with_repeated_member(&with_repeated_member(&reg_json, "1"), "2")), h),
            authority(&tx_of("reg-plain", reg_json.clone()), h)
        );
    }
}
