use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::http::Uri;

use crate::account::Account;
use crate::api_types as api;
use crate::error::{Error, Result, invalid};
use crate::network::Network;
use crate::transfer::{SignedTransfer, Transfer, check_address, exact_integer, sign_transfer};
use crate::world::{Answer, Real, World};

const DEFAULT_URL: &str = "http://127.0.0.1:8556";
/// The node refuses a sender and nonce it has seen in the last 10 minutes, so a repeat before that
/// is no use.
const REPLAY_WINDOW: Duration = Duration::from_secs(600);
/// After a refusal (a rate limit, say) the node has forgotten the transfer; it may be posted again
/// soon.
const REFUSED_PAUSE: Duration = Duration::from_secs(60);
const HISTORY_PAGE: u64 = 100;

/// What a transfer costs and needs right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    /// What will be signed.
    pub transfer: Transfer,
    /// Burned network fee in base units, charged on top of the amount.
    pub fee: u64,
    /// The chain height, read after the nonce.
    pub quoted_at_height: u64,
}

/// What became of a signed transfer.
#[derive(Debug, Clone, PartialEq)]
pub enum Settlement {
    /// Paid: a transfer with this sender, recipient and amount is in a block made after the quote.
    Included {
        /// Its id.
        tx_id: String,
        /// Its block.
        block_height: u64,
    },
    /// Not paid, and it never can be: every number used since the quote is shown to belong to
    /// another transfer.
    Replaced,
    /// Its number is used, but this node cannot show by what. Look at the account before paying
    /// again.
    Unclear {
        /// Equal transfers that may be this one or an older one.
        candidates: Vec<api::AddressTransaction>,
    },
}

/// Where to continue reading observations.
#[derive(Debug, Clone, Copy, Default)]
pub struct ObservationPage {
    /// `next_after` of the previous page.
    pub after: Option<u64>,
    /// `next_offset` of the previous page.
    pub offset: Option<u64>,
    /// Page size.
    pub limit: Option<u64>,
}

/// Which contribution statuses to read.
#[derive(Debug, Clone, Default)]
pub struct StatusPage {
    /// Items to skip.
    pub offset: Option<u64>,
    /// Page size.
    pub limit: Option<u64>,
    /// Only this status.
    pub status: Option<String>,
}

/// A client for one node. Calls block the current thread.
pub struct WrfcoinNode {
    network: Network,
    base: String,
    token: Option<String>,
    world: Box<dyn World>,
    /// The last transfer of each account that this client posted and that was not refused.
    posted: Mutex<BTreeMap<String, SignedTransfer>>,
}

impl WrfcoinNode {
    /// A node on this machine, `http://127.0.0.1:8556`, without a token.
    pub fn local(network: Network) -> Result<Self> {
        Self::new(network, DEFAULT_URL, None)
    }

