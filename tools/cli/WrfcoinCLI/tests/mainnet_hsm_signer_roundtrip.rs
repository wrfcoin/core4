//! End-to-end integration tests for mainnet (`111`) PKCS#11 HSM signing of
//! `wrfcoin station registrar-sign` and `wrfcoin node bond admit`, plus
//! fresh-chain consensus round-trip verification.

#[cfg(feature = "hsm")]
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(not(feature = "hsm"))]
use wrfcoin_shared_protocol::blockchain::transaction::StationRegistrationPayload;
use wrfcoin_shared_protocol::{
    blockchain::{
        block::Block,
        state::{State, StateTransition},
        transaction::{
            Transaction, TransactionInput, TransactionOutput, TransactionType,
            station_ownership_message_with_domain,
        },
    },
    common::types::{Address, Balance},
    consensus::{
        node_bond_registry::{NODE_BOND_UNITS, NodeBondLifecycle},
        node_share_contracts::*,
        station_registrar::{MOBILE_STATION_SLOT, mobile_station_id},
    },
    crypto::{
        chain_binding::*,
        domain_signing::sign_domain_for,
        mainnet,
        signature::{PrivateKey, PublicKey},
    },
    governance::schedule_extension::install_schedule_extension_authority_from_block1,
};

#[allow(dead_code)]
#[path = "../../../../shared-protocol/tests/common/mainnet_fixture.rs"]
mod mainnet_fixture;

#[allow(dead_code)]
#[path = "../../../../shared-protocol/tests/common/node_bond_fixture.rs"]
mod node_bond_fixture;

const NOW: i64 = 1_800_000_000;

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn temp_dir(tag: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!(
        "wrfcoin-mainnet-hsm-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn wrfcoin_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wrfcoin")
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}

fn write_secret_file(path: &Path, content: &[u8]) {
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn write_phone_row(dir: &Path, name: &str, owner: &PrivateKey, chain_id: &str) -> (PathBuf, String, String) {
    let pk = PublicKey::from_private_key(owner);
    let owner_address = format!("0x{}", pk.to_address().trim_start_matches("wrf")); // secret-leak-ok: public address derived from synthetic test key
    let station_id = mobile_station_id(&owner_address, MOBILE_STATION_SLOT).unwrap();
    let msg = station_ownership_message_with_domain(chain_id, "mainnet", &station_id, &owner_address);
    let row = json!({
        "station_id": station_id,
        "owner_address": owner_address,
        "owner_pubkey": pk.to_hex(),
        "owner_signature": owner.sign(&msg).to_hex(),
        "latitude": 46.8,
        "longitude": -92.1,
        "hardware_model": "phone-barometer",
        "provenance_class": "real",
        "data_quality_tier": "unverified",
    });
    let path = dir.join(name);
    fs::write(&path, serde_json::to_vec_pretty(&row).unwrap()).unwrap();
    (path, station_id, owner_address)
}

fn write_bond_packet(
    dir: &Path,
    name: &str,
    chain_id: &str,
    genesis_bytes: [u8; 32],
    admission_pubkey_bytes: [u8; 32],
) -> PathBuf {
    let identity = ChainIdentity::new(chain_id, "mainnet");
    let mut p = node_bond_fixture::auth(10, 1, 0, NodeBondAction::Deposit, 1);
    p.signed.authorization.genesis_hash = genesis_bytes;
    p.governance_key = Some(admission_pubkey_bytes);
    p.governance_signature.clear();
    let a = &p.signed.authorization;
    p.signed.owner_signature =
        sign_domain_for(&node_bond_fixture::key(10), a, &identity, SigningProtocolVersion::V2)
            .as_bytes()
            .to_vec();
    p.payout_signature =
        sign_domain_for(&node_bond_fixture::key(10), a, &identity, SigningProtocolVersion::V2)
            .as_bytes()
            .to_vec();
    let digest = node_contract_digest(a, &identity);
    for (role, byte) in [
        (NodeBondKeyRole::Server, 11u8),
        (NodeBondKeyRole::Consumer, 12u8),
    ] {
        let sig = sign_domain_for(
            &node_bond_fixture::key(byte),
            &NodeBondPossession {
                authorization_preimage_hash: digest,
                role,
            },
            &identity,
            SigningProtocolVersion::V2,
        )
        .as_bytes()
        .to_vec();
        match role {
            NodeBondKeyRole::Server => p.signed.server_signature = sig,
            NodeBondKeyRole::Consumer => p.signed.consumer_signature = sig,
        }
    }
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: wrfcoin_shared_protocol::crypto::hash::hash_bytes(b"mainnet-hsm-bond-input"),
            vout: 0,
            signature: None,
            public_key: Some(hex::encode(p.owner_key)),
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            address: a.owner_account.to_string(),
            amount: 0,
            script: "OP_TRUE".into(),
            nft_data: None,
        }],
    );
    tx.tx_type = TransactionType::NodeBondLifecycle;
    tx.sender_address = a.owner_account;
    tx.nonce = a.expected_nonce;
    tx.fee = 1_000_000;
    tx.data = Some(serde_json::to_string(&p).unwrap());
    tx.set_id();
    let path = dir.join(name);
    fs::write(&path, serde_json::to_vec_pretty(&tx).unwrap()).unwrap();
    path
}

