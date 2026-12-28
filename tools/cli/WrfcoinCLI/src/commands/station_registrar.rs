//! `wrfcoin station registrar-sign`: the signer the testnet station registrar
//! service (infra `testnet/services/station-registrar`) calls.
//!
//! It builds exactly one v2 registration for a NEW phone station, authorized
//! by a pinned `station_registrar_key` key instead of the governance key, and
//! refuses anything the chain's registrar rule would not apply:
//!
//! - the owner proof is checked and must be bound to the address (the same
//!   `prepare_registration` path as `build-registration`);
//! - the row must pass `consensus::station_registrar::registrar_shape_refusal`,
//!   the chain's own rule function, called here as is;
//! - after signing, the tx must pass
//!   `Transaction::verify_station_registrar_authorization_with_domain`, the
//!   consensus predicate over the keys this build pins for `--genesis-hash`.
//!
//! `--check` reads no key: it runs the first two and answers. With
//! `--key-file` the key is read only after both passed. Nothing goes to a node.
//! Testnet only: the online registrar key is a software key.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Value, json};

use wrfcoin_cli::constants::MAX_STATION_ARTIFACT_BYTES;
use wrfcoin_shared_protocol::blockchain::transaction::Transaction;
use wrfcoin_shared_protocol::consensus::station_registrar::{
    registrar_shape_refusal, web_shape_refusal,
};
use wrfcoin_shared_protocol::crypto::chain_binding::ConsensusFeature;
use wrfcoin_shared_protocol::crypto::mainnet;
use wrfcoin_shared_protocol::crypto::signature::PublicKey;
use wrfcoin_shared_protocol::crypto::signer::BlockSigner;
use wrfcoin_shared_protocol::governance::schedule_extension::{
    is_canonical_genesis_hash, station_registrar_keys,
};

use super::governance_keys::{governance_keys, is_governance_key};
use super::hsm_args::Pkcs11SignerArgs;
use super::station::{
    RegistrationRow, STATION_ARTIFACT_VERSION, atomic_artifact_write, prepare_registration,
    read_key,
};

/// The one network a software registrar key may sign for.
pub const REGISTRAR_NETWORK: &str = "testnet";
/// Mainnet network identifier accepted with chain id `111` and a PKCS#11 HSM signer.
pub const MAINNET_NETWORK: &str = "mainnet";

/// The row the registrar service sends: the phone's own export, every field
/// explicit (no defaults), nothing else. `submitted_at` is stamped by this
/// command, elevation is never allowed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistrarRow {
    station_id: String,
    owner_address: String,
    owner_pubkey: String,
    owner_signature: String,
    latitude: f64,
    longitude: f64,
    hardware_model: String,
    provenance_class: String,
    data_quality_tier: String,
}

pub(crate) struct RegistrarSignArgs<'a> {
    pub row_file: &'a Path,
    pub chain_id: &'a str,
    pub network_id: &'a str,
    pub genesis_hash: &'a str,
    pub expected_nonce: u64,
    pub check: bool,
    pub key_file: Option<&'a PathBuf>,
    pub mainnet_block_one: Option<&'a PathBuf>,
    pub hsm: &'a Pkcs11SignerArgs,
    /// Governance keys the registrar key must not be; needed to sign.
    pub allowlist: Option<&'a str>,
    pub submitted_at: Option<i64>,
    pub out: Option<&'a PathBuf>,
    /// `station_registrar_web_v1`: a website row, checked by the website rule.
    pub web: bool,
}

/// The registrar keys of one chain instance: from the verified block one on
/// chain 111, from this build's pins elsewhere. Refuses when a governance key
/// is one of them.
pub(crate) fn registrar_keys(
    chain_id: &str,
    network_id: &str,
    genesis_hash: &str,
    mainnet_block_one: Option<&Path>,
    allowlist: Option<&str>,
) -> Result<Value> {
    mainnet::validate_identity(chain_id, network_id).map_err(anyhow::Error::msg)?;
    let genesis = genesis_hash.trim();
    if !is_canonical_genesis_hash(genesis) {
        return Err(anyhow!(
            "--genesis-hash must be the chain's block-1 hash, 64 lowercase hex"
        ));
    }
    let governance = governance_keys(allowlist, chain_id)?;
    let keys = if mainnet::matches(chain_id, network_id) {
        let pinned = super::mainnet_keys::resolve_governance_key(mainnet_block_one, Some(genesis))?;
        if !is_governance_key(&governance, &pinned) {
            return Err(anyhow!("--allowlist does not name the governance key in block one"));
        }
        vec![super::mainnet_keys::resolve_registrar_key(mainnet_block_one, genesis)?]
    } else {
        station_registrar_keys(genesis)
    };
    if keys.is_empty() {
        return Err(anyhow!(
            "this build pins no station registrar key for chain instance {genesis}"
        ));
    }
    if let Some(key) = keys.iter().find(|key| is_governance_key(&governance, key)) {
        return Err(anyhow!(
            "station registrar key {key} is on the governance allowlist; a registrar key must \
             never be a governance key"
        ));
    }
    Ok(json!({
        "chain_id": chain_id,
        "network_id": network_id,
        "registrar_keys": keys,
        "governance_keys": governance,
    }))
}

pub(crate) fn registrar_sign(args: RegistrarSignArgs<'_>) -> Result<Value> {
    registrar_sign_inner(args, None)
}