    /// `token` is one your node's operator set: Reader for account and station reads,
    /// Contributor to send. It is refused over plain http to another machine, where anyone on
    /// the path could read it: use https or an SSH tunnel.
    pub fn new(network: Network, base_url: &str, token: Option<&str>) -> Result<Self> {
        let Ok(uri) = base_url.parse::<Uri>() else {
            return invalid("base_url is not a URL");
        };
        let host = uri.host().unwrap_or_default();
        let plain = match uri.scheme_str() {
            Some("http") => true,
            Some("https") => false,
            _ => return invalid("base_url must be http or https"),
        };
        // The parser takes any text after the colon, so a login without a host would pass as a port.
        let address = uri.port_u16().map(|port| format!("{host}:{port}"));
        let address = address.as_deref().unwrap_or(host);
        let whole = uri.authority().is_some_and(|all| all.as_str() == address);
        if host.is_empty() || !whole || base_url.contains(['@', '?', '#']) {
            return invalid("base_url must be a plain address such as https://node.example");
        }
        let token = token.filter(|token| !token.is_empty());
        if token.is_some_and(|token| !token.bytes().all(|byte| byte.is_ascii_graphic())) {
            return invalid("the token has a character that cannot be sent");
        }
        if token.is_some() && plain && !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
            return invalid("refusing to send a token over plain http to another machine");
        }
        Ok(WrfcoinNode {
            network,
            base: base_url.trim_end_matches('/').to_owned(),
            token: token.map(str::to_owned),
            world: Box::new(Real::new(Duration::from_secs(15))),
            posted: Mutex::default(),
        })
    }

    /// How long one call may take. 15 seconds unless set.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.world = Box::new(Real::new(timeout));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_world(mut self, world: Box<dyn World>) -> Self {
        self.world = world;
        self
    }

    // --- reads: no token needed ---

    /// Chain, height, sync state and the transfer fee.
    pub fn network_info(&self) -> Result<api::NetworkInfo> {
        self.raw("/network/info")
    }

    /// The newest blocks, oldest first. The node caps `limit` at 100.
    pub fn blocks(&self, limit: u64) -> Result<api::BlockList> {
        self.data(&format!("/chain/blocks?limit={limit}"))
    }

    /// One block with its transactions.
    pub fn block(&self, height: u64) -> Result<api::Block> {
        self.data(&format!("/chain/block/{height}"))
    }

    /// Progress of one observation or forecast. An unknown id is a 404 [`Error::Api`].
    pub fn commit_status(&self, commit_id: &str) -> Result<api::ContributionStatus> {
        self.raw(&format!(
            "/transactions/commit/{}/status",
            encode(commit_id)
        ))
    }

    /// Forecast scoring as a whole.
    pub fn forecast_status(&self) -> Result<api::ForecastStatus> {
        self.data("/forecast/late-score")
    }

    /// One station, variable and hour being scored.
    pub fn forecast_bucket(&self, bucket_id: &str) -> Result<api::ForecastBucket> {
        self.data(&format!(
            "/forecast/late-score/buckets/{}",
            encode(bucket_id)
        ))
    }

    /// One forecast.
    pub fn forecast_record(&self, commit_id: &str) -> Result<api::ForecastRecordView> {
        self.data(&format!(
            "/forecast/late-score/records/{}",
            encode(commit_id)
        ))
    }

    // --- reads: Reader token ---

    /// Balance, nonce and rewards of an address.
    pub fn account(&self, address: &str) -> Result<api::Account> {
        check_address(address, "address")?;
        self.data(&format!("/addresses/{address}"))
    }

    /// Transactions in the node's newest blocks, newest first. The node caps `limit` at 100.
    pub fn address_transactions(
        &self,
        address: &str,
        offset: u64,
        limit: u64,
    ) -> Result<api::AddressTransactions> {
        check_address(address, "address")?;
        self.data(&format!(
            "/addresses/{address}/transactions?offset={offset}&limit={limit}"
        ))
    }

    /// One station's registration.
    pub fn station(&self, station_id: &str) -> Result<api::StationRegistration> {
        self.raw(&format!(
            "/transactions/station/registrations/{}",
            encode(station_id)
        ))
    }

    /// Oldest first. Pass `next_after` and `next_offset` back while `has_more`; a page may be
    /// empty.
    pub fn observations(
        &self,
        station_id: &str,
        page: ObservationPage,
    ) -> Result<api::ObservationList> {
        let query = query([
            ("after", page.after.map(|n| n.to_string())),
            ("offset", page.offset.map(|n| n.to_string())),
            ("limit", page.limit.map(|n| n.to_string())),
        ]);
        self.data(&format!(
            "/transactions/contributions/{}/observations{query}",
            encode(station_id)
        ))
    }

    /// Progress of all recent observations and forecasts.
    pub fn commit_statuses(&self, page: StatusPage) -> Result<api::ContributionStatusList> {
        let query = query([
            ("offset", page.offset.map(|n| n.to_string())),
            ("limit", page.limit.map(|n| n.to_string())),
            ("status", page.status),
        ]);
        self.raw(&format!("/transactions/contributions/status{query}"))
    }

    /// Whether a transaction is waiting or in a block.
    pub fn transaction_status(&self, tx_id: &str) -> Result<api::TransactionStatus> {
        self.data(&format!("/transactions/{}/status", encode(tx_id)))
    }

    // --- sending: Contributor token ---

    /// Read what a transfer would cost and need right now. Show it to the user, then
    /// [`sign_quote`](Self::sign_quote) it. Refuses a node on another chain or behind it, an
    /// amount the account cannot pay, and a second transfer while this client's last one from the
    /// account is not in a block.
    pub fn quote(&self, from: &str, to: &str, amount: u64) -> Result<Quote> {
        check_address(from, "from")?;
        check_address(to, "to")?;
        if amount == 0 {
            return invalid("amount must be positive");
        }
        let before = self.checked_info()?;
        let state = self.account(from)?;
        // The height again, after the nonce: then every transfer above it used this nonce or a
        // later one, and `settle` can count them.
        let info = self.checked_info()?;
        let nonce = integer(&state.nonce, "nonce")?;
        let fee = integer(&info.transfer_fee.base_units, "transfer fee")?;
        let spendable = integer(&state.spendable_balance, "spendable balance")?;
        if let Some(last) = self.posted().get(from) {
            if nonce <= last.nonce {
                return Err(Error::TransferPending(Box::new(last.clone())));
            }
        }
        let needed = u128::from(amount) + u128::from(fee);
        if needed > u128::from(spendable) {
            return invalid(format!(
                "not enough spendable balance: {spendable}, needed {needed}"
            ));
        }
        Ok(Quote {
            transfer: Transfer {
                network: self.network.clone(),
                from: from.to_owned(),
                to: to.to_owned(),
                amount,
                nonce,
            },
            fee,
            quoted_at_height: before.chain_height.max(info.chain_height),
        })
    }

    /// Sign a quote on this machine.
    pub fn sign_quote(&self, quote: &Quote, account: &Account) -> Result<SignedTransfer> {
        let height = Some(quote.quoted_at_height);
        sign_transfer(&quote.transfer, account, Some(quote.fee), height)
    }

    /// Hand a signed transfer to the node, once. Accepted means in the node's waiting list, not yet
    /// in a block. [`Error::Api`] means this node refused it. After [`Error::SubmitUncertain`] call
    /// [`settle`](Self::settle).
    pub fn submit(&self, signed: &SignedTransfer) -> Result<api::TransferAccepted> {
        let body = signed.body()?;
        let uncertain = |message: &str, cause: Option<Error>| {
            self.posted().insert(signed.from.clone(), signed.clone());
            Error::SubmitUncertain {
                message: format!("{message} Keep this signed transfer and settle it."),
                signed: Box::new(signed.clone()),
                cause: cause.map(Box::new),
            }
        };
        let url = format!("{}/transactions/submit", self.base);
        let answer = match self.world.send(&url, self.token.as_deref(), Some(&body)) {
            Ok(answer) => answer,
            Err(reason) => {
                return Err(uncertain(
                    "no answer from the node; the transfer may have been accepted.",
                    Some(Error::Transport(reason)),
                ));
            },
        };
        let said = answer.body.as_ref().unwrap_or(&Value::Null);
        if (200..300).contains(&answer.status) {
            let accepted = (said["ok"] == true)
                .then(|| read::<api::TransferAccepted>(said["data"].clone()).ok())
                .flatten()
                .filter(|data| data.accepted && !data.tx_id.is_empty());
            let Some(accepted) = accepted else {
                return Err(uncertain(
                    "the answer does not say that the transfer was accepted.",
                    None,
                ));
            };
            self.posted().insert(signed.from.clone(), signed.clone());
            return Ok(accepted);
        }
        let error = refusal(&answer);
        if already_seen(&error) {
            return Err(uncertain(
                "the node has already seen a transfer with this sender and nonce: this one or another.",
                Some(error),
            ));
        }
        // Only the node's own words are a refusal. A proxy's 4xx, or a 500, says nothing about the
        // transfer.
        let node_spoke = said["ok"] == false && said["error"].is_object();
        if !node_spoke || (answer.status >= 500 && error.code() != Some("FEATURE_NOT_ACTIVE")) {
            return Err(uncertain(
                "the answer does not say what became of the transfer.",
                Some(error),
            ));
        }
        Err(error)
    }

    /// Find out what became of a signed transfer, and post the same one again while that is safe. It
    /// never signs. 15 minutes and a poll every 15 seconds suit testnet.
    ///
    /// While the account's nonce has not passed the transfer's, the transfer is in no block, and
    /// posting the same one again cannot pay twice: the chain takes each nonce once. Once the nonce
    /// has passed, it is never posted again; the account's history shows whether this transfer or
    /// another used the number. While the history does not account for every used number (it may be a
    /// block behind), it is read again, and at the end the answer is [`Settlement::Unclear`].
    ///
    /// Single failed reads do not stop it. After `timeout` it returns [`Error::NotSettledYet`],
    /// which is not proof of failure: call it again later with the same signed transfer.
    pub fn settle(
        &self,
        signed: &SignedTransfer,
        timeout: Duration,
        poll: Duration,
    ) -> Result<Settlement> {
        signed.body()?; // refuses a damaged one before anything is sent
        let deadline = self.world.now().saturating_add(timeout);
        let mut post_again_at = Duration::ZERO;
        let mut used = 0; // the highest account nonce seen; a later, older answer does not undo it
        let mut refused = None;
        let mut unclear = false;
        let mut nonces_shown = false;
        loop {
            let mut failure = None;
            match self.used_nonce(&signed.from) {
                Ok(current) => used = used.max(current),
                Err(error @ Error::WrongNetwork(_)) => return Err(error),
                Err(error) => failure = Some(error),
            }
            if failure.is_some() {
                // Nothing is known now, so nothing is posted.
            } else if used > signed.nonce {
                self.forget(signed);
                match self.who_used_the_nonce(signed, used, &mut nonces_shown) {
                    // More reads can complete the history, but not supply a missing height.
                    Ok(Settlement::Unclear { candidates }) if candidates.is_empty() => {
                        unclear = true;
                    },
                    Ok(result) => return Ok(result),
                    Err(error) => failure = Some(error),
                }
            } else if self.world.now() >= post_again_at {
                refused = self.submit(signed).err();
                // A refusal now does not undo an earlier post: a copy may still be waiting for a
                // block.
                let pause = match refused {
                    Some(Error::Api { .. }) => REFUSED_PAUSE,
                    _ => REPLAY_WINDOW + Duration::from_secs(30),
                };
                post_again_at = self.world.now() + pause;
            }
            for error in [&failure, &refused].into_iter().flatten() {
                if token_refused(error) {
                    return Err(error.clone());
                }
            }
            if self.world.now().saturating_add(poll) > deadline {
                if unclear {
                    return Ok(Settlement::Unclear { candidates: vec![] });
                }
                return Err(Error::NotSettledYet {
                    message: format!(
                        "no final answer after {timeout:?}; the transfer can still be paid, settle it again later"
                    ),
                    signed: Box::new(signed.clone()),
                    cause: failure.or(refused).map(Box::new),
                });
            }
            self.world.sleep(poll);
        }
    }

    /// Poll until the transfer is in a block. A block takes about 77 seconds on testnet, so allow
    /// several minutes and poll about every 10 seconds. Single failed reads and rate limits do not
    /// stop it.
    pub fn wait_for_inclusion(
        &self,
        tx_id: &str,
        timeout: Duration,
        poll: Duration,
    ) -> Result<api::TransactionStatus> {
        let deadline = self.world.now().saturating_add(timeout);
        loop {
            let seen = match self.transaction_status(tx_id) {
                Ok(status) if status.status == "included" => return Ok(status),
                Ok(status) => status.status,
                Err(error @ Error::Api { status: 400, .. }) => return Err(error),
                Err(error) if token_refused(&error) => return Err(error),
                Err(error) => format!("not known ({error})"),
            };
            if self.world.now().saturating_add(poll) > deadline {
                return Err(Error::NotIncludedYet(format!(
                    "{tx_id} is {seen} after {timeout:?}; settle the signed transfer"
                )));
            }
            self.world.sleep(poll);
        }
    }

    fn used_nonce(&self, address: &str) -> Result<u64> {
        self.checked_info()?;
        integer(&self.account(address)?.nonce, "nonce")
    }

    /// The account's nonce, now `used`, has passed the transfer's. Was it this transfer?
    ///
    /// The row that shows the transfer's nonce answers that. `nonces_shown` remembers that some answer
    /// of this `settle` had nonces. From then on only such a row counts, also when an older node
    /// answers next.
    ///
    /// An older node's rows do not say which nonce they used, so they are counted. The history may come
    /// from a moment before `used` was read, so a missing payment proves nothing by itself: the rows
    /// must account for every number used since the quote. Other actions that use a number (a
    /// governance vote, for example) are not counted, which leaves the answer unclear.
    fn who_used_the_nonce(
        &self,
        signed: &SignedTransfer,
        used: u64,
        nonces_shown: &mut bool,
    ) -> Result<Settlement> {
        let after = signed.quoted_at_height;
        let nonce = signed.nonce.to_string();
        let (mut sent, mut exact) = (Vec::new(), Vec::new());
        let mut offset = 0;
        loop {
            let page = self.address_transactions(&signed.from, offset, HISTORY_PAGE)?;
            let mut recent = 0;
            for row in page.transactions {
                *nonces_shown |= row.nonce.is_some(); // an older node leaves it out
                let ours = row.from.as_ref() == Some(&signed.from);
                if ours && row.nonce.as_ref() == Some(&nonce) {
                    add(&mut exact, &row);
                }
                if after.is_some_and(|after| row.block_height <= after) {
                    continue;
                }
                recent += 1;
                if ours {
                    add(&mut sent, &row);
                }
            }
            if recent < HISTORY_PAGE {
                break;
            }
            offset += HISTORY_PAGE;
        }
        let amount = signed.amount.to_string();
        let equal = |row: &api::AddressTransaction| {
            row.to.as_ref() == Some(&signed.to) && row.amount_base_units.as_ref() == Some(&amount)
        };
        let included = |row: &api::AddressTransaction| Settlement::Included {
            tx_id: row.tx_id.clone(),
            block_height: row.block_height,
        };
        if *nonces_shown {
            let paid = exact.iter().filter(|row| equal(row)).count();
            return Ok(match exact.first() {
                Some(row) if paid == exact.len() => included(row),
                Some(_) if paid == 0 => Settlement::Replaced,
                _ => Settlement::Unclear { candidates: vec![] },
            });
        }
        // Without the height, count from the account's first number. More rows than numbers is no
        // proof either.
        let numbers = used - after.map_or(0, |_| signed.nonce);
        let complete = sent.len() as u64 == numbers;
        sent.retain(equal);
        Ok(match sent.last() {
            // Without the height an older, equal payment cannot be told apart from this one.
            Some(first) if after.is_some() => included(first),
            None if complete => Settlement::Replaced,
            _ => Settlement::Unclear { candidates: sent },
        })
    }

    /// The transfer's number is used, so it no longer stands in the way of the next one.
    fn forget(&self, signed: &SignedTransfer) {
        let mut posted = self.posted();
        if posted.get(&signed.from).map(|last| last.nonce) == Some(signed.nonce) {
            posted.remove(&signed.from);
        }
    }

    fn posted(&self) -> MutexGuard<'_, BTreeMap<String, SignedTransfer>> {
        self.posted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // --- transport ---

    /// The node's state, if it is on the right chain and up to date.
    fn checked_info(&self) -> Result<api::NetworkInfo> {
        let info = self.network_info()?;
        self.check_network(&info)?;
        if info.sync_status == "syncing" {
            return Err(Error::NodeSyncing(format!(
                "the node is still catching up (height {}); its balances are old, try again when it is synced",
                info.chain_height
            )));
        }
        Ok(info)
    }

    fn check_network(&self, info: &api::NetworkInfo) -> Result<()> {
        let expected = &self.network;
        if info.chain_id != expected.chain_id || info.network_id != expected.network_id {
            return Err(Error::WrongNetwork(format!(
                "the node is on {}/{}, expected {}/{}",
                info.chain_id, info.network_id, expected.chain_id, expected.network_id
            )));
        }
        let bare = |hash: &str| hash.trim_start_matches("0x").to_lowercase();
        match &expected.genesis_hash {
            Some(genesis) if bare(genesis) != bare(&info.genesis_hash) => {
                Err(Error::WrongNetwork(format!(
                    "the node's genesis is {}, expected {genesis}",
                    info.genesis_hash
                )))
            },
            _ => Ok(()),
        }
    }

    fn get(&self, path: &str) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let answer = self
            .world
            .send(&url, self.token.as_deref(), None)
            .map_err(|error| Error::Transport(format!("no answer from the node: {error}")))?;
        if (200..300).contains(&answer.status) {
            Ok(answer.body.unwrap_or(Value::Null))
        } else {
            Err(refusal(&answer))
        }
    }

    fn raw<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        read(self.get(path)?)
    }

    fn data<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let mut body = self.get(path)?;
        if body["ok"] != Value::Bool(true) {
            return Err(Error::Transport("the node answered without data".into()));
        }
        read(body["data"].take())
    }
}

