//! What becomes of a transfer whose answer was lost, against a small model of the node's rules
//! (native-chain/src/bin/launch_api: helpers.rs replay check, routes/transactions.rs,
//! routes/chain.rs):
//! - a sender and nonce seen in the last 10 minutes is answered 409; that list survives a restart;
//! - the waiting list does not survive a restart, and refuses a number it already holds;
//! - a block takes each nonce once, in order; a used one is accepted into the waiting list and
//!   never mined.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::world::{Answer, World};
use crate::{Account, Error, Network, Result, Settlement, SignedTransfer, WrfcoinNode};

const MINUTE: Duration = Duration::from_secs(60);

type Plan = Box<dyn FnOnce(&mut Model) + Send>;
type Fault = Box<dyn FnMut(&mut Model, bool, &str) -> Option<Say> + Send>;

enum Say {
    /// The node does it, and the answer is lost.
    Lost,
    Down,
    This(u16, Value),
}

struct Waiting {
    to: String,
    amount: u64,
    nonce: u64,
    id: String,
}

struct Model {
    now: Duration,
    plan: Vec<(Duration, Plan)>,
    sender: String,
    height: u64,
    nonce: u64,
    syncing: bool,
    waiting: Vec<Waiting>,
    seen: BTreeMap<u64, Duration>,
    rows: Vec<Value>,
    window_start: u64,
    posts: Vec<Value>,
    ids: u32,
    fault: Option<Fault>,
}

impl Model {
    fn id(&mut self, kind: &str) -> String {
        self.ids += 1;
        format!("{kind}-{}", self.ids)
    }

    /// Another program with the same key.
    fn other(&mut self, to: &str, amount: u64) {
        let (nonce, id) = (self.nonce, self.id("other"));
        self.seen.insert(nonce, self.now);
        self.waiting.push(Waiting {
            to: to.into(),
            amount,
            nonce,
            id,
        });
    }

    fn mine(&mut self) {
        self.height += 1;
        while let Some(at) = self.waiting.iter().position(|tx| tx.nonce == self.nonce) {
            let tx = self.waiting.remove(at);
            self.nonce += 1;
            let row = json!({
                "event_id": tx.id, "tx_id": tx.id, "tx_type": "Transfer", "sender": self.sender,
                "block_height": self.height, "direction": "sent", "from": self.sender, "to": tx.to,
                "counterparty": tx.to, "amount_base_units": tx.amount.to_string(),
                "kind": "transfer", "settlement": "included",
            });
            self.rows.insert(0, row);
        }
    }

    fn answer(&mut self, path: &str, body: Option<&Value>) -> (u16, Value) {
        let ok = |data: Value| (200, json!({"ok": true, "data": data}));
        if let Some(tx) = body {
            self.posts.push(tx.clone());
            let nonce = tx["nonce"].as_str().unwrap().parse().unwrap();
            if self
                .seen
                .get(&nonce)
                .is_some_and(|at| self.now - *at < 10 * MINUTE)
            {
                return no(409, "REPLAY_REJECTED", "m");
            }
            if self.waiting.iter().any(|tx| tx.nonce == nonce) {
                let words = "Failed to add transaction: Launch protocol replay detected";
                return no(400, "TRANSACTION_REJECTED", words);
            }
            self.seen.insert(nonce, self.now);
            let id = self.id("tx"); // a new id each time, as the node makes it from the time too
            self.waiting.push(Waiting {
                to: tx["to"].as_str().unwrap().into(),
                amount: tx["amount"].as_u64().unwrap(),
                nonce,
                id: id.clone(),
            });
            let mut data = captured("transfer")["data"].clone();
            data["tx_id"] = json!(id);
            return (202, json!({"ok": true, "data": data}));
        }
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        if path == "/network/info" {
            let mut info = captured("network info");
            info["chain_height"] = json!(self.height);
            info["sync_status"] = json!(if self.syncing { "syncing" } else { "synced" });
            return (200, info);
        }
        if path.ends_with("/transactions") {
            let number = |key: &str| -> usize {
                let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
                let found = pairs.find(|(name, _)| *name == key).unwrap();
                found.1.parse().unwrap()
            };
            let mut data = captured("address transactions")["data"].clone();
            let kept = |row: &&Value| row["block_height"].as_u64().unwrap() >= self.window_start;
            let rows: Vec<_> = self.rows.iter().filter(kept).cloned().collect();
            let page = rows.into_iter().skip(number("offset"));
            data["transactions"] = page.take(number("limit")).collect();
            return ok(data);
        }
        if let Some(id) = path
            .strip_suffix("/status")
            .and_then(|path| path.strip_prefix("/transactions/"))
        {
            let row = self.rows.iter().find(|row| row["tx_id"] == id);
            let mut data = json!({"tx_id": id, "status": "pending", "window_limited": true});
            if let Some(row) = row {
                data["status"] = json!("included");
                data["block_height"] = row["block_height"].clone();
            }
            return ok(data);
        }
        assert_eq!(path, format!("/addresses/{}", self.sender));
        let mut data = captured("account")["data"].clone();
        data["nonce"] = json!(self.nonce.to_string());
        data["spendable_balance"] = json!("1000");
        ok(data)
    }
}

