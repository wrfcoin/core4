//! Quotes from defi-protocols' `defi-node` (`crates/defi-node/src/routes.rs`).
//!
//! That service prices swaps against made-up pools from a fixture file. It holds no
//! funds and settles nothing, and it says so on every answer; an answer that does not
//! say so is refused. Amounts are integer text on the wire and `u128` here, never floats.
//! There is no default address: without `WRFCOIN_DEFI_API_URL` quotes are unavailable.

use crate::errors::{CliError, CliErrorCode};
use crate::service_url;
use anyhow::Result;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

pub const DEFI_URL_ENV: &str = "WRFCOIN_DEFI_API_URL";

fn fail(code: CliErrorCode, message: impl Into<String>) -> anyhow::Error {
    CliError::new(code, message).into()
}

/// Which side of the pool is paid in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteDirection {
    AToB,
    BToA,
}

/// A simulated quote. Not a price anyone will trade at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixtureQuote {
    pub pool_id: u64,
    pub direction: QuoteDirection,
    pub amount_in: u128,
    pub amount_out: u128,
}

/// `Envelope<QuoteData>` as the service sends it.
#[derive(Deserialize)]
struct Answer {
    simulated: bool,
    custodial: bool,
    settlement: String,
    pool_id: u64,
    amount_in: String,
    amount_out: String,
    direction: QuoteDirection,
}

/// An unsigned integer in its one plain spelling: no sign, spaces, fraction or leading zeros.
fn exact(text: &str) -> Option<u128> {
    text.parse::<u128>().ok().filter(|n| n.to_string() == text)
}

pub struct DefiQuoteClient {
    client: Client,
    base: url::Url,
}

impl DefiQuoteClient {
    pub fn from_env() -> Result<Self> {
        Self::new(&std::env::var(DEFI_URL_ENV).unwrap_or_default())
    }

    pub fn new(base: &str) -> Result<Self> {
        let base = service_url::parse(DEFI_URL_ENV, base)?.ok_or_else(|| {
            fail(
                CliErrorCode::NotFound,
                format!(
                    "swap quotes are unavailable: no DeFi service is configured. Set {DEFI_URL_ENV} to the address \
                     of a running defi-node (for example http://127.0.0.1:7100)"
                ),
            )
        })?;
        let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
        Ok(Self { client, base })
    }

    /// `POST /api/defi/pools/{pool_id}/quote`
    pub async fn quote(&self, pool_id: u64, direction: QuoteDirection, amount_in: u128) -> Result<FixtureQuote> {
        let no_answer = |err: reqwest::Error| {
            fail(CliErrorCode::ConnectionError, format!("no complete answer from the DeFi service: {}", err.without_url()))
        };
        let response = self
            .client
            .post(service_url::join(&self.base, &["api", "defi", "pools", &pool_id.to_string(), "quote"]))
            .json(&json!({ "amount_in": amount_in.to_string(), "direction": direction }))
            .send()
            .await
            .map_err(no_answer)?;
        let status = response.status();
        let body = response.bytes().await.map_err(no_answer)?;
        if !status.is_success() {
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let code = match status.as_u16() {
                404 | 501 => CliErrorCode::NotFound,
                400 | 422 => CliErrorCode::ValidationError,
                _ => CliErrorCode::UserError,
            };
            let reason = value["reason"].as_str().unwrap_or("no reason given");
            return Err(fail(code, format!("the DeFi service answered {status}: {reason}")));
        }
        let unexpected = |what: &str| fail(CliErrorCode::UserError, format!("the DeFi service's quote was refused: {what}"));
        let answer: Answer =
            serde_json::from_slice(&body).map_err(|_| unexpected("it is not in the form defi-node sends"))?;
        if !answer.simulated || answer.custodial || answer.settlement != "none" {
            return Err(unexpected("it is not marked as simulated, non-custodial and unsettled"));
        }
        if answer.pool_id != pool_id || answer.direction != direction || exact(&answer.amount_in) != Some(amount_in) {
            return Err(unexpected("it answers a different request"));
        }
        let amount_out = exact(&answer.amount_out).ok_or_else(|| unexpected("amount_out is not an integer"))?;
        Ok(FixtureQuote { pool_id, direction, amount_in, amount_out })
    }
}
