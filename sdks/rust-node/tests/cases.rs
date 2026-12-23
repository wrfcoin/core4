//! `contract-fixtures/node-kit-cases.json`: the refusals every kit shares.
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{CONTRIBUTOR, MockNode, Reply, Request, captured, fixture};
use serde_json::{Value, json};
use wrfcoin_node_sdk::{
    Account, Error, Network, Settlement, SignedTransfer, Transfer, WrfcoinNode, format_wrf,
    parse_wrf, sign_transfer,
};

fn network() -> Network {
    Network {
        chain_id: "777".into(),
        network_id: "testnet".into(),
        genesis_hash: None,
    }
}

fn cases(name: &str) -> Value {
    fixture("node-kit-cases.json")[name].clone()
}

fn list(value: &Value) -> &Vec<Value> {
    let list = value.as_array().unwrap();
    assert!(!list.is_empty());
    list
}

fn texts(value: &Value) -> Vec<String> {
    let text = |item: &Value| item.as_str().unwrap().to_owned();
    list(value).iter().map(text).collect()
}

fn vector(key: &str) -> Value {
    fixture("transparent-transfer-auth-vector-777.json")["case"][key].clone()
}

fn address(key: &str) -> String {
    vector(key).as_str().unwrap().to_owned()
}

fn sign(amount: u64, nonce: u64, height: Option<u64>) -> Result<SignedTransfer, Error> {
    let signer = fixture("transparent-transfer-auth-vector-777.json")["signer"].clone();
    let phrase = signer["mnemonic"].as_str().unwrap();
    let account = Account::from_recovery_phrase(phrase, "").unwrap();
    let transfer = Transfer {
        network: network(),
        from: address("from"),
        to: address("to"),
        amount,
        nonce,
    };
    sign_transfer(&transfer, &account, None, height)
}

fn client(mock: &MockNode, token: &str) -> WrfcoinNode {
    WrfcoinNode::new(network(), &mock.base_url, Some(token)).unwrap()
}

