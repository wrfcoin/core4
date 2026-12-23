//! Client for storage-providers' `storage-node` (`crates/storage-node/src/main.rs`).
//!
//! There is no default address: without `WRFCOIN_STORAGE_API_URL` every call is
//! unavailable. Each request is sent once, and the chain node's bearer token is never sent.

use crate::errors::{CliError, CliErrorCode};
use crate::service_url;
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

pub const STORAGE_URL_ENV: &str = "WRFCOIN_STORAGE_API_URL";

fn fail(code: CliErrorCode, message: impl Into<String>) -> anyhow::Error {
    CliError::new(code, message).into()
}

/// How the node names stored content: `provider:hash`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ContentId {
    pub provider: String,
    pub hash: String,
}

impl ContentId {
    /// From `provider:hash`, or from a bare hash and the network it is on.
    pub fn parse(id: &str, network: Option<&str>) -> Result<Self> {
        let (provider, hash) = match (id.split_once(':'), network) {
            (Some((provider, _)), Some(network)) if provider != network => {
                return Err(fail(
                    CliErrorCode::ValidationError,
                    format!("the content id is on {provider}, not on {network}"),
                ));
            },
            (Some(parts), _) => parts,
            (None, Some(network)) => (network, id),
            (None, None) => ("", id),
        };
        if provider.is_empty() || hash.is_empty() {
            return Err(fail(
                CliErrorCode::ValidationError,
                "give the content id as provider:hash (for example ipfs:<cid>), or the hash and its network",
            ));
        }
        Ok(Self { provider: provider.to_string(), hash: hash.to_string() })
    }
}

impl std::fmt::Display for ContentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.provider, self.hash)
    }
}

/// The node's answer to `POST /api/store`.
#[derive(Clone, Debug, Deserialize)]
pub struct Stored {
    pub content_id: ContentId,
    pub timestamp: u64,
    pub size: u64,
}

pub struct StorageNodeClient {
    client: Client,
    base: url::Url,
}

impl StorageNodeClient {
    pub fn from_env() -> Result<Self> {
        let raw = std::env::var(STORAGE_URL_ENV).unwrap_or_default();
        let base = service_url::parse(STORAGE_URL_ENV, &raw)?.ok_or_else(|| {
            fail(
                CliErrorCode::NotFound,
                format!(
                    "storage is unavailable: no storage node is configured. Set {STORAGE_URL_ENV} to the address \
                     of a running storage-node (for example http://127.0.0.1:7001)"
                ),
            )
        })?;
        let client = Client::builder().timeout(Duration::from_secs(60)).build()?;
        Ok(Self { client, base })
    }

    pub fn base_url(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    async fn send(&self, method: Method, path: &[&str], body: Option<Value>) -> Result<(StatusCode, Vec<u8>)> {
        let mut request = self.client.request(method, service_url::join(&self.base, path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let no_answer = |err: reqwest::Error| {
            fail(CliErrorCode::ConnectionError, format!("no complete answer from the storage node: {}", err.without_url()))
        };
        let response = request.send().await.map_err(no_answer)?;
        let status = response.status();
        Ok((status, response.bytes().await.map_err(no_answer)?.to_vec()))
    }

    /// Store `data`, on the node's default provider when none is named.
    pub async fn store(&self, data: &[u8], content_type: &str, provider: Option<&str>) -> Result<Stored> {
        let mut body = json!({ "data": STANDARD.encode(data), "content_type": content_type });
        if let Some(provider) = provider {
            body["provider"] = json!(provider);
        }
        let stored: Stored = decode(success(self.send(Method::POST, &["api", "store"], Some(body)).await?)?)?;
        if stored.size != data.len() as u64 {
            return Err(fail(
                CliErrorCode::UserError,
                format!("the storage node says it stored {} bytes, but {} were sent", stored.size, data.len()),
            ));
        }
        Ok(stored)
    }

    /// The stored bytes, exactly as the node returns them.
    pub async fn retrieve(&self, id: &ContentId) -> Result<Vec<u8>> {
        success(self.send(Method::GET, &["api", "retrieve", &id.to_string()], None).await?)
    }

    /// Provider list and health. A degraded node answers 503 with the same body.
    pub async fn health(&self) -> Result<Value> {
        let (status, body) = self.send(Method::GET, &["health"], None).await?;
        if status == StatusCode::SERVICE_UNAVAILABLE {
            if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                if value["providers"].is_array() {
                    return Ok(value);
                }
            }
        }
        decode(success((status, body))?)
    }

    pub async fn stats(&self) -> Result<Value> {
        decode(success(self.send(Method::GET, &["stats"], None).await?)?)
    }
}

fn decode<T: for<'de> Deserialize<'de>>(body: Vec<u8>) -> Result<T> {
    serde_json::from_slice(&body).map_err(|err| {
        fail(CliErrorCode::UserError, format!("the answer is not one a storage-node gives: {err}"))
    })
}

/// The body of a successful answer; otherwise an error with the node's own reason.
fn success((status, body): (StatusCode, Vec<u8>)) -> Result<Vec<u8>> {
    if status.is_success() {
        return Ok(body);
    }
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reason = value["reason"].as_str().or(value["error"].as_str()).unwrap_or("no reason given");
    let code = match status.as_u16() {
        401 | 403 => CliErrorCode::AuthError,
        404 | 501 => CliErrorCode::NotFound,
        429 => CliErrorCode::RateLimitError,
        400 | 413 | 422 => CliErrorCode::ValidationError,
        503 | 504 => CliErrorCode::ConnectionError,
        _ => CliErrorCode::UserError,
    };
    Err(fail(code, format!("the storage node answered {status}: {reason}")))
}