fn read<T: DeserializeOwned>(body: Value) -> Result<T> {
    serde_json::from_value(body)
        .map_err(|error| Error::Transport(format!("the node's answer was not understood: {error}")))
}

/// An amount or nonce as the node writes them. An empty one is an error, never 0.
fn integer(text: &str, name: &str) -> Result<u64> {
    exact_integer(text)
        .ok_or_else(|| Error::Transport(format!("the node's {name} is not a whole number")))
}

/// A new block between two pages repeats a row.
fn add(rows: &mut Vec<api::AddressTransaction>, row: &api::AddressTransaction) {
    if !rows.iter().any(|known| known.tx_id == row.tx_id) {
        rows.push(row.clone());
    }
}

/// Asking again would get the same answer.
fn token_refused(error: &Error) -> bool {
    matches!(
        error,
        Error::Api {
            status: 401 | 403,
            ..
        }
    )
}

/// The node knows this sender and nonce, from this transfer or another. Every 409 says that. A node
/// that has no code of its own for its waiting list says it in words, with a 400.
fn already_seen(error: &Error) -> bool {
    let Error::Api {
        status,
        code,
        message,
        ..
    } = error
    else {
        return false;
    };
    let message = message.to_lowercase();
    *status == 409
        || (code == "TRANSACTION_REJECTED"
            && (message.contains("replay detected") || message.contains("already in mempool")))
}

fn refusal(answer: &Answer) -> Error {
    let error = answer.body.as_ref().map(|body| &body["error"]);
    let text = |key: &str| error.and_then(|error| error[key].as_str().map(str::to_owned));
    Error::Api {
        status: answer.status,
        code: text("code").unwrap_or_else(|| {
            let code = if answer.status == 404 {
                "NOT_FOUND"
            } else {
                "HTTP_ERROR"
            };
            code.into()
        }),
        message: text("message").unwrap_or_else(|| "request refused".into()),
        request_id: answer.request_id.clone(),
    }
}

/// Percent-encodes everything but unreserved characters.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            },
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn query<const N: usize>(pairs: [(&str, Option<String>); N]) -> String {
    let given: Vec<String> = pairs
        .into_iter()
        .filter_map(|(key, value)| Some(format!("{key}={}", encode(&value?))))
        .collect();
    if given.is_empty() {
        String::new()
    } else {
        format!("?{}", given.join("&"))
    }
}