fn quote_with(
    change: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> Result<u64, Error> {
    let mock = MockNode::with(change);
    let quote = client(&mock, CONTRIBUTOR).quote(&address("from"), &address("to"), 1);
    quote.map(|quote| quote.transfer.nonce)
}

#[test]
fn a_token_that_cannot_be_a_header_is_refused_and_never_repeated() {
    let tokens = cases("tokens");
    for token in texts(&tokens["accepted"]) {
        WrfcoinNode::new(network(), "http://127.0.0.1:8556", Some(&token)).unwrap();
    }
    for token in texts(&tokens["refused"]) {
        let refused = WrfcoinNode::new(network(), "http://127.0.0.1:8556", Some(&token));
        let shown = refused.err().expect("refused").to_string();
        let start = token.trim().split([' ', '\0', '\r']).next().unwrap();
        assert!(start.is_empty() || !shown.contains(start), "{shown}");
    }
}

#[test]
fn no_error_of_a_refused_or_failed_request_holds_the_token() {
    let token = ["mock", "token-never-shown"].join("-");
    let from = address("from");
    let dropping = MockNode::with(|_| Some(Reply::Drop));
    let node = client(&dropping, &token);
    let errors = [
        node.account(&from).unwrap_err(),
        node.submit(&sign(5, 7, None).unwrap()).unwrap_err(),
        client(&MockNode::start(), &token)
            .account(&from)
            .unwrap_err(),
    ];
    for error in errors {
        assert!(!format!("{error} {error:?}").contains(&token));
    }
}

#[test]
fn addresses_https_or_this_computer_with_a_token_never_a_login() {
    let urls = cases("base_urls");
    let new = |url: &str, token| WrfcoinNode::new(network(), url, token);
    for url in texts(&urls["accepted_with_token"]) {
        new(&url, Some("mock")).unwrap();
    }
    for url in texts(&urls["refused_with_token"]) {
        assert!(new(&url, Some("mock")).is_err(), "{url}");
        new(&url, None).unwrap();
    }
    for url in texts(&urls["refused_always"]) {
        assert!(new(&url, None).is_err(), "{url}");
    }
    let part = |key: &str| urls["login_parts"][key].as_str().unwrap();
    let (scheme, user, word, host) = (part("scheme"), part("user"), part("word"), part("host"));
    for login in [format!("{user}:{word}"), user.into(), format!(":{word}")] {
        for rest in [format!("@{host}"), "@".into(), String::new()] {
            if rest.is_empty() && login == user {
                continue; // a plain host name
            }
            let shown = new(&[scheme, &login, &rest].concat(), None).err();
            let shown = shown.expect("refused").to_string();
            assert!(!shown.contains(user) && !shown.contains(word), "{shown}");
        }
    }
}

#[test]
fn amounts_are_exact_up_to_64_bits() {
    let amounts = cases("wrf_amounts");
    for pair in list(&amounts["accepted"]) {
        let [text, units] = texts(pair).try_into().unwrap();
        let units: u64 = units.parse().unwrap();
        assert_eq!(parse_wrf(&text).unwrap(), units);
        assert_eq!(parse_wrf(&format_wrf(units)).unwrap(), units);
    }
    for text in texts(&amounts["refused"]) {
        assert!(parse_wrf(&text).is_err(), "{text}");
    }
    let amounts = cases("transfer_amounts");
    for units in texts(&amounts["accepted"]) {
        let mock = MockNode::start();
        let signed = sign(units.parse().unwrap(), 7, Some(5)).unwrap();
        let saved = serde_json::to_string(&signed).unwrap();
        assert!(
            saved.contains(&format!("\"amount\":\"{units}\"")),
            "{saved}"
        );
        assert_eq!(
            serde_json::from_str::<SignedTransfer>(&saved).unwrap(),
            signed
        );
        client(&mock, CONTRIBUTOR).submit(&signed).unwrap();
        assert_eq!(mock.requests()[0].body["amount"].to_string(), units);
    }
    for units in texts(&amounts["refused"]) {
        // What does not fit in the type cannot be asked for.
        assert!(
            units
                .parse()
                .ok()
                .is_none_or(|units| sign(units, 7, None).is_err())
        );
    }
}

#[test]
fn a_number_the_node_leaves_out_is_an_error_not_0() {
    let quote = |field: &'static str, value: Option<Value>| {
        quote_with(move |request| {
            let (mut account, mut info) = (
                captured("account")["body"].clone(),
                captured("network info")["body"].clone(),
            );
            let (holder, key) = match field {
                "fee" => (&mut info["transfer_fee"], "base_units"),
                _ => (&mut account["data"], field),
            };
            match &value {
                Some(value) => holder[key] = value.clone(),
                None => drop(holder.as_object_mut().unwrap().remove(key).unwrap()),
            }
            match request.path.as_str() {
                "/network/info" => Some(Reply::Json(200, info)),
                path if path == format!("/addresses/{}", address("from")) => {
                    Some(Reply::Json(200, account))
                },
                _ => None,
            }
        })
    };
    let integers = cases("node_integers");
    for text in texts(&integers["accepted"]) {
        assert_eq!(quote("nonce", Some(json!(text))).unwrap().to_string(), text);
    }
    for field in ["nonce", "spendable_balance", "fee"] {
        for value in list(&integers["refused"])
            .iter()
            .cloned()
            .map(Some)
            .chain([None])
        {
            let refused = quote(field, value.clone());
            assert!(
                matches!(refused, Err(Error::Transport(_))),
                "{field} {value:?} {refused:?}"
            );
        }
    }
}

#[test]
fn only_the_nodes_own_refusal_is_a_refusal() {
    let answers = cases("submit_answers");
    let refused = list(&answers["refused"])
        .iter()
        .map(|answer| (true, answer.clone()));
    let uncertain = list(&answers["uncertain"])
        .iter()
        .map(|answer| (false, answer.clone()));
    for (refused, answer) in refused.chain(uncertain).chain([(false, Value::Null)]) {
        let reply = answer.clone();
        let mock = MockNode::with(move |request| {
            (request.method == "POST").then(|| match (reply["status"].as_u64(), &reply["body"]) {
                (None, _) => Reply::Drop,
                (Some(status), Value::String(text)) => Reply::Text(status, text.clone()),
                (Some(status), body) => Reply::Json(status, body.clone()),
            })
        });
        let signed = sign(5, 7, None).unwrap();
        match client(&mock, CONTRIBUTOR).submit(&signed).unwrap_err() {
            Error::Api { code, .. } if refused => {
                assert_eq!(code, answer["body"]["error"]["code"].as_str().unwrap());
            },
            Error::SubmitUncertain { signed: kept, .. } if !refused => assert_eq!(*kept, signed),
            other => panic!("refused {refused} {answer}: {other:?}"),
        }
        assert_eq!(mock.requests().len(), 1);
    }
}

