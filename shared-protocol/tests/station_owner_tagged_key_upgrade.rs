//! Station owner steps after the owner account upgrades to a tagged key.
//!
//! Owner-signed station steps (transfer, owner actions, `set_submitter_key`,
//! recovery cancel) carry a classical owner signature: ed25519, or a passkey
//! P-256 (`passkey_station_owner`). Once the owner account has upgraded to a
//! tagged key that disables classical-only signing, that signature no longer
//! speaks for the account. From `pq_hybrid_sig_v1` (`H` here) such a step is
//! an inert no-op and admission refuses it; below `H` the step applies exactly
//! as on a binary without this rule.
//!
//! This binary owns its process-wide schedule: the owner features,
//! `station_submitter_key` and `passkey_station_owner` from genesis/1, and
//! `pq_hybrid_sig_v1` from `H = 5,000`.
//!
//! Run from core4:
//!   cargo test -p wrfcoin-shared-protocol --test station_owner_tagged_key_upgrade

use wrfcoin_shared_protocol::accounts::authorization::{
    AccountAuthorization, AccountAuthorizationDeclaration, AuthorizationRule,
};
use wrfcoin_shared_protocol::accounts::passkey::test_support::SoftwareAuthenticator;
use wrfcoin_shared_protocol::accounts::passkey_station::PASSKEY_STATION_ACTION_DOMAIN;
use wrfcoin_shared_protocol::accounts::passkey_station::test_support::{
    authorize, station_owner_authenticator,
};
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::blockchain::station_owner::{
    StationOwnerActionPayload, StationOwnerLedgerRefusal,
    StationOwnerRecoveryCancelPayload, StationOwnerTransferPayload, StationOwnerTxRejection,
    StationSubmitterKeyPayload,
};
use wrfcoin_shared_protocol::blockchain::transaction::{
    StationOwnerActionKind, SubmitterClass, Transaction, TransactionInput, TransactionOutput,
    TransactionType,
};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::crypto::agility::{CryptoSuiteId, KeyId};
use wrfcoin_shared_protocol::crypto::chain_binding::{FeatureSchedule, install_feature_schedule};
use wrfcoin_shared_protocol::crypto::domain_signing::{signing_chain_id, signing_network_id};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

/// `pq_hybrid_sig_v1` activation in this process.
const H: u64 = 5_000;
/// Below `H`, above the ownership-binding height (3,000).
const BELOW: u64 = 4_000;
const EXPIRES: u64 = 9_000;
const STATION: &str = "st-pq-owner-1";
const REFUSED: StationOwnerLedgerRefusal = StationOwnerLedgerRefusal::ClassicalOwnerKeyDisabledByUpgrade;

fn schedule() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            ("station_owner_consent".to_string(), 1),
            ("station_owner_actions".to_string(), 1),
            ("station_registration_nonce".to_string(), 1),
            ("station_submitter_key".to_string(), 0),
            ("passkey_station_owner".to_string(), 1),
            ("pq_hybrid_sig_v1".to_string(), H),
        ])
        .unwrap(),
    );
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}
fn chain() -> (String, String) {
    (signing_chain_id(), signing_network_id())
}
fn pubkey(k: &PrivateKey) -> String {
    PublicKey::from_private_key(k).to_hex()
}
fn address(k: &PrivateKey) -> String {
    Address::from_public_key(&PublicKey::from_private_key(k)).to_hex()
}
fn passkey() -> SoftwareAuthenticator {
    station_owner_authenticator(&[0x41; 32])
}

/// How the owner account stands in `authorization_declarations`.
#[derive(Clone, Copy, Debug)]
enum Account {
    /// No declaration (every account today).
    Plain,
    /// A tagged key whose suite does NOT disable classical signing.
    TaggedClassical,
    /// Upgraded to a hybrid / PQ tagged key (classical-only disabled).
    Upgraded(CryptoSuiteId),
}

fn state_with(owner: &str, account: Account) -> State {
    let mut state = State::new();
    state
        .register_weather_station(WeatherStation {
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
        })
        .unwrap();
    let suite = match account {
        Account::Plain => return state,
        Account::TaggedClassical => CryptoSuiteId::Ed25519,
        Account::Upgraded(suite) => suite,
    };
    let rule = AuthorizationRule::TaggedKey { suite, key_id: KeyId([0x77; 32]) };
    assert_eq!(rule.disables_classical_only(), matches!(account, Account::Upgraded(_)));
    state.authorization_declarations.insert(
        owner.parse::<Address>().unwrap(),
        AccountAuthorizationDeclaration {
            next_nonce: 1,
            current: Some(AccountAuthorization::declaring(rule)),
            generation: 1,
        },
    );
    state
}

