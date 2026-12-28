//! The address of an optional service, read from an environment variable.

use crate::errors::{CliError, CliErrorCode};
use anyhow::Result;
use url::Url;

/// `raw` as an http(s) base address without a trailing slash or `/api`; `None` when it is empty.
///
/// The address is shown in results, so one that carries a user name, password, query or fragment is
/// refused. No error repeats the address.
pub fn parse(env_var: &str, raw: &str) -> Result<Option<Url>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let refuse = |why: &str| CliError::new(CliErrorCode::ConfigError, format!("{env_var} {why}"));
    let mut url = Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| refuse("is not an http(s) address"))?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(refuse("must be a plain address, with no user name, password, query or fragment").into());
    }
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/api").unwrap_or(path).to_string();
    url.set_path(&path);
    Ok(Some(url))
}

/// Adds path segments, each one escaped.
pub fn join(base: &Url, path: &[&str]) -> Url {
    let mut url = base.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop_if_empty().extend(path);
    }
    url
}
