//! A registration built with an explicit chain identity depends on its
//! arguments only: the same call gives the same transaction id on every
//! machine, whatever chain identity that machine's environment declares.
//!
//! The environment is process-wide, so every test here holds `ENV` while it
//! runs, and nothing else belongs in this file.

use std::sync::{Mutex, MutexGuard, PoisonError};

use wrfcoin_shared_protocol::blockchain::transaction::{StationRegistrationPayload, Transaction};
use wrfcoin_shared_protocol::crypto::domain_signing::{CHAIN_ID_ENV, NETWORK_ID_ENV};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey, Signature};
use wrfcoin_shared_protocol::crypto::signer::{BlockSigner, SignerProvenance};
use wrfcoin_shared_protocol::station_registry::{ContributionProvenanceClass, DataQualityTier};

const ACTIVATED_AT: i64 = 1_800_000_000;
const SUBMITTED_AT: i64 = 1_800_000_100;

/// What a machine's environment declares; `None` declares nothing.
type Declared = Option<(&'static str, &'static str)>;

const ENVIRONMENTS: [Declared; 4] = [
    None,
    Some(("111", "mainnet")),
    Some(("888", "testnet")),
    Some(("111", "testnet")),
];

static ENV: Mutex<()> = Mutex::new(());

fn lock_env() -> MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(PoisonError::into_inner)
}

fn declare(_held: &MutexGuard<'static, ()>, declared: Declared) {
    match declared {
        Some((chain_id, network_id)) => {
            std::env::set_var(CHAIN_ID_ENV, chain_id);
            std::env::set_var(NETWORK_ID_ENV, network_id);
        },
        None => {
            std::env::remove_var(CHAIN_ID_ENV);
            std::env::remove_var(NETWORK_ID_ENV);
        },
    }
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}

#[derive(Debug)]
struct TestSigner(PrivateKey, SignerProvenance);

impl TestSigner {
    fn governance() -> Self {
        let provenance = SignerProvenance::Pkcs11 {
            module_path: "/synthetic/module.so".into(),
            token_label: "synthetic".into(),
            key_label: "synthetic".into(),
        };
        Self(key(0x61), provenance)
    }
}

impl BlockSigner for TestSigner {
    fn sign(&self, payload: &[u8]) -> anyhow::Result<Signature> {
        Ok(self.0.sign(payload))
    }
    fn public_key(&self) -> PublicKey {
        PublicKey::from_private_key(&self.0)
    }
    fn provenance(&self) -> &SignerProvenance {
        &self.1
    }
}

/// (input txid, transaction id), with the wall-clock timestamp pinned as the
/// ceremony tools pin it.
fn ids(mut tx: Transaction) -> (String, String) {
    tx.timestamp = chrono::DateTime::from_timestamp(SUBMITTED_AT, 0).unwrap();
    tx.set_id();
    (tx.inputs[0].txid.to_hex(), tx.id.unwrap().to_hex())
}

fn oracle_with_key(chain_id: &str, network_id: &str, bond: Option<&str>) -> (String, String) {
    let identity = PublicKey::from_private_key(&key(0x71)).to_hex();
    ids(
        Transaction::new_oracle_registration_with_payout_bond_and_domain(
            chain_id,
            network_id,
            vec![identity.clone()],
            1,
            &identity,
            &identity,
            1,
            ACTIVATED_AT,
            bond,
            &key(0x61),
        ),
    )
}

fn oracle_with_signer(chain_id: &str, network_id: &str, bond: Option<&str>) -> (String, String) {
    let identity = PublicKey::from_private_key(&key(0x71)).to_hex();
    ids(
        Transaction::new_oracle_registration_with_payout_bond_and_signer(
            chain_id,
            network_id,
            vec![identity.clone()],
            1,
            &identity,
            &identity,
            1,
            ACTIVATED_AT,
            bond,
            &TestSigner::governance(),
        )
        .unwrap(),
    )
}

fn station_payload(chain_id: &str, network_id: &str) -> StationRegistrationPayload {
    let owner = key(0x51);
    let owner_public = PublicKey::from_private_key(&owner);
    let mut payload = StationRegistrationPayload::new(
        "station-id-golden",
        owner_public.to_address(),
        46.8,
        -92.1,
        "synthetic-station",
        DataQualityTier::Unverified,
        ContributionProvenanceClass::Synthetic,
    )
    .with_expected_nonce(0);
    payload.owner_pubkey = Some(owner_public.to_hex());
    payload.sign_ownership_with_domain(chain_id, network_id, &owner);
    payload
}

fn station_with_key(chain_id: &str, network_id: &str) -> (String, String) {
    ids(Transaction::new_station_registration_with_domain(
        chain_id,
        network_id,
        station_payload(chain_id, network_id),
        &key(0x61),
    ))
}

fn station_with_signer(chain_id: &str, network_id: &str) -> (String, String) {
    ids(Transaction::new_station_registration_with_signer(
        chain_id,
        network_id,
        station_payload(chain_id, network_id),
        &TestSigner::governance(),
    )
    .unwrap())
}

/// `build` gives one result for one set of arguments in every environment.
fn assert_same_everywhere(build: impl Fn() -> (String, String)) {
    let held = lock_env();
    let built: Vec<_> = ENVIRONMENTS
        .iter()
        .map(|&declared| {
            declare(&held, declared);
            build()
        })
        .collect();
    declare(&held, None);
    for (declared, ids) in ENVIRONMENTS.iter().zip(&built) {
        assert_eq!(
            ids, &built[0],
            "the id changed with the environment {declared:?}"
        );
    }
}

