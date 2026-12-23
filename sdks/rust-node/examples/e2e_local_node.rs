//! A real send on a throwaway chain: starts `launch_api` with an empty data folder and new
//! random keys, and drives it only through the kit.
//!
//!     cargo run --example e2e_local_node -- <path to launch_api> [--slow]
//!
//! Loopback only, no peers. Not part of `cargo test`: it needs a built node.

use std::fs::{self, File};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::json;
use wrfcoin_node_sdk::{
    Account, Error, Network, Quote, Settlement, SignedTransfer, Transfer, WrfcoinNode, parse_wrf,
    sign_transfer,
};

/// Stops the node and removes its folder, also when a check fails.
struct LocalNode {
    child: Child,
    dir: PathBuf,
}

impl Drop for LocalNode {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let log = fs::read_to_string(self.dir.join("node.log")).unwrap_or_default();
            let lines: Vec<_> = log.lines().collect();
            eprintln!("{}", lines[lines.len().saturating_sub(25)..].join("\n"));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Why the outcome of a post is uncertain.
fn uncertain(result: wrfcoin_node_sdk::Result<impl std::fmt::Debug>) -> Error {
    match result {
        Err(Error::SubmitUncertain { cause, .. }) => *cause.expect("a cause"),
        other => panic!("{other:?}"),
    }
}

fn random_hex() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).unwrap();
    hex::encode(bytes)
}

