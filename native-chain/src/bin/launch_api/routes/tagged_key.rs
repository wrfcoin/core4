//! Post-quantum hybrid account upgrade routes (`pq_hybrid_sig_v1`; Stage 2D).
//!
//! - `GET /accounts/{address}/tagged-key`: public read of the account's
//!   `AuthorizationRule::TaggedKey` status, active suite, `KeyId`, next
//!   declaration nonce, and whether `tagged_key_upgrade_active(tip + 1)` holds.
//! - `POST /accounts/tagged-key/upgrade`: admits a dual-authorized
//!   [`TaggedKeyUpgradePayload`], dry-runs [`apply_upgrade`] against this
//!   node's `State` at `tip + 1` so callers get exact refusals instead of
//!   silent block-assembly drops, and enqueues `TransactionType::TaggedKeyUpgrade`.
//!
//! Non-consensus HTTP ingress: consensus (`tagged_key::apply_upgrade`) remains
//! the sole authority at block inclusion height.

use std::collections::BTreeMap;

use actix_web::{HttpRequest, Responder, http::StatusCode, web};
use serde::Serialize;
use wrfcoin_native_chain::blockchain::transaction::TransactionType;
use wrfcoin_native_chain::common::types::Address;
use wrfcoin_native_chain::security::api_auth::ApiRole;
use wrfcoin_shared_protocol::accounts::authorization::AuthorizationRule;
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, apply_upgrade, tagged_key_upgrade_active,
};
use wrfcoin_shared_protocol::blockchain::state::same_station_owner_at_height;
use wrfcoin_shared_protocol::crypto::chain_binding::ChainIdentity;

use crate::helpers::{
    enforce_legacy_submit_rate_limit, enqueue_protocol_transaction_with_nonce, envelope_error,
    envelope_success, require_role,
};
use crate::state::AppState;

/// Largest JSON body accepted by `POST /accounts/tagged-key/upgrade`.
/// Fits even a hybrid ML-DSA-87 -> ML-DSA-87 rotation payload (~25 KiB).
pub const MAX_TAGGED_KEY_UPGRADE_JSON_BYTES: usize = 32 * 1024;

#[derive(Debug, Serialize)]
pub struct TaggedKeyStatus {
    pub address: String,
    pub next_height: u64,
    pub feature_active_at_next_height: bool,
    /// Monotonic declaration nonce required on the next `TaggedKeyUpgrade`.
    pub next_nonce: u64,
    pub generation: u64,
    /// True when the account's active rule is `AuthorizationRule::TaggedKey`.
    pub upgraded: bool,
    /// Active `CryptoSuiteId` wire tag (`0x10` / `0x11`) when upgraded.
    pub suite_tag: Option<u8>,
    /// Human-readable `CryptoSuiteId` variant name when upgraded.
    pub suite_name: Option<String>,
    /// Lowercase 64-hex `KeyId` when upgraded.
    pub key_id: Option<String>,
    /// True when standalone classical Ed25519 / P-256 signing is permanently
    /// disabled for this account (Owner Condition #1).
    pub classical_disabled: bool,
}

pub async fn get_tagged_key_status(
    req: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
) -> impl Responder {
    let Ok(address) = path.trim().parse::<Address>() else {
        return envelope_error(
            &req,
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "address must be a valid hex address",
        );
    };
    let chain = state.blockchain.read().await;
    let next_height = chain.height.saturating_add(1);
    let declaration = chain
        .state
        .authorization_declarations
        .get(&address)
        .cloned()
        .unwrap_or_default();
    drop(chain);

    let active_rule = declaration
        .current
        .as_ref()
        .and_then(|auth| auth.declared.as_ref());
    let (upgraded, suite_tag, suite_name, key_id, classical_disabled) = match active_rule {
        Some(AuthorizationRule::TaggedKey { suite, key_id }) => (
            true,
            Some(suite.tag()),
            Some(format!("{suite:?}")),
            Some(hex::encode(key_id.as_bytes())),
            suite.disables_classical_only_on_upgrade(),
        ),
        _ => (false, None, None, None, false),
    };

    let status = TaggedKeyStatus {
        address: address.to_string(),
        next_height,
        feature_active_at_next_height: tagged_key_upgrade_active(next_height),
        next_nonce: declaration.next_nonce,
        generation: declaration.generation,
        upgraded,
        suite_tag,
        suite_name,
        key_id,
        classical_disabled,
    };
    envelope_success(&req, StatusCode::OK, status)
}