fn no(status: u16, code: &str, message: &str) -> (u16, Value) {
    let error = json!({"code": code, "message": message});
    (status, json!({"ok": false, "data": null, "error": error}))
}

fn refuse(status: u16, code: &str) -> Say {
    let (status, body) = no(status, code, "m");
    Say::This(status, body)
}

fn captured(name: &str) -> Value {
    static ALL: &str = include_str!("../../../contract-fixtures/launch-api-responses.json");
    let all: Value = serde_json::from_str(ALL).unwrap();
    let mut responses = all["responses"].as_array().unwrap().iter();
    responses.find(|r| r["name"] == name).unwrap()["body"].clone()
}

#[derive(Clone)]
struct Shared(Arc<Mutex<Model>>);

impl World for Shared {
    fn now(&self) -> Duration {
        self.0.lock().unwrap().now
    }

    fn sleep(&self, time: Duration) {
        let mut model = self.0.lock().unwrap();
        let end = model.now + time;
        while model.plan.first().is_some_and(|(at, _)| *at <= end) {
            let (at, run) = model.plan.remove(0);
            model.now = model.now.max(at);
            run(&mut model);
        }
        model.now = end;
    }

    fn send(
        &self,
        url: &str,
        _: Option<&str>,
        body: Option<&Value>,
    ) -> std::result::Result<Answer, String> {
        let mut model = self.0.lock().unwrap();
        let path = url.strip_prefix("http://127.0.0.1:8556").unwrap();
        let mut fault = model.fault.take();
        let said = fault
            .as_mut()
            .and_then(|fault| fault(&mut model, body.is_some(), path));
        model.fault = fault;
        let (status, body) = match said {
            Some(Say::Down) => return Err("no connection".into()),
            Some(Say::This(status, body)) => (status, body),
            Some(Say::Lost) => {
                model.answer(path, body);
                return Err("no answer".into());
            },
            None => model.answer(path, body),
        };
        Ok(Answer {
            status,
            request_id: None,
            body: Some(body).filter(|body| !body.is_null()),
        })
    }
}

struct Bench {
    shared: Shared,
    node: WrfcoinNode,
    account: Account,
    bob: String,
    eve: String,
}

fn network() -> Network {
    let info = captured("network info");
    Network {
        chain_id: info["chain_id"].as_str().unwrap().into(),
        network_id: info["network_id"].as_str().unwrap().into(),
        genesis_hash: None,
    }
}

fn bench() -> Bench {
    let account = Account::from_secret_hex(&"11".repeat(32)).unwrap();
    let shared = Shared(Arc::new(Mutex::new(Model {
        now: Duration::from_secs(1000),
        plan: vec![],
        sender: account.address().into(),
        height: 100,
        nonce: 7,
        syncing: false,
        waiting: vec![],
        seen: BTreeMap::new(),
        rows: vec![],
        window_start: 1,
        posts: vec![],
        ids: 0,
        fault: None,
    })));
    let node = WrfcoinNode::new(network(), "http://127.0.0.1:8556", Some("mock"));
    Bench {
        node: node.unwrap().with_world(Box::new(shared.clone())),
        shared,
        account,
        bob: format!("0x{}", "b".repeat(40)),
        eve: format!("0x{}", "e".repeat(40)),
    }
}