fn tx_of(tag: &str, data: String) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("pq-owner-input-{tag}")),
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

/// Admission precheck, then the mined step (extract + apply) at `height`.
fn admit_and_apply(state: &mut State, tx: &Transaction, height: u64) -> Result<(), StationOwnerTxRejection> {
    let (c, n) = chain();
    let admitted = state.precheck_station_owner_tx(tx, height, &c, &n).map(|_| ());
    let transition = tx
        .station_owner_ledger_transition(height)
        .expect("the stateless half verifies at every height here");
    state.apply_transition(transition).expect("an extracted owner step never fails the block");
    admitted
}

fn owner_of(state: &State) -> String {
    state.station_registry.get(STATION).unwrap().owner_address.clone()
}
fn nonce_of(state: &State) -> u64 {
    state.station_owner_ledger.get(STATION).map_or(0, |e| e.owner_nonce)
}

fn ed25519_transfer(from: &PrivateKey, to: &PrivateKey) -> Transaction {
    let (c, n) = chain();
    let mut p = StationOwnerTransferPayload::new(
        STATION,
        address(from),
        pubkey(from),
        address(to),
        pubkey(to),
        0,
        EXPIRES,
    );
    p.sign_as_owner_with_domain(&c, &n, from);
    p.countersign_with_domain(&c, &n, to);
    tx_of("transfer", serde_json::to_string(&p).unwrap())
}

/// Run one ed25519 transfer at `height` from an owner whose account stands as
/// `account`; return (admission verdict, owner after, nonce after).
fn transfer_case(account: Account, height: u64) -> (Result<(), StationOwnerTxRejection>, bool, u64) {
    let (from, to) = (key(0x11), key(0x12));
    let mut state = state_with(&address(&from), account);
    let verdict = admit_and_apply(&mut state, &ed25519_transfer(&from, &to), height);
    (verdict, owner_of(&state) == address(&to), nonce_of(&state))
}

#[test]
fn an_upgraded_owners_ed25519_transfer_is_refused_from_activation_only() {
    schedule();
    for suite in [CryptoSuiteId::HybridEd25519MlDsa65, CryptoSuiteId::MlDsa87] {
        // Below activation: exactly main (the transfer moves the station).
        assert_eq!(transfer_case(Account::Upgraded(suite), BELOW), (Ok(()), true, 1), "{suite:?} below");
        assert_eq!(transfer_case(Account::Upgraded(suite), H - 1), (Ok(()), true, 1), "{suite:?} H-1");
        // From activation: refused at admission, inert when mined.
        let refused = (Err(StationOwnerTxRejection::Ledger(REFUSED)), false, 0);
        assert_eq!(transfer_case(Account::Upgraded(suite), H), refused, "{suite:?} at H");
        assert_eq!(transfer_case(Account::Upgraded(suite), H + 1), refused, "{suite:?} after H");
    }
}

#[test]
fn a_non_upgraded_owners_transfer_is_unchanged() {
    schedule();
    for account in [Account::Plain, Account::TaggedClassical] {
        for height in [BELOW, H, H + 1] {
            assert_eq!(transfer_case(account, height), (Ok(()), true, 1), "{account:?} at {height}");
        }
    }
}

/// An ed25519 owner action (report stolen) and an ed25519 `set_submitter_key`.
#[test]
fn an_upgraded_owners_ed25519_actions_are_refused_from_activation_only() {
    schedule();
    let (c, n) = chain();
    let owner = key(0x21);
    let relay = key(0x22);
    let mut report = StationOwnerActionPayload::new(
        STATION,
        address(&owner),
        pubkey(&owner),
        StationOwnerActionKind::ReportStolen,
        0,
        EXPIRES,
    );
    report.sign_with_domain(&c, &n, &owner);
    let report = tx_of("report", serde_json::to_string(&report).unwrap());
    let mut approve = StationSubmitterKeyPayload::new(
        STATION,
        address(&owner),
        pubkey(&owner),
        Some((pubkey(&relay), SubmitterClass::Relay)),
        0,
        EXPIRES,
    );
    approve.sign_with_domain(&c, &n, &owner);
    let approve = tx_of("approve", serde_json::to_string(&approve).unwrap());

    let upgraded = Account::Upgraded(CryptoSuiteId::HybridEd25519MlDsa65);
    for (account, height, applies) in [
        (upgraded, BELOW, true),
        (upgraded, H, false),
        (Account::Plain, H, true),
        (Account::TaggedClassical, H, true),
    ] {
        let mut state = state_with(&address(&owner), account);
        let verdict = admit_and_apply(&mut state, &report, height);
        assert_eq!(verdict.is_ok(), applies, "report {account:?} at {height}");
        let frozen = state.station_owner_ledger.get(STATION).is_some_and(|e| e.frozen.is_some());
        assert_eq!(frozen, applies, "report {account:?} at {height}");

        let mut state = state_with(&address(&owner), account);
        let verdict = admit_and_apply(&mut state, &approve, height);
        assert_eq!(verdict.is_ok(), applies, "approve {account:?} at {height}");
        assert_eq!(state.station_submitter(STATION).is_some(), applies, "approve {account:?} at {height}");
        if !applies {
            assert_eq!(verdict, Err(StationOwnerTxRejection::Ledger(REFUSED)));
            assert_eq!(nonce_of(&state), 0);
        }
    }
}

