mod common;

use common::{fixture, repo_file};
use serde_json::{Value, json};
use wrfcoin_node_sdk::{
    Account, Error, Network, Transfer, WrfcoinNode, address_from_public_key, format_wrf,
    new_recovery_phrase, parse_wrf, sign_transfer, transfer_message,
};

fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("not text: {value}"))
        .to_owned()
}

fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .unwrap_or_else(|| text(value).parse().unwrap())
}

fn transfer(input: &Value) -> Transfer {
    Transfer {
        network: Network {
            chain_id: text(&input["chain_id"]),
            network_id: text(&input["network_id"]),
            genesis_hash: None,
        },
        from: text(&input["from"]),
        to: text(&input["to"]),
        amount: number(&input["amount"]),
        nonce: number(&input["nonce"]),
    }
}

fn vector() -> (Value, Account, Transfer) {
    let vector = fixture("transparent-transfer-auth-vector-777.json");
    let account = Account::from_recovery_phrase(&text(&vector["signer"]["mnemonic"]), "").unwrap();
    let transfer = transfer(&vector["case"]);
    (vector, account, transfer)
}

#[test]
fn cores_golden_transfer_case_gives_the_same_bytes_and_signature() {
    let golden: Value = serde_json::from_str(&repo_file(
        "shared-protocol/tests/fixtures/golden/signing_preimage_v2.json",
    ))
    .unwrap();
    assert_eq!(golden["schema"], "wrfcoin.signing-preimage-v2.golden/4");
    let cases = golden["cases"].as_array().unwrap();
    let case = cases
        .iter()
        .find(|case| case["kind"] == "transparent_transfer_authorization_v2")
        .unwrap();
    let account = Account::from_secret_hex(&text(&case["signer_secret_hex"])).unwrap();
    assert_eq!(account.public_key(), text(&case["signer_public_key_hex"]));
    let message = transfer_message(&transfer(&case["input"])).unwrap();
    assert_eq!(hex::encode(&message), text(&case["preimage_hex"]));
    assert_eq!(account.sign(&message), text(&case["signature_hex"]));
    let tampered = transfer_message(&transfer(&case["tampered_input"])).unwrap();
    assert_ne!(tampered, message);
}

#[test]
fn the_phrase_opens_the_same_account_as_the_wallets() {
    let wallet = fixture("wallet-key-scheme-vector.json");
    let phrase = format!("  {} ", text(&wallet["mnemonic"]).to_uppercase());
    let account = Account::from_recovery_phrase(&phrase, &text(&wallet["passphrase"])).unwrap();
    assert_eq!(
        account.public_key(),
        text(&wallet["ed25519_public_key_hex"])
    );
    assert_eq!(account.address(), text(&wallet["address"]));
    // The vector has no passphrase. This address was computed with Node's own crypto.
    let account = Account::from_recovery_phrase(&phrase, "TREZOR é").unwrap();
    assert_eq!(
        account.address(),
        "0xf52ab505adb4f544ce717125ed6c9a84b5054a8a"
    );
}

#[test]
fn builds_the_body_the_node_test_admits() {
    let (vector, account, transfer) = vector();
    let case = &vector["case"];
    assert_eq!(
        hex::encode(transfer_message(&transfer).unwrap()),
        text(&case["preimage_hex"])
    );
    let signed = sign_transfer(&transfer, &account, None, None).unwrap();
    let expected = json!({
        "from": case["from"],
        "to": case["to"],
        "amount": case["amount"],
        "nonce": number(&case["nonce"]).to_string(),
        "transparent_opt_out": true,
        "auth_pubkey": vector["signer"]["ed25519_public_key_hex"],
        "auth_signature": case["signature_hex"],
    });
    let mock = common::MockNode::start();
    let node = WrfcoinNode::new(transfer.network, &mock.base_url, Some(common::CONTRIBUTOR));
    node.unwrap().submit(&signed).unwrap();
    assert_eq!(mock.requests()[0].body, expected);
}