impl Bench {
    fn model<T>(&self, run: impl FnOnce(&mut Model) -> T) -> T {
        run(&mut self.shared.0.lock().unwrap())
    }

    fn fault(&self, fault: impl FnMut(&mut Model, bool, &str) -> Option<Say> + Send + 'static) {
        self.model(|model| model.fault = Some(Box::new(fault)));
    }

    /// Every post is answered with this.
    fn posts(&self, answer: fn() -> Say) {
        self.fault(move |_, post, _| post.then(answer));
    }

    fn works(&self) {
        self.model(|model| model.fault = None);
    }

    fn at(&self, seconds: u64, run: impl FnOnce(&mut Model) + Send + 'static) {
        self.model(|model| {
            let at = model.now + Duration::from_secs(seconds);
            model.plan.push((at, Box::new(run)));
        });
    }

    fn quote_and_sign(&self, amount: u64) -> Result<SignedTransfer> {
        let quote = self.node.quote(self.account.address(), &self.bob, amount)?;
        self.node.sign_quote(&quote, &self.account)
    }

    fn signed(&self) -> SignedTransfer {
        self.quote_and_sign(5).unwrap()
    }

    fn lose_answer(&self, transfer: &SignedTransfer) {
        self.posts(|| Say::Lost);
        self.uncertain(transfer);
        self.works();
    }

    /// Why a post of `transfer` is uncertain.
    fn uncertain(&self, transfer: &SignedTransfer) -> Error {
        match self.node.submit(transfer) {
            Err(Error::SubmitUncertain { signed, cause, .. }) if *signed == *transfer => {
                *cause.unwrap()
            },
            other => panic!("{other:?}"),
        }
    }

    fn settle(&self, transfer: &SignedTransfer) -> Result<Settlement> {
        let poll = Duration::from_secs(15);
        self.node.settle(transfer, 15 * MINUTE, poll)
    }

    fn block(&self, transfer: &SignedTransfer) -> u64 {
        match self.settle(transfer) {
            Ok(Settlement::Included { block_height, .. }) => block_height,
            other => panic!("{other:?}"),
        }
    }

    /// Nothing but the one signed transfer was ever posted.
    fn only_posted(&self, transfer: &SignedTransfer, times: usize) {
        self.model(|model| {
            assert_eq!(model.posts.len(), times);
            for post in &model.posts {
                assert_eq!(post["auth_signature"], transfer.auth_signature.as_str());
            }
        });
    }

    fn paid_once(&self) {
        let paid = |row: &&Value| row["to"] == self.bob.as_str();
        assert_eq!(
            self.model(|model| model.rows.iter().filter(paid).count()),
            1
        );
    }
}

fn unclear() -> Settlement {
    Settlement::Unclear { candidates: vec![] }
}

#[test]
fn the_first_copy_is_still_waiting() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.at(60, Model::mine);
    let paid = Settlement::Included {
        tx_id: "tx-1".into(),
        block_height: 101,
    };
    assert_eq!(bench.settle(&transfer), Ok(paid));
    bench.only_posted(&transfer, 2);
    bench.paid_once();
}

#[test]
fn the_post_never_arrived() {
    let bench = bench();
    let transfer = bench.signed();
    bench.posts(|| Say::Down);
    bench.uncertain(&transfer);
    bench.works();
    bench.at(60, Model::mine);
    assert_eq!(bench.block(&transfer), 101);
    bench.only_posted(&transfer, 1);
}

#[test]
fn replay_rejected_can_mean_another_transfer() {
    let bench = bench();
    let transfer = bench.signed();
    bench.model(|model| model.other(&bench.eve, 5));
    let cause = bench.uncertain(&transfer);
    assert_eq!(cause.code(), Some("REPLAY_REJECTED"));
    bench.at(60, Model::mine);
    assert_eq!(bench.settle(&transfer), Ok(Settlement::Replaced));
    bench.only_posted(&transfer, 2);
}

