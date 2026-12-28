//! The governance public keys a command checks against.
//!
//! They come from `--allowlist`. Away from chain 111 the variable
//! `WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS` may supply them instead. Without at
//! least one key the command refuses.

use anyhow::{Result, bail};
use wrfcoin_shared_protocol::crypto::domain_signing::ORACLE_GOVERNANCE_PUBKEYS_ENV;
use wrfcoin_shared_protocol::crypto::mainnet;

/// The keys for a command about `chain_id`, lowercase hex, never empty.
pub(crate) fn governance_keys(flag: Option<&str>, chain_id: &str) -> Result<Vec<String>> {
    let on_mainnet = chain_id.trim() == mainnet::CHAIN_ID;
    let value = match flag {
        Some(raw) => raw.to_string(),
        None if on_mainnet => String::new(),
        None => std::env::var(ORACLE_GOVERNANCE_PUBKEYS_ENV).unwrap_or_default(),
    };
    let keys: Vec<String> = value
        .split(',')
        .map(|key| key.trim().to_ascii_lowercase())
        .filter(|key| !key.is_empty())
        .collect();
    if keys.is_empty() {
        if on_mainnet {
            bail!(
                "no governance allowlist: on chain {} pass --allowlist with the governance public \
                 keys (hex, comma-separated); the environment is not used there",
                mainnet::CHAIN_ID
            );
        }
        bail!(
            "no governance allowlist: pass --allowlist with the governance public keys (hex, \
             comma-separated) or set {ORACLE_GOVERNANCE_PUBKEYS_ENV}"
        );
    }
    // A mistyped key would match nobody, and a check against it would say so little.
    if let Some(bad) = keys.iter().find(|key| hex::decode(key).map_or(true, |bytes| bytes.len() != 32)) {
        bail!("governance allowlist: {bad:?} is not a public key (64 hex characters)");
    }
    Ok(keys)
}

/// Whether `public_key` (hex) is one of `keys`.
pub(crate) fn is_governance_key(keys: &[String], public_key: &str) -> bool {
    let public_key = public_key.trim().to_ascii_lowercase();
    keys.contains(&public_key)
}