fn mainnet_block_with_keys(registrar_hex: &str, admission_hex: &str) -> (Block, [u8; 32], String) {
    let mut block = mainnet_fixture::genesis();
    block
        .metadata
        .insert(mainnet::REGISTRAR_KEYS.into(), registrar_hex.to_string());
    block
        .metadata
        .insert(mainnet::ADMISSION_KEYS.into(), admission_hex.to_string());
    let id = ChainIdentity::new("111", "mainnet");
    let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&id));
    let bytes = *hash.as_bytes();
    let hex_str = hash.to_hex();
    (block, bytes, hex_str)
}

fn bootstrap_fresh_111_state(block: &Block, hash_bytes: [u8; 32], hash_hex: &str) -> State {
    // SAFETY: isolated inside this dedicated integration test binary, single-threaded
    // or matching identical 111/mainnet identity for every test in this file.
    unsafe {
        std::env::set_var("WRFCOIN_CHAIN_ID", "111");
        std::env::set_var("WRFCOIN_NETWORK_ID", "mainnet");
    }
    let resolved = resolve_uncut_chain_protocol_with_schedule(
        Some(SigningProtocolVersion::V2),
        &ChainIdentity::new("111", "mainnet"),
        Some(&block.metadata[GENESIS_ACTIVATION_SCHEDULE_KEY]),
    )
    .unwrap();
    install_uncut_chain_protocol(resolved);
    install_schedule_extension_authority_from_block1(hash_hex, Some(block)).unwrap();
    let mut state = State::new();
    state
        .apply_transitions_batch_at_height(
            1,
            vec![StateTransition::RecordGenesisEmissionConfig {
                config: GenesisEmissionConfig::from_block(block).unwrap(),
            }],
        )
        .unwrap();
    state.begin_node_service_block(2, hash_bytes).unwrap();
    state
}