fn registrar_sign_inner(
    args: RegistrarSignArgs<'_>,
    injected_hsm: Option<&dyn BlockSigner>,
) -> Result<Value> {
    let is_mainnet = args.network_id == MAINNET_NETWORK;
    if is_mainnet {
        if args.chain_id != mainnet::CHAIN_ID {
            return Err(anyhow!(
                "station registrar-sign on network {MAINNET_NETWORK} requires --chain-id {} \
                 (other chains are {REGISTRAR_NETWORK} only), not {}",
                mainnet::CHAIN_ID,
                args.chain_id
            ));
        }
        if args.web {
            return Err(anyhow!(
                "mainnet station registrar-sign does not support --web"
            ));
        }
    } else if args.network_id != REGISTRAR_NETWORK {
        return Err(anyhow!(
            "station registrar-sign signs for network {REGISTRAR_NETWORK} only, not {}",
            args.network_id
        ));
    } else if args.chain_id == mainnet::CHAIN_ID {
        return Err(anyhow!(
            "chain id {} is reserved for --network-id {MAINNET_NETWORK}",
            mainnet::CHAIN_ID
        ));
    }
    if args.expected_nonce != 0 {
        return Err(anyhow!(
            "the registrar registers new stations only: --expected-nonce must be 0, not {}",
            args.expected_nonce
        ));
    }
    let genesis = args.genesis_hash.trim();
    if !is_canonical_genesis_hash(genesis) {
        return Err(anyhow!(
            "--genesis-hash must be the chain's block-1 hash, 64 lowercase hex"
        ));
    }
    let (check, key_file, submitted_at, out) =
        (args.check, args.key_file, args.submitted_at, args.out);
    let has_hsm = args.hsm.any_specified() || injected_hsm.is_some();
    if check && (key_file.is_some() || has_hsm || submitted_at.is_some() || out.is_some()) {
        return Err(anyhow!(
            "--check reads no key and writes nothing: drop --key-file, PKCS#11 HSM options, \
             --submitted-at and --out"
        ));
    }
    if key_file.is_some() && has_hsm {
        return Err(anyhow!(
            "--key-file and PKCS#11 HSM options are mutually exclusive"
        ));
    }
    if is_mainnet && key_file.is_some() {
        return Err(anyhow!(
            "a software --key-file is refused on mainnet; use a PKCS#11 HSM signer \
             (--pkcs11-module, --token-label, --key-label)"
        ));
    }
    if !check && is_mainnet && !has_hsm {
        return Err(anyhow!(
            "mainnet station registrar-sign requires PKCS#11 HSM options \
             (--pkcs11-module, --token-label, --key-label)"
        ));
    }
    // Resolve authority BEFORE reading any key or touching the HSM:
    // - On mainnet (`111`), read `station_registrar_keys` strictly from the
    //   verified block-one file; NEVER consult compiled-in testnet pins.
    // - On testnet, keep the existing compiled-in pin gate byte-identical.
    let mainnet_registrar_key = if is_mainnet {
        Some(super::mainnet_keys::resolve_registrar_key(
            args.mainnet_block_one.map(PathBuf::as_path),
            genesis,
        )?)
    } else {
        if !ConsensusFeature::StationRegistrarKey.schedulable(Some(genesis)) {
            return Err(anyhow!(
                "this build pins no station registrar key for chain instance {genesis}; \
                 nothing it signs could apply there"
            ));
        }
        if args.web && !ConsensusFeature::StationRegistrarWebV1.schedulable(Some(genesis)) {
            return Err(anyhow!(
                "this build cannot register website stations on chain instance {genesis}"
            ));
        }
        None
    };

    let raw = fs::read_to_string(args.row_file)
        .with_context(|| format!("cannot read row file {}", args.row_file.display()))?;
    let row: RegistrarRow =
        serde_json::from_str(&raw).map_err(|e| anyhow!("the row is not a registrar row: {e}"))?;

    let submitted_at = if check {
        // Only for the timestamp validity check in `prepare_registration`;
        // nothing is signed or written in this mode.
        1
    } else {
        submitted_at.ok_or_else(|| anyhow!("--submitted-at is required to sign"))?
    };
    let registration = RegistrationRow {
        station_id: row.station_id,
        owner_address: row.owner_address,
        owner_pubkey: Some(row.owner_pubkey),
        owner_signature: Some(row.owner_signature),
        latitude: row.latitude,
        longitude: row.longitude,
        elevation_meters: None,
        hardware_model: row.hardware_model,
        provenance_class: row.provenance_class,
        data_quality_tier: row.data_quality_tier,
        submitted_at,
        expected_nonce: Some(0),
    };
    // Owner proof verified and bound to the address, or refused.
    let prepared = prepare_registration(&registration, None, args.chain_id, args.network_id)?;
    // The chain's own rule, on the exact payload that would be signed. The
    // f64 form: the fixed-point form is not built here. `--web` takes the
    // website rule and nothing else; without it, the phone rule as before.
    let refusal = if args.web {
        web_shape_refusal(&prepared.payload, false)
    } else {
        registrar_shape_refusal(&prepared.payload, false)
    };
    if let Some(reason) = refusal {
        return Err(anyhow!("outside the station registrar limits: {reason}"));
    }
    let station_id = prepared.payload.station_id.clone();
    if check {
        return Ok(json!({
            "check": true,
            "station_id": station_id,
            "owner_address": prepared.payload.owner_address,
            "owner_proof": "valid",
            "registrar_limits": "inside",
            "expected_nonce": 0,
        }));
    }

    let out = out.ok_or_else(|| anyhow!("--out is required to sign"))?;
    // Before any key is read: without the list the check below would mean nothing.
    let governance = governance_keys(args.allowlist, args.chain_id)?;
    let (registrar_pubkey, tx) = if has_hsm {
        let owned_signer: Option<Box<dyn BlockSigner>> = match injected_hsm {
            Some(_) => None,
            None => Some(args.hsm.build_signer()?),
        };
        let signer: &dyn BlockSigner = match injected_hsm {
            Some(s) => s,
            None => owned_signer
                .as_deref()
                .ok_or_else(|| anyhow!("PKCS#11 HSM signer unavailable"))?,
        };
        let registrar_pubkey = signer.public_key().to_hex();
        if is_governance_key(&governance, &registrar_pubkey) {
            return Err(anyhow!(
                "this key is a governance key; the registrar signer never signs with one"
            ));
        }
        if let Some(expected_key) = mainnet_registrar_key.as_deref() {
            if registrar_pubkey != expected_key {
                return Err(anyhow!(
                    "HSM token public key {registrar_pubkey} does not match block-one \
                     station_registrar_keys ({expected_key}) for chain instance {genesis}; \
                     nothing signed or written"
                ));
            }
        }
        let mut tx = Transaction::new_station_registration_with_signer(
            args.chain_id,
            args.network_id,
            prepared.payload,
            signer,
        )?;
        // Reproducible: the declared time, not the wall clock, then the id again.
        tx.timestamp = DateTime::from_timestamp(prepared.submitted_at, 0)
            .ok_or_else(|| anyhow!("submitted_at is outside the supported timestamp range"))?;
        tx.set_id();
        let verified = if let Some(expected_key) = mainnet_registrar_key {
            tx.verify_station_registrar_authorization_with_keys(
                args.chain_id,
                args.network_id,
                &[expected_key],
                args.web,
            )
        } else {
            tx.verify_station_registrar_authorization_for_class(
                args.chain_id,
                args.network_id,
                genesis,
                args.web,
            )
        };
        if !verified {
            return Err(anyhow!(
                "signed station registration did not verify against authorized registrar key for \
                 chain instance {genesis}; nothing written"
            ));
        }
        (registrar_pubkey, tx)
    } else {
        // Testnet software `--key-file` path: unchanged byte-for-byte.
        let key_file = key_file.ok_or_else(|| anyhow!("--key-file is required to sign"))?;
        // Read only now, after every rule passed.
        let key = read_key(key_file)?;
        let registrar_pubkey = PublicKey::from_private_key(&key).to_hex();
        if is_governance_key(&governance, &registrar_pubkey) {
            return Err(anyhow!(
                "this key is a governance key; the registrar signer never signs with one"
            ));
        }
        let mut tx = Transaction::new_station_registration_with_domain(
            args.chain_id,
            args.network_id,
            prepared.payload,
            &key,
        );
        drop(key);
        // Reproducible: the declared time, not the wall clock, then the id again.
        tx.timestamp = DateTime::from_timestamp(prepared.submitted_at, 0)
            .ok_or_else(|| anyhow!("submitted_at is outside the supported timestamp range"))?;
        tx.set_id();
        // The consensus predicate over this build's pins, on the signed bytes.
        if !tx.verify_station_registrar_authorization_for_class(
            args.chain_id,
            args.network_id,
            genesis,
            args.web,
        ) {
            return Err(anyhow!(
                "this key is not a station registrar key pinned for chain instance {genesis}; \
                 nothing written"
            ));
        }
        (registrar_pubkey, tx)
    };
    let transaction_id = tx.id.map(|id| id.to_hex());
    let artifact = json!({
        "version": STATION_ARTIFACT_VERSION,
        "chain_id": args.chain_id,
        "network_id": args.network_id,
        "submitted_at": prepared.submitted_at,
        "transactions": [tx],
    });
    let rendered = serde_json::to_string_pretty(&artifact)? + "\n";
    if rendered.len() > MAX_STATION_ARTIFACT_BYTES {
        return Err(anyhow!("registrar artifact is over the launch API ceiling"));
    }
    atomic_artifact_write(out, |file| file.write_all(rendered.as_bytes()))
        .with_context(|| format!("cannot write artifact {}", out.display()))?;
    Ok(json!({
        "signed": true,
        "self_verified": true,
        "station_id": station_id,
        "transaction_id": transaction_id,
        "registrar_pubkey": registrar_pubkey,
        "artifact": out.display().to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrfcoin_shared_protocol::blockchain::transaction::{
        StationRegistrationPayload, station_ownership_message_with_domain,
    };
    use wrfcoin_shared_protocol::consensus::station_registrar::{
        MOBILE_STATION_SLOT, mobile_station_id,
    };
    use wrfcoin_shared_protocol::crypto::signature::PrivateKey;
    use wrfcoin_shared_protocol::governance::schedule_extension::install_station_registrar_pin_for_tests;

    const CHAIN: &str = "888";
    const NETWORK: &str = "testnet";
    const NOW: i64 = 1_800_000_000;
    // Test keys only: fixed throwaway seeds.
    const REGISTRAR: u8 = 0x51;
    const SPARE: u8 = 0x52;
    const WRONG: u8 = 0x53;

    fn key(seed: u8) -> PrivateKey {
        PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
    }
    fn pk_hex(seed: u8) -> String {
        PublicKey::from_private_key(&key(seed)).to_hex()
    }
    /// A governance public key that is none of the registrar keys here.
    const GOVERNANCE: &str = "4242424242424242424242424242424242424242424242424242424242424242"; // pragma: allowlist secret -- made-up public key
    fn genesis() -> String {
        hex::encode([7u8; 32])
    }
    fn unpinned_genesis() -> String {
        hex::encode([8u8; 32])
    }
    /// Pin the test keys, and hold the process signing-domain lock for the
    /// test: the tx's input fingerprint folds the chain identity from the
    /// environment, which other tests in this binary change.
    fn pin() -> std::sync::MutexGuard<'static, ()> {
        install_station_registrar_pin_for_tests(&genesis(), vec![pk_hex(REGISTRAR), pk_hex(SPARE)]);
        crate::crypto::SIGNING_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn dir(tag: &str) -> Dir {
        let path = std::env::temp_dir().join(format!(
            "wrfcoin-registrar-sign-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&path).unwrap();
        Dir(path)
    }

    /// A phone row signed by `owner`, inside every registrar limit.
    fn row(owner: &PrivateKey) -> Value {
        let pk = PublicKey::from_private_key(owner);
        let owner_address = format!("0x{}", pk.to_address().trim_start_matches("wrf")); // secret-leak-ok: a public address from a test key's public key
        let station_id = mobile_station_id(&owner_address, MOBILE_STATION_SLOT).unwrap();
        let message =
            station_ownership_message_with_domain(CHAIN, NETWORK, &station_id, &owner_address);
        json!({
            "station_id": station_id,
            "owner_address": owner_address,
            "owner_pubkey": pk.to_hex(),
            "owner_signature": owner.sign(&message).to_hex(),
            "latitude": 46.8,
            "longitude": -92.1,
            "hardware_model": "phone-barometer",
            "provenance_class": "real",
            "data_quality_tier": "unverified",
        })
    }

    fn write_row(dir: &Dir, value: &Value) -> PathBuf {
        let path = dir.0.join("row.json");
        fs::write(&path, value.to_string()).unwrap();
        path
    }
    fn write_key(dir: &Dir, seed: u8) -> PathBuf {
        let path = dir.0.join(format!("k{seed}.key")); // secret-leak-ok: test; a file name from a fixed throwaway seed number, no key bytes
        fs::write(&path, key(seed).to_hex()).unwrap();
        path
    }

    fn check(row_file: &Path, genesis: &str) -> Result<Value> {
        let hsm = Pkcs11SignerArgs::default();
        registrar_sign(RegistrarSignArgs {
            row_file,
            chain_id: CHAIN,
            network_id: NETWORK,
            genesis_hash: genesis,
            expected_nonce: 0,
            check: true,
            key_file: None,
            mainnet_block_one: None,
            hsm: &hsm,
            allowlist: None,
            submitted_at: None,
            out: None,
            web: false,
        })
    }
    fn sign(row_file: &Path, genesis: &str, key_file: &PathBuf, out: &PathBuf) -> Result<Value> {
        sign_with_list(row_file, genesis, key_file, out, Some(GOVERNANCE))
    }
    fn sign_with_list(
        row_file: &Path,
        genesis: &str,
        key_file: &PathBuf,
        out: &PathBuf,
        allowlist: Option<&str>,
    ) -> Result<Value> {
        let hsm = Pkcs11SignerArgs::default();
        registrar_sign(RegistrarSignArgs {
            row_file,
            chain_id: CHAIN,
            network_id: NETWORK,
            genesis_hash: genesis,
            expected_nonce: 0,
            check: false,
            key_file: Some(key_file),
            mainnet_block_one: None,
            hsm: &hsm,
            allowlist,
            submitted_at: Some(NOW),
            out: Some(out),
            web: false,
        })
    }
    /// `station_registrar_web_v1`: a website row signed by `owner`.
    fn web_row(owner: &PrivateKey, station_id: &str) -> Value {
        let pk = PublicKey::from_private_key(owner);
        let owner_address = format!("0x{}", pk.to_address().trim_start_matches("wrf")); // secret-leak-ok: a public address from a test key's public key
        let message =
            station_ownership_message_with_domain(CHAIN, NETWORK, station_id, &owner_address);
        json!({
            "station_id": station_id,
            "owner_address": owner_address,
            "owner_pubkey": pk.to_hex(),
            "owner_signature": owner.sign(&message).to_hex(),
            "latitude": 37.4,
            "longitude": -122.1,
            "hardware_model": "personal-weather-station",
            "provenance_class": "real",
            "data_quality_tier": "unverified",
        })
    }

    static NO_HSM: Pkcs11SignerArgs = Pkcs11SignerArgs {
        pkcs11_module: None,
        token_label: None,
        key_label: None,
        pubkey_label: None,
        pin_env: None,
    };

    fn args<'a>(
        row_file: &'a Path,
        genesis: &'a str,
        key_file: Option<&'a PathBuf>,
        out: Option<&'a PathBuf>,
        web: bool,
    ) -> RegistrarSignArgs<'a> {
        RegistrarSignArgs {
            row_file,
            chain_id: CHAIN,
            network_id: NETWORK,
            genesis_hash: genesis,
            expected_nonce: 0,
            check: key_file.is_none(),
            key_file,
            mainnet_block_one: None,
            hsm: &NO_HSM,
            allowlist: key_file.map(|_| GOVERNANCE),
            submitted_at: key_file.map(|_| NOW),
            out,
            web,
        }
    }

    #[test]
    fn web_flag_checks_and_signs_website_rows_only() {
        let _domain = pin();
        let d = dir("web");
        let owner = key(0xB7);
        let web_file = write_row(&d, &web_row(&owner, "pws-0123456789abcdef"));
        // Without --web a website row is outside the (phone) rule, as before.
        let err = registrar_sign(args(&web_file, &genesis(), None, None, false)).unwrap_err();
        assert!(err.to_string().contains("phone-barometer"), "{err}");
        // With --web it passes the check, and signs a tx the website rule accepts.
        let checked = registrar_sign(args(&web_file, &genesis(), None, None, true)).unwrap();
        assert_eq!(checked["station_id"], "pws-0123456789abcdef");
        let out = d.0.join("web.json");
        let key_file = write_key(&d, REGISTRAR);
        registrar_sign(args(
            &web_file,
            &genesis(),
            Some(&key_file),
            Some(&out),
            true,
        ))
        .unwrap();
        let tx = tx_of(&out);
        assert!(tx.verify_station_registrar_authorization_for_class(
            CHAIN,
            NETWORK,
            &genesis(),
            true
        ));
        assert!(!tx.verify_station_registrar_authorization_with_domain(CHAIN, NETWORK, &genesis()));
        // --web refuses a phone row, and any free-text id.
        let phone_file = d.0.join("phone.json");
        fs::write(&phone_file, row(&owner).to_string()).unwrap();
        assert!(registrar_sign(args(&phone_file, &genesis(), None, None, true)).is_err());
        let named = web_row(&owner, "my-backyard");
        let named_file = d.0.join("named.json");
        fs::write(&named_file, named.to_string()).unwrap();
        assert!(registrar_sign(args(&named_file, &genesis(), None, None, true)).is_err());
        // An unpinned chain is refused before anything else.
        assert!(registrar_sign(args(&web_file, &unpinned_genesis(), None, None, true)).is_err());
    }

    fn tx_of(out: &Path) -> Transaction {
        let artifact: Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
        assert_eq!(artifact["chain_id"], CHAIN);
        assert_eq!(artifact["network_id"], NETWORK);
        assert_eq!(artifact["transactions"].as_array().unwrap().len(), 1);
        serde_json::from_value(artifact["transactions"][0].clone()).unwrap()
    }

    #[test]
    fn check_then_sign_builds_the_registration_the_rule_accepts() {
        let _domain = pin();
        let d = dir("ok");
        let owner = key(0xA1);
        let value = row(&owner);
        let row_file = write_row(&d, &value);

        let checked = check(&row_file, &genesis()).unwrap();
        assert_eq!(checked["owner_proof"], "valid");
        assert_eq!(checked["station_id"], value["station_id"]);

        for (seed, name) in [(REGISTRAR, "online"), (SPARE, "spare")] {
            let out = d.0.join(format!("{name}.json"));
            let summary = sign(&row_file, &genesis(), &write_key(&d, seed), &out).unwrap();
            assert_eq!(summary["signed"], true);
            assert_eq!(summary["registrar_pubkey"], pk_hex(seed)); // secret-leak-ok: test; compares public keys of throwaway test seeds
            let tx = tx_of(&out);
            assert!(tx.verify_station_registrar_authorization_with_domain(
                CHAIN,
                NETWORK,
                &genesis()
            ));
            assert_eq!(tx.id, Some(tx.calculate_hash()), "txid recomputes");
            assert_eq!(tx.timestamp.timestamp(), NOW);
            assert_eq!(
                summary["transaction_id"],
                json!(tx.id.map(|id| id.to_hex()))
            );
            let p: StationRegistrationPayload = tx.parse_station_registration().unwrap();
            assert!(p.is_v2());
            assert_eq!(p.expected_nonce, Some(0));
            assert_eq!(p.auth_pubkey.as_deref(), Some(pk_hex(seed).as_str())); // secret-leak-ok: test; compares public keys of throwaway test seeds
            assert_eq!(p.station_id, value["station_id"].as_str().unwrap());
            assert_eq!(p.latitude.to_bits(), 46.8_f64.to_bits());
            assert!(p.elevation_meters.is_none());
            // Not a governance registration.
            assert!(!tx.verify_station_registration_authorization_with_domain(CHAIN, NETWORK));
        }
        // Reproducible: the same inputs give the same bytes.
        let again = d.0.join("again.json");
        sign(&row_file, &genesis(), &write_key(&d, REGISTRAR), &again).unwrap();
        assert_eq!(
            fs::read(d.0.join("online.json")).unwrap(),
            fs::read(again).unwrap()
        );
    }

    #[test]
    fn a_governance_key_never_signs_as_registrar() {
        use wrfcoin_shared_protocol::crypto::domain_signing::{
            CHAIN_ID_ENV, NETWORK_ID_ENV, ORACLE_GOVERNANCE_PUBKEYS_ENV,
        };
        const NAMES: [&str; 3] = [CHAIN_ID_ENV, NETWORK_ID_ENV, ORACLE_GOVERNANCE_PUBKEYS_ENV];
        struct Restore([Option<String>; 3]);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (name, value) in NAMES.iter().zip(&self.0) {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
        let _domain = pin();
        let _restore = Restore(NAMES.map(|name| std::env::var(name).ok()));
        let d = dir("governance-key");
        let row_file = write_row(&d, &row(&key(0xA7)));
        let key_file = write_key(&d, REGISTRAR);
        let out = d.0.join("out.json");
        for (chain, network) in [("111", "mainnet"), (CHAIN, NETWORK)] {
            // `pin` holds the environment lock of this test binary.
            std::env::set_var(CHAIN_ID_ENV, chain);
            std::env::set_var(NETWORK_ID_ENV, network);
            std::env::set_var(ORACLE_GOVERNANCE_PUBKEYS_ENV, pk_hex(REGISTRAR));
            let refused = sign_with_list(&row_file, &genesis(), &key_file, &out, None)
                .expect_err("a governance key must not sign")
                .to_string();
            assert!(refused.contains("this key is a governance key"), "{chain}: {refused}");
            assert!(!out.exists(), "{chain}");
        }
    }

    #[test]
    fn registrar_keys_refuses_a_registrar_key_on_the_governance_list() {
        use wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_GOVERNANCE_KEYS_KEY;
        let _domain = pin();
        let testnet = |list: Option<&str>| registrar_keys(CHAIN, NETWORK, &genesis(), None, list);
        let shown = testnet(Some(GOVERNANCE)).unwrap();
        assert_eq!(shown["registrar_keys"], json!([pk_hex(REGISTRAR), pk_hex(SPARE)]));
        assert_eq!(shown["governance_keys"], json!([GOVERNANCE]));
        for (list, expected) in [
            (pk_hex(REGISTRAR), "is on the governance allowlist"),
            (format!("{GOVERNANCE},{}", pk_hex(SPARE).to_ascii_uppercase()), "is on the governance allowlist"),
            (String::new(), "no governance allowlist"),
            ("42".to_string(), "not a public key"),
        ] {
            let refused = testnet(Some(&list)).unwrap_err().to_string();
            assert!(refused.contains(expected), "{list}: {refused}");
        }
        let unpinned = registrar_keys(CHAIN, NETWORK, &unpinned_genesis(), None, Some(GOVERNANCE));
        assert!(unpinned.unwrap_err().to_string().contains("pins no station registrar key"));

        let d = dir("mainnet-keys");
        let (block1, hash, registrar_key) = write_mainnet_block_one(&d);
        let on_111 = |file: Option<&Path>, list: Option<&str>| registrar_keys("111", "mainnet", &hash, file, list);
        let block: Value = serde_json::from_slice(&fs::read(&block1).unwrap()).unwrap();
        let governance = block["metadata"][GENESIS_GOVERNANCE_KEYS_KEY].as_str().unwrap();
        assert_eq!(on_111(Some(&block1), Some(governance)).unwrap()["registrar_keys"], json!([registrar_key]));
        let both = format!("{governance},{registrar_key}");
        for (file, list, expected) in [
            (Some(block1.as_path()), Some(both.as_str()), "is on the governance allowlist"),
            (Some(block1.as_path()), Some(GOVERNANCE), "does not name the governance key in block one"),
            (Some(block1.as_path()), None, "on chain 111 pass --allowlist"),
            (None, Some(GOVERNANCE), "verified block-one file"),
        ] {
            let refused = on_111(file, list).unwrap_err().to_string();
            assert!(refused.contains(expected), "{refused}");
        }
        assert!(registrar_keys("111", "testnet", &genesis(), None, Some(GOVERNANCE)).is_err());
    }

    #[test]
    fn signing_needs_a_usable_governance_list_before_any_key_is_read() {
        let _domain = pin();
        let d = dir("governance-list");
        let row_file = write_row(&d, &row(&key(0xA8)));
        let out = d.0.join("out.json");
        let missing_key = d.0.join("no-such.key");
        for (list, expected) in [("", "no governance allowlist"), (" , ", "no governance allowlist"), ("42", "not a public key")] {
            let refused = sign_with_list(&row_file, &genesis(), &missing_key, &out, Some(list))
                .unwrap_err()
                .to_string();
            assert!(refused.contains(expected), "{list:?}: {refused}");
        }
        let key_file = write_key(&d, REGISTRAR);
        let listed = format!("{GOVERNANCE},{}", pk_hex(REGISTRAR).to_ascii_uppercase());
        let refused = sign_with_list(&row_file, &genesis(), &key_file, &out, Some(&listed))
            .unwrap_err()
            .to_string();
        assert!(refused.contains("this key is a governance key"), "{refused}");
        assert!(!out.exists());
    }

    #[test]
    fn an_unpinned_key_or_chain_is_refused_and_nothing_is_written() {
        let _domain = pin();
        let d = dir("unpinned");
        let row_file = write_row(&d, &row(&key(0xA2)));
        let out = d.0.join("out.json");
        let wrong = sign(&row_file, &genesis(), &write_key(&d, WRONG), &out).unwrap_err();
        assert!(
            wrong
                .to_string()
                .contains("not a station registrar key pinned"),
            "{wrong}"
        );
        assert!(!out.exists());
        for result in [
            check(&row_file, &unpinned_genesis()),
            sign(
                &row_file,
                &unpinned_genesis(),
                &write_key(&d, REGISTRAR),
                &out,
            ),
        ] {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("pins no station registrar key")
            );
        }
        assert!(!out.exists());
        assert!(
            check(&row_file, "ABC")
                .unwrap_err()
                .to_string()
                .contains("block-1 hash")
        );
    }

    #[test]
    fn anything_outside_the_rule_is_refused_before_a_key_is_read() {
        let _domain = pin();
        let d = dir("shape");
        let owner = key(0xA3);
        // The key file does not exist: a refusal must come before reading it.
        let missing_key = d.0.join("no-such.key");
        let out = d.0.join("out.json");
        let cases: Vec<(&str, Box<dyn Fn(&mut Value)>, &str)> = vec![
            (
                "hardware",
                Box::new(|v| v["hardware_model"] = json!("davis-vantage")),
                "phone-barometer",
            ),
            (
                "tier",
                Box::new(|v| v["data_quality_tier"] = json!("gold")),
                "unverified",
            ),
            (
                "provenance",
                Box::new(|v| v["provenance_class"] = json!("synthetic")),
                "real",
            ),
            (
                "off grid",
                Box::new(|v| v["latitude"] = json!(46.85)),
                "0.1 degree grid",
            ),
            (
                "slot 1",
                Box::new(|v| {
                    let id = mobile_station_id(v["owner_address"].as_str().unwrap(), 1).unwrap();
                    v["station_id"] = json!(id);
                }),
                "owner signature does not verify",
            ),
            (
                "bad owner proof",
                Box::new(|v| v["owner_signature"] = json!("00".repeat(64))),
                "owner signature does not verify",
            ),
            (
                "elevation",
                Box::new(|v| v["elevation_meters"] = json!(10.0)),
                "not a registrar row",
            ),
            (
                "extra field",
                Box::new(|v| v["submitted_at"] = json!(1)),
                "not a registrar row",
            ),
            (
                "missing field",
                Box::new(|v| {
                    v.as_object_mut().unwrap().remove("longitude");
                }),
                "not a registrar row",
            ),
        ];
        for (name, mutate, expected) in cases {
            let mut value = row(&owner);
            mutate(&mut value);
            let row_file = write_row(&d, &value);
            let refused = check(&row_file, &genesis()).unwrap_err().to_string();
            assert!(refused.contains(expected), "{name}: {refused}");
            let refused = sign(&row_file, &genesis(), &missing_key, &out)
                .unwrap_err()
                .to_string();
            assert!(refused.contains(expected), "{name} (sign): {refused}");
            assert!(!out.exists(), "{name}");
        }
    }

    #[test]
    fn a_slot_1_id_with_its_own_owner_proof_is_outside_the_rule() {
        let _domain = pin();
        let d = dir("slot1");
        let owner = key(0xA4);
        let mut value = row(&owner);
        let address = value["owner_address"].as_str().unwrap().to_string();
        let id = mobile_station_id(&address, 1).unwrap();
        let message = station_ownership_message_with_domain(CHAIN, NETWORK, &id, &address);
        value["station_id"] = json!(id);
        value["owner_signature"] = json!(owner.sign(&message).to_hex());
        let refused = check(&write_row(&d, &value), &genesis())
            .unwrap_err()
            .to_string();
        assert!(refused.contains("slot-0"), "{refused}");
    }

    #[test]
    fn only_new_stations_on_testnet_and_check_writes_nothing() {
        let _domain = pin();
        let d = dir("args");
        let row_file = write_row(&d, &row(&key(0xA5)));
        let base = |nonce: u64, network: &'static str| RegistrarSignArgs {
            row_file: &row_file,
            chain_id: CHAIN,
            network_id: network,
            genesis_hash: "0707070707070707070707070707070707070707070707070707070707070707",
            expected_nonce: nonce,
            check: true,
            key_file: None,
            mainnet_block_one: None,
            hsm: &NO_HSM,
            allowlist: None,
            submitted_at: None,
            out: None,
            web: false,
        };
        assert!(
            registrar_sign(base(1, NETWORK))
                .unwrap_err()
                .to_string()
                .contains("new stations only")
        );
        assert!(
            registrar_sign(base(0, "mainnet"))
                .unwrap_err()
                .to_string()
                .contains("testnet only")
        );
        let key_file = write_key(&d, REGISTRAR);
        let mut with_key = base(0, NETWORK);
        with_key.key_file = Some(&key_file);
        assert!(
            registrar_sign(with_key)
                .unwrap_err()
                .to_string()
                .contains("reads no key")
        );
        assert!(registrar_sign(base(0, NETWORK)).is_ok());
    }

    use super::super::mainnet_keys::fixture as mainnet_fixture;

    #[derive(Debug)]
    struct TestBlockSigner {
        key: PrivateKey,
        provenance: wrfcoin_shared_protocol::crypto::signer::SignerProvenance,
    }
    impl TestBlockSigner {
        fn from_seed(seed: u8) -> Self {
            Self {
                key: key(seed),
                provenance: wrfcoin_shared_protocol::crypto::signer::SignerProvenance::Pkcs11 {
                    module_path: "/synthetic/libsofthsm2.so".into(),
                    token_label: "wrfcoin-mainnet-registrar".into(),
                    key_label: "wrfcoin-mainnet-registrar".into(),
                },
            }
        }
    }
    impl BlockSigner for TestBlockSigner {
        fn sign(
            &self,
            payload: &[u8],
        ) -> anyhow::Result<wrfcoin_shared_protocol::crypto::signature::Signature> {
            Ok(self.key.sign(payload))
        }
        fn public_key(&self) -> PublicKey {
            PublicKey::from_private_key(&self.key)
        }
        fn provenance(&self) -> &wrfcoin_shared_protocol::crypto::signer::SignerProvenance {
            &self.provenance
        }
    }

    fn mainnet_row(owner: &PrivateKey, chain_id: &str) -> Value {
        let pk = PublicKey::from_private_key(owner);
        let owner_address = format!("0x{}", pk.to_address().trim_start_matches("wrf")); // secret-leak-ok: public address from synthetic test key
        let station_id = mobile_station_id(&owner_address, MOBILE_STATION_SLOT).unwrap();
        let message =
            station_ownership_message_with_domain(chain_id, "mainnet", &station_id, &owner_address);
        json!({
            "station_id": station_id,
            "owner_address": owner_address,
            "owner_pubkey": pk.to_hex(),
            "owner_signature": owner.sign(&message).to_hex(),
            "latitude": 46.8,
            "longitude": -92.1,
            "hardware_model": "phone-barometer",
            "provenance_class": "real",
            "data_quality_tier": "unverified",
        })
    }

    fn write_mainnet_block_one(dir: &Dir) -> (PathBuf, String, String) {
        use wrfcoin_shared_protocol::crypto::chain_binding::{
            ChainIdentity, SigningProtocolVersion,
        };
        let block = mainnet_fixture::genesis();
        let hash = block
            .calculate_hash_for(
                SigningProtocolVersion::V2,
                Some(&ChainIdentity::new("111", "mainnet")),
            )
            .to_hex();
        let registrar_key = block.metadata[mainnet::REGISTRAR_KEYS].clone();
        let path = dir.0.join("block1.json");
        fs::write(&path, serde_json::to_vec_pretty(&block).unwrap()).unwrap();
        (path, hash, registrar_key)
    }

    fn dummy_hsm_args() -> Pkcs11SignerArgs {
        Pkcs11SignerArgs {
            pkcs11_module: Some(PathBuf::from("/usr/lib/softhsm/libsofthsm2.so")),
            token_label: Some("wrfcoin-mainnet-registrar".into()),
            key_label: Some("wrfcoin-mainnet-registrar".into()),
            pubkey_label: None,
            pin_env: Some("WRFCOIN_HSM_PIN".into()),
        }
    }

    #[test]
    fn mainnet_refuses_software_key_file_and_non_111_chain_ids() {
        let _domain = pin();
        let d = dir("mainnet-guards");
        let (block1, hash, _) = write_mainnet_block_one(&d);
        let owner = key(0xC1);
        let row_file = write_row(&d, &mainnet_row(&owner, "111"));
        let key_file = write_key(&d, 2);
        let out = d.0.join("out.json");
        let hsm = dummy_hsm_args();

        // Mainnet with --key-file -> refused.
        let err = registrar_sign(RegistrarSignArgs {
            row_file: &row_file,
            chain_id: "111",
            network_id: "mainnet",
            genesis_hash: &hash,
            expected_nonce: 0,
            check: false,
            key_file: Some(&key_file),
            mainnet_block_one: Some(&block1),
            hsm: &NO_HSM,
            allowlist: Some(GOVERNANCE),
            submitted_at: Some(NOW),
            out: Some(&out),
            web: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("refused on mainnet"), "{err}");
        assert!(!out.exists());

        // --key-file and HSM args together -> mutually exclusive.
        let err = registrar_sign(RegistrarSignArgs {
            row_file: &row_file,
            chain_id: "111",
            network_id: "mainnet",
            genesis_hash: &hash,
            expected_nonce: 0,
            check: false,
            key_file: Some(&key_file),
            mainnet_block_one: Some(&block1),
            hsm: &hsm,
            allowlist: Some(GOVERNANCE),
            submitted_at: Some(NOW),
            out: Some(&out),
            web: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("mutually exclusive"), "{err}");

        // Mainnet with any chain id other than "111" (including leading-zero and padded forms) -> refused.
        let signer = TestBlockSigner::from_seed(2);
        for bad_chain in ["1", "0111", "112", "007", "111 "] {
            let bad_row = write_row(&d, &mainnet_row(&owner, bad_chain));
            let err = registrar_sign_inner(
                RegistrarSignArgs {
                    row_file: &bad_row,
                    chain_id: bad_chain,
                    network_id: "mainnet",
                    genesis_hash: &hash,
                    expected_nonce: 0,
                    check: false,
                    key_file: None,
                    mainnet_block_one: Some(&block1),
                    hsm: &hsm,
                    allowlist: Some(GOVERNANCE),
                    submitted_at: Some(NOW),
                    out: Some(&out),
                    web: false,
                },
                Some(&signer),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("--chain-id 111"), "{bad_chain}: {err}");
            assert!(!out.exists(), "{bad_chain}");
        }
    }

    #[test]
    fn mainnet_refuses_bad_block_one_hash_and_wrong_token_key_and_signs_matching_key() {
        let _domain = pin();
        let d = dir("mainnet-sign");
        let (block1, hash, expected_registrar_key) = write_mainnet_block_one(&d);
        let owner = key(0xC2);
        let row_file = write_row(&d, &mainnet_row(&owner, "111"));
        let out = d.0.join("signed.json");
        let hsm = dummy_hsm_args();

        // Block-one file whose hash != --genesis-hash -> refused.
        let wrong_hash = "aa".repeat(32);
        let matching_signer = TestBlockSigner::from_seed(2);
        let err = registrar_sign_inner(
            RegistrarSignArgs {
                row_file: &row_file,
                chain_id: "111",
                network_id: "mainnet",
                genesis_hash: &wrong_hash,
                expected_nonce: 0,
                check: false,
                key_file: None,
                mainnet_block_one: Some(&block1),
                hsm: &hsm,
                allowlist: Some(GOVERNANCE),
                submitted_at: Some(NOW),
                out: Some(&out),
                web: false,
            },
            Some(&matching_signer),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("does not match"), "{err}");
        assert!(!out.exists());

        // Token key differs from block-one station_registrar_keys -> refused.
        // Even if the wrong key matches a compiled-in testnet pin for another chain,
        // chain 111 never consults compiled-in testnet pins.
        let wrong_signer = TestBlockSigner::from_seed(REGISTRAR);
        let err = registrar_sign_inner(
            RegistrarSignArgs {
                row_file: &row_file,
                chain_id: "111",
                network_id: "mainnet",
                genesis_hash: &hash,
                expected_nonce: 0,
                check: false,
                key_file: None,
                mainnet_block_one: Some(&block1),
                hsm: &hsm,
                allowlist: Some(GOVERNANCE),
                submitted_at: Some(NOW),
                out: Some(&out),
                web: false,
            },
            Some(&wrong_signer),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("station_registrar_keys"), "{err}");
        assert!(!out.exists());

        // Token key matches block-one station_registrar_keys -> signs and verifies.
        let summary = registrar_sign_inner(
            RegistrarSignArgs {
                row_file: &row_file,
                chain_id: "111",
                network_id: "mainnet",
                genesis_hash: &hash,
                expected_nonce: 0,
                check: false,
                key_file: None,
                mainnet_block_one: Some(&block1),
                hsm: &hsm,
                allowlist: Some(GOVERNANCE),
                submitted_at: Some(NOW),
                out: Some(&out),
                web: false,
            },
            Some(&matching_signer),
        )
        .unwrap();
        assert_eq!(summary["signed"], true);
        assert_eq!(summary["registrar_pubkey"], expected_registrar_key);
        let artifact: Value = serde_json::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(artifact["chain_id"], "111");
        assert_eq!(artifact["network_id"], "mainnet");
        let tx: Transaction = serde_json::from_value(artifact["transactions"][0].clone()).unwrap();
        assert!(tx.verify_station_registrar_authorization_with_keys(
            "111",
            "mainnet",
            &[expected_registrar_key],
            false,
        ));
        // Compiled-in testnet verifier must NOT accept a mainnet 111 registration.
        assert!(!tx.verify_station_registrar_authorization_with_domain("111", "mainnet", &hash));
    }

    #[cfg(not(feature = "hsm"))]
    #[test]
    fn hsm_args_return_clear_error_without_hsm_feature() {
        let _domain = pin();
        let d = dir("no-hsm-feature");
        let (block1, hash, _) = write_mainnet_block_one(&d);
        let owner = key(0xC3);
        let row_file = write_row(&d, &mainnet_row(&owner, "111"));
        let out = d.0.join("out.json");
        let hsm = dummy_hsm_args();
        let err = registrar_sign(RegistrarSignArgs {
            row_file: &row_file,
            chain_id: "111",
            network_id: "mainnet",
            genesis_hash: &hash,
            expected_nonce: 0,
            check: false,
            key_file: None,
            mainnet_block_one: Some(&block1),
            hsm: &hsm,
            allowlist: Some(GOVERNANCE),
            submitted_at: Some(NOW),
            out: Some(&out),
            web: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("--features hsm"), "{err}");
        assert!(!out.exists());
    }
}