#[test]
fn oracle_registration_id_with_key_ignores_the_environment() {
    assert_same_everywhere(|| oracle_with_key("111", "mainnet", None));
}

#[test]
fn oracle_registration_id_with_signer_ignores_the_environment() {
    assert_same_everywhere(|| oracle_with_signer("111", "mainnet", None));
}

#[test]
fn station_registration_id_with_key_ignores_the_environment() {
    assert_same_everywhere(|| station_with_key("111", "mainnet"));
}

#[test]
fn station_registration_id_with_signer_ignores_the_environment() {
    assert_same_everywhere(|| station_with_signer("111", "mainnet"));
}

/// The ids stay bound to the chain identity that was passed in.
#[test]
fn registration_ids_differ_between_chain_identities() {
    let held = lock_env();
    declare(&held, None);
    for build in [
        (|c, n| oracle_with_key(c, n, None)) as fn(&str, &str) -> (String, String),
        |c, n| oracle_with_signer(c, n, None),
        station_with_key,
        station_with_signer,
    ] {
        let (mainnet, _) = build("111", "mainnet");
        assert_ne!(mainnet, build("888", "mainnet").0, "chain id must be bound");
        assert_ne!(
            mainnet,
            build("111", "testnet").0,
            "network id must be bound"
        );
    }
}

/// Frozen ids, recorded where the environment and the arguments agree. They
/// must never change: a correctly configured machine keeps building exactly
/// the transactions it always built.
#[test]
fn registration_ids_are_unchanged_where_environment_and_arguments_agree() {
    let held = lock_env();
    let bond = "cd".repeat(32);
    let mut actual = Vec::new();
    for (declared, chain_id, network_id) in [
        (None, "wrfcoin-main", "mainnet"),
        (Some(("111", "mainnet")), "111", "mainnet"),
        (Some(("888", "testnet")), "888", "testnet"),
    ] {
        declare(&held, declared);
        let oracle = oracle_with_key(chain_id, network_id, None);
        assert_eq!(oracle, oracle_with_signer(chain_id, network_id, None));
        let bonded = oracle_with_key(chain_id, network_id, Some(&bond));
        assert_eq!(
            bonded,
            oracle_with_signer(chain_id, network_id, Some(&bond))
        );
        let station = station_with_key(chain_id, network_id);
        assert_eq!(station, station_with_signer(chain_id, network_id));
        for (kind, (txid, id)) in [("oracle", oracle), ("bonded", bonded), ("station", station)] {
            actual.push(format!("{chain_id}/{network_id} {kind} {txid} {id}"));
        }
    }
    declare(&held, None);
    assert_eq!(
        actual,
        GOLDEN,
        "recorded ids changed:\n{}",
        actual.join("\n")
    );
}

/// `chain/network kind txid id`, in the order the test above builds them.
const GOLDEN: [&str; 9] = [
    "wrfcoin-main/mainnet oracle 3b93dbc0009c6fa02950746736c6ea31000916de263828e2325d837f65c1fd30 5e2eba7c6da15458d6ea6cca41cfe7c0473727d4880b1e2cda4657fdc93da9be",
    "wrfcoin-main/mainnet bonded 37f9caf32bb75257b6f7e6cc677e9dd153b8817bb543b399c2eac6abddac9726 228ddfbafd6eb2eb24b13cc3aa7f338d9c14f0e2463c9b4d546d05f18900fab3",
    "wrfcoin-main/mainnet station 0e9faae2bc6e81c630aba0e39a8da53e5da900a813a44ee37155cb024e0c8435 9f504f64b40c79057a564074b12a2ecb0a1fa4b5e2f70801169a418097b579a7",
    "111/mainnet oracle a77ef04204aa84a6610b5031e29bed65ba252b4941a2011edcba298d99069f88 b7bcd4ae326b151d703c7de81e38f80ed0ba113c04c4f8a23cdae68a0aca2ff8",
    "111/mainnet bonded bf0a94e133d3d86bb50a7c079d66806092772e4d7a819c152dc11024aab92fc9 42d5a5fdf100e88de198c248e15e28e86ecbc4f3a9369f38dcb85fd7eeaaec72",
    "111/mainnet station 43ae7982675627f4556d67611151e4301a2db7489b8a323f1cf2ab1578fd8439 abfab19a45640d544cc0706a8c295abb82c25052666116ea484765b2a3cf968a",
    "888/testnet oracle f1d531a3351b92e04dbd4022a6b13b1795b9a14827726584e17927c95f89a852 464bde637c8f7798c27b79e16124cc0e6fc9cd3d163a2a39ab1461eb408798eb",
    "888/testnet bonded d8d01a1b6a97cae2140bc20e6024c99d914d7790b439ae6bf6e44fd1f6082010 b3148e7ac07eb946fc69200746e8e08a40470b011fe1a6c1ef6e3237bf7ab4b8",
    "888/testnet station 8a84068450e3ed2175aaff9771cb8b611eb62662f9fc2e78cc5393aec643f7b0 5d1a70cd22c54c59ef6eb4118b5e55ef96ae939d073af5c628d2a00e10331ef4",
];