#[cfg(not(feature = "hsm"))]
#[test]
fn cli_without_hsm_feature_returns_clear_error_and_enforces_mainnet_guards() {
    let dir = temp_dir("no-hsm-cli");
    let registrar_hex = mainnet_fixture::test_public(2);
    let admission_hex = mainnet_fixture::test_public(3);
    let (block, hash_bytes, hash_hex) = mainnet_block_with_keys(&registrar_hex, &admission_hex);
    let block_file = dir.0.join("block1.json");
    fs::write(&block_file, serde_json::to_vec_pretty(&block).unwrap()).unwrap();

    let owner = key(0xD1);
    let (row_file, station_id, owner_address) = write_phone_row(&dir.0, "row.json", &owner, "111");
    let admission_pk: [u8; 32] = hex::decode(&admission_hex).unwrap().try_into().unwrap();
    let bond_file = write_bond_packet(&dir.0, "bond.json", "111", hash_bytes, admission_pk);
    let key_file = dir.0.join("soft.key");
    write_secret_file(&key_file, key(2).to_hex().as_bytes());
    let reg_out = dir.0.join("reg.json");
    let bond_out = dir.0.join("admitted.json");

    // 1. station registrar-sign with HSM flags on non-HSM build -> clear error.
    let output = Command::new(wrfcoin_bin())
        .args([
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &hash_hex,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--pkcs11-module",
            "/usr/lib/softhsm/libsofthsm2.so",
            "--token-label",
            "wrfcoin-mainnet-registrar",
            "--key-label",
            "wrfcoin-mainnet-registrar",
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            reg_out.to_str().unwrap(),
        ])
        .output()
        .expect("run wrfcoin");
    assert!(!output.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("--features hsm"), "unexpected output: {combined}");
    assert!(!reg_out.exists());

    // 2. node bond admit with HSM flags on non-HSM build -> clear error.
    let output = Command::new(wrfcoin_bin())
        .args([
            "node",
            "bond",
            "admit",
            "--transaction-file",
            bond_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--genesis-hash",
            &hash_hex,
            "--pkcs11-module",
            "/usr/lib/softhsm/libsofthsm2.so",
            "--token-label",
            "wrfcoin-mainnet-bond-admission",
            "--key-label",
            "wrfcoin-mainnet-bond-admission",
            "--out",
            bond_out.to_str().unwrap(),
        ])
        .output()
        .expect("run wrfcoin");
    assert!(!output.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("--features hsm"), "unexpected output: {combined}");
    assert!(!bond_out.exists());

    // 3. Mainnet with --key-file -> refused for both commands.
    let output = Command::new(wrfcoin_bin())
        .args([
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &hash_hex,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--key-file",
            key_file.to_str().unwrap(),
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            reg_out.to_str().unwrap(),
        ])
        .output()
        .expect("run wrfcoin");
    assert!(!output.status.success());
    assert!(!reg_out.exists());

    // 4. Fresh 111 consensus verifier round-trip via Transaction::new_station_registration_with_signer.
    let mut state = bootstrap_fresh_111_state(&block, hash_bytes, &hash_hex);
    let pk = PublicKey::from_private_key(&owner);
    let mut payload = StationRegistrationPayload::new(
        station_id.clone(),
        owner_address.clone(),
        46.8,
        -92.1,
        "phone-barometer",
        wrfcoin_shared_protocol::station_registry::DataQualityTier::Unverified,
        wrfcoin_shared_protocol::station_registry::ContributionProvenanceClass::Real,
    )
    .with_expected_nonce(0);
    let ownership_msg = station_ownership_message_with_domain("111", "mainnet", &station_id, &owner_address);
    payload.owner_pubkey = Some(pk.to_hex());
    payload.owner_signature = Some(owner.sign(&ownership_msg).to_hex());

    #[derive(Debug)]
    struct LocalSigner(PrivateKey, wrfcoin_shared_protocol::crypto::signer::SignerProvenance);
    impl wrfcoin_shared_protocol::crypto::signer::BlockSigner for LocalSigner {
        fn sign(&self, bytes: &[u8]) -> anyhow::Result<wrfcoin_shared_protocol::crypto::signature::Signature> {
            Ok(self.0.sign(bytes))
        }
        fn public_key(&self) -> PublicKey {
            PublicKey::from_private_key(&self.0)
        }
        fn provenance(&self) -> &wrfcoin_shared_protocol::crypto::signer::SignerProvenance {
            &self.1
        }
    }
    let signer = LocalSigner(
        key(2),
        wrfcoin_shared_protocol::crypto::signer::SignerProvenance::Pkcs11 {
            module_path: "/synthetic/libsofthsm2.so".into(),
            token_label: "wrfcoin-mainnet-registrar".into(),
            key_label: "wrfcoin-mainnet-registrar".into(),
        },
    );
    let tx = Transaction::new_station_registration_with_signer("111", "mainnet", payload, &signer)
        .unwrap();
    let step = tx
        .station_registration_step(2)
        .expect("fresh 111 consensus verifier accepts BlockSigner-signed registration");
    state.apply_transition(step).unwrap();
    assert_eq!(
        state.station_registry.get(&station_id).unwrap().owner_address,
        owner_address
    );
}