/// The shared cases leave fields out; here only the one field is wrong.
#[test]
fn a_complete_answer_must_still_say_accepted_and_name_the_transaction() {
    for (key, value) in [("accepted", json!(false)), ("tx_id", json!(""))] {
        let mut body = captured("transfer")["body"].clone();
        body["data"][key] = value;
        let mock = MockNode::with(move |_| Some(Reply::Json(202, body.clone())));
        let sent = client(&mock, CONTRIBUTOR).submit(&sign(5, 7, None).unwrap());
        assert!(matches!(sent, Err(Error::SubmitUncertain { .. })), "{key}");
    }
}

#[test]
fn replaced_only_when_the_history_accounts_for_every_used_number() {
    let settle = cases("settle");
    let number = |key: &str| settle[key].as_str().unwrap().parse().unwrap();
    for case in list(&settle["cases"]) {
        let (reads, case_) = (AtomicUsize::new(0), case.clone());
        let place = |name: &Value| match name.as_str() {
            Some("sender") => json!(address("from")),
            Some("recipient") => json!(address("to")),
            Some("other") => json!(format!("0x{}", "e".repeat(40))),
            _ => Value::Null,
        };
        let mock = MockNode::with(move |request| {
            let account = format!("/addresses/{}", address("from"));
            if request.path == account {
                let mut body = captured("account")["body"].clone();
                body["data"]["nonce"] = case_["account_nonce"].clone();
                return Some(Reply::Json(200, body));
            }
            if !request.path.starts_with(&format!("{account}/transactions")) {
                return None;
            }
            let histories = list(&case_["histories"]);
            let read = reads
                .fetch_add(1, Ordering::SeqCst)
                .min(histories.len() - 1);
            let mut body = captured("address transactions")["body"].clone();
            let example = body["data"]["transactions"][0].clone();
            let row = |row: &Value| {
                let mut full = example.clone();
                full["tx_id"] = row["id"].clone();
                full["tx_type"] = row["type"].clone();
                full["block_height"] = row["block_height"].clone();
                full["from"] = place(&row["from"]);
                full["to"] = place(&row["to"]);
                full["amount_base_units"] = row["amount"].clone();
                full.as_object_mut().unwrap().remove("nonce");
                if let Some(nonce) = row.get("nonce") {
                    full["nonce"] = nonce.clone();
                }
                full
            };
            let rows = histories[read]
                .as_array()
                .unwrap()
                .iter()
                .map(row)
                .collect();
            body["data"]["transactions"] = rows;
            Some(Reply::Json(200, body))
        });
        let height = case["quoted_at_height"].as_u64();
        let signed = sign(number("amount"), number("nonce"), height).unwrap();
        // Only `unclear` waits until the end.
        let limit = if case["expect"] == "unclear" {
            500
        } else {
            20_000
        };
        let (timeout, poll) = (Duration::from_millis(limit), Duration::from_millis(5));
        let result = client(&mock, CONTRIBUTOR).settle(&signed, timeout, poll);
        let state = match result.unwrap() {
            Settlement::Included { .. } => "included",
            Settlement::Replaced => "replaced",
            Settlement::Unclear { .. } => "unclear",
        };
        assert_eq!(state, case["expect"], "{}", case["name"]);
        assert!(mock.requests().iter().all(|r| r.method == "GET"));
        let requests = mock.requests();
        let reads = requests.iter().filter(|r| r.path.contains("/transactions"));
        assert!(reads.count() >= list(&case["histories"]).len());
    }
}