#[test]
fn a_signature_is_bound_to_its_chain() {
    let (_, _, transfer) = vector();
    let other = Transfer {
        network: Network::testnet_888(),
        ..transfer.clone()
    };
    assert_ne!(
        transfer_message(&other).unwrap(),
        transfer_message(&transfer).unwrap()
    );
}

#[test]
fn the_888_pin_is_the_one_the_windows_node_ships() {
    let conf = repo_file("packaging/windows/chain-888.conf");
    let value = |key: &str| {
        let line = conf
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")));
        line.unwrap().trim().to_owned()
    };
    let expected = Network {
        chain_id: value("WRFCOIN_CHAIN_ID"),
        network_id: value("WRFCOIN_NETWORK_ID"),
        genesis_hash: Some(value("WRFCOIN_GENESIS_HASH")),
    };
    assert_eq!(Network::testnet_888(), expected);
}

#[test]
fn refuses_what_would_sign_something_else_than_meant() {
    let (_, account, good) = vector();
    let upper = format!("0x{}", "A".repeat(40));
    for bad in [
        Transfer {
            amount: 0,
            ..good.clone()
        },
        Transfer {
            to: good.to[2..].to_owned(),
            ..good.clone()
        },
        Transfer {
            to: upper,
            ..good.clone()
        },
        Transfer {
            to: format!("{} ", good.to),
            ..good.clone()
        },
        Transfer {
            from: good.to.clone(),
            ..good.clone()
        },
    ] {
        assert!(
            matches!(
                sign_transfer(&bad, &account, None, None),
                Err(Error::InvalidInput(_))
            ),
            "{bad:?}"
        );
    }
    sign_transfer(&good, &account, None, None).unwrap();
}

#[test]
fn refuses_a_mistyped_phrase_and_shows_no_secret() {
    let wallet = fixture("wallet-key-scheme-vector.json");
    let wrong = text(&wallet["mnemonic"]).replace("about", "abandon");
    assert!(Account::from_recovery_phrase(&wrong, "").is_err());
    let mistyped = Account::from_recovery_phrase("abandon secretword", "").unwrap_err();
    assert!(!mistyped.to_string().contains("secretword"));
    for bad in ["", "00", &"0".repeat(66), &"g".repeat(64)] {
        assert!(Account::from_secret_hex(bad).is_err());
    }

    let phrase = new_recovery_phrase().unwrap();
    assert_eq!(phrase.split(' ').count(), 12);
    assert_ne!(phrase, new_recovery_phrase().unwrap());
    let account = Account::from_recovery_phrase(&phrase, "").unwrap();
    let key: [u8; 32] = hex::decode(account.public_key())
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(account.address(), address_from_public_key(&key));

    let secret = "11".repeat(32);
    let shown = format!("{:?}", Account::from_secret_hex(&secret).unwrap());
    assert!(shown.contains("0x") && !shown.contains(&secret[..16]) && !shown.contains("17, 17"));
}

#[test]
fn amounts_are_exact() {
    assert_eq!(parse_wrf("1.5").unwrap(), 150_000_000);
    assert_eq!(parse_wrf("0.00000001").unwrap(), 1);
    assert_eq!(parse_wrf("21000000").unwrap(), 2_100_000_000_000_000);
    assert_eq!(parse_wrf("184467440737.09551615").unwrap(), u64::MAX);
    for bad in [
        "",
        "1.",
        ".5",
        "1.123456789",
        "-1",
        "+1",
        "1e3",
        "1,5",
        " 1",
        "1.+5",
        "1.2.3",
        "184467440737.09551616",
        "99999999999999999999999",
    ] {
        assert!(parse_wrf(bad).is_err(), "{bad}");
    }
    for text in [
        "0",
        "1",
        "1.5",
        "0.00000001",
        "21000000",
        "184467440737.09551615",
    ] {
        assert_eq!(format_wrf(parse_wrf(text).unwrap()), text);
    }
}
