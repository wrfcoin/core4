//! Contract check pinning the real `wrfcoin` binary's `--help` surface and
//! clap argument-shape rules for `node bond admit`, `station registrar-keys` and `station registrar-sign`
//! against the flag sets invoked by the `bond-admission` and
//! `station-registrar` services.
//!
//! Catches flag renames, missing flags, or `requires`/`conflicts_with_all`
//! drift directly against the compiled CLI binary in `CLI test gate`.

use std::process::{Command, Output};

/// Synthetic 64-hex genesis hash for clap argument-shape checks.
const TEST_GENESIS_HASH: &str = "abababababababababababababababababababababababababababababababab"; // pragma: allowlist secret -- synthetic test hash

fn run_raw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wrfcoin"))
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .expect("run wrfcoin binary")
}

fn assert_clap_rejects(args: &[&str], expected_stderr_substring: &str) {
    let out = run_raw(args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "expected clap parse error (exit 2) for {args:?}, got {:?}; stderr={stderr}",
        out.status.code()
    );
    assert!(
        stderr.contains(expected_stderr_substring),
        "expected stderr to mention `{expected_stderr_substring}` for {args:?}; got: {stderr}"
    );
}

fn assert_clap_accepts(args: &[&str]) {
    let out = run_raw(args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(
        out.status.code(),
        Some(2),
        "expected clap to accept {args:?}, but got clap error (exit 2): {stderr}"
    );
}

#[test]
fn bond_admit_help_and_clap_rules_match_service_contract() {
    let help = run_raw(&["node", "bond", "admit", "--help"]);
    assert!(
        help.status.success(),
        "node bond admit --help failed: {}",
        String::from_utf8_lossy(&help.stderr)
    );
    let stdout = String::from_utf8_lossy(&help.stdout);
    for flag in [
        "--transaction-file",
        "--chain-id",
        "--network-id",
        "--genesis-hash",
        "--mainnet-block-one",
        "--key-file",
        "--out",
        "--pkcs11-module",
        "--token-label",
        "--key-label",
        "--pin-env",
    ] {
        assert!(
            stdout.contains(flag),
            "node bond admit --help missing expected flag {flag}:\n{stdout}"
        );
    }

    let req = "/nonexistent/bond-request.json";
    let b1 = "/nonexistent/mainnet-block-one.json";
    let out_file = "/nonexistent/signed-bond.json";
    let key_file = "/nonexistent/bond.key";
    let hsm_mod = "/nonexistent/libsofthsm2.so";

    // Mutual requirement between --genesis-hash and --mainnet-block-one.
    assert_clap_rejects(
        &[
            "node",
            "bond",
            "admit",
            "--transaction-file",
            req,
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            TEST_GENESIS_HASH,
        ],
        "--mainnet-block-one",
    );
    assert_clap_rejects(
        &[
            "node",
            "bond",
            "admit",
            "--transaction-file",
            req,
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--mainnet-block-one",
            b1,
        ],
        "--genesis-hash",
    );
    // --key-file requires --out and conflicts with PKCS#11 HSM flags.
    assert_clap_rejects(
        &[
            "node",
            "bond",
            "admit",
            "--transaction-file",
            req,
            "--chain-id",
            "888",
            "--network-id",
            "testnet",
            "--key-file",
            key_file,
        ],
        "--out",
    );
    assert_clap_rejects(
        &[
            "node",
            "bond",
            "admit",
            "--transaction-file",
            req,
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--mainnet-block-one",
            b1,
            "--genesis-hash",
            TEST_GENESIS_HASH,
            "--key-file",
            key_file,
            "--pkcs11-module",
            hsm_mod,
            "--out",
            out_file,
        ],
        "cannot be used with",
    );

    // Exact flag shapes emitted by bond-admission service must pass clap parsing.
    assert_clap_accepts(&[
        "--json",
        "node",
        "bond",
        "admit",
        "--transaction-file",
        req,
        "--chain-id",
        "111",
        "--network-id",
        "mainnet",
        "--mainnet-block-one",
        b1,
        "--genesis-hash",
        TEST_GENESIS_HASH,
    ]);
    assert_clap_accepts(&[
        "--json",
        "node",
        "bond",
        "admit",
        "--transaction-file",
        req,
        "--chain-id",
        "111",
        "--network-id",
        "mainnet",
        "--mainnet-block-one",
        b1,
        "--genesis-hash",
        TEST_GENESIS_HASH,
        "--pkcs11-module",
        hsm_mod,
        "--token-label",
        "wrfcoin-bond-mainnet",
        "--key-label",
        "bond-admitter-111",
        "--pin-env",
        "WRFCOIN_HSM_PIN",
        "--out",
        out_file,
    ]);
    assert_clap_accepts(&[
        "--json",
        "node",
        "bond",
        "admit",
        "--transaction-file",
        req,
        "--chain-id",
        "888",
        "--network-id",
        "testnet",
    ]);
    assert_clap_accepts(&[
        "--json",
        "node",
        "bond",
        "admit",
        "--transaction-file",
        req,
        "--chain-id",
        "888",
        "--network-id",
        "testnet",
        "--key-file",
        key_file,
        "--out",
        out_file,
    ]);
}

/// The station registrar service runs this first and reads both answers.
#[test]
fn station_registrar_keys_takes_the_arguments_the_service_sends() {
    let governance = "61".repeat(32);
    let run = |chain: [&str; 2], more: &[&str]| {
        let args = [
            &["--json", "station", "registrar-keys", "--chain-id", chain[0], "--network-id", chain[1]][..],
            &["--genesis-hash", TEST_GENESIS_HASH, "--allowlist", &governance],
            more,
        ]
        .concat();
        let out = run_raw(&args);
        assert_eq!(out.status.code(), Some(1), "parsed, then refused: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let testnet = run(["888", "testnet"], &[]);
    assert!(testnet.contains("\"ok\":false") && testnet.contains("pins no station registrar key"), "{testnet}");
    let mainnet = run(["111", "mainnet"], &["--mainnet-block-one", "/nonexistent/block-one.json"]);
    assert!(mainnet.contains("cannot open mainnet block-one file"), "{mainnet}");
}

#[test]
fn station_registrar_sign_help_and_clap_rules_match_service_contract() {
    let help = run_raw(&["station", "registrar-sign", "--help"]);
    assert!(
        help.status.success(),
        "station registrar-sign --help failed: {}",
        String::from_utf8_lossy(&help.stderr)
    );
    let stdout = String::from_utf8_lossy(&help.stdout);
    for flag in [
        "--row-file",
        "--chain-id",
        "--network-id",
        "--genesis-hash",
        "--expected-nonce",
        "--check",
        "--web",
        "--key-file",
        "--allowlist",
        "--mainnet-block-one",
        "--submitted-at",
        "--out",
        "--pkcs11-module",
        "--token-label",
        "--key-label",
        "--pin-env",
    ] {
        assert!(
            stdout.contains(flag),
            "station registrar-sign --help missing expected flag {flag}:\n{stdout}"
        );
    }

    let row = "/nonexistent/row.json";
    let b1 = "/nonexistent/mainnet-block-one.json";
    let out_file = "/nonexistent/signed-row.json";
    let key_file = "/nonexistent/registrar.key";
    let hsm_mod = "/nonexistent/libsofthsm2.so";

    // --check conflicts with key-file, PKCS#11 HSM flags, --submitted-at, and --out.
    for extra in [
        vec!["--pkcs11-module", hsm_mod],
        vec!["--key-file", key_file],
        vec!["--submitted-at", "1800000000"],
        vec!["--out", out_file],
    ] {
        let mut args = vec![
            "station",
            "registrar-sign",
            "--row-file",
            row,
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            TEST_GENESIS_HASH,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            b1,
            "--check",
        ];
        args.extend(extra);
        assert_clap_rejects(&args, "cannot be used with");
    }

    // --key-file conflicts with PKCS#11 HSM flags.
    assert_clap_rejects(
        &[
            "station",
            "registrar-sign",
            "--row-file",
            row,
            "--chain-id",
            "111",
            "--network-id",
            "mainnet",
            "--genesis-hash",
            TEST_GENESIS_HASH,
            "--expected-nonce",
            "0",
            "--mainnet-block-one",
            b1,
            "--submitted-at",
            "1800000000",
            "--key-file",
            key_file,
            "--pkcs11-module",
            hsm_mod,
            "--out",
            out_file,
        ],
        "cannot be used with",
    );

    // Exact flag shapes emitted by station-registrar service must pass clap parsing.
    assert_clap_accepts(&[
        "--json",
        "station",
        "registrar-sign",
        "--row-file",
        row,
        "--chain-id",
        "111",
        "--network-id",
        "mainnet",
        "--genesis-hash",
        TEST_GENESIS_HASH,
        "--expected-nonce",
        "0",
        "--mainnet-block-one",
        b1,
        "--check",
    ]);
    assert_clap_accepts(&[
        "--json",
        "station",
        "registrar-sign",
        "--row-file",
        row,
        "--chain-id",
        "111",
        "--network-id",
        "mainnet",
        "--genesis-hash",
        TEST_GENESIS_HASH,
        "--expected-nonce",
        "0",
        "--mainnet-block-one",
        b1,
        "--submitted-at",
        "1800000000",
        "--pkcs11-module",
        hsm_mod,
        "--token-label",
        "wrfcoin-registrar-mainnet",
        "--key-label",
        "station-registrar-111",
        "--pin-env",
        "WRFCOIN_HSM_PIN",
        "--out",
        out_file,
    ]);
    assert_clap_accepts(&[
        "--json",
        "station",
        "registrar-sign",
        "--row-file",
        row,
        "--chain-id",
        "888",
        "--network-id",
        "testnet",
        "--genesis-hash",
        TEST_GENESIS_HASH,
        "--expected-nonce",
        "0",
        "--check",
    ]);
    assert_clap_accepts(&[
        "--json",
        "station",
        "registrar-sign",
        "--row-file",
        row,
        "--chain-id",
        "888",
        "--network-id",
        "testnet",
        "--genesis-hash",
        TEST_GENESIS_HASH,
        "--expected-nonce",
        "0",
        "--submitted-at",
        "1800000000",
        "--key-file",
        key_file,
        "--out",
        out_file,
    ]);
}

#[test]
fn physical_mainnet_registration_requires_hardware_and_verified_genesis() {
    let help = run_raw(&["station", "build-registration", "--help"]);
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(help.status.success());
    for flag in ["--pkcs11-module", "--token-label", "--key-label", "--governance-key"] {
        assert!(text.contains(flag), "missing {flag}");
    }
    let args = ["station", "build-registration", "--chain-id", "111",
                "--network-id", "mainnet", "--batch", "absent.json", "--out", "unused.json"];
    let hardware = ["--pkcs11-module", "unavailable", "--token-label", "fixture", "--key-label", "fixture"];
    let refused = |extra: &[&str], reason: &str| {
        let out = run_raw(&[&args[..], extra].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(reason), "expected {reason}, got {err}");
        assert!(!err.contains("cannot read batch"));
    };
    refused(&hardware, "--mainnet-block-one");
    refused(&["--governance-key", "absent.key"], "requires PKCS#11");
    assert_clap_rejects(&[&args[..], &hardware, &["--governance-key", "absent.key"]].concat(),
                        "--governance-key");
}