#[test]
fn the_node_restarted_and_forgot_it() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.model(|model| model.waiting.clear());
    bench.at(5 * 60, Model::mine);
    bench.at(12 * 60, Model::mine);
    assert_eq!(bench.block(&transfer), 102);
    bench.only_posted(&transfer, 3);
    bench.paid_once();
}

#[test]
fn after_10_minutes_the_first_copy_still_waits() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.shared.sleep(11 * MINUTE);
    assert!(matches!(
        bench.uncertain(&transfer),
        Error::Api { status: 400, .. }
    ));
    bench.at(60, Model::mine);
    assert_eq!(bench.block(&transfer), 101);
    bench.paid_once();
}

#[test]
fn a_used_nonce_is_never_posted_again() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.model(Model::mine);
    bench.shared.sleep(11 * MINUTE);
    assert_eq!(bench.block(&transfer), 101);
    bench.only_posted(&transfer, 1);
}

#[test]
fn a_number_once_seen_as_used_is_not_posted_again_when_an_older_answer_follows() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.model(Model::mine);
    let rows = bench.model(|model| std::mem::take(&mut model.rows));
    bench.at(60, |model| model.nonce = 7);
    bench.at(12 * 60, |model| {
        model.nonce = 8;
        model.rows = rows;
    });
    assert_eq!(bench.block(&transfer), 101);
    bench.only_posted(&transfer, 1);
}

#[test]
fn an_older_equal_payment_is_not_taken_for_this_one() {
    let bench = bench();
    bench.model(|model| {
        model.other(&bench.bob, 5);
        model.mine();
    });
    let mut transfer = bench.signed();
    bench.model(|model| {
        model.other(&bench.eve, 5);
        model.mine();
    });
    assert_eq!(bench.settle(&transfer), Ok(Settlement::Replaced));
    // Without the height of the quote it cannot be told apart, and settle says so.
    transfer.quoted_at_height = None;
    match bench.settle(&transfer) {
        Ok(Settlement::Unclear { candidates }) => {
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].block_height, 101);
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_history_a_block_behind_or_shortened_is_unclear() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.model(Model::mine);
    let rows = bench.model(|model| std::mem::take(&mut model.rows));
    bench.at(120, |model| model.rows = rows);
    assert_eq!(bench.block(&transfer), 101);
    bench.model(|model| model.window_start = 4000);
    assert_eq!(bench.settle(&transfer), Ok(unclear()));
    bench.only_posted(&transfer, 1);
}

#[test]
fn a_block_between_the_reads_of_a_quote_does_not_hide_a_missing_payment() {
    let bench = bench();
    bench.model(|model| model.other(&bench.eve, 5));
    let mut reads = 0;
    bench.fault(move |model, _, _| {
        reads += 1;
        if reads == 2 {
            model.mine();
        }
        None
    });
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.model(|model| {
        model.mine();
        model.rows.retain(|row| row["to"] != bench.bob.as_str());
    });
    assert_eq!(bench.settle(&transfer), Ok(unclear()));
}

#[test]
fn the_history_is_read_to_the_end() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    bench.model(|model| {
        model.mine();
        for _ in 0..250 {
            model.other(&bench.eve, 1);
            model.mine();
        }
    });
    assert_eq!(bench.block(&transfer), 101);
}

#[test]
fn failed_reads_a_rate_limit_and_a_syncing_node_do_not_stop_it() {
    let bench = bench();
    let transfer = bench.signed();
    let mut calls = 0;
    bench.fault(move |_, post, _| {
        calls += 1;
        match calls {
            1 | 2 => Some(Say::Down),
            3..=5 => Some(Say::This(502, Value::Null)),
            6..=8 => Some(refuse(429, "RATE_LIMITED")),
            9..=13 if post => Some(refuse(429, "RATE_LIMITED")),
            _ => None,
        }
    });
    bench.at(126, |model| model.syncing = true);
    bench.at(180, |model| model.syncing = false);
    bench.at(360, Model::mine);
    assert_eq!(bench.block(&transfer), 101);
    bench.only_posted(&transfer, 1);
}

