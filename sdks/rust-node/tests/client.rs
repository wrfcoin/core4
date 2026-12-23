mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{CONTRIBUTOR, MockNode, READER, Reply, captured, fixture};
use serde::Serialize;
use serde_json::{Value, json};
use wrfcoin_node_sdk::{Account, Error, Network, ObservationPage, StatusPage, WrfcoinNode};

fn network() -> Network {
    Network {
        chain_id: "777".into(),
        network_id: "testnet".into(),
        genesis_hash: None,
    }
}

fn client(mock: &MockNode, token: &str) -> WrfcoinNode {
    WrfcoinNode::new(network(), &mock.base_url, Some(token)).unwrap()
}

struct Case {
    account: Account,
    from: String,
    to: String,
    amount: u64,
    signature: String,
}

fn case() -> Case {
    let vector = fixture("transparent-transfer-auth-vector-777.json");
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    Case {
        account: Account::from_recovery_phrase(&text(&vector["signer"]["mnemonic"]), "").unwrap(),
        from: text(&vector["case"]["from"]),
        to: text(&vector["case"]["to"]),
        amount: vector["case"]["amount"].as_u64().unwrap(),
        signature: text(&vector["case"]["signature_hex"]),
    }
}

/// Every field the node sent is in the typed answer, with the same value.
fn same(answer: impl Serialize, expected: &Value) {
    assert_eq!(&serde_json::to_value(answer).unwrap(), expected);
}

fn part(name: &str, from_end: usize) -> String {
    let uri = captured(name)["uri"].as_str().unwrap().to_owned();
    uri.rsplit('/').nth(from_end).unwrap().to_owned()
}

#[test]
fn reads_chain_blocks_and_forecasts_without_a_token() {
    let mock = MockNode::start();
    let node = client(&mock, "");
    same(
        node.network_info().unwrap(),
        &captured("network info")["body"],
    );
    same(node.blocks(2).unwrap(), &captured("blocks")["body"]["data"]);
    assert_eq!(
        mock.requests().last().unwrap().path,
        "/chain/blocks?limit=2"
    );
    same(node.block(2).unwrap(), &captured("block")["body"]["data"]);
    same(
        node.commit_status(&part("commit status", 1)).unwrap(),
        &captured("commit status")["body"],
    );
    same(
        node.forecast_status().unwrap(),
        &captured("forecasts")["body"]["data"],
    );
    let bucket = node.forecast_bucket(&part("forecast bucket", 0)).unwrap();
    same(bucket, &captured("forecast bucket")["body"]["data"]);
    let record = node.forecast_record(&part("forecast record", 0)).unwrap();
    same(record, &captured("forecast record")["body"]["data"]);
    assert!(
        mock.requests()
            .iter()
            .all(|request| request.token.is_none())
    );
}

#[test]
fn reads_accounts_stations_and_observations_with_a_reader_token() {
    let mock = MockNode::start();
    let node = client(&mock, READER);
    same(
        node.account(&case().from).unwrap(),
        &captured("account")["body"]["data"],
    );
    let station = captured("station")["body"].clone();
    let id = station["station_id"].as_str().unwrap();
    same(node.station(id).unwrap(), &station);
    let page = ObservationPage {
        after: Some(1),
        offset: None,
        limit: Some(5),
    };
    same(
        node.observations(id, page).unwrap(),
        &captured("observations")["body"]["data"],
    );
    assert!(
        mock.requests()
            .last()
            .unwrap()
            .path
            .ends_with("/observations?after=1&limit=5")
    );
    let page = StatusPage {
        status: Some("a b&c".into()),
        ..Default::default()
    };
    same(
        node.commit_statuses(page).unwrap(),
        &captured("contribution statuses")["body"],
    );
    assert!(
        mock.requests()
            .last()
            .unwrap()
            .path
            .ends_with("/status?status=a%20b%26c")
    );
    same(
        node.address_transactions(&case().from, 0, 5).unwrap(),
        &captured("address transactions")["body"]["data"],
    );
    let last = mock.requests().last().unwrap().path.clone();
    assert!(last.ends_with("/transactions?offset=0&limit=5"), "{last}");
}

#[test]
fn a_refusal_carries_the_nodes_status_and_code() {
    let mock = MockNode::start();
    let node = client(&mock, "");
    let refused = |error: Error, wanted: u16| match error {
        Error::Api { status, code, .. } if status == wanted => code,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        refused(node.account(&case().from).unwrap_err(), 401),
        "UNAUTHORIZED"
    );
    assert_eq!(refused(node.block(999).unwrap_err(), 404), "NOT_FOUND");
    refused(node.commit_status("none").unwrap_err(), 404);
}