#[cfg(feature = "hsm")]
#[test]
fn softhsm2_mainnet_111_registrar_and_bond_admission_round_trip() {
    use wrfcoin_shared_protocol::crypto::signer::enumerate_public_keys;

    let module = std::env::var_os("WRFCOIN_HSM_TEST_MODULE")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            [
                "/usr/lib/softhsm/libsofthsm2.so",
                "/usr/lib/x86_64-linux-gnu/softhsm/libsofthsm2.so",
                "/usr/local/lib/softhsm/libsofthsm2.so",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.exists())
        });
    let Some(module) = module else {
        eprintln!("SoftHSM2 library not installed on this host; skipping live PKCS#11 round-trip");
        return;
    };

    let dir = temp_dir("softhsm2");
    let token_dir = dir.0.join("tokens");
    fs::create_dir_all(&token_dir).unwrap();
    let conf = dir.0.join("softhsm2.conf");
    fs::write(
        &conf,
        format!( // secret-leak-ok: temporary SoftHSM2 token directory path only, no secret material
            "directories.tokendir = {}\nobjectstore.backend = file\nlog.level = ERROR\n",
            token_dir.display()
        ),
    )
    .unwrap();

    // Throwaway test-only SoftHSM2 PINs (never reused outside this temp dir).
    const TEST_SO_PIN: &str = "0102030405";
    const TEST_USER_PIN: &str = "123456";
    const REG_TOKEN: &str = "wrfcoin-mainnet-registrar-test";
    const REG_KEY: &str = "wrfcoin-mainnet-registrar";
    const WRONG_KEY: &str = "wrfcoin-wrong-key";
    const ADMIT_TOKEN: &str = "wrfcoin-mainnet-admit-test";
    const ADMIT_KEY: &str = "wrfcoin-mainnet-bond-admission";

    let run_checked = |prog: &str, args: &[&str]| {
        let out = Command::new(prog)
            .args(args)
            .env("SOFTHSM2_CONF", &conf)
            .output()
            .unwrap_or_else(|e| panic!("failed to run {prog}: {e}"));
        assert!(
            out.status.success(),
            "{prog} {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // Provision registrar token (authorized key + one mismatched key) and admission token.
    run_checked(
        "softhsm2-util",
        &[
            "--init-token",
            "--free",
            "--label",
            REG_TOKEN,
            "--so-pin",
            TEST_SO_PIN,
            "--pin",
            TEST_USER_PIN,
        ],
    );
    run_checked(
        "pkcs11-tool",
        &[
            "--module",
            module.to_str().unwrap(),
            "--login",
            "--pin",
            TEST_USER_PIN,
            "--token-label",
            REG_TOKEN,
            "--keypairgen",
            "--key-type",
            "EC:edwards25519",
            "--label",
            REG_KEY,
            "--id",
            "01",
        ],
    );
    run_checked(
        "pkcs11-tool",
        &[
            "--module",
            module.to_str().unwrap(),
            "--login",
            "--pin",
            TEST_USER_PIN,
            "--token-label",
            REG_TOKEN,
            "--keypairgen",
            "--key-type",
            "EC:edwards25519",
            "--label",
            WRONG_KEY,
            "--id",
            "02",
        ],
    );
    run_checked(
        "softhsm2-util",
        &[
            "--init-token",
            "--free",
            "--label",
            ADMIT_TOKEN,
            "--so-pin",
            TEST_SO_PIN,
            "--pin",
            TEST_USER_PIN,
        ],
    );
    run_checked(
        "pkcs11-tool",
        &[
            "--module",
            module.to_str().unwrap(),
            "--login",
            "--pin",
            TEST_USER_PIN,
            "--token-label",
            ADMIT_TOKEN,
            "--keypairgen",
            "--key-type",
            "EC:edwards25519",
            "--label",
            ADMIT_KEY,
            "--id",
            "03",
        ],
    );

    // SAFETY: dedicated integration test process; SOFTHSM2_CONF points at our temp dir.
    unsafe {
        std::env::set_var("SOFTHSM2_CONF", &conf);
    }
    let discovered = enumerate_public_keys(&module).expect("enumerate SoftHSM2 public keys");
    let find_pub = |tok: &str, label: &str| -> String {
        discovered
            .iter()
            .find(|k| k.token_label == tok && k.object_label == label)
            .unwrap_or_else(|| panic!("missing SoftHSM2 key {tok}/{label} in {discovered:?}"))
            .public_key
            .clone()
    };
    let registrar_pubkey_hex = find_pub(REG_TOKEN, REG_KEY);
    let admission_pubkey_hex = find_pub(ADMIT_TOKEN, ADMIT_KEY);
    let admission_pubkey_bytes: [u8; 32] = hex::decode(&admission_pubkey_hex)
        .unwrap()
        .try_into()
        .unwrap();

    let (block1, hash_bytes, hash_hex) =
        mainnet_block_with_keys(&registrar_pubkey_hex, &admission_pubkey_hex);
    let block_file = dir.0.join("block1.json");
    fs::write(&block_file, serde_json::to_vec_pretty(&block1).unwrap()).unwrap();

    let owner = key(0xE1);
    let (row_file, station_id, owner_address) = write_phone_row(&dir.0, "row.json", &owner, "111");
    let bond_file = write_bond_packet(&dir.0, "bond.json", "111", hash_bytes, admission_pubkey_bytes);
    let soft_key_file = dir.0.join("soft.key");
    write_secret_file(&soft_key_file, key(2).to_hex().as_bytes());

    let run_cli = |args: &[&str], pin_env_name: &str| {
        Command::new(wrfcoin_bin())
            .args(args)
            .env("SOFTHSM2_CONF", &conf)
            .env(pin_env_name, TEST_USER_PIN)
            .output()
            .expect("invoke wrfcoin")
    };

    // --- Negative controls for station registrar-sign ---
    // Wrong token key (does not match block-one station_registrar_keys) -> refused.
    let bad_out = dir.0.join("bad-reg.json");
    let res = run_cli(
        &[
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &hash_hex,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--pkcs11-module",
            module.to_str().unwrap(),
            "--token-label",
            REG_TOKEN,
            "--key-label",
            WRONG_KEY,
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            bad_out.to_str().unwrap(),
        ],
        "WRFCOIN_HSM_PIN",
    );
    assert!(!res.status.success(), "wrong token key must be refused");
    assert!(!bad_out.exists());

    // Wrong block-one hash -> refused.
    let wrong_hash = "cc".repeat(32);
    let res = run_cli(
        &[
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &wrong_hash,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--pkcs11-module",
            module.to_str().unwrap(),
            "--token-label",
            REG_TOKEN,
            "--key-label",
            REG_KEY,
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            bad_out.to_str().unwrap(),
        ],
        "WRFCOIN_HSM_PIN",
    );
    assert!(!res.status.success(), "mismatched genesis hash must be refused");
    assert!(!bad_out.exists());

    // Software --key-file on mainnet -> refused.
    let res = run_cli(
        &[
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &hash_hex,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--key-file",
            soft_key_file.to_str().unwrap(),
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            bad_out.to_str().unwrap(),
        ],
        "WRFCOIN_HSM_PIN",
    );
    assert!(!res.status.success(), "--key-file on mainnet must be refused");
    assert!(!bad_out.exists());

    // Mainnet with any non-111 chain id (including leading-zero and padded forms) -> refused.
    for (i, bad_chain) in ["1", "0111", "112", "007", "111 "].into_iter().enumerate() {
        let (bad_row, _, _) =
            write_phone_row(&dir.0, &format!("row-{i}.json"), &owner, bad_chain);
        let res = run_cli(
            &[
                "station",
                "registrar-sign",
                "--row-file",
                bad_row.to_str().unwrap(),
                "--chain-id",
                bad_chain,
                "--network-id",
                "mainnet",
                "--genesis-hash",
                &hash_hex,
                "--expected-nonce",
                "0",
                "--mainnet-block-one",
                block_file.to_str().unwrap(),
                "--pkcs11-module",
                module.to_str().unwrap(),
                "--token-label",
                REG_TOKEN,
                "--key-label",
                REG_KEY,
                "--submitted-at",
                &NOW.to_string(),
                "--out",
                bad_out.to_str().unwrap(),
            ],
            "WRFCOIN_HSM_PIN",
        );
        assert!(
            !res.status.success(),
            "mainnet with chain_id={bad_chain} must be refused"
        );
        assert!(!bad_out.exists());
    }

    // --- Positive: real SoftHSM2 signs mainnet 111 station registration ---
    // Form A: subcommand --mainnet-block-one + default WRFCOIN_HSM_PIN
    let reg_out_a = dir.0.join("reg-a.json");
    let res = run_cli(
        &[
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &hash_hex,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--pkcs11-module",
            module.to_str().unwrap(),
            "--token-label",
            REG_TOKEN,
            "--key-label",
            REG_KEY,
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            reg_out_a.to_str().unwrap(),
        ],
        "WRFCOIN_HSM_PIN",
    );
    assert!(
        res.status.success(),
        "registrar-sign HSM failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );

    // Form B: top-level --mainnet-block-one + --mainnet-block-hash + custom --pin-env
    let reg_out_b = dir.0.join("reg-b.json");
    let res = run_cli(
        &[
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--mainnet-block-hash",
            &hash_hex,
            "station",
            "registrar-sign",
            "--row-file",
            row_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            &hash_hex,
            "--expected-nonce",
            "0",
            "--pkcs11-module",
            module.to_str().unwrap(),
            "--token-label",
            REG_TOKEN,
            "--key-label",
            REG_KEY,
            "--pin-env",
            "CUSTOM_REGISTRAR_PIN",
            "--submitted-at",
            &NOW.to_string(),
            "--out",
            reg_out_b.to_str().unwrap(),
        ],
        "CUSTOM_REGISTRAR_PIN",
    );
    assert!(
        res.status.success(),
        "registrar-sign HSM (top-level block1 + custom pin-env) failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    assert_eq!(fs::read(&reg_out_a).unwrap(), fs::read(&reg_out_b).unwrap());

    // --- Negative controls for node bond admit ---
    let bad_bond_out = dir.0.join("bad-bond.json");
    let res = run_cli(
        &[
            "node",
            "bond",
            "admit",
            "--transaction-file",
            bond_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--genesis-hash",
            &hash_hex,
            "--pkcs11-module",
            module.to_str().unwrap(),
            "--token-label",
            REG_TOKEN,
            "--key-label",
            WRONG_KEY,
            "--out",
            bad_bond_out.to_str().unwrap(),
        ],
        "WRFCOIN_HSM_PIN",
    );
    assert!(!res.status.success(), "wrong bond admission token key must be refused");
    assert!(!bad_bond_out.exists());

    // --- Positive: real SoftHSM2 signs mainnet 111 bond admission ---
    let bond_out = dir.0.join("admitted.json");
    let res = run_cli(
        &[
            "node",
            "bond",
            "admit",
            "--transaction-file",
            bond_file.to_str().unwrap(),
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--mainnet-block-one",
            block_file.to_str().unwrap(),
            "--genesis-hash",
            &hash_hex,
            "--pkcs11-module",
            module.to_str().unwrap(),
            "--token-label",
            ADMIT_TOKEN,
            "--key-label",
            ADMIT_KEY,
            "--pin-env",
            "CUSTOM_ADMIT_PIN",
            "--out",
            bond_out.to_str().unwrap(),
        ],
        "CUSTOM_ADMIT_PIN",
    );
    assert!(
        res.status.success(),
        "node bond admit HSM failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );

    // --- Fresh 111/mainnet consensus verifier round-trip ---
    let mut state = bootstrap_fresh_111_state(&block1, hash_bytes, &hash_hex);

    // 1. Consensus verifier accepts the SoftHSM2-signed StationRegistration.
    let artifact: Value = serde_json::from_str(&fs::read_to_string(&reg_out_a).unwrap()).unwrap();
    let reg_tx: Transaction = serde_json::from_value(artifact["transactions"][0].clone()).unwrap();
    let step = reg_tx
        .station_registration_step(2)
        .expect("fresh 111 consensus verifier must accept SoftHSM2-signed station registration");
    state
        .apply_transition(step)
        .expect("fresh 111 state must apply SoftHSM2-signed station registration");
    assert_eq!(
        state.station_registry.get(&station_id).unwrap().owner_address,
        owner_address
    );

    // 2. Consensus verifier accepts the SoftHSM2-signed NodeBondLifecycle Deposit.
    let bond_tx: Transaction =
        serde_json::from_slice(&fs::read(&bond_out).unwrap()).unwrap();
    let bond_lifecycle = NodeBondLifecycle::parse(&bond_tx).unwrap();
    let owner_addr: Address = bond_lifecycle.signed.authorization.owner_account;
    state.create_account(owner_addr, Balance::new(u128::from(NODE_BOND_UNITS)));
    state
        .apply_transition(StateTransition::ApplyNodeBondLifecycle {
            payload: bond_lifecycle.clone(),
            block_height: 2,
        })
        .expect("fresh 111 state must apply SoftHSM2-signed bond admission Deposit");
    assert!(
        state
            .node_bond_registry
            .as_ref()
            .unwrap()
            .registrations
            .contains_key(&bond_lifecycle.signed.authorization.deployment_id)
    );
}