#[test]
fn an_upgraded_owners_ed25519_recovery_cancel_is_refused_from_activation_only() {
    schedule();
    let (c, n) = chain();
    let owner = key(0x31);
    let new_owner = key(0x32);
    let mut cancel = StationOwnerRecoveryCancelPayload::new(STATION, address(&owner), pubkey(&owner), 0);
    cancel.sign_with_domain(&c, &n, &owner);
    let cancel = tx_of("cancel", serde_json::to_string(&cancel).unwrap());

    let upgraded = Account::Upgraded(CryptoSuiteId::HybridEd25519MlDsa87);
    for (account, height, applies) in [(upgraded, BELOW, true), (upgraded, H, false), (Account::Plain, H, true)] {
        let mut state = state_with(&address(&owner), account);
        // A pending recovery filed one block earlier (still inside the notice).
        state
            .apply_station_owner_recovery_filing(STATION, &address(&owner), &address(&new_owner), 0, height - 1)
            .unwrap();
        let verdict = admit_and_apply(&mut state, &cancel, height);
        assert_eq!(verdict.is_ok(), applies, "cancel {account:?} at {height}");
        assert_eq!(nonce_of(&state), u64::from(applies), "cancel {account:?} at {height}");
    }
}

/// A passkey (P-256) owner's `set_submitter_key`.
#[test]
fn an_upgraded_passkey_owners_action_is_refused_from_activation_only() {
    schedule();
    let (c, n) = chain();
    let auth = passkey();
    let owner = auth.account().to_hex();
    let relay = key(0x42);
    let unsigned = StationSubmitterKeyPayload::new(
        STATION,
        &owner,
        "",
        Some((pubkey(&relay), SubmitterClass::Relay)),
        0,
        EXPIRES,
    );
    let message = unsigned.message_with_domain(&c, &n).unwrap();
    let approve = unsigned.with_owner_passkey(authorize(&auth, PASSKEY_STATION_ACTION_DOMAIN, &message));
    let approve = tx_of("passkey-approve", serde_json::to_string(&approve).unwrap());

    for suite in [CryptoSuiteId::HybridP256WebAuthnMlDsa65, CryptoSuiteId::HybridEd25519MlDsa65] {
        let upgraded = Account::Upgraded(suite);
        for (account, height, applies) in [
            (upgraded, BELOW, true),
            (upgraded, H - 1, true),
            (upgraded, H, false),
            (upgraded, H + 1, false),
            (Account::Plain, H, true),
            (Account::TaggedClassical, H, true),
        ] {
            let mut state = state_with(&owner, account);
            let verdict = admit_and_apply(&mut state, &approve, height);
            assert_eq!(verdict.is_ok(), applies, "{account:?} at {height}");
            assert_eq!(state.station_submitter(STATION).is_some(), applies, "{account:?} at {height}");
            assert_eq!(nonce_of(&state), u64::from(applies), "{account:?} at {height}");
            if !applies {
                assert_eq!(verdict, Err(StationOwnerTxRejection::Ledger(REFUSED)));
            }
        }
    }
}

/// The rule reads the account from the owner address the way owners are
/// compared (`0x`, bare hex): a differently spelled address is no way round it.
#[test]
fn the_owner_address_spelling_does_not_change_the_rule() {
    schedule();
    let owner = key(0x51);
    let state = state_with(&address(&owner), Account::Upgraded(CryptoSuiteId::HybridEd25519MlDsa65));
    let bare = address(&owner).trim_start_matches("0x").to_string();
    for spelling in [address(&owner), bare.clone(), bare.to_uppercase(), format!("wrf{bare}")] {
        assert_eq!(state.refuse_classical_owner_after_upgrade(&spelling, H), Err(REFUSED), "{spelling}");
        assert_eq!(state.refuse_classical_owner_after_upgrade(&spelling, BELOW), Ok(()), "{spelling}");
    }
    assert_eq!(StationOwnerTxRejection::Ledger(REFUSED).code(), "OWNER_TX_TAGGED_KEY_REQUIRED");
}