#[test]
fn an_id_cannot_leave_its_place_in_the_path() {
    let mock = MockNode::start();
    let _ = client(&mock, READER).station("a/../b?c#d");
    assert_eq!(
        mock.requests()[0].path,
        "/transactions/station/registrations/a%2F..%2Fb%3Fc%23d"
    );
}

#[test]
fn quote_sign_submit_and_wait_send_no_secret() {
    let mock = MockNode::start();
    let node = client(&mock, CONTRIBUTOR);
    let case = case();
    let quote = node.quote(&case.from, &case.to, case.amount).unwrap();
    let signed = node.sign_quote(&quote, &case.account).unwrap();
    assert_eq!(signed.auth_signature, case.signature);
    let accepted = node.submit(&signed).unwrap();
    same(&accepted, &captured("transfer")["body"]["data"]);
    // The mock serves the first captured status for this id, "pending".
    let (timeout, poll) = (Duration::from_millis(30), Duration::from_millis(10));
    let waited = node.wait_for_inclusion(&accepted.tx_id, timeout, poll);
    assert!(matches!(waited, Err(Error::NotIncludedYet(_))));

    let posts: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|r| r.method == "POST")
        .collect();
    assert_eq!(posts.len(), 1);
    let mut keys: Vec<_> = posts[0].body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    let expected = [
        "amount",
        "auth_pubkey",
        "auth_signature",
        "fee",
        "from",
        "nonce",
        "to",
        "transparent_opt_out",
    ];
    assert_eq!(keys, expected);
}

#[test]
fn wait_for_inclusion_returns_the_block_once_the_node_reports_it() {
    let polls = AtomicUsize::new(0);
    let mock = MockNode::with(move |request| {
        let included =
            request.path.ends_with("/status") && polls.fetch_add(1, Ordering::SeqCst) > 0;
        included.then(|| Reply::Json(200, captured("transaction included")["body"].clone()))
    });
    let tx_id = captured("transfer")["body"]["data"]["tx_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (timeout, poll) = (Duration::from_secs(5), Duration::from_millis(1));
    let status = client(&mock, READER)
        .wait_for_inclusion(&tx_id, timeout, poll)
        .unwrap();
    assert_eq!(status.block_height, Some(3));
    assert_eq!(mock.requests().len(), 2);
}

#[test]
fn a_changed_transfer_is_refused_by_the_node() {
    let mock = MockNode::start();
    let node = client(&mock, CONTRIBUTOR);
    let case = case();
    let quote = node.quote(&case.from, &case.to, case.amount).unwrap();
    let mut signed = node.sign_quote(&quote, &case.account).unwrap();
    signed.amount += 1;
    assert_eq!(
        node.submit(&signed).unwrap_err().code(),
        Some("AUTHORIZATION_INVALID")
    );
}

#[test]
fn another_chain_or_genesis_is_refused_before_the_account_is_read() {
    let case = case();
    for wrong in [
        Network {
            chain_id: "888".into(),
            ..network()
        },
        Network {
            network_id: "mainnet".into(),
            ..network()
        },
        Network {
            genesis_hash: Some("0".repeat(64)),
            ..network()
        },
    ] {
        let mock = MockNode::start();
        let node = WrfcoinNode::new(wrong, &mock.base_url, Some(CONTRIBUTOR)).unwrap();
        let refused = node.quote(&case.from, &case.to, case.amount);
        assert!(
            matches!(refused, Err(Error::WrongNetwork(_))),
            "{refused:?}"
        );
        assert_eq!(mock.requests().len(), 1);
        assert_eq!(mock.requests()[0].path, "/network/info");
    }
    let genesis = captured("network info")["body"]["genesis_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let right = Network {
        genesis_hash: Some(genesis.to_uppercase().replace("0X", "0x")),
        ..network()
    };
    let mock = MockNode::start();
    let node = WrfcoinNode::new(right, &mock.base_url, Some(CONTRIBUTOR)).unwrap();
    node.quote(&case.from, &case.to, case.amount).unwrap();
}

#[test]
fn the_fee_counts_toward_the_spendable_balance() {
    let mock = MockNode::with(|request| {
        (request.path == "/network/info").then(|| {
            let mut info = captured("network info")["body"].clone();
            info["transfer_fee"]["base_units"] = json!("5000");
            Reply::Json(200, info)
        })
    });
    let node = client(&mock, CONTRIBUTOR);
    let case = case();
    let state = captured("account")["body"]["data"].clone();
    let spendable: u64 = state["spendable_balance"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        node.quote(&case.from, &case.to, spendable - 5000)
            .unwrap()
            .fee,
        5000
    );
    for amount in [spendable - 4999, u64::MAX] {
        let refused = node.quote(&case.from, &case.to, amount).unwrap_err();
        assert!(refused.to_string().contains("not enough"), "{refused}");
    }
}
