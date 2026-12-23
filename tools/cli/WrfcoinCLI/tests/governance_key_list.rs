//! Commands that check against the governance keys get the list from
//! `--allowlist` or, away from chain 111, from the variable. The chain comes
//! from the command's own arguments, so every command here runs with the
//! environment naming chain 111.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};

const NOW: &str = "1700000000";

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dir(tag: &str) -> Dir {
    let path = std::env::temp_dir().join(format!("wrfcoin-key-list-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    Dir(path)
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}
fn public(seed: u8) -> String {
    PublicKey::from_private_key(&key(seed)).to_hex()
}
fn write_key(dir: &Path, seed: u8) -> String {
    let path = dir.join(format!("k{seed}.key")); // secret-leak-ok: test; a file name from a throwaway seed number
    std::fs::write(&path, key(seed).to_hex()).unwrap();
    path.display().to_string()
}

const GOVERNANCE: u8 = 0x61;

/// Run on a machine that declares chain 111; `variable` is the governance list
/// it exports, if any. Returns success and everything printed.
fn run(dir: &Path, variable: Option<&str>, args: &[&str]) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrfcoin"));
    command
        .arg("--config")
        .arg(dir.join("cli-config.json"))
        .args(args)
        .env("WRFCOIN_CHAIN_ID", "111")
        .env("WRFCOIN_NETWORK_ID", "mainnet")
        .env_remove("WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS");
    if let Some(list) = variable {
        command.env("WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS", list);
    }
    let out = command.output().expect("run wrfcoin");
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

/// `station recover-file` for one chain; the filing is correct every time.
fn recover(dir: &Path, chain: &str, network: &str, variable: Option<&str>, list: Option<&str>) -> (bool, String, bool) {
    let out = dir.join("filing.json");
    let _ = std::fs::remove_file(&out);
    let owner = PublicKey::from_private_key(&key(0x11)).to_address();
    let (governance, new_owner) = (write_key(dir, GOVERNANCE), write_key(dir, 0x12));
    let out_text = out.display().to_string();
    let mut args = vec![
        "station", "recover-file", "--station-id", "ws-key-list", "--from-owner-address", &owner,
        "--governance-key", &governance, "--new-owner-key", &new_owner, "--nonce", "0", "--chain-id", chain,
        "--network-id", network, "--submitted-at", NOW, "--out", &out_text,
    ];
    if let Some(list) = list {
        args.extend(["--allowlist", list]);
    }
    let (ok, text) = run(dir, variable, &args);
    (ok, text, out.exists())
}

#[test]
fn station_recovery_accepts_its_own_filing_when_the_list_is_named() {
    let dir = dir("recovery");
    let list = public(GOVERNANCE);
    let (ok, text, written) = recover(&dir.0, "888", "testnet", Some(&list), None);
    assert!(ok && written, "the exported list counts away from chain 111: {text}");
    let (ok, text, written) = recover(&dir.0, "888", "testnet", None, Some(&list));
    assert!(ok && written, "so does the named one: {text}");
}

/// The signing itself is tested with a token in `mainnet_hsm_signer_roundtrip`.
#[test]
fn station_recovery_on_chain_111_takes_no_key_file() {
    let dir = dir("recovery-key-file");
    let list = public(GOVERNANCE);
    let (ok, text, written) = recover(&dir.0, "111", "mainnet", None, Some(&list));
    assert!(!ok && !written && text.contains("--governance-key is refused on mainnet"), "{text}");
}

#[test]
fn station_recovery_refuses_without_a_usable_list() {
    let dir = dir("recovery-refused");
    let (list, other) = (public(GOVERNANCE), public(0x62));
    for (chain, network, variable, named, expected) in [
        ("111", "mainnet", Some(list.as_str()), None, "on chain 111 pass --allowlist"),
        ("111", "mainnet", None, Some(""), "no governance allowlist"),
        ("888", "testnet", None, None, "no governance allowlist"),
        ("888", "testnet", Some(list.as_str()), Some(""), "no governance allowlist"),
        ("888", "testnet", Some("61"), None, "not a public key"),
        ("888", "testnet", Some(list.as_str()), Some(other.as_str()), "NotGovernance"),
    ] {
        let (ok, text, written) = recover(&dir.0, chain, network, variable, named);
        assert!(!ok && !written && text.contains(expected), "{chain} {variable:?} {named:?}: {text}");
    }
}

/// Sign an upgrade notice for `chain`, then verify it.
fn verify_notice(dir: &Path, chain: &str, network: &str, variable: Option<&str>, list: Option<&str>) -> (bool, String) {
    let (notice, signed) = (dir.join("notice.json"), dir.join("signed.json"));
    let _ = std::fs::remove_file(&signed);
    let body = json!({
        "notice_id": "", "chain_id": chain, "network_id": network, "activation_height": 25_000,
        "min_protocol_version": 3, "features": [], "release_commit": "ab".repeat(20),
        "image_digests": {}, "issued_at": 1_700_000_000, "expires_at": null,
    });
    std::fs::write(&notice, body.to_string()).unwrap();
    let (notice, signed) = (notice.display().to_string(), signed.display().to_string());
    let governance = write_key(dir, GOVERNANCE);
    let (ok, text) = run(dir, None, &[
        "governance", "upgrade-notice", "sign", "--notice", &notice, "--governance-key", &governance, "--out", &signed,
    ]);
    assert!(ok, "{text}");
    let mut args = vec!["governance", "upgrade-notice", "verify", "--signed", &signed, "--now", "1700000100"];
    if let Some(list) = list {
        args.extend(["--allowlist", list]);
    }
    run(dir, variable, &args)
}

#[test]
fn a_notice_is_verified_against_the_list_that_was_named() {
    let dir = dir("notice");
    let list = public(GOVERNANCE);
    let (ok, text) = verify_notice(&dir.0, "888", "testnet", Some(&list), None);
    assert!(ok, "the exported list counts away from chain 111: {text}");
    let (ok, text) = verify_notice(&dir.0, "111", "mainnet", None, Some(&list));
    assert!(ok, "the named list counts on chain 111: {text}");
    let (ok, text) = verify_notice(&dir.0, "111", "mainnet", Some(&list), None);
    assert!(!ok && text.contains("on chain 111 pass --allowlist"), "{text}");
    let (ok, text) = verify_notice(&dir.0, "111", "mainnet", None, Some(&public(0x62)));
    assert!(!ok && text.contains("not in the governance allowlist"), "{text}");
}

#[test]
fn a_registration_is_checked_against_the_list_that_was_named() {
    let dir = dir("registration");
    let out = dir.0.join("registration.json");
    let owner = PublicKey::from_private_key(&key(0x11)).to_address();
    let (governance, owner_key) = (write_key(&dir.0, GOVERNANCE), write_key(&dir.0, 0x11));
    let out_text = out.display().to_string();
    let args = [
        "station", "build-registration", "--station-id", "ws-key-list", "--owner-address", &owner, "--owner-key",
        &owner_key, "--governance-key", &governance, "--chain-id", "888", "--network-id", "testnet", "--latitude", "46.8",
        "--longitude", "-92.1", "--submitted-at", NOW, "--out", &out_text,
    ];
    let (list, other) = (public(GOVERNANCE), public(0x62));
    let (ok, text) = run(&dir.0, None, &args);
    assert!(!ok && !out.exists() && text.contains("no governance allowlist"), "{text}");
    let (ok, text) = run(&dir.0, Some(&list), &[&args[..], &["--allowlist", &other]].concat());
    assert!(!ok && !out.exists() && text.contains("not in the allowlist"), "the named list wins: {text}");
    let (ok, text) = run(&dir.0, Some(&list), &args);
    assert!(ok && out.exists(), "the exported list counts away from chain 111: {text}");
}
