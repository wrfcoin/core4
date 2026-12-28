//! End-to-end integration tests for mainnet (`111`) PKCS#11 HSM signing of
//! `wrfcoin station registrar-sign` and `wrfcoin node bond admit`, plus
//! fresh-chain consensus round-trip verification, and of the offline
//! governance signing commands (key file or PKCS#11 token).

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

// Each test already owns a unique temporary directory. Do not let
// concurrent CLI runs read a partially written default configuration.
fn test_cli(dir: &Path) -> Command {
    let mut cmd = Command::new(wrfcoin_bin());
    cmd.arg("--config").arg(dir.join("cli-config.json"));
    // The chain identity these commands use comes from their flags and input files.
    cmd.env_remove("WRFCOIN_CHAIN_ID").env_remove("WRFCOIN_NETWORK_ID");
    cmd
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

/// Run the named test again in a child process that declares `111`/`mainnet`,
/// so this process and the tests beside it keep the environment they started
/// with. Returns `true` in the child, where the caller runs its body, and
/// `false` in the parent once the child has passed.
fn run_as_chain_111(test_name: &str) -> bool {
    const CHILD: &str = "WRFCOIN_TEST_CHAIN_111_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let output = Command::new(std::env::current_exe().expect("test binary path"))
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("WRFCOIN_CHAIN_ID", "111")
        .env("WRFCOIN_NETWORK_ID", "mainnet")
        .output()
        .expect("run the test in a child process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // A name that matches nothing also exits with success.
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{test_name} failed in its child process:\n{stdout}\n{stderr}"
    );
    false
}

fn bootstrap_fresh_111_state(block: &Block, hash_bytes: [u8; 32], hash_hex: &str) -> State {
    // The consensus verifier reads the chain identity from the environment, so
    // the calling test must run in its own process: see `run_as_chain_111`.
    assert_eq!(std::env::var("WRFCOIN_CHAIN_ID").as_deref(), Ok("111"));
    assert_eq!(std::env::var("WRFCOIN_NETWORK_ID").as_deref(), Ok("mainnet"));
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
    if !run_as_chain_111("cli_without_hsm_feature_returns_clear_error_and_enforces_mainnet_guards") {
        return;
    }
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
    let output = test_cli(&dir.0)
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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
    let output = test_cli(&dir.0)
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
    let output = test_cli(&dir.0)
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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
    if !run_as_chain_111("softhsm2_mainnet_111_registrar_and_bond_admission_round_trip") {
        return;
    }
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

    // SAFETY: this test runs alone in its child process; SOFTHSM2_CONF points at our temp dir.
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
        test_cli(&dir.0)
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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
                "--allowlist",
                &mainnet_fixture::test_public(1),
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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
            "--allowlist",
            &mainnet_fixture::test_public(1),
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

// ---------------------------------------------------------------------------
// Governance signing commands: key file or PKCS#11 token
// ---------------------------------------------------------------------------

// Synthetic genesis hash shared by the signing and verification fixtures.
fn governance_genesis() -> String {
    hex::encode([0x42_u8; 32])
}

/// The four governance signing commands with valid mainnet (`111`) inputs,
/// without signer options and `--out`.
fn governance_commands(dir: &Path) -> Vec<(&'static str, Vec<String>)> {
    let write = |name: &str, value: serde_json::Value| {
        let path = dir.join(name);
        fs::write(&path, value.to_string()).unwrap();
        path.to_str().unwrap().to_string()
    };
    let public = |seed: u8| PublicKey::from_private_key(&key(seed));
    let oracles: Vec<String> = (0x71..0x74).map(|seed| public(seed).to_hex()).collect();
    let extension = write("extension.json", json!({
        "chain_id": "111", "network_id": "mainnet", "genesis_hash": governance_genesis(), "sequence": 0,
        "entries": [{"feature": "verify_unit_pricing", "activation_height": 25_000}],
        "version_steps": [], "min_protocol_version": 3, "release_commit": "ab".repeat(20),
    }));
    let change = write("change.json", json!({
        "epoch": 2, "effective_height": 25_000,
        "members": [{
            "producer_id": "producer-a",
            "payout_address": Address::from_public_key(&public(0x74)).to_string(),
            "public_key": public(0x75).as_bytes(),
        }],
    }));
    let notice = write("notice.json", json!({
        "notice_id": "", "chain_id": "111", "network_id": "mainnet", "activation_height": 25_000,
        "min_protocol_version": 3, "features": [], "release_commit": "ab".repeat(20),
        "image_digests": {}, "issued_at": NOW, "expires_at": null,
    }));
    let genesis = write("genesis.json", json!({
        "network_id": "mainnet", "oracle_config": {"authorized_oracles": oracles, "quorum": 2},
    }));
    let bonds = write("bonds.json", json!({ oracles[1].clone(): "cd".repeat(32) }));
    let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    vec![
        ("schedule-extension", args(&[
            "governance", "schedule-extension", "sign", "--extension", &extension,
            "--carrying-height", "21300",
        ])),
        ("producer-set", args(&[
            "governance", "producer-set", "sign", "--change", &change, "--chain-id", "111",
            "--network-id", "mainnet",
        ])),
        ("upgrade-notice", args(&["governance", "upgrade-notice", "sign", "--notice", &notice])),
        ("build-registrations", args(&[
            "oracle", "build-registrations", "--genesis", &genesis, "--chain-id", "111",
            "--activated-at", "1800000000", "--submitted-at", "1800000100", "--payout-bonds", &bonds,
        ])),
    ]
}

fn run_wrfcoin(args: &[String], extra: &[&str], out: &Path, env: &[(&str, &str)]) -> (bool, String) {
    let output = test_cli(out.parent().expect("fixture output directory"))
        .args(args)
        .args(extra)
        .arg("--out")
        .arg(out)
        .env_remove("WRFCOIN_HSM_PIN")
        .envs(env.iter().copied())
        .output()
        .expect("run wrfcoin");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

#[test]
fn governance_commands_need_exactly_one_signer() {
    let dir = temp_dir("gov-signer-choice");
    let key_file = dir.0.join("governance.key");
    write_secret_file(&key_file, key(0x61).to_hex().as_bytes());
    let key_file = key_file.to_str().unwrap();
    for (name, args) in governance_commands(&dir.0) {
        let out = dir.0.join(format!("{name}.out.json"));
        let (ok, text) = run_wrfcoin(&args, &[], &out, &[]);
        assert!(!ok && text.contains("no governance signer"), "{name}, neither: {text}");
        let (ok, text) = run_wrfcoin(
            &args,
            &[
                "--governance-key", key_file, "--pkcs11-module", "/nonexistent/pkcs11.so",
                "--token-label", "token", "--key-label", "key",
            ],
            &out,
            &[],
        );
        assert!(!ok && text.contains("not both"), "{name}, both: {text}");
        assert!(!out.exists(), "{name}: nothing may be written");
    }
}

/// The key file writes exactly what the raw-key library signers produce.
#[test]
fn governance_key_file_output_matches_the_raw_key_signers() {
    use wrfcoin_shared_protocol::consensus::producer_set::{
        ProducerSetChange, ProducerSetChangeEnvelope,
    };
    use wrfcoin_shared_protocol::consensus::producer_set_tx::{
        PRODUCER_SET_SIGNING_VERSION, ProducerSetChangePayload,
    };
    use wrfcoin_shared_protocol::governance::schedule_extension::{
        SignedFeatureScheduleExtension, sign_feature_schedule_extension_with_key,
    };
    use wrfcoin_shared_protocol::governance::upgrade_notice::{
        SignedUpgradeNotice, sign_upgrade_notice_with_key,
    };
    use wrfcoin_shared_protocol::oracle::ceremony::{
        GenesisOracleCeremony, GenesisOracleCeremonyArtifact,
    };

    let dir = temp_dir("gov-key-file");
    let governance = key(0x61);
    let key_file = dir.0.join("governance.key");
    write_secret_file(&key_file, governance.to_hex().as_bytes());
    for (name, args) in governance_commands(&dir.0) {
        let out = dir.0.join(format!("{name}.out.json"));
        let (ok, text) =
            run_wrfcoin(&args, &["--governance-key", key_file.to_str().unwrap()], &out, &[]);
        assert!(ok, "{name}: {text}");
        let written = fs::read_to_string(&out).unwrap();
        let expected = match name {
            "schedule-extension" => {
                let mut signed: SignedFeatureScheduleExtension =
                    serde_json::from_str(&written).unwrap();
                signed.signatures = vec![
                    sign_feature_schedule_extension_with_key(&signed.extension, &governance).unwrap(),
                ];
                serde_json::to_string_pretty(&signed).unwrap()
            },
            "producer-set" => {
                let change: ProducerSetChange =
                    serde_json::from_slice(&fs::read(dir.0.join("change.json")).unwrap()).unwrap();
                let envelope = ProducerSetChangeEnvelope::sign(
                    change,
                    &governance,
                    &ChainIdentity::new("111", "mainnet"),
                    PRODUCER_SET_SIGNING_VERSION,
                );
                serde_json::to_string_pretty(&ProducerSetChangePayload { envelope }).unwrap()
            },
            "upgrade-notice" => {
                let mut signed: SignedUpgradeNotice = serde_json::from_str(&written).unwrap();
                signed.signatures = vec![sign_upgrade_notice_with_key(&signed.notice, &governance)];
                serde_json::to_string_pretty(&signed).unwrap()
            },
            "build-registrations" => {
                let got: GenesisOracleCeremonyArtifact = serde_json::from_str(&written).unwrap();
                let mut want = GenesisOracleCeremony::new(
                    "111",
                    "mainnet",
                    got.oracle_set.clone(),
                    2,
                    got.oracle_set.iter().map(|id| (id.clone(), id.clone())).collect(),
                    1,
                    1_800_000_000,
                    1_800_000_100,
                )
                .unwrap()
                .build_artifact(&governance);
                // The one identity named in bonds.json is signed again with its bond.
                let bonded = PublicKey::from_private_key(&key(0x72)).to_hex();
                for tx in want.transactions.iter_mut() {
                    let payload = tx.parse_oracle_registration().unwrap();
                    if payload.identity != bonded {
                        continue;
                    }
                    let timestamp = tx.timestamp;
                    *tx = Transaction::new_oracle_registration_with_payout_bond_and_domain(
                        "111",
                        "mainnet",
                        payload.oracle_set,
                        payload.oracle_quorum,
                        &payload.identity,
                        &payload.public_key,
                        payload.epoch,
                        payload.activated_at,
                        Some(&"cd".repeat(32)),
                        &governance,
                    );
                    tx.timestamp = timestamp;
                    tx.set_id();
                }
                serde_json::to_string_pretty(&want).unwrap()
            },
            other => panic!("no raw-key route for {other}"),
        };
        assert_eq!(written, format!("{expected}\n"), "{name}");
    }
}

#[cfg(not(feature = "hsm"))]
#[test]
fn governance_pkcs11_options_need_the_hsm_feature() {
    let dir = temp_dir("gov-no-hsm");
    for (name, args) in governance_commands(&dir.0) {
        let out = dir.0.join(format!("{name}.out.json"));
        let (ok, text) = run_wrfcoin(
            &args,
            &[
                "--pkcs11-module", "/usr/lib/softhsm/libsofthsm2.so", "--token-label", "token",
                "--key-label", "key",
            ],
            &out,
            &[],
        );
        assert!(!ok && text.contains("built without --features hsm"), "{name}: {text}");
        assert!(!out.exists(), "{name}: nothing may be written");
    }
}

/// A throwaway SoftHSM2 token holding known test keys. Missing SoftHSM2 is a
/// failure, never a skip: an absent module must not read as a passing run.
#[cfg(feature = "hsm")]
struct GovernanceToken {
    module: String,
    conf: String,
}

#[cfg(feature = "hsm")]
impl GovernanceToken {
    const LABEL: &'static str = "wrfcoin-governance-test";
    const KEY: &'static str = "wrfcoin-governance";
    const OTHER_KEY: &'static str = "wrfcoin-other";
    // Distinctive, so its absence from the output is meaningful.
    const PIN: &'static str = "739158246037";

    /// Import `governance` as [`Self::KEY`] and an unrelated key as
    /// [`Self::OTHER_KEY`].
    fn provision(dir: &Path, governance: &PrivateKey) -> Self {
        use base64::Engine;
        let probed = [
            "/usr/lib/softhsm/libsofthsm2.so",
            "/usr/lib/x86_64-linux-gnu/softhsm/libsofthsm2.so",
            "/usr/local/lib/softhsm/libsofthsm2.so",
        ];
        let module = std::env::var("WRFCOIN_HSM_TEST_MODULE").ok().unwrap_or_else(|| {
            probed
                .iter()
                .find(|p| Path::new(p).exists())
                .unwrap_or_else(|| panic!("SoftHSM2 is required for this test; probed {probed:?}"))
                .to_string()
        });
        let tokens = dir.join("gov-tokens");
        fs::create_dir_all(&tokens).unwrap();
        let conf = dir.join("gov-softhsm2.conf");
        fs::write(
            &conf,
            format!( // secret-leak-ok: temporary SoftHSM2 token directory path only
                "directories.tokendir = {}\nobjectstore.backend = file\nlog.level = ERROR\n",
                tokens.display()
            ),
        )
        .unwrap();
        let token = Self { module, conf: conf.to_str().unwrap().to_string() };
        let util = |args: &[&str]| {
            let out = Command::new("softhsm2-util")
                .args(args)
                .env("SOFTHSM2_CONF", &token.conf)
                .output()
                .expect("run softhsm2-util");
            assert!(
                out.status.success(),
                "softhsm2-util {} failed: {}{}",
                args[0],
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        util(&[
            "--init-token", "--free", "--label", Self::LABEL, "--so-pin", "0102030405", "--pin",
            Self::PIN,
        ]);
        for (id, label, private) in
            [("01", Self::KEY, governance.clone()), ("02", Self::OTHER_KEY, key(0x62))]
        {
            // PKCS#8 wrapping of a raw ed25519 seed (RFC 8410).
            let mut der = hex::decode("302e020100300506032b657004220420").unwrap();
            der.extend(hex::decode(private.to_hex()).unwrap());
            let pem = format!( // secret-leak-ok: fixed all-one-byte test seed in a temp file
                "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", // pragma: allowlist secret
                base64::engine::general_purpose::STANDARD.encode(der)
            );
            let file = dir.join(format!("import-{id}.pem"));
            write_secret_file(&file, pem.as_bytes());
            util(&[
                "--import", file.to_str().unwrap(), "--token", Self::LABEL, "--label", label, "--id",
                id, "--pin", Self::PIN,
            ]);
        }
        token
    }

    fn options<'a>(&'a self, token: &'a str, label: &'a str) -> Vec<&'a str> {
        vec!["--pkcs11-module", &self.module, "--token-label", token, "--key-label", label]
    }

    fn env<'a>(&'a self, pin_env: &'a str, pin: &'a str) -> Vec<(&'a str, &'a str)> {
        vec![("SOFTHSM2_CONF", &self.conf), (pin_env, pin)]
    }
}

/// One key, two ways to hold it: the token and the key file write the same
/// bytes for chain `111`, and the PIN shows up nowhere.
#[cfg(feature = "hsm")]
#[test]
fn softhsm2_governance_signatures_equal_the_key_files() {
    let dir = temp_dir("gov-softhsm2");
    let governance = key(0x61);
    let public = PublicKey::from_private_key(&governance).to_hex();
    let token = GovernanceToken::provision(&dir.0, &governance);
    let key_file = dir.0.join("governance.key");
    write_secret_file(&key_file, governance.to_hex().as_bytes());

    for (name, args) in governance_commands(&dir.0) {
        let by_file = dir.0.join(format!("{name}.file.json"));
        let (ok, text) =
            run_wrfcoin(&args, &["--governance-key", key_file.to_str().unwrap()], &by_file, &[]);
        assert!(ok, "{name}, key file: {text}");

        let by_token = dir.0.join(format!("{name}.token.json"));
        let mut options = token.options(GovernanceToken::LABEL, GovernanceToken::KEY);
        options.extend(["--expected-pubkey", &public, "--pin-env", "GOVERNANCE_TEST_PIN"]);
        let env = token.env("GOVERNANCE_TEST_PIN", GovernanceToken::PIN);
        let (ok, text) = run_wrfcoin(&args, &options, &by_token, &env);
        assert!(ok, "{name}, token: {text}");
        assert!(!text.contains(GovernanceToken::PIN), "{name}: PIN in the output");

        let written = fs::read_to_string(&by_token).unwrap();
        assert_eq!(fs::read_to_string(&by_file).unwrap(), written, "{name}");
        assert!(!written.contains(GovernanceToken::PIN), "{name}: PIN in the artifact");
    }

    // The artifacts verify for chain "111", and the id is text: "0111" is
    // another chain.
    let verify = |args: &[&str]| {
        test_cli(&dir.0).args(args).output().expect("run wrfcoin").status.success()
    };
    let path = |name: &str| dir.0.join(name).to_str().unwrap().to_string();
    let (extension, change, notice, registrations) = (
        path("schedule-extension.token.json"),
        path("producer-set.token.json"),
        path("upgrade-notice.token.json"),
        path("build-registrations.token.json"),
    );
    for (chain, want) in [("111", true), ("0111", false), ("888", false)] {
        assert_eq!(want, verify(&[
            "governance", "schedule-extension", "verify", "--signed", &extension, "--genesis-hash",
            &governance_genesis(), "--chain-id", chain, "--network-id", "mainnet", "--allowlist", &public,
        ]), "schedule-extension on {chain}");
        assert_eq!(want, verify(&[
            "governance", "producer-set", "verify", "--signed", &change, "--chain-id", chain,
            "--network-id", "mainnet",
        ]), "producer-set on {chain}");
        assert_eq!(want, verify(&[
            "governance", "upgrade-notice", "verify", "--signed", &notice, "--chain-id", chain,
            "--network-id", "mainnet", "--allowlist", &public,
        ]), "upgrade-notice on {chain}");
    }
    assert!(verify(&["oracle", "verify-registrations", "--artifact", &registrations]));
    let artifact: Value = serde_json::from_slice(&fs::read(&registrations).unwrap()).unwrap();
    assert_eq!(artifact["chain_id"], json!("111"));
}

/// A token that cannot sign as asked is an error: nothing is written, and no
/// other key is used instead.
#[cfg(feature = "hsm")]
#[test]
fn softhsm2_governance_signing_refuses_the_wrong_token_key_or_input() {
    let dir = temp_dir("gov-softhsm2-refuse");
    let governance = key(0x61);
    let public = PublicKey::from_private_key(&governance).to_hex();
    let token = GovernanceToken::provision(&dir.0, &governance);
    let pin = token.env("WRFCOIN_HSM_PIN", GovernanceToken::PIN);
    let good = token.options(GovernanceToken::LABEL, GovernanceToken::KEY);

    for (name, args) in governance_commands(&dir.0) {
        let out = dir.0.join(format!("{name}.out.json"));
        let refuse = |case: &str, options: &[&str], env: &[(&str, &str)], want: &str| {
            let (ok, text) = run_wrfcoin(&args, options, &out, env);
            assert!(!ok && text.contains(want), "{name}, {case}: {text}");
            assert!(!text.contains(GovernanceToken::PIN), "{name}, {case}: PIN in the output");
            assert!(!out.exists(), "{name}, {case}: nothing may be written");
        };
        refuse(
            "wrong token",
            &token.options("no-such-token", GovernanceToken::KEY),
            &pin,
            "no-such-token",
        );
        refuse(
            "wrong key label",
            &token.options(GovernanceToken::LABEL, "no-such-key"),
            &pin,
            "no-such-key",
        );
        let mut other = token.options(GovernanceToken::LABEL, GovernanceToken::OTHER_KEY);
        other.extend(["--expected-pubkey", &public]);
        refuse("another key", &other, &pin, "nothing signed");
        refuse("no PIN", &good, &pin[..1], "WRFCOIN_HSM_PIN is not set");
        let wrong_pin = token.env("WRFCOIN_HSM_PIN", "864209753180");
        refuse("wrong PIN", &good, &wrong_pin, "PIN LOGIN FAILED");
        let mut pin_as_name = good.clone();
        pin_as_name.extend(["--pin-env", GovernanceToken::PIN]);
        refuse("PIN as the variable name", &pin_as_name, &pin, "NAME of an environment variable");
        // A separate public-key label is honoured: it names an object that is
        // not there.
        let mut public_label = good.clone();
        public_label.extend(["--pubkey-label", "no-such-public-key"]);
        refuse("wrong public label", &public_label, &pin, "no-such-public-key");
    }

    // The input checks run for a token exactly as for a key file.
    let commands = governance_commands(&dir.0);
    let tamper = |file: &str, pointer: &str, value: Value| {
        let path = dir.0.join(file);
        let mut body: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        *body.pointer_mut(pointer).unwrap() = value;
        fs::write(&path, body.to_string()).unwrap();
    };
    let out = dir.0.join("policy.out.json");
    for (command, file, pointer, value, want) in [
        (0, "extension.json", "/entries/0/feature", json!("no_such_feature"), "no_such_feature"),
        (
            0,
            "extension.json",
            "/entries/0/feature",
            json!("reference_sea_level_pressure"),
            "is held",
        ),
        (2, "notice.json", "/chain_id", json!(""), "must name chain_id"),
        (3, "genesis.json", "/oracle_config/quorum", json!(9), "ceremony inputs rejected"),
    ] {
        tamper(file, pointer, value);
        let (ok, text) = run_wrfcoin(&commands[command].1, &good, &out, &pin);
        assert!(!ok && text.contains(want), "{}: {text}", commands[command].0);
        assert!(!out.exists());
    }
}

/// `station recover-file` on chain 111: signed by the token that holds the
/// governance key named in block one, or not at all.
#[cfg(feature = "hsm")]
#[test]
fn softhsm2_station_recovery_signs_with_the_governance_token_only() {
    use wrfcoin_shared_protocol::blockchain::station_owner::StationOwnerRecoveryFilingPayload;
    use wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_GOVERNANCE_KEYS_KEY;

    let dir = temp_dir("recovery-softhsm2");
    let governance = key(0x61);
    let public = PublicKey::from_private_key(&governance).to_hex();
    let token = GovernanceToken::provision(&dir.0, &governance);
    let pin = token.env("GOVERNANCE_TEST_PIN", GovernanceToken::PIN);
    let block_one = |name: &str, governance_key: &str| {
        let mut block = mainnet_fixture::genesis();
        block.metadata.insert(GENESIS_GOVERNANCE_KEYS_KEY.into(), governance_key.to_string());
        let id = ChainIdentity::new("111", "mainnet");
        let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&id)).to_hex();
        let path = dir.0.join(name);
        fs::write(&path, serde_json::to_vec_pretty(&block).unwrap()).unwrap();
        (path.to_str().unwrap().to_string(), hash)
    };
    let (block1, hash) = block_one("block1.json", &public);
    // A chain whose governance key is another one.
    let other_public = PublicKey::from_private_key(&key(0x62)).to_hex();
    let (other_block1, other_hash) = block_one("other-block1.json", &other_public);

    let (owner, claimant) = (key(0x11), key(0x12));
    let from = PublicKey::from_private_key(&owner).to_address();
    let claimant_key = dir.0.join("claimant.key");
    write_secret_file(&claimant_key, claimant.to_hex().as_bytes());
    let governance_file = dir.0.join("governance.key");
    write_secret_file(&governance_file, governance.to_hex().as_bytes());
    // The claimant signs on their own machine and sends back two public values.
    let accept = |chain: &str, network: &str| {
        let out = test_cli(&dir.0)
            .args([
                "--output", "json", "station", "recover-accept", "--station-id", "ws-recovery",
                "--from-owner-address", &from, "--new-owner-key", claimant_key.to_str().unwrap(),
                "--nonce", "3", "--chain-id", chain, "--network-id", network,
            ])
            .output()
            .expect("run wrfcoin");
        let answer: Value = serde_json::from_slice(&out.stdout).expect("JSON envelope");
        let field = |name: &str| answer["data"][name].as_str().unwrap().to_string();
        (field("to_pubkey"), field("to_owner_signature"))
    };
    let base = |chain: &str, network: &str| -> Vec<String> {
        let (to_pubkey, signature) = accept(chain, network);
        [
            "station", "recover-file", "--station-id", "ws-recovery", "--from-owner-address", &from,
            "--to-pubkey", &to_pubkey, "--to-owner-signature", &signature, "--nonce", "3", "--chain-id",
            chain, "--network-id", network, "--submitted-at", "1800000000",
        ]
        .map(str::to_string)
        .to_vec()
    };
    let good = token.options(GovernanceToken::LABEL, GovernanceToken::KEY);
    let with = |options: &[&str], more: &[&str]| -> Vec<String> {
        [options, &["--pin-env", "GOVERNANCE_TEST_PIN"], more].concat().iter().map(|s| s.to_string()).collect()
    };
    let run = |args: &[String], extra: &[String], out: &Path, env: &[(&str, &str)]| {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let result = run_wrfcoin(args, &extra, out, env);
        assert!(!result.1.contains(GovernanceToken::PIN), "PIN in the output");
        result
    };

    let mainnet = base("111", "mainnet");
    let pins = ["--mainnet-block-one", &block1, "--genesis-hash", &hash, "--allowlist", &public];
    let out = dir.0.join("filing.json");
    let (ok, text) = run(&mainnet, &with(&good, &pins), &out, &pin);
    assert!(ok, "{text}");
    let artifact: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    assert_eq!((&artifact["chain_id"], &artifact["network_id"]), (&json!("111"), &json!("mainnet")));
    let tx: Transaction = serde_json::from_value(artifact["transactions"][0].clone()).unwrap();
    let filing: StationOwnerRecoveryFilingPayload = serde_json::from_str(tx.data.as_deref().unwrap()).unwrap();
    let list = [public.clone()];
    filing.verify_stateless_with_governance_keys("111", "mainnet", &list).unwrap();
    assert!(filing.verify_stateless_with_governance_keys("888", "testnet", &list).is_err());

    // Off chain 111 a key file and the token write the same artifact.
    let testnet = base("888", "testnet");
    let (by_file, by_token) = (dir.0.join("file.json"), dir.0.join("token.json"));
    let file_options =
        ["--governance-key", governance_file.to_str().unwrap(), "--allowlist", &public].map(str::to_string);
    let (ok, text) = run(&testnet, &file_options, &by_file, &[]);
    assert!(ok, "{text}");
    let (ok, text) = run(&testnet, &with(&good, &["--allowlist", &public]), &by_token, &pin);
    assert!(ok, "{text}");
    assert_eq!(fs::read_to_string(&by_file).unwrap(), fs::read_to_string(&by_token).unwrap());

    // Everything else is refused and writes nothing.
    let refused = dir.0.join("refused.json");
    let refuse = |case: &str, extra: &[String], env: &[(&str, &str)], want: &str| {
        let (ok, text) = run(&mainnet, extra, &refused, env);
        assert!(!ok && text.contains(want), "{case}: {text}");
        assert!(!refused.exists(), "{case}: nothing may be written");
    };
    let mut key_file = file_options.to_vec();
    key_file.extend(["--mainnet-block-one", &block1, "--genesis-hash", &hash].map(str::to_string));
    refuse("key file", &key_file, &[], "--governance-key is refused on mainnet");
    refuse("no block one", &with(&good, &["--allowlist", &public]), &pin, "verified block-one file");
    refuse(
        "no hash",
        &with(&good, &["--mainnet-block-one", &block1, "--allowlist", &public]),
        &pin,
        "--genesis-hash is required",
    );
    refuse(
        "another chain's hash",
        &with(&good, &["--mainnet-block-one", &block1, "--genesis-hash", &other_hash, "--allowlist", &public]),
        &pin,
        "does not match",
    );
    refuse("no list", &with(&good, &pins[..4]), &pin, "on chain 111 pass --allowlist");
    refuse(
        "the list misses the block-one key",
        &with(&good, &["--mainnet-block-one", &block1, "--genesis-hash", &hash, "--allowlist", &other_public]),
        &pin,
        "does not name the governance key in block one",
    );
    refuse(
        "a token key block one does not name",
        &with(&good, &["--mainnet-block-one", &other_block1, "--genesis-hash", &other_hash, "--allowlist", &format!("{public},{other_public}")]),
        &pin,
        "is not the governance key in block one",
    );
    let other_key = token.options(GovernanceToken::LABEL, GovernanceToken::OTHER_KEY);
    refuse("another key on the token", &with(&other_key, &pins), &pin, "is not the governance key in block one");
    refuse("no PIN", &with(&good, &pins), &pin[..1], "GOVERNANCE_TEST_PIN is not set");
    let wrong_pin = token.env("GOVERNANCE_TEST_PIN", "864209753180");
    refuse("wrong PIN", &with(&good, &pins), &wrong_pin, "PIN LOGIN FAILED");

    // The claimant's key file has no place on a chain 111 machine.
    let position = mainnet.iter().position(|arg| arg == "--to-pubkey").unwrap();
    let mut owner_file = mainnet.clone();
    owner_file.splice(position..position + 4, ["--new-owner-key", claimant_key.to_str().unwrap()].map(str::to_string));
    let (ok, text) = run(&owner_file, &with(&good, &pins), &refused, &pin);
    assert!(!ok && text.contains("never their key file on mainnet") && !refused.exists(), "{text}");
}