fn main() {
    let binary = std::env::args()
        .nth(1)
        .expect("usage: e2e_local_node <path to launch_api>");
    let binary = fs::canonicalize(binary).unwrap();
    // An identity no real chain uses, so nothing signed here is valid anywhere else.
    let network = Network {
        chain_id: "sdk-e2e".into(),
        network_id: "local".into(),
        genesis_hash: None,
    };
    // Alice produces the blocks, so the block rewards fund her.
    let secrets = [random_hex(), random_hex(), random_hex()];
    let [alice, bob, eve] = secrets
        .each_ref()
        .map(|s| Account::from_secret_hex(s).unwrap());
    let (operator, contributor) = (random_hex(), random_hex());
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base_url = format!("http://127.0.0.1:{port}");
    let dir = std::env::temp_dir().join(format!("wrfcoin-sdk-e2e-{}", &random_hex()[..12]));
    fs::create_dir(&dir).unwrap();
    let log = File::create(dir.join("node.log")).unwrap();
    let producers = json!({"version": 1, "members": [{
        "producer_id": "sdk-e2e",
        "payout_address": alice.address(),
        "public_key": alice.public_key(),
    }]});

    let mut command = Command::new(binary);
    command
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", &dir)
        .env("RUST_LOG", "info")
        .env("WRFCOIN_API_HOST", "127.0.0.1")
        .env("WRFCOIN_API_PORT", port.to_string())
        .env("WRFCOIN_P2P_ENABLED", "false")
        .env("WRFCOIN_DATA_DIR", dir.join("data"))
        .env("ALLOW_UNENCRYPTED_STORAGE", "true")
        .env("WRFCOIN_CHAIN_ID", &network.chain_id)
        .env("WRFCOIN_NETWORK_ID", &network.network_id)
        .env("WRFCOIN_MIN_WORK_FACTOR", "0")
        .env("WRFCOIN_OPERATOR_TOKEN", &operator)
        .env("WRFCOIN_CONTRIBUTOR_TOKEN", &contributor)
        .env("WRFCOIN_PRODUCER_SIGNER_PRIVATE_KEY", &secrets[0])
        .env("WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS", alice.public_key())
        .env("WRFCOIN_GENESIS_PRODUCER_SET", producers.to_string())
        .env("WRFCOIN_GENESIS_ORACLE_SET", "none");
    let child = command.spawn().unwrap();
    let mut local = LocalNode { child, dir };

    // `/blocks/mine` is an operator route. The kit uses no such route.
    let mine = || {
        ureq::post(format!("{base_url}/blocks/mine"))
            .header("authorization", format!("Bearer {operator}"))
            .send_json(json!({"miner_address": alice.address()}))
            .expect("mine a block");
    };
    let node = WrfcoinNode::new(network.clone(), &base_url, Some(&contributor)).unwrap();
    let ready = |local: &mut LocalNode| {
        let mut tries = 0;
        while let Err(error) = node.network_info() {
            tries += 1;
            assert!(
                local.child.try_wait().unwrap().is_none() && tries < 120,
                "{error}"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    };
    ready(&mut local);
    mine();
    let start = node.account(alice.address()).unwrap();
    println!(
        "block 1 mined; sender has {} base units",
        start.spendable_balance
    );

    let amount = parse_wrf("1.5").unwrap();
    let quote = node.quote(alice.address(), bob.address(), amount).unwrap();
    let signed = node.sign_quote(&quote, &alice).unwrap();

    let mut stolen = signed.clone();
    stolen.to = eve.address().to_owned();
    assert_eq!(
        node.submit(&stolen).unwrap_err().code(),
        Some("AUTHORIZATION_INVALID")
    );
    let other = Network {
        chain_id: "888".into(),
        ..network.clone()
    };
    let mut elsewhere: Quote = quote.clone();
    elsewhere.transfer.network = other.clone();
    let elsewhere = node.sign_quote(&elsewhere, &alice).unwrap();
    assert_eq!(
        node.submit(&elsewhere).unwrap_err().code(),
        Some("AUTHORIZATION_INVALID")
    );
    let wrong = WrfcoinNode::new(other, &base_url, Some(&contributor)).unwrap();
    let refused = wrong.quote(alice.address(), bob.address(), amount);
    assert!(matches!(refused, Err(Error::WrongNetwork(_))));
    println!("refused: a changed recipient, a signature for chain 888, a node on another chain");

    let tx_id = node.submit(&signed).unwrap().tx_id;
    assert_eq!(node.transaction_status(&tx_id).unwrap().status, "pending");
    let cause = uncertain(node.submit(&signed));
    assert_eq!(cause.code(), Some("REPLAY_REJECTED"));
    mine();
    let (timeout, poll) = (Duration::from_secs(5), Duration::from_millis(200));
    let status = node.wait_for_inclusion(&tx_id, timeout, poll).unwrap();
    println!(
        "transfer {tx_id} included in block {}",
        status.block_height.unwrap()
    );

    let number = |text: &str| text.parse::<u64>().unwrap();
    let sender = node.account(alice.address()).unwrap();
    let recipient = node.account(bob.address()).unwrap();
    assert_eq!(number(&recipient.spendable_balance), amount);
    // Alice also earned the reward of the block that carried her transfer.
    let reward = number(&sender.earned_balance_total) - number(&start.earned_balance_total);
    assert_eq!(
        number(&sender.balance),
        number(&start.balance) + reward - amount - quote.fee
    );
    assert_eq!(number(&sender.nonce), quote.transfer.nonce + 1);
    let cause = uncertain(node.submit(&signed));
    assert_eq!(cause.code(), Some("REPLAY_REJECTED"));
    mine();
    let after = node.account(bob.address()).unwrap();
    assert_eq!(
        number(&after.spendable_balance),
        amount,
        "a replay paid nothing"
    );

    // The recipient can spend what it received.
    let back = node.quote(bob.address(), alice.address(), 1).unwrap();
    let reply = node.submit(&node.sign_quote(&back, &bob).unwrap()).unwrap();
    mine();
    node.wait_for_inclusion(&reply.tx_id, timeout, poll)
        .unwrap();
    assert_eq!(node.block(4).unwrap().height, 4);
    println!("balances, nonce and replay refusal match; the recipient spent too");

    // --- lost answers ---
    // Posts straight to the node, so that the kit never hears the answer.
    let post = |signed: &SignedTransfer| {
        let mut body = serde_json::to_value(signed).unwrap();
        body["amount"] = json!(signed.amount);
        body["fee"] = json!(signed.fee.unwrap_or(0));
        body.as_object_mut().unwrap().remove("quoted_at_height");
        loop {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into();
            let answer = agent
                .post(format!("{base_url}/transactions/submit"))
                .header("authorization", format!("Bearer {contributor}"))
                .send_json(&body)
                .unwrap();
            match answer.status().as_u16() {
                202 => return,
                // The node allows an account a few posts a minute.
                429 => std::thread::sleep(Duration::from_secs(10)),
                other => panic!("HTTP {other}"),
            }
        }
    };
    let new_transfer = || {
        let to = Account::from_secret_hex(&random_hex()).unwrap();
        let quote = node.quote(alice.address(), to.address(), 7).unwrap();
        let signed = node.sign_quote(&quote, &alice).unwrap();
        // Through storage, as after a crash.
        let saved = serde_json::to_string(&signed).unwrap();
        serde_json::from_str::<SignedTransfer>(&saved).unwrap()
    };
    // Settles while blocks are made; the recipient must have `paid` in total.
    let settles = |signed: &SignedTransfer, paid: u64, block_every: u64| {
        let (timeout, poll) = (Duration::from_secs(1200), Duration::from_secs(1));
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(|| node.settle(signed, timeout, poll));
            let mut waited = 0;
            while !worker.is_finished() {
                std::thread::sleep(Duration::from_millis(500));
                waited += 1;
                if waited % (2 * block_every) == 0 && !worker.is_finished() {
                    mine();
                }
            }
            worker.join().unwrap().unwrap()
        });
        mine();
        mine();
        let received = match node.account(&signed.to) {
            Ok(account) => number(&account.balance),
            Err(Error::Api { status: 404, .. }) => 0,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(received, paid);
        result
    };
    let included = |result: Settlement| assert!(matches!(result, Settlement::Included { .. }));

    let lost = new_transfer();
    post(&lost);
    included(settles(&lost, 7, 3));
    println!("answer lost, first copy waiting: settled as included, paid once");

    let lost = new_transfer();
    let rival = Transfer {
        network: network.clone(),
        from: alice.address().into(),
        to: eve.address().into(),
        amount: 9,
        nonce: lost.nonce,
    };
    post(&sign_transfer(&rival, &alice, None, None).unwrap());
    let cause = uncertain(node.submit(&lost));
    assert_eq!(cause.code(), Some("REPLAY_REJECTED"));
    assert_eq!(settles(&lost, 0, 3), Settlement::Replaced);
    println!("REPLAY_REJECTED because of another transfer: settled as replaced, not paid");

    if std::env::args().any(|arg| arg == "--slow") {
        let lost = new_transfer();
        post(&lost);
        local.child.kill().unwrap();
        local.child.wait().unwrap();
        local.child = command.spawn().unwrap();
        ready(&mut local);
        included(settles(&lost, 7, 20));
        println!("node restarted: settled as included, paid once");

        let lost = new_transfer();
        post(&lost);
        std::thread::sleep(Duration::from_secs(615));
        let cause = uncertain(node.submit(&lost));
        println!("the same transfer again after 10 minutes, first copy still waiting: {cause}");
        // 400 comes from a node without TRANSACTION_ALREADY_PENDING.
        assert!(matches!(
            cause,
            Error::Api {
                status: 400 | 409,
                ..
            }
        ));
        included(settles(&lost, 7, 3));
        println!("sent again after 10 minutes: settled as included, paid once");
    }
    println!("PASS");
}