pub async fn submit_tagged_key_upgrade(
    req: HttpRequest,
    state: web::Data<AppState>,
    body: web::Json<TaggedKeyUpgradePayload>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Contributor) {
        return resp;
    }
    let payload = body.into_inner();
    let Ok(account) = payload.account.trim().parse::<Address>() else {
        return envelope_error(
            &req,
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "account must be a valid hex address",
        );
    };

    // Dry-run against this node's State at tip + 1 before touching the mempool.
    let dry_run = {
        let chain = state.blockchain.read().await;
        let next_height = chain.height.saturating_add(1);
        if !tagged_key_upgrade_active(next_height) {
            return envelope_error(
                &req,
                StatusCode::SERVICE_UNAVAILABLE,
                "FEATURE_NOT_ACTIVE",
                format!(
                    "pq_hybrid_sig_v1 (tagged key upgrade) is not active at the next block height \
                     {next_height}"
                ),
            );
        }
        // Same refusal as state apply: a node bond owner signs bond and
        // receipt steps with the classical key the upgrade would retire.
        if chain.state.owns_node_bond(&account) {
            return envelope_error(
                &req,
                StatusCode::CONFLICT,
                "TAGGED_KEY_UPGRADE_NODE_BOND",
                "this account owns a node bond; withdraw it before upgrading the account key",
            );
        }
        let mut scratch = BTreeMap::new();
        if let Some(existing) = chain.state.authorization_declarations.get(&account) {
            scratch.insert(account, existing.clone());
        }
        let identity = ChainIdentity::active();
        let mut verify = || apply_upgrade(
            &mut scratch,
            &payload,
            next_height,
            &identity.chain_id,
            &identity.network_id,
        );
        let (result, refused) = if wrfcoin_shared_protocol::crypto::chain_binding::station_owner_upgrade_guard_active(next_height) {
            // The pool rechecks its own canonical parent at insertion. Do
            // the expensive proof verification outside this chain read lock.
            let refused = chain.state.first_owner_upgrade_refusal(&account, next_height).is_some();
            drop(chain);
            (verify(), refused)
        } else {
            // Preserve #490's signature-first, single-prefix policy below activation.
            let result = verify();
            let refused = result.as_ref().is_ok_and(|(_, suite)| {
                if !suite.disables_classical_only_on_upgrade()
                    || chain.state.classical_signing_disabled(&account, next_height)
                {
                    return false;
                }
                let owner = account.to_string();
                chain.state.station_registry.entries()
                    .any(|(_, station)| same_station_owner_at_height(&station.owner_address, &owner, next_height))
            });
            (result, refused)
        };
        if refused && result.is_ok() {
            return envelope_error(
                &req,
                StatusCode::CONFLICT,
                "TAGGED_KEY_UPGRADE_STATION_OWNER",
                "this upgrade would disable signing for registered station owner actions",
            );
        }
        result
    };
    let (_, suite) = match dry_run {
        Ok(res) => res,
        Err(error) => {
            // Each refused attempt can cost ML-DSA + Ed25519 verifications:
            // charge it to the caller's failed-submit budget.
            if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                return resp;
            }
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "TAGGED_KEY_UPGRADE_REJECTED",
                error.to_string(),
            );
        },
    };

    let nonce = payload.nonce;
    let value = match serde_json::to_value(&payload) {
        Ok(value) => value,
        Err(_) => {
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "VALIDATION_ERROR",
                "upgrade payload is not serializable",
            );
        },
    };
    match enqueue_protocol_transaction_with_nonce(
        state.clone(),
        TransactionType::TaggedKeyUpgrade,
        &account.to_string(),
        value,
        nonce,
    )
    .await
    {
        Ok(accepted) => envelope_success(
            &req,
            StatusCode::ACCEPTED,
            serde_json::json!({
                "accepted": true,
                "tx_id": accepted.id,
                "tx_type": accepted.tx_type,
                "account": account.to_string(),
                "nonce": nonce,
                "suite_tag": suite.tag(),
                "suite_name": format!("{suite:?}"),
            }),
        ),
        Err(err) => envelope_error(&req, StatusCode::BAD_REQUEST, "TRANSACTION_REJECTED", err),
    }
}