#[test]
fn a_transfer_saved_by_any_kit_is_written_the_same_way_and_settled_here() {
    let whole = |value: &Value| value.as_str().map(|text| text.parse::<u64>().unwrap());
    for case in list(&fixture("node-kit-saved-transfers.json")["cases"]) {
        let (amount, nonce) = (
            whole(&case["amount"]).unwrap(),
            whole(&case["nonce"]).unwrap(),
        );
        let mut signed = sign(amount, nonce, case["quoted_at_height"].as_u64()).unwrap();
        signed.fee = whole(&case["fee"]);
        let saved_by = case["saved_by"].as_object().unwrap();
        assert_eq!(
            serde_json::to_string(&signed).unwrap(),
            saved_by["rust"].as_str().unwrap()
        );
        assert_eq!(saved_by.len(), 3);
        for (kit, text) in saved_by {
            let (posts, text_amount) = (AtomicUsize::new(0), case["amount"].clone());
            let mock = MockNode::with(move |request| {
                if request.method == "POST" {
                    posts.fetch_add(1, Ordering::SeqCst); // the mock checks the signature
                    return None;
                }
                if request.path == format!("/addresses/{}", address("from")) {
                    let mut body = captured("account")["body"].clone();
                    let used = nonce + posts.load(Ordering::SeqCst) as u64;
                    body["data"]["nonce"] = json!(used.to_string());
                    return Some(Reply::Json(200, body));
                }
                request.path.contains("/transactions?").then(|| {
                    let mut body = captured("address transactions")["body"].clone();
                    let row = &mut body["data"]["transactions"][0];
                    row["block_height"] = json!(101);
                    row["to"] = json!(address("to"));
                    row["amount_base_units"] = text_amount.clone();
                    Reply::Json(200, body)
                })
            });
            let saved: SignedTransfer = serde_json::from_str(text.as_str().unwrap()).unwrap();
            let (timeout, poll) = (Duration::from_secs(5), Duration::from_millis(1));
            let result = client(&mock, CONTRIBUTOR).settle(&saved, timeout, poll);
            let state = match result.unwrap() {
                Settlement::Included { .. } => "included",
                Settlement::Replaced => "replaced",
                Settlement::Unclear { .. } => "unclear",
            };
            assert_eq!(state, case["settles_as"], "saved by {kit}");
            let requests = mock.requests();
            let posts: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
            let expected: Value = serde_json::from_str(case["post"].as_str().unwrap()).unwrap();
            assert_eq!(posts.len(), 1, "saved by {kit}");
            assert_eq!(posts[0].body, expected, "saved by {kit}");
        }
    }
}

#[test]
fn a_height_that_is_no_height_is_refused() {
    for height in list(&cases("settle")["refused_heights"]) {
        let mut info = captured("network info")["body"].clone();
        info["chain_height"] = height.clone();
        let refused = quote_with(move |request| {
            (request.path == "/network/info").then(|| Reply::Json(200, info.clone()))
        });
        assert!(matches!(refused, Err(Error::Transport(_))), "{height}");
        let mut saved = serde_json::to_value(sign(5, 7, None).unwrap()).unwrap();
        saved["quoted_at_height"] = height.clone();
        assert!(
            serde_json::from_value::<SignedTransfer>(saved).is_err(),
            "{height}"
        );
    }
}

#[test]
fn a_damaged_saved_transfer_is_refused() {
    let good = serde_json::to_value(sign(5, 7, None).unwrap()).unwrap();
    for (key, bad) in [
        ("amount", json!(5)),
        ("amount", json!("05")),
        ("amount", json!("+5")),
        ("nonce", Value::Null),
        ("fee", json!(0)),
        ("auth_signature", Value::Null),
    ] {
        let mut saved = good.clone();
        saved[key] = bad;
        assert!(
            serde_json::from_value::<SignedTransfer>(saved).is_err(),
            "{key}"
        );
    }
    let mut signed = sign(5, 7, None).unwrap();
    signed.to = "x".into();
    let mock = MockNode::start();
    let refused = client(&mock, CONTRIBUTOR).settle(&signed, Duration::ZERO, Duration::ZERO);
    assert!(matches!(refused, Err(Error::InvalidInput(_))));
    assert!(mock.requests().is_empty());
}

#[test]
fn a_redirect_is_followed_by_neither_the_token_nor_the_transfer() {
    let target = MockNode::start();
    for status in list(&cases("submit_answers")["redirects"]) {
        let (status, to) = (status.as_u64().unwrap(), format!("{}/x", target.base_url));
        let source = MockNode::with(move |_| Some(Reply::Redirect(status, to.clone())));
        let node = client(&source, "mock");
        node.account(&address("from")).unwrap_err();
        let sent = node.submit(&sign(5, 7, None).unwrap());
        assert!(
            matches!(sent, Err(Error::SubmitUncertain { .. })),
            "{status} {sent:?}"
        );
        assert_eq!(source.requests().len(), 2);
    }
    assert!(target.requests().is_empty());
}