#[test]
fn a_wait_for_ever_is_allowed() {
    let bench = bench();
    let transfer = bench.signed();
    let tx_id = bench.node.submit(&transfer).unwrap().tx_id;
    bench.at(60, Model::mine);
    let poll = Duration::from_secs(10);
    let status = bench.node.wait_for_inclusion(&tx_id, Duration::MAX, poll);
    assert_eq!(status.unwrap().block_height, Some(101));
    let settled = bench.node.settle(&transfer, Duration::MAX, poll);
    assert!(matches!(settled, Ok(Settlement::Included { .. })));
    // A pause longer than the time left ends the wait.
    bench.posts(|| refuse(400, "TRANSACTION_REJECTED"));
    let late = bench.node.wait_for_inclusion("none", MINUTE, Duration::MAX);
    assert!(matches!(late, Err(Error::NotIncludedYet(_))));
}

#[test]
fn out_of_time_is_not_failure() {
    let bench = bench();
    let transfer = bench.signed();
    bench.posts(|| refuse(400, "TRANSACTION_REJECTED"));
    match bench.settle(&transfer) {
        Err(Error::NotSettledYet { signed, cause, .. }) => {
            assert_eq!(*signed, transfer);
            assert_eq!(cause.unwrap().code(), Some("TRANSACTION_REJECTED"));
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refused_token_and_another_chain_stop_it_at_once() {
    let bench = bench();
    let transfer = bench.signed();
    bench.fault(|_, _, path| {
        path.starts_with("/addresses/")
            .then(|| refuse(403, "FORBIDDEN"))
    });
    let refused = bench.settle(&transfer);
    assert!(matches!(refused, Err(Error::Api { status: 403, .. })));
    bench.works();
    let other = Network {
        chain_id: "other".into(),
        ..network()
    };
    let wrong = WrfcoinNode::local(other).unwrap();
    let wrong = wrong.with_world(Box::new(bench.shared.clone()));
    let refused = wrong.settle(&transfer, 15 * MINUTE, MINUTE);
    assert!(matches!(refused, Err(Error::WrongNetwork(_))));
    bench.only_posted(&transfer, 0);
    assert_eq!(bench.shared.now(), Duration::from_secs(1000));
}

#[test]
fn a_second_transfer_waits_until_the_first_is_in_a_block() {
    let bench = bench();
    let transfer = bench.signed();
    bench.lose_answer(&transfer);
    let pending = Error::TransferPending(Box::new(transfer));
    assert_eq!(bench.quote_and_sign(6), Err(pending));
    bench.model(Model::mine);
    assert_eq!(bench.quote_and_sign(6).unwrap().nonce, 8);
}

#[test]
fn a_refused_transfer_does_not_block_the_next_one() {
    let bench = bench();
    let transfer = bench.signed();
    bench.posts(|| refuse(400, "TRANSACTION_REJECTED"));
    let refused = bench.node.submit(&transfer);
    assert!(matches!(refused, Err(Error::Api { .. })));
    assert_eq!(bench.quote_and_sign(6).unwrap().nonce, 7);
}

#[test]
fn a_node_that_is_catching_up_gives_no_quote() {
    let bench = bench();
    bench.model(|model| model.syncing = true);
    let refused = bench.quote_and_sign(5);
    assert!(matches!(refused, Err(Error::NodeSyncing(_))));
}

#[test]
fn wait_for_inclusion_outlives_single_errors() {
    let bench = bench();
    let tx_id = bench.node.submit(&bench.signed()).unwrap().tx_id;
    let mut calls = 0;
    bench.fault(move |_, _, _| {
        calls += 1;
        match calls {
            2 => Some(Say::Down),
            3 => Some(Say::This(502, Value::Null)),
            4 => Some(refuse(429, "RATE_LIMITED")),
            _ => None,
        }
    });
    bench.at(60, Model::mine);
    let poll = Duration::from_secs(10);
    let status = bench.node.wait_for_inclusion(&tx_id, 10 * MINUTE, poll);
    assert_eq!(status.unwrap().block_height, Some(101));
    bench.fault(|_, _, _| Some(refuse(429, "RATE_LIMITED")));
    let late = bench.node.wait_for_inclusion(&tx_id, 10 * MINUTE, poll);
    assert!(matches!(late, Err(Error::NotIncludedYet(text)) if text.contains("RATE_LIMITED")));
}
