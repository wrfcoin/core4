use actix_web::{HttpRequest, HttpResponse, Responder, http::StatusCode, web};
use serde::{Deserialize, Serialize};

use crate::helpers::{
    build_transparent_opt_out_payload, enforce_contribution_commit_rate_limit,
    enforce_legacy_authenticated_submit_rate_limit, enforce_legacy_submit_rate_limit,
    enforce_permissionless_replay_protection, enforce_permissionless_submit_rate_limit,
    enqueue_protocol_transaction, enqueue_protocol_transaction_with_nonce_and_fee, envelope_error,
    envelope_success, feature_disabled_envelope_with_hint, refuse_seen_permissionless_replay_key,
    release_permissionless_replay_key, require_role, resolve_forecast_submitter,
    submit_protocol_transaction, validate_commit_hash, validate_nonce, validate_participant_id,
    validate_station_id, validate_timestamp,
};
use crate::state::{
    AppState, DEFAULT_CONTRIBUTION_STATUS_PAGE_SIZE, MAX_CONTRIBUTION_STATUS_PAGE_SIZE,
};
use wrfcoin_native_chain::blockchain::transaction::{
    CommitPayload, ComputeReceipt, ForecastArtifactManifest, ForecastVerificationReceipt,
    RevealPayload, SensorProvenance, Transaction, TransactionType,
};
use wrfcoin_native_chain::common::types::Address;
use wrfcoin_native_chain::crypto::hash::hash_bytes;
#[cfg(feature = "p2p")]
use wrfcoin_p2p::P2pCommand;
use wrfcoin_native_chain::crypto::signature::{PublicKey, Signature};
use wrfcoin_native_chain::security::api_auth::ApiRole;
use wrfcoin_shared_protocol::station_registry::ContributionProvenanceClass;

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub struct LegacyTransactionSubmitRequest {
    pub from: Option<String>,
    pub to: Option<String>,
    pub amount: Option<u64>,
    #[serde(default)]
    pub transparent_opt_out: bool,
    #[serde(default)]
    pub transparent_opt_out_reason: Option<String>,
    /// Hex ed25519 public key of the `from` account, required for transparent
    /// transfers so the server never mints an unauthorized debit (#1727).
    #[serde(default)]
    pub auth_pubkey: Option<String>,
    /// Hex ed25519 signature over the canonical transparent-transfer
    /// authorization message, produced by the `from` account key (#1727).
    /// The signature must cover the required request nonce.
    #[serde(default)]
    pub auth_signature: Option<String>,
    /// Required per-request nonce for replay protection (#1846/#1882).
    ///
    /// The server records `from:nonce` in the replay-seen set
    /// and rejects any subsequent request with the same pair, preventing
    /// replay of a stolen bearer token. Public launch ingress rejects requests
    /// without a nonce so the legacy compatibility endpoint cannot bypass the
    /// shared replay guard.
    ///
    /// For transparent transfers (`transparent_opt_out=true`) the nonce is
    /// also incorporated into the `auth_signature` message (as a u64
    /// parsed from this string); clients must sign with the same nonce.
    #[serde(default)]
    pub nonce: Option<String>,
    /// WebAuthn P-256 passkey authorization of the transfer, in the shape
    /// `TransparentTransferPayload::verify_passkey_authorization` checks
    /// (credential bound to `from`, assertion over the from|to|amount|nonce
    /// transfer challenge). Used only when `auth_pubkey`/`auth_signature` are
    /// absent, and only once `passkey_p256_auth` is active at tip+1 (#2169).
    #[serde(default)]
    pub passkey_auth: Option<wrfcoin_shared_protocol::accounts::passkey::PasskeyAuthorization>,
    /// A sponsor's signed promise to pay this transfer's fee (sponsored first
    /// sends). Accepted only once `paymaster` is active at tip+1, and only
    /// when it passes every stateless rule for this exact transfer.
    #[serde(default)]
    pub sponsorship: Option<wrfcoin_shared_protocol::accounts::paymaster::SponsorAuthorization>,
    /// A registered session key's signature over the transfer
    /// (`session_key_transfer_authorization_message`). Used only when neither
    /// `auth_pubkey`/`auth_signature` nor `passkey_auth` is supplied, and only
    /// once `session_keys` is active at tip+1. The node also pre-checks the
    /// key's on-chain scope and limits so an over-limit send fails fast.
    #[serde(default)]
    pub session_key_auth: Option<wrfcoin_shared_protocol::blockchain::transaction::SessionKeyTransferAuth>,
    /// The network fee the wallet showed the user, in base units (burned
    /// transfer fee, `transfer_fee_burn`). Optional: when absent the node
    /// declares the fee the chain requires. Once the fee is in force at the
    /// next block, a value below it is refused with `FEE_BELOW_MINIMUM` before
    /// any replay or rate state changes. The chain debits exactly its own fee,
    /// never more, whatever is declared here.
    #[serde(default)]
    pub fee: Option<u64>,
    /// WebAuthn assertion from the account's registered security key
    /// (`security_key_spend`), over `security_key::spend_challenge(from,
    /// ed25519 preimage)`. Required, alongside `auth_pubkey`/`auth_signature`,
    /// when the `from` account has a security-key policy in force at tip+1;
    /// ignored otherwise.
    #[serde(default)]
    pub security_key_auth: Option<wrfcoin_shared_protocol::accounts::security_key::SecurityKeyAssertionWire>,
    /// Hybrid post-quantum (`0x10` Ed25519+ML-DSA-65 or `0x11` Ed25519+ML-DSA-87)
    /// spend proof over `tagged_debit_message(suite, transfer_preimage)` (Stage 2D).
    /// Required when the `from` account has upgraded to `AuthorizationRule::TaggedKey`
    /// or is a native `addr_v2` hybrid PQ account once `pq_hybrid_sig_v1` is active.
    #[serde(default)]
    pub tagged_key_auth: Option<wrfcoin_shared_protocol::accounts::tagged_key::TaggedKeySpendProofWire>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PermissionlessSubmitRequest {
    pub signer_public_key: String,
    pub signature: String,
    pub nonce: String,
    pub timestamp: i64,
    pub tx_type: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ContributionCommitRequest {
    pub contributor: String,
    pub station_id: String,
    pub commit_hash: String,
    /// Contributor's hex-encoded ed25519 public key (#1848).
    #[serde(default)]
    pub auth_pubkey: Option<String>,
    /// Hex-encoded ed25519 signature over the canonical commit-authorization
    /// message, produced by the holder of `auth_pubkey` (#1848).
    #[serde(default)]
    pub auth_signature: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ContributionRevealRequest {
    pub contributor: String,
    pub station_id: String,
    pub payload: serde_json::Value,
    pub nonce: String,
    pub commit_hash: String,
    pub timestamp: Option<i64>,
    pub data_cid: Option<String>,
    pub data_hash: Option<String>,
    pub storage_provider: Option<String>,
    pub compute_receipt: Option<ComputeReceipt>,
    pub provenance: Option<SensorProvenance>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ContributionStatusResponse {
    pub commit_id: String,
    pub station_id: Option<String>,
    pub contribution_type: Option<String>,
    pub committed_at: Option<u64>,
    pub commit_expires_at: Option<u64>,
    pub reveal_expires_at: Option<u64>,
    pub revealed_at: Option<u64>,
    /// Only the single-commit lookup on 111 can include this. The result
    /// belongs to the exact included observation, regardless of payment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_receipt: Option<ComputeReceipt>,
    pub provenance_class: Option<ContributionProvenanceClass>,
    #[serde(serialize_with = "crate::routes::decimal::option_u128")]
    pub reward_amount: Option<u128>,
    pub reward_finalized: bool,
    pub reward_status: String,
    pub approvals: usize,
    pub rejections: usize,
    pub has_quorum: bool,
    pub oracle_quorum: usize,
    pub status: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ContributionStatusListResponse {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub items: Vec<ContributionStatusResponse>,
}

#[derive(Debug, Deserialize)]
pub struct ContributionStatusQuery {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub status: Option<String>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Whether the mempool refused a transfer because it already holds one from the
/// same account with the same nonce. That one can still reach a block, so this
/// is no refusal of the payment. Developer kits also match these two texts.
fn already_pending(refusal: &str) -> bool {
    ["Launch protocol replay detected", "Transaction already in mempool"]
        .iter()
        .any(|text| refusal.ends_with(text))
}

pub async fn submit_transaction_compat(
    req: HttpRequest,
    state: web::Data<AppState>,
    body: web::Json<LegacyTransactionSubmitRequest>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Contributor) {
        return resp;
    }

    let from = body.from.as_deref().unwrap_or("").trim();
    let to = body.to.as_deref().unwrap_or("").trim();
    let amount = body.amount.unwrap_or_default();
    let transparent_opt_out = body.transparent_opt_out;
    if from.is_empty() || to.is_empty() || amount == 0 {
        return envelope_error(
            &req,
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "from, to, and positive amount are required",
        );
    }
    if from.parse::<Address>().is_err() || to.parse::<Address>().is_err() {
        return envelope_error(
            &req,
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "from and to must be valid hex addresses",
        );
    }

    // #1846/#1882: require a per-request nonce for replay protection.
    // Replay check runs BEFORE rate limiting so replayed requests do not
    // consume rate-limit budget (a replayed nonce is not a new request).
    let nonce_u64: u64 = match body.nonce.as_deref() {
        None => {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                "nonce is required",
            );
        },
        Some(raw) => {
            let trimmed = raw.trim();
            if let Err(resp) = validate_nonce(&req, trimmed) {
                return resp;
            }
            match trimmed.parse::<u64>() {
                Ok(n) => n,
                Err(_) => {
                    return envelope_error(
                        &req,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "VALIDATION_ERROR",
                        "nonce must be a non-negative integer when provided",
                    );
                },
            }
        },
    };

    // The former default manufactured hash-shaped privacy fields and returned
    // 202 even though consensus rejects that payload as an invalid MLSAG. Refuse
    // before replay/rate-limit state changes so an unavailable feature burns no
    // caller nonce or request budget (#3235).
    if !transparent_opt_out {
        return feature_disabled_envelope_with_hint(
            &req,
            "confidential_transfer",
            "set transparent_opt_out=true with auth_pubkey/auth_signature (#1727); \
             confidential transfers are tracked in #2080; backend wallet replacement is #1165",
        );
    }

    // Burned transfer fee (`transfer_fee_burn`): what the transfer would pay
    // in the block it is mined in (tip+1). Refused before replay/rate-limit
    // state changes, like an unavailable feature (#3235), when the wallet
    // declared less than the chain requires. `declared_fee` is 0 on a chain
    // that schedules no fee, so the envelope is unchanged there.
    let next_height = state.blockchain.read().await.height.saturating_add(1);
    let required_fee = wrfcoin_shared_protocol::consensus::transfer_fee::transfer_fee_at(next_height);
    let declared_fee =
        wrfcoin_shared_protocol::consensus::transfer_fee::transfer_fee_to_declare(next_height);
    if let Some(required) = required_fee {
        let format_wrf = wrfcoin_shared_protocol::consensus::transfer_fee::format_wrf;
        if let Some(offered) = body.fee.filter(|offered| *offered < required) {
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "FEE_BELOW_MINIMUM",
                format!(
                    "this transfer costs a network fee of {} WRF ({required} base units), which \
                     is burned; the request offered {offered} base units. Send fee >= {required}, \
                     or attach a sponsorship that pays it",
                    format_wrf(required)
                ),
            );
        }
        if let Some(sponsorship) = body.sponsorship.as_ref().filter(|s| s.fee < required) {
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "FEE_BELOW_MINIMUM",
                format!(
                    "the sponsorship pays {} base units; the network fee is {} WRF ({required} \
                     base units, burned)",
                    sponsorship.fee,
                    format_wrf(required)
                ),
            );
        }
    }

    // Set when the `from` account's security-key policy is in force at tip+1
    // and the supplied assertion verified; carried as `security_key_auth`.
    let mut security_key_member = None;
    // Set when a hybrid PQ `tagged_key_auth` spend proof verified; carried as
    // `tagged_key_auth` in `Transaction::data` (Stage 2D).
    let mut tagged_key_member = None;
    let (tx_type, payload_value, privacy_mode) = {
        // #1727: a transparent transfer debits `from` with no per-input
        // signature, so it must carry a verifiable `from`-bound authorization.
        // The server cannot sign for the user, so the client must supply it.
        let ed25519_auth = match (body.auth_pubkey.as_deref(), body.auth_signature.as_deref()) {
            (Some(pk), Some(sig)) if !pk.trim().is_empty() && !sig.trim().is_empty() => {
                Some((pk.trim().to_string(), sig.trim().to_string()))
            },
            _ => None,
        };
        let payload = match (ed25519_auth, body.passkey_auth.clone()) {
            (Some((auth_pubkey, auth_signature)), _) => {
                let payload = build_transparent_opt_out_payload(
                    from,
                    to,
                    amount,
                    body.transparent_opt_out_reason.as_deref(),
                    Some(auth_pubkey),
                    Some(auth_signature),
                );
                // Fail fast on a bad/forged authorization rather than enqueueing a tx
                // the mempool would reject. Bind authorization to the required caller
                // nonce so a captured request cannot be replayed on the legacy lane.
                if !payload.verify_authorization(nonce_u64) {
                    // #3258 review R1: every failed authorization — each one costs an
                    // ed25519 verification and an address derivation — is charged to
                    // the legacy submit rate limit, so forged attempts cannot be
                    // driven without bound. The limiter is keyed by the caller's
                    // bearer token, never by `from`, so this spends only the caller's
                    // own budget. Authenticated requests are charged to a separate
                    // per-`from` budget after the replay check below, so a replay
                    // costs no budget (#1846) and one relayed user's failures never
                    // starve another user's sends on a shared token (#3337).
                    if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                        return resp;
                    }
                    return envelope_error(
                        &req,
                        StatusCode::BAD_REQUEST,
                        "AUTHORIZATION_INVALID",
                        "auth_signature does not verify for auth_pubkey over from|to|amount|nonce, \
                         or auth_pubkey does not derive to from",
                    );
                }
                // `security_key_spend`: the State-backed debit check at the
                // height the transfer would be mined at. For an account
                // without a security-key policy this is the ed25519 check
                // above again; for a protected account it also needs a valid
                // `security_key_auth`, so a phrase-only send is refused here
                // instead of being silently dropped at block assembly.
                let checked = {
                    let chain = state.blockchain.read().await;
                    let next_height = chain.height.saturating_add(1);
                    let required = wrfcoin_shared_protocol::accounts::security_key::security_key_active(next_height)
                        && from.parse::<Address>().ok().is_some_and(|account| {
                            chain.state.authorization_declarations.get(&account)
                                .and_then(wrfcoin_shared_protocol::accounts::security_key::stored_policy)
                                .is_some_and(|policy| policy.enforced_at(next_height))
                        });
                    let result = payload.authorize_with_view_and_security_key(
                        &chain.state,
                        nonce_u64,
                        next_height,
                        wrfcoin_shared_protocol::accounts::authorization::DEBIT_TIME_UNPLUMBED_2168,
                        body.security_key_auth.as_ref(),
                    );
                    (required, result)
                };
                match checked {
                    (required, Ok(())) => {
                        if required {
                            security_key_member = body.security_key_auth.clone();
                        }
                    },
                    (_, Err(wrfcoin_shared_protocol::accounts::authorization::AuthorizationError::SecurityKeyRequired)) => {
                        return envelope_error(
                            &req,
                            StatusCode::BAD_REQUEST,
                            "SECURITY_KEY_REQUIRED",
                            "this account requires its security key to send: add security_key_auth \
                             (a WebAuthn assertion over the security-key spend challenge)",
                        );
                    },
                    (
                        _,
                        Err(
                            wrfcoin_shared_protocol::accounts::authorization::AuthorizationError::ClassicalOnlyDisabledByUpgrade
                            | wrfcoin_shared_protocol::accounts::authorization::AuthorizationError::TaggedSignatureRequired,
                        ),
                    ) => {
                        return envelope_error(
                            &req,
                            StatusCode::BAD_REQUEST,
                            "TAGGED_KEY_REQUIRED",
                            "this account upgraded to a post-quantum hybrid key: standalone \
                             classical Ed25519 signatures are disabled; supply tagged_key_auth",
                        );
                    },
                    (_, Err(error)) => {
                        if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                            return resp;
                        }
                        return envelope_error(
                            &req,
                            StatusCode::BAD_REQUEST,
                            "SECURITY_KEY_INVALID",
                            error.to_string(),
                        );
                    },
                }
                payload
            },
            (None, Some(passkey_auth)) => {
                // #2169: a passkey transfer is accepted only once
                // `passkey_p256_auth` is active at the height it would be mined
                // at (tip+1), so this node never enqueues a passkey transfer
                // that the producer self-screen and block validation would
                // still refuse. Refused before replay/rate-limit state changes,
                // like an unavailable feature (#3235).
                let next_height = state.blockchain.read().await.height.saturating_add(1);
                if !wrfcoin_shared_protocol::accounts::passkey::passkey_auth_active(next_height) {
                    return envelope_error(
                        &req,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "FEATURE_NOT_ACTIVE",
                        format!(
                            "passkey_p256_auth is not active at the next block height \
                             {next_height}; use auth_pubkey/auth_signature (ed25519)"
                        ),
                    );
                }
                let classical_disabled = {
                    let chain = state.blockchain.read().await;
                    from.parse::<Address>().ok().is_some_and(|account| {
                        let decl = wrfcoin_shared_protocol::accounts::authorization::AuthorizationView::declared(
                            &chain.state,
                            &account,
                        );
                        wrfcoin_shared_protocol::accounts::authorization::authorization_for(
                            &decl,
                            next_height,
                            wrfcoin_shared_protocol::accounts::authorization::DEBIT_TIME_UNPLUMBED_2168,
                        )
                        .disables_classical_only()
                    })
                };
                if classical_disabled {
                    return envelope_error(
                        &req,
                        StatusCode::BAD_REQUEST,
                        "TAGGED_KEY_REQUIRED",
                        "this account upgraded to a post-quantum hybrid key: standalone \
                         passkey signatures are disabled; supply tagged_key_auth",
                    );
                }
                let mut payload = build_transparent_opt_out_payload(
                    from,
                    to,
                    amount,
                    body.transparent_opt_out_reason.as_deref(),
                    None,
                    None,
                );
                payload.passkey_auth = Some(passkey_auth);
                if !payload.verify_passkey_authorization(nonce_u64) {
                    // Charged like a failed ed25519 authorization (#3258 R1):
                    // each attempt costs a P-256 verification.
                    if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                        return resp;
                    }
                    return envelope_error(
                        &req,
                        StatusCode::BAD_REQUEST,
                        "AUTHORIZATION_INVALID",
                        "passkey_auth does not verify over from|to|amount|nonce, \
                         or its credential does not derive to from",
                    );
                }
                payload
            },
            (None, None) if body.session_key_auth.is_some() => {
                let next_height = state.blockchain.read().await.height.saturating_add(1);
                if !wrfcoin_shared_protocol::accounts::session_keys::session_keys_active(next_height) {
                    return envelope_error(
                        &req,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "FEATURE_NOT_ACTIVE",
                        format!(
                            "session_keys is not active at the next block height \
                             {next_height}; use auth_pubkey/auth_signature (ed25519)"
                        ),
                    );
                }
                let mut payload = build_transparent_opt_out_payload(
                    from,
                    to,
                    amount,
                    body.transparent_opt_out_reason.as_deref(),
                    None,
                    None,
                );
                payload.session_key_auth = body.session_key_auth.clone();
                if !payload.verify_session_key_signature(nonce_u64) {
                    // Charged like a failed ed25519 authorization (#3258 R1).
                    if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                        return resp;
                    }
                    return envelope_error(
                        &req,
                        StatusCode::BAD_REQUEST,
                        "AUTHORIZATION_INVALID",
                        "session_key_auth does not verify over from|to|amount|nonce|session key",
                    );
                }
                // Advisory pre-check against the current state: is the key
                // registered to `from`, live, and is this send inside its
                // scope and limits? Consensus re-checks at apply; this only
                // spares the caller a send that would be dropped.
                let session_key = payload
                    .session_key_auth
                    .as_ref()
                    .and_then(|auth| auth.session_key_address());
                let (Ok(from_address), Ok(to_address), Some(session_key)) =
                    (from.parse::<Address>(), to.parse::<Address>(), session_key)
                else {
                    return envelope_error(
                        &req,
                        StatusCode::BAD_REQUEST,
                        "VALIDATION_ERROR",
                        "invalid session key or address",
                    );
                };
                let precheck = {
                    let chain = state.blockchain.read().await;
                    wrfcoin_shared_protocol::accounts::session_keys::check_transfer(
                        &chain.state.session_keys,
                        &from_address,
                        &session_key,
                        &to_address,
                        u128::from(amount),
                        next_height,
                    )
                };
                if let Err(err) = precheck {
                    return envelope_error(
                        &req,
                        StatusCode::FORBIDDEN,
                        "SESSION_KEY_LIMIT",
                        format!("session key cannot authorize this transfer: {err}"),
                    );
                }
                payload
            },
            (None, None) if body.tagged_key_auth.is_some() => {
                let next_height = state.blockchain.read().await.height.saturating_add(1);
                if !wrfcoin_shared_protocol::accounts::tagged_key::tagged_key_upgrade_active(next_height) {
                    return envelope_error(
                        &req,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "FEATURE_NOT_ACTIVE",
                        format!(
                            "pq_hybrid_sig_v1 is not active at the next block height \
                             {next_height}; use auth_pubkey/auth_signature (ed25519)"
                        ),
                    );
                }
                let payload = build_transparent_opt_out_payload(
                    from,
                    to,
                    amount,
                    body.transparent_opt_out_reason.as_deref(),
                    None,
                    None,
                );
                let checked = {
                    let chain = state.blockchain.read().await;
                    payload.authorize_with_view_security_and_tagged_key(
                        &chain.state,
                        nonce_u64,
                        next_height,
                        wrfcoin_shared_protocol::accounts::authorization::DEBIT_TIME_UNPLUMBED_2168,
                        None,
                        body.tagged_key_auth.as_ref(),
                    )
                };
                if let Err(error) = checked {
                    // Each refused attempt can cost an ML-DSA + Ed25519 verify.
                    if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                        return resp;
                    }
                    return envelope_error(
                        &req,
                        StatusCode::BAD_REQUEST,
                        "AUTHORIZATION_INVALID",
                        format!("tagged_key_auth failed verification: {error}"),
                    );
                }
                tagged_key_member = body.tagged_key_auth.clone();
                payload
            },
            (None, None) => {
                // #3258 review R1: a failed authorization is charged to
                // the caller's budget (see the AUTHORIZATION_INVALID arm).
                if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                    return resp;
                }
                return envelope_error(
                    &req,
                    StatusCode::BAD_REQUEST,
                    "VALIDATION_ERROR",
                    "transparent transfers require auth_pubkey and auth_signature \
                     (ed25519 over from|to|amount|nonce) from the from-account key, \
                     tagged_key_auth once pq_hybrid_sig_v1 is active, or passkey_auth \
                     once passkey_p256_auth is active",
                );
            },
        };
        let mut payload = payload;
        if let Some(sponsorship) = body.sponsorship.clone() {
            // Sponsored first sends: refused before replay/rate-limit state
            // changes, like an unavailable feature (#3235), unless `paymaster`
            // is active at the height this transfer would be mined at.
            let next_height = state.blockchain.read().await.height.saturating_add(1);
            if !wrfcoin_shared_protocol::accounts::paymaster::sponsorship_active(next_height) {
                return envelope_error(
                    &req,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "FEATURE_NOT_ACTIVE",
                    format!(
                        "paymaster is not active at the next block height {next_height}; \
                         send without a sponsorship"
                    ),
                );
            }
            if let Err(err) = sponsorship.check(from, to, amount, nonce_u64, next_height) {
                // Charged like a failed authorization (#3258 R1): each attempt
                // costs an ed25519 verification.
                if let Err(resp) = enforce_legacy_submit_rate_limit(&req, &state).await {
                    return resp;
                }
                return envelope_error(
                    &req,
                    StatusCode::BAD_REQUEST,
                    "SPONSORSHIP_INVALID",
                    err.to_string(),
                );
            }
            payload.sponsorship = Some(sponsorship);
        }
        let mut value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
        if let (Some(proof), Some(object)) = (security_key_member.take(), value.as_object_mut()) {
            object.insert(
                wrfcoin_shared_protocol::accounts::security_key::SECURITY_KEY_AUTH_MEMBER.to_string(),
                serde_json::to_value(proof).unwrap_or(serde_json::Value::Null),
            );
        }
        if let (Some(proof), Some(object)) = (tagged_key_member.take(), value.as_object_mut()) {
            object.insert(
                wrfcoin_shared_protocol::accounts::tagged_key::TAGGED_KEY_AUTH_MEMBER.to_string(),
                serde_json::to_value(proof).unwrap_or(serde_json::Value::Null),
            );
        }
        (TransactionType::Transfer, value, "transparent_opt_out")
    };

    // Send allowlist: refuse here, with a clear code, a transparent transfer
    // the sender's policy will refuse at apply. Advisory only: consensus
    // (`BalanceTransfer`) is the authority whatever app built the transfer.
    if tx_type == TransactionType::Transfer {
        let refusal = {
            let chain = state.blockchain.read().await;
            super::send_allowlist::transfer_refusal(&chain.state, from, to, chain.height.saturating_add(1))
        };
        if let Some(message) = refusal {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "SEND_ALLOWLIST_DESTINATION_REFUSED",
                message,
            );
        }
    }

    // Deduplicate only after the caller has proved authorization. Recording
    // an unsigned or forged request here earlier let an attacker reserve a
    // victim's from+nonce for the full permissionless replay TTL (#3258).
    //
    // #3337 order: (1) refuse an already-observed replay read-only, before
    // any budget is charged (#1846); (2) charge the authenticated budget;
    // (3) only then reserve the key (atomic, durable); (4) hand it back if
    // the mempool refuses the transfer. A rate-limited or refused transfer
    // never entered the mempool and stays retryable at the same nonce, and a
    // 429 costs no storage write.
    let from_canonical = from
        .parse::<Address>()
        .map(|addr| addr.to_hex())
        .unwrap_or_else(|_| from.to_ascii_lowercase());
    let replay_key = format!("legacy:{from_canonical}:{nonce_u64}");
    if let Err(resp) = refuse_seen_permissionless_replay_key(&req, &state, &replay_key).await {
        return resp;
    }

    // #3337: authenticated transfers are charged per signed `from` (plus a
    // per-token ceiling), not to the bearer's failed-authorization budget
    // charged above (#3258 R1) — the backend relays every user with one token.
    if let Err(resp) = enforce_legacy_authenticated_submit_rate_limit(&req, &state, from).await {
        return resp;
    }

    // Atomic reservation: a concurrent duplicate that passed the read-only
    // check above is refused here, so two copies can never both enqueue.
    let reserved_at =
        match enforce_permissionless_replay_protection(&req, &state, &replay_key).await {
            Ok(reserved_at) => reserved_at,
            Err(resp) => return resp,
        };

    let accepted = match enqueue_protocol_transaction_with_nonce_and_fee(
        state.clone(),
        tx_type,
        from,
        payload_value,
        nonce_u64,
        declared_fee,
    )
    .await
    {
        Ok(accepted) => accepted,
        Err(err) => {
            release_permissionless_replay_key(&state, &replay_key, reserved_at).await;
            if already_pending(&err) {
                return envelope_error(
                    &req,
                    StatusCode::CONFLICT,
                    "TRANSACTION_ALREADY_PENDING",
                    err,
                );
            }
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "TRANSACTION_REJECTED",
                err,
            );
        },
    };

    envelope_success(
        &req,
        StatusCode::ACCEPTED,
        serde_json::json!({
            "accepted": true,
            "tx_id": accepted.id,
            "tx_type": accepted.tx_type,
            "from": from,
            "to": to,
            "amount": amount.to_string(),
            "privacy_mode": privacy_mode,
            "transparent_opt_out": transparent_opt_out,
            "sponsored": body.sponsorship.is_some(),
            // Burned transfer fee: what this transfer declares and, once the
            // fee is in force at the next block, who pays it. Base units as a
            // decimal string, like `amount`.
            "fee": declared_fee.to_string(),
            "fee_burned": required_fee.is_some(),
            "fee_paid_by": match (required_fee, body.sponsorship.is_some()) {
                (None, _) => serde_json::Value::Null,
                (Some(_), true) => serde_json::json!("sponsor"),
                (Some(_), false) => serde_json::json!("sender"),
            },
            "default_privacy_mode": "feature_disabled",
            "transparent_mode_note": "supported transfers require transparent_opt_out=true with from-account authorization (#1727)",
        }),
    )
}

fn build_permissionless_signing_message(
    req: &HttpRequest,
    body: &PermissionlessSubmitRequest,
) -> Result<String, HttpResponse> {
    let canonical_payload = serde_json::to_string(&body.payload).map_err(|_| {
        envelope_error(
            req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "payload must be valid JSON for canonical signing",
        )
    })?;
    Ok(format!(
        "permissionless-v1|{}|{}|{}|{}|{}",
        body.signer_public_key.trim(),
        body.nonce.trim(),
        body.timestamp,
        body.tx_type.trim().to_ascii_lowercase(),
        canonical_payload
    ))
}

pub async fn submit_permissionless_transaction(
    req: HttpRequest,
    state: web::Data<AppState>,
    body: web::Json<PermissionlessSubmitRequest>,
) -> impl Responder {
    if let Err(resp) = validate_nonce(&req, &body.nonce) {
        return resp;
    }
    if let Err(resp) = validate_timestamp(&req, body.timestamp, "timestamp") {
        return resp;
    }
    if body.tx_type.trim().to_ascii_lowercase() != "data_analysis" {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            "tx_type must be data_analysis for permissionless lane",
        );
    }

    let signer_key = match PublicKey::from_hex(body.signer_public_key.trim()) {
        Ok(pk) => pk,
        Err(_) => {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_ERROR",
                "signer_public_key must be an ed25519 public key hex string",
            );
        },
    };

    let signature = match Signature::from_hex(body.signature.trim()) {
        Ok(sig) => sig,
        Err(_) => {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_ERROR",
                "signature must be a valid ed25519 signature hex string",
            );
        },
    };

    let signing_message = match build_permissionless_signing_message(&req, &body) {
        Ok(message) => message,
        Err(resp) => return resp,
    };
    if !signer_key.verify(signing_message.as_bytes(), &signature) {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "SIGNATURE_INVALID",
            "signature did not verify for signer_public_key and canonical payload",
        );
    }

    // The replay key is taken only AFTER the signature verifies (#3258 review
    // R3): this route needs no role, so recording it earlier let anyone who
    // knows a signer's public key pre-burn that signer's nonces with junk
    // signatures. #3337 order: (1) refuse an already-observed replay
    // read-only, before the throttle, so a verified replay spends no budget;
    // (2) throttle; (3) validate the payload; (4) only then reserve the key
    // (atomic, durable); (5) hand it back if the mempool refuses. A
    // submission that is throttled, malformed or refused never entered the
    // mempool and stays retryable at the same nonce, and a throttled retry
    // loop writes no storage.
    // The replay key and rate-limit bucket use the canonical trimmed signer
    // key and trimmed nonce (matching `build_permissionless_signing_message`)
    // so whitespace variants of the same signed request cannot bypass replay
    // protection or throttling.
    let signer_canonical = signer_key.to_hex();
    let nonce_canonical = body.nonce.trim();
    let replay_key = hash_bytes(format!("{}|{}", signer_canonical, nonce_canonical).as_bytes())
        .to_string();
    if let Err(resp) = refuse_seen_permissionless_replay_key(&req, &state, &replay_key).await {
        return resp;
    }

    let signer_fingerprint = hash_bytes(signer_canonical.as_bytes()).to_string();
    if let Err(resp) =
        enforce_permissionless_submit_rate_limit(&req, &state, &signer_fingerprint).await
    {
        return resp;
    }

    let payload_object = match body.payload.as_object() {
        Some(map) => map,
        None => {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_ERROR",
                "payload must be a JSON object",
            );
        },
    };

    let from = match payload_object.get("from").and_then(|value| value.as_str()) {
        Some(value) if !value.trim().is_empty() => value.trim(),
        _ => {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_ERROR",
                "payload.from is required",
            );
        },
    };
    let to = match payload_object.get("to").and_then(|value| value.as_str()) {
        Some(value) if !value.trim().is_empty() => value.trim(),
        _ => {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "VALIDATION_ERROR",
                "payload.to is required",
            );
        },
    };
    let amount = payload_object
        .get("amount")
        .and_then(|value| value.as_u64())
        .unwrap_or_default();
    if amount == 0 {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            "payload.amount must be a positive integer",
        );
    }
    if from.parse::<Address>().is_err() || to.parse::<Address>().is_err() {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            "payload.from and payload.to must be valid hex addresses",
        );
    }

    let permissionless_payload = serde_json::json!({
        "from": from,
        "to": to,
        "amount": amount,
        "nonce": nonce_canonical,
        "timestamp": body.timestamp,
        "tx_type": "data_analysis",
        "signer_public_key": signer_canonical,
        "admission_policy": "behavior-risk-signature-v1"
    });

    // Atomic reservation: a concurrent duplicate that passed the read-only
    // check above is refused here, so two copies can never both enqueue.
    let reserved_at =
        match enforce_permissionless_replay_protection(&req, &state, &replay_key).await {
            Ok(reserved_at) => reserved_at,
            Err(resp) => return resp,
        };

    let response = submit_protocol_transaction(
        &req,
        state.clone(),
        TransactionType::DataAnalysis,
        &signer_fingerprint,
        permissionless_payload,
    )
    .await;
    if !response.status().is_success() {
        release_permissionless_replay_key(&state, &replay_key, reserved_at).await;
        return response;
    }
    declare_no_fund_movement(response).await
}

/// core4#3239 (owner Option A): this route is a participation signal. Its
/// transfer-shaped payload moves no funds, so a success response says so and
/// never reads like an accepted transfer.
async fn declare_no_fund_movement(response: HttpResponse) -> HttpResponse {
    let status = response.status();
    let bytes = match actix_web::body::to_bytes(response.into_body()).await {
        Ok(bytes) => bytes,
        Err(_) => return HttpResponse::build(status).finish(),
    };
    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(serde_json::Value::Object(mut object)) => {
            object.insert("effect".to_string(), serde_json::json!("none"));
            object.insert("moves_funds".to_string(), serde_json::json!(false));
            HttpResponse::build(status).json(serde_json::Value::Object(object))
        }
        _ => HttpResponse::build(status)
            .content_type("application/json")
            .body(bytes),
    }
}

pub async fn get_participation_policy(req: HttpRequest) -> impl Responder {
    envelope_success(
        &req,
        StatusCode::OK,
        serde_json::json!({
            "policy_id": "permissionless-participation-v1",
            "human_readable_rules": [
                "Valid cryptographic signatures are required for permissionless submissions.",
                "Permissionless submit is a participation signal: it moves no funds, and its response says effect none.",
                "Replay attempts are rejected using signer+nonce replay protection.",
                "Behavior-based throttling is enforced for spam abuse controls.",
                "Default confidential transfer submission is disabled; supported transfers require explicit transparent_opt_out with from-account authorization.",
                "No jurisdictional or geofence-based exclusion logic is allowed."
            ],
            "privacy_safety": "Only aggregate and hashed telemetry are retained for abuse controls.",
            "enforcement_scope": "Actor-neutral across humans, AI agents, and robots."
        }),
    )
}

pub async fn submit_contribution_commit(
    req: HttpRequest,
    state: web::Data<AppState>,
    request: web::Json<ContributionCommitRequest>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Contributor) {
        return resp;
    }
    if let Err(resp) = validate_participant_id(&req, &request.contributor, "contributor") {
        return resp;
    }
    if let Err(resp) = validate_station_id(&req, &request.station_id, "station_id") {
        return resp;
    }
    if let Err(resp) = validate_commit_hash(&req, &request.commit_hash) {
        return resp;
    }
    // Per-contributor backpressure (#1609): cap a single collector's commit
    // rate so a retry storm cannot flood the mempool and stall block
    // production while the node still reports healthy.
    if let Err(resp) = enforce_contribution_commit_rate_limit(&req, &state, &request.contributor).await
    {
        return resp;
    }
    // #2148: Sybil caps — stations per identity and commits per station per
    // window — refused before the commit can reach the mempool.
    if let Err(resp) = super::sybil::enforce_contribution_sybil_policy(
        &req,
        &state,
        &request.contributor,
        &request.station_id,
    ) {
        return resp;
    }

    let payload = CommitPayload {
        commit_id: request.commit_hash.clone(),
        station_id: request.station_id.clone(),
        timestamp: chrono::Utc::now().timestamp(),
        contribution_type: "contribution".to_string(),
        auth_pubkey: request.auth_pubkey.clone(),
        auth_signature: request.auth_signature.clone(),
    };
    let payload_value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
    let accepted = match enqueue_protocol_transaction(
        state.clone(),
        TransactionType::ContributionCommit,
        &request.contributor,
        payload_value,
    )
    .await
    {
        Ok(accepted) => accepted,
        Err(err) => {
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "TRANSACTION_REJECTED",
                err,
            );
        },
    };

    #[cfg(feature = "p2p")]
    if let Some(p2p) = &state.p2p {
        let _ = p2p.command_tx.try_send(P2pCommand::BroadcastWeatherDataV2 {
            station_id: request.station_id.clone(),
            data: request.commit_hash.as_bytes().to_vec(),
            content_ref: None,
            // #1969: sign V2 gossip with the node-local key so peers can verify
            // the origin and reject injected weather payloads.
            station_signing_key: (*state.weather_gossip_signing_key).clone(),
        });
    }

    HttpResponse::Created().json(accepted)
}

pub async fn submit_contribution_reveal(
    req: HttpRequest,
    state: web::Data<AppState>,
    request: web::Json<ContributionRevealRequest>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Contributor) {
        return resp;
    }
    if let Err(resp) = validate_participant_id(&req, &request.contributor, "contributor") {
        return resp;
    }
    if let Err(resp) = validate_station_id(&req, &request.station_id, "station_id") {
        return resp;
    }
    if let Err(resp) = validate_commit_hash(&req, &request.commit_hash) {
        return resp;
    }
    if let Err(resp) = validate_nonce(&req, &request.nonce) {
        return resp;
    }
    if !request.payload.is_object() {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "payload must be a JSON object",
        );
    }

    let reveal_timestamp = request
        .timestamp
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    if let Err(resp) = validate_timestamp(&req, reveal_timestamp, "timestamp") {
        return resp;
    }

    let reveal = RevealPayload {
        commit_id: request.commit_hash.clone(),
        station_id: request.station_id.clone(),
        timestamp: reveal_timestamp,
        contribution_type: "contribution".to_string(),
        data: request.payload.clone(),
        nonce: request.nonce.clone(),
        data_cid: request.data_cid.clone(),
        data_hash: request.data_hash.clone(),
        storage_provider: request.storage_provider.clone(),
        compute_receipt: request.compute_receipt.clone(),
        provenance: request.provenance.clone(),
        manifest: None,
        verification_receipt: None,
        quality_tier: None,
    };

    let computed = Transaction::compute_commit_id(
        &reveal.data,
        &reveal.nonce,
        &reveal.station_id,
        reveal.timestamp,
        &reveal.contribution_type,
    );
    if computed != reveal.commit_id {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "Reveal payload does not match commit_hash",
        );
    }

    let (mainnet, next) = {
        let chain = state.blockchain.read().await;
        (chain.state.station_scaled_settlement(), chain.height.saturating_add(1))
    };
    if mainnet && !wrfcoin_shared_protocol::weather::pressure_profile::valid(&reveal, next) {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "PRESSURE_RECEIPT_REQUIRED",
            "A matching signed pressure profile is required for this observation",
        );
    }

    let payload_value = serde_json::to_value(reveal).unwrap_or(serde_json::Value::Null);
    submit_protocol_transaction(
        &req,
        state,
        TransactionType::ContributionReveal,
        &request.contributor,
        payload_value,
    )
    .await
}

// ---------------------------------------------------------------------------
// Forecast submission (2026-09-09 forecast earning-loop prototype)
//
// `TransactionType::ForecastCommit` / `ForecastReveal` are handled end to end
// by the mempool (`legacy/pool.rs`), the transition extractor and the
// consensus reward loop — but before this there was NO HTTP surface that
// could put one in the mempool. `/transactions/contribution/reveal` hardwires
// `manifest: None, verification_receipt: None` and emits a
// `ContributionReveal`, and `/transactions/submit` is transfer-only. These
// two routes are the missing surface, deliberately kept as thin twins of the
// contribution pair so the validation, rate limiting and payee rules stay
// identical; the only differences are `contribution_type: "forecast"`, the
// forecast transaction types, and carrying the manifest and the oracle
// verification receipt through to the reveal payload.
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub struct ForecastCommitRequest {
    pub forecaster: String,
    pub station_id: String,
    pub commit_hash: String,
    /// Forecaster's hex-encoded ed25519 public key (#1848).
    #[serde(default)]
    pub auth_pubkey: Option<String>,
    /// Hex-encoded ed25519 signature over the canonical commit-authorization
    /// message, produced by the holder of `auth_pubkey` (#1848).
    #[serde(default)]
    pub auth_signature: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ForecastRevealRequest {
    pub forecaster: String,
    pub station_id: String,
    pub payload: serde_json::Value,
    pub nonce: String,
    pub commit_hash: String,
    pub timestamp: Option<i64>,
    /// The forecast artifact manifest. Required: a `ForecastReveal` whose
    /// manifest is absent or invalid is skipped entirely by the consensus
    /// reward loop, so accepting one would be accepting an unpayable reveal.
    pub manifest: ForecastArtifactManifest,
    /// Optional oracle scoring receipt. When present, valid, signed by an
    /// authorized oracle under the chain binding this node resolves, and
    /// bound to this manifest and commit, consensus scores the forecast at
    /// the receipt's `skill_score` instead of `BASELINE_FORECAST_SKILL`.
    #[serde(default)]
    pub verification_receipt: Option<ForecastVerificationReceipt>,
    #[serde(default)]
    pub data_cid: Option<String>,
    #[serde(default)]
    pub data_hash: Option<String>,
    #[serde(default)]
    pub storage_provider: Option<String>,
    #[serde(default)]
    pub compute_receipt: Option<ComputeReceipt>,
    #[serde(default)]
    pub provenance: Option<SensorProvenance>,
    /// Key-bound relay only: the forecaster's hex ed25519 public key, the same
    /// `auth_pubkey` its commit carried. Not part of the reveal transaction.
    #[serde(default)]
    pub auth_pubkey: Option<String>,
    /// Key-bound relay only: the commit's `auth_signature` (over this
    /// `station_id` and `commit_hash`). Not part of the reveal transaction.
    #[serde(default)]
    pub auth_signature: Option<String>,
}

async fn enforce_forecast_quota(req: &HttpRequest, state: &AppState, wallet: &str, reveal: bool) -> Result<(), HttpResponse> {
    use crate::state::forecast_quota::Refusal;
    // determinism-ok: node-local HTTP rate limit clock, never a consensus input.
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    let result = state.forecast_quotas.write().await.charge(wallet, reveal, now);
    let error = match result { Ok(()) => return Ok(()), Err(error) => error };
    let (status, code, message) = match error {
        Refusal::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, "FORECAST_QUOTA_EXCEEDED", "Forecast request quota exceeded for this wallet and route"),
        Refusal::Capacity => (StatusCode::SERVICE_UNAVAILABLE, "FORECAST_QUOTA_CAPACITY", "Forecast rate limiter capacity reached; retry later"),
    };
    let mut response = envelope_error(req, status, code, message);
    if let Refusal::RateLimited(seconds) = error {
        response.headers_mut().insert(actix_web::http::header::RETRY_AFTER,
            actix_web::http::header::HeaderValue::from_str(&seconds.to_string()).expect("numeric retry delay")); // panic-ok: decimal formatting of a u64 contains only digits and is always a valid HTTP header value.
    }
    Err(response)
}

/// A commit id this node already holds: pending in the mempool, or recorded
/// on chain as committed, revealed or rewarded.
async fn forecast_commit_already_known(state: &AppState, commit_id: &str) -> bool {
    if state.mempool.read().await.has_protocol_replay_key(&format!("commit:{commit_id}")) {
        return true;
    }
    let chain = state.blockchain.read().await;
    chain.state.pending_commits.contains_key(commit_id)
        || chain.state.pending_reveals.contains_key(commit_id)
        || chain.state.contribution_reward_records.contains_key(commit_id)
}

/// A commit id already revealed: pending in the mempool, or on chain.
async fn forecast_reveal_already_known(state: &AppState, commit_id: &str) -> bool {
    if state.mempool.read().await.has_protocol_replay_key(&format!("reveal:{commit_id}")) {
        return true;
    }
    let chain = state.blockchain.read().await;
    chain.state.pending_reveals.contains_key(commit_id)
        || chain.state.contribution_reward_records.contains_key(commit_id)
}

pub async fn submit_forecast_commit(
    req: HttpRequest,
    state: web::Data<AppState>,
    request: web::Json<ForecastCommitRequest>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Contributor) {
        return resp;
    }
    if let Err(resp) = validate_participant_id(&req, &request.forecaster, "forecaster") {
        return resp;
    }
    // #3070: the bearer's wallet claim, not the request body, decides whom a
    // forecast may be submitted for.
    // Everything below uses `forecaster`, the canonical identity, never the
    // raw request string: case/whitespace variants must share one rate-limit
    // bucket and one sender (review of core4#3114).
    // A relay whose bearer is not bound to this forecaster may still submit
    // when the forecaster's own key signed the commit (key-bound relay).
    let submitter = match resolve_forecast_submitter(
        &req, &state, &request.forecaster, &request.station_id, &request.commit_hash,
        request.auth_pubkey.as_deref(), request.auth_signature.as_deref(),
    ) {
        Ok(submitter) => submitter,
        Err(resp) => return resp,
    };
    let forecaster = submitter.forecaster.clone();
    // A relayed authorization may be resent by anyone who has seen it; refuse
    // a commit id this node already holds before spending any budget on it.
    if submitter.relayed && forecast_commit_already_known(&state, request.commit_hash.trim()).await {
        return envelope_error(&req, StatusCode::CONFLICT, "FORECAST_COMMIT_DUPLICATE",
            "this commit_hash is already pending or on chain");
    }
    if let Err(response) = enforce_forecast_quota(&req, &state, &submitter.quota_key, false).await {
        return response;
    }
    if let Err(resp) = validate_station_id(&req, &request.station_id, "station_id") {
        return resp;
    }
    if let Err(resp) = validate_commit_hash(&req, &request.commit_hash) {
        return resp;
    }
    if let Err(resp) =
        enforce_contribution_commit_rate_limit(&req, &state, &submitter.quota_key).await
    {
        return resp;
    }

    let payload = CommitPayload {
        commit_id: request.commit_hash.clone(),
        station_id: request.station_id.clone(),
        // The stamp is frozen into the CommitPayload that is submitted, and
        // every validator then replays that recorded number instead of
        // reading its own clock. Identical construct to the contribution
        // twin above, which is frozen in the determinism baseline.
        // determinism-ok: HTTP ingress stamp, not a consensus computation
        timestamp: chrono::Utc::now().timestamp(),
        contribution_type: "forecast".to_string(),
        auth_pubkey: request.auth_pubkey.clone(),
        auth_signature: request.auth_signature.clone(),
    };
    // The bearer grants a submission role, not authority to forge a commit.
    // Reuse the canonical, chain-bound authorization used at consensus admission.
    // Below FORECAST_MANIFEST_ACTIVATION_HEIGHT this edge check is the only authorization gate; mempool enforcement is height-gated.
    if !payload.verify_authorization() {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_FORECAST_AUTHORIZATION",
            "forecast commit requires valid chain-bound auth_pubkey and auth_signature",
        );
    }
    let payload_value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
    submit_protocol_transaction(
        &req,
        state,
        TransactionType::ForecastCommit,
        &forecaster,
        payload_value,
    )
    .await
}

pub async fn submit_forecast_reveal(
    req: HttpRequest,
    state: web::Data<AppState>,
    request: web::Json<ForecastRevealRequest>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Contributor) {
        return resp;
    }
    if let Err(resp) = validate_participant_id(&req, &request.forecaster, "forecaster") {
        return resp;
    }
    // #3070: the bearer's wallet claim, not the request body, decides whom a
    // forecast may be submitted for.
    // Everything below uses `forecaster`, the canonical identity, never the
    // raw request string: case/whitespace variants must share one rate-limit
    // bucket and one sender (review of core4#3114).
    // Key-bound relay: the reveal carries the forecaster's commit
    // authorization, and `commit_hash` must re-derive from the revealed data
    // below, so it can only reveal a commit that forecaster's key signed.
    let submitter = match resolve_forecast_submitter(
        &req, &state, &request.forecaster, &request.station_id, &request.commit_hash,
        request.auth_pubkey.as_deref(), request.auth_signature.as_deref(),
    ) {
        Ok(submitter) => submitter,
        Err(resp) => return resp,
    };
    let forecaster = submitter.forecaster.clone();
    if submitter.relayed {
        // Before any budget is spent: the revealed data must re-derive the
        // signed commit_hash (a relayed reveal must state its timestamp), and
        // the commit must not already be revealed.
        let rederives = request.timestamp.is_some_and(|timestamp| {
            Transaction::compute_commit_id(
                &request.payload, &request.nonce, &request.station_id, timestamp, "forecast",
            ) == request.commit_hash
        });
        if !rederives {
            return envelope_error(&req, StatusCode::UNPROCESSABLE_ENTITY, "UNPROCESSABLE_ENTITY",
                "Reveal payload does not match commit_hash");
        }
        if forecast_reveal_already_known(&state, request.commit_hash.trim()).await {
            return envelope_error(&req, StatusCode::CONFLICT, "FORECAST_REVEAL_DUPLICATE",
                "this commit_hash is already revealed");
        }
    }
    if let Err(response) = enforce_forecast_quota(&req, &state, &submitter.quota_key, true).await {
        return response;
    }
    if let Err(resp) = validate_station_id(&req, &request.station_id, "station_id") {
        return resp;
    }
    if let Err(resp) = validate_commit_hash(&req, &request.commit_hash) {
        return resp;
    }
    if let Err(resp) = validate_nonce(&req, &request.nonce) {
        return resp;
    }
    if !request.payload.is_object() {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "payload must be a JSON object",
        );
    }
    // Reject an unpayable reveal at the edge rather than letting it occupy a
    // block: consensus skips any ForecastReveal whose manifest does not
    // validate.
    if let Err(err) = request.manifest.validate() {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            format!("manifest is invalid: {err}"),
        );
    }
    // Refuse unusable receipts before they occupy the mempool. This read-only
    // check invokes the same verifier as state replay, without applying a slash.
    // Peer-submitted transactions still undergo the unchanged consensus checks.
    if let Some(receipt) = request.verification_receipt.as_ref() {
        if let Err(err) = receipt.validate() {
            return envelope_error(
                &req,
                StatusCode::UNPROCESSABLE_ENTITY,
                "UNPROCESSABLE_ENTITY",
                format!("verification_receipt is invalid: {err}"),
            );
        }
        if receipt.nonce.trim().is_empty() {
            return envelope_error(&req, StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_FORECAST_RECEIPT", "verification_receipt nonce must not be blank");
        }
        if receipt.commit_id != request.commit_hash
            || receipt.manifest_digest != request.manifest.manifest_digest()
        {
            return envelope_error(&req, StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_FORECAST_RECEIPT", "verification_receipt must bind this commit_hash and manifest");
        }
        if !receipt.has_valid_signature() {
            return envelope_error(&req, StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_FORECAST_RECEIPT",
                "verification_receipt requires a valid signature under this node's configured chain binding");
        }
        let chain = state.blockchain.read().await;
        // #3070: is_registered is oracle_set().contains, the exact set copied by
        // PopConsensusAdapter::create_block into PoP's is_authorized_oracle.
        // Receipt validation here may refuse more than the reward loop, never less.
        // Below FORECAST_MANIFEST_ACTIVATION_HEIGHT the edge is the only gate; mempool enforcement is height-gated.
        if let Some(trigger) = chain.state.oracle_registry().verify_receipt_with_slashing(
            receipt, &request.manifest, &*chain.state.zk_verifier,
        ) {
            return envelope_error(&req, StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_FORECAST_RECEIPT", format!("verification_receipt refused: {trigger:?}"));
        }
    }

    let reveal_timestamp = request
        .timestamp
        // Used only when the client omits `timestamp`. validate_timestamp
        // bounds it below and it must still reproduce the client's
        // commit_id, so this read cannot change what consensus replays.
        // Identical construct to the contribution twin above, frozen in
        // the determinism baseline.
        // determinism-ok: HTTP ingress default, not a consensus computation
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    if let Err(resp) = validate_timestamp(&req, reveal_timestamp, "timestamp") {
        return resp;
    }

    let reveal = RevealPayload {
        commit_id: request.commit_hash.clone(),
        station_id: request.station_id.clone(),
        timestamp: reveal_timestamp,
        contribution_type: "forecast".to_string(),
        data: request.payload.clone(),
        nonce: request.nonce.clone(),
        data_cid: request.data_cid.clone(),
        data_hash: request.data_hash.clone(),
        storage_provider: request.storage_provider.clone(),
        compute_receipt: request.compute_receipt.clone(),
        provenance: request.provenance.clone(),
        manifest: Some(request.manifest.clone()),
        verification_receipt: request.verification_receipt.clone(),
        quality_tier: None,
    };

    let computed = Transaction::compute_commit_id(
        &reveal.data,
        &reveal.nonce,
        &reveal.station_id,
        reveal.timestamp,
        &reveal.contribution_type,
    );
    if computed != reveal.commit_id {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "Reveal payload does not match commit_hash",
        );
    }

    let payload_value = serde_json::to_value(reveal).unwrap_or(serde_json::Value::Null);
    submit_protocol_transaction(
        &req,
        state,
        TransactionType::ForecastReveal,
        &forecaster,
        payload_value,
    )
    .await
}

pub fn contribution_status(
    state: &wrfcoin_native_chain::blockchain::state::State,
    commit_id: &str,
) -> ContributionStatusResponse {
    let commit = state.pending_commits.get(commit_id);
    let reveal = state.pending_reveals.get(commit_id);
    let reward = state.contribution_reward_records.get(commit_id);
    let attestation = state.attestations.get(commit_id);

    let approvals = attestation.map(|s| s.approvals()).unwrap_or(0);
    let rejections = attestation
        .map(|s| s.by_oracle.values().filter(|r| !r.approved).count())
        .unwrap_or(0);
    let has_quorum = attestation
        .map(|s| s.has_quorum(state.oracle_quorum))
        .unwrap_or(false);
    let reward_finalized = state.finalized_contribution_rewards.contains(commit_id);

    let status = if reveal.is_some() && has_quorum {
        "revealed_attested"
    } else if reveal.is_some() {
        "revealed_pending_attestation"
    } else if commit.is_some() {
        "committed_pending_reveal"
    } else if attestation.is_some() {
        "attested_without_pending_records"
    } else if reward.is_some() && reward_finalized {
        "reward_finalized"
    } else if reward.is_some() {
        "reward_pending_quorum"
    } else {
        "not_found"
    };
    let reward_status = match reward {
        None => "not_evaluated",
        Some(_) if !reward_finalized => "pending_quorum",
        Some(record) if !record.provenance_class.is_reward_eligible() => "excluded_non_real",
        Some(record) if record.amount.0 == 0 => "finalized_zero",
        Some(_) => "paid",
    };

    ContributionStatusResponse {
        commit_id: commit_id.to_string(),
        station_id: commit
            .map(|c| c.station_id.clone())
            .or_else(|| reveal.map(|r| r.station_id.clone()))
            .or_else(|| reward.map(|r| r.station_id.clone())),
        contribution_type: commit.map(|c| c.contribution_type.clone()).or_else(|| {
            reward.map(|record| {
                if record.reason.starts_with("forecast:") {
                    "forecast".to_string()
                } else {
                    "contribution".to_string()
                }
            })
        }),
        committed_at: commit.map(|c| c.committed_at),
        commit_expires_at: commit.map(|c| c.commit_expires_at),
        reveal_expires_at: commit.map(|c| c.reveal_expires_at),
        revealed_at: reveal.map(|r| r.revealed_at),
        compute_receipt: None,
        provenance_class: commit
            .map(|c| c.provenance_class)
            .or_else(|| reveal.map(|r| r.provenance_class))
            .or_else(|| reward.map(|r| r.provenance_class)),
        reward_amount: reward.map(|r| r.amount.0),
        reward_finalized,
        reward_status: reward_status.to_string(),
        approvals,
        rejections,
        has_quorum,
        oracle_quorum: state.oracle_quorum,
        status: status.to_string(),
    }
}

pub async fn get_contribution_statuses(
    req: HttpRequest,
    state: web::Data<AppState>,
    query: web::Query<ContributionStatusQuery>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Reader) {
        return resp;
    }
    let limit = query
        .limit
        .unwrap_or(DEFAULT_CONTRIBUTION_STATUS_PAGE_SIZE)
        .min(MAX_CONTRIBUTION_STATUS_PAGE_SIZE)
        .max(1);
    let offset = query.offset.unwrap_or(0);

    let blockchain = state.blockchain.read().await;
    let state_ref = &blockchain.state;

    let mut commit_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    commit_ids.extend(state_ref.pending_commits.keys().cloned());
    commit_ids.extend(state_ref.pending_reveals.keys().cloned());
    commit_ids.extend(state_ref.attestations.keys().cloned());
    commit_ids.extend(state_ref.contribution_reward_records.keys().cloned());

    let mut all_items: Vec<ContributionStatusResponse> = commit_ids
        .iter()
        .map(|id| contribution_status(state_ref, id))
        .collect();

    // Stable deterministic order: descending by timestamp, then ascending by commit_id as
    // tie-breaker so identical timestamps yield the same page across requests.
    all_items.sort_by(|a, b| {
        let a_ts = a.revealed_at.or(a.committed_at).unwrap_or(0);
        let b_ts = b.revealed_at.or(b.committed_at).unwrap_or(0);
        b_ts.cmp(&a_ts).then_with(|| a.commit_id.cmp(&b.commit_id))
    });

    let filtered: Vec<ContributionStatusResponse> = if let Some(ref status_filter) = query.status {
        all_items
            .into_iter()
            .filter(|item| &item.status == status_filter)
            .collect()
    } else {
        all_items
    };

    let total = filtered.len();
    let items: Vec<ContributionStatusResponse> =
        filtered.into_iter().skip(offset).take(limit).collect();

    HttpResponse::Ok().json(ContributionStatusListResponse {
        total,
        offset,
        limit,
        items,
    })
}

// ---------------------------------------------------------------------------
// #2456 — evidence-backed reward progress: one read model per commit
// ---------------------------------------------------------------------------
//
// The onboarding flow must never infer "earning" from registration. This route
// assembles, for ONE commit id, every leg of the evidence chain the story names
// and says which leg is missing. It is fail-closed: `rewarded` is true only when
// a non-zero, reward-eligible, finalized `contribution:<commit_id>` record
// exists, the block that carried it is found and is at or below the BFT
// finalized height, and the payee account's earned total covers the amount.
// Anything short of that is reported as exactly what it is — a pending quorum,
// a zero decision, an unfinalized block, a block outside the search window —
// never as success. Chain identity travels with the answer so a consumer can
// bind the evidence to `network_id` / `chain_id` / `genesis_hash` and archive,
// rather than count, evidence from a reset chain.

/// Blocks below the tip the block search covers: the in-memory window first,
/// then the durable archive. `WRFCOIN_REWARD_EVIDENCE_SCAN_BLOCKS` overrides
/// the default up to the ceiling.
pub const DEFAULT_REWARD_EVIDENCE_SCAN_BLOCKS: u64 = 4_096;
pub const MAX_REWARD_EVIDENCE_SCAN_BLOCKS: u64 = 65_536;
pub const REWARD_EVIDENCE_SCAN_BLOCKS_ENV: &str = "WRFCOIN_REWARD_EVIDENCE_SCAN_BLOCKS";
/// Archive reads are chunked and byte-bounded so one request cannot pull the
/// whole history into memory (same discipline as the block-sync serve path).
const REWARD_EVIDENCE_ARCHIVE_CHUNK_BLOCKS: u64 = 256;
const REWARD_EVIDENCE_ARCHIVE_CHUNK_BYTES: u64 = 8 << 20;
/// Block-metadata key the producer writes its applied reward records under.
const REWARD_ENTRIES_METADATA_KEY: &str = "reward_entries";

pub fn reward_evidence_scan_blocks() -> u64 {
    // determinism-ok: node-local read-API search window for GET /transactions/contributions/{id}/reward-evidence (capped by MAX_REWARD_EVIDENCE_SCAN_BLOCKS); it bounds a read-locked block scan and never reaches state or consensus
    std::env::var(REWARD_EVIDENCE_SCAN_BLOCKS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_REWARD_EVIDENCE_SCAN_BLOCKS)
        .min(MAX_REWARD_EVIDENCE_SCAN_BLOCKS)
}

#[derive(Debug, Clone, Serialize)]
pub struct ChainIdentityEvidence {
    /// From the genesis block when it is available, else the node's declared
    /// identity; `None` when neither is known — never a placeholder.
    pub network_id: Option<String>,
    pub chain_id: Option<String>,
    pub genesis_hash: Option<String>,
    pub height: u64,
    pub finalized_height: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RewardRecordEvidence {
    pub address: String,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub amount: u128,
    pub reason: String,
    pub station_id: String,
    pub provenance_class: ContributionProvenanceClass,
    pub reward_eligible: bool,
    /// The decision reached quorum and the account was credited.
    pub finalized: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RewardBlockEvidence {
    pub height: u64,
    pub hash: Option<String>,
    pub timestamp: i64,
    /// `height <= finalized_height`.
    pub finalized: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockSearchEvidence {
    pub scanned_from: u64,
    pub scanned_to: u64,
    pub archive_consulted: bool,
    /// Every height in `[scanned_from, scanned_to]` was inspected. When false,
    /// a missing block is "unknown", not "absent".
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountEvidence {
    pub address: String,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub balance: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub earned_balance_total: u128,
    pub credit_covers_reward: bool,
}

#[derive(Debug, Serialize)]
pub struct RewardEvidenceResponse {
    pub commit_id: String,
    pub chain: ChainIdentityEvidence,
    pub contribution: ContributionStatusResponse,
    pub reward: Option<RewardRecordEvidence>,
    pub block: Option<RewardBlockEvidence>,
    pub block_search: BlockSearchEvidence,
    pub account: Option<AccountEvidence>,
    /// True only when every leg above is proven. Never inferred.
    pub rewarded: bool,
    /// The first unproven leg, when `rewarded` is false.
    pub rewarded_blocker: Option<&'static str>,
}

fn block_carries_reward_for(
    block: &wrfcoin_native_chain::blockchain::block::Block,
    commit_id: &str,
) -> bool {
    use wrfcoin_native_chain::blockchain::state::ContributionRewardRecord;
    block
        .metadata
        .get(REWARD_ENTRIES_METADATA_KEY)
        .and_then(|raw| serde_json::from_str::<Vec<ContributionRewardRecord>>(raw).ok())
        .map(|records| records.iter().any(|r| r.commit_id() == Some(commit_id)))
        .unwrap_or(false)
}

fn reward_block_evidence(
    block: &wrfcoin_native_chain::blockchain::block::Block,
    finalized_height: u64,
) -> RewardBlockEvidence {
    RewardBlockEvidence {
        height: block.height,
        hash: block.hash.as_ref().map(|h| h.to_string()),
        timestamp: block.timestamp.timestamp(),
        finalized: block.height <= finalized_height,
    }
}

/// Decide `rewarded` from the assembled legs; returns the first blocker.
pub fn reward_evidence_verdict(
    reward: Option<&RewardRecordEvidence>,
    block: Option<&RewardBlockEvidence>,
    search_complete: bool,
    account: Option<&AccountEvidence>,
) -> Result<(), &'static str> {
    let Some(reward) = reward else { return Err("no_reward_record") };
    if !reward.reward_eligible {
        return Err("provenance_not_reward_eligible");
    }
    if reward.amount == 0 {
        return Err("zero_amount");
    }
    if !reward.finalized {
        return Err("reward_not_finalized");
    }
    let Some(block) = block else {
        return Err(if search_complete { "block_not_found_in_scan_window" } else { "block_scan_incomplete" });
    };
    if !block.finalized {
        return Err("block_not_finalized");
    }
    let Some(account) = account else { return Err("account_missing") };
    if !account.credit_covers_reward {
        return Err("account_credit_short");
    }
    Ok(())
}

pub async fn get_contribution_reward_evidence(
    req: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Reader) {
        return resp;
    }
    let commit_id = path.into_inner();
    let scan_blocks = reward_evidence_scan_blocks();

    // Everything state-derived under one read lock; the archive scan (if any)
    // runs after the lock is released.
    let (contribution, reward, account, chain, mut block, scanned_to, scan_floor, memory_floor) = {
        let blockchain = state.blockchain.read().await;
        let st = &blockchain.state;
        let contribution = contribution_status(st, &commit_id);
        if contribution.status == "not_found" {
            return envelope_error(
                &req,
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                "no commit, reveal, attestation or reward record for this commit id",
            );
        }
        let finalized = st.finalized_contribution_rewards.contains(&commit_id);
        let record = st.contribution_reward_records.get(&commit_id);
        let reward = record.map(|r| RewardRecordEvidence {
            address: r.address.to_string(),
            amount: r.amount.0,
            reason: r.reason.clone(),
            station_id: r.station_id.clone(),
            provenance_class: r.provenance_class,
            reward_eligible: r.provenance_class.is_reward_eligible(),
            finalized,
        });
        let account = record.and_then(|r| {
            st.get_account(&r.address).map(|a| AccountEvidence {
                address: r.address.to_string(),
                balance: a.balance.0,
                earned_balance_total: a.earned_balance_total.0,
                credit_covers_reward: finalized && a.earned_balance_total.0 >= r.amount.0,
            })
        });

        let tip = blockchain.height;
        let finalized_height = blockchain.finalized_height();
        let genesis = blockchain.block_at_height(1);
        let chain = ChainIdentityEvidence {
            network_id: genesis
                .and_then(|b| b.metadata.get(wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_NETWORK_ID_KEY).cloned())
                // determinism-ok: identity FALLBACK for the reward-evidence API response only (genesis metadata is preferred); the handler is read-only and this value is serialized to the caller, never hashed, signed or applied to state
                .or_else(|| std::env::var("WRFCOIN_NETWORK_ID").ok().filter(|v| !v.trim().is_empty())),
            chain_id: st
                .genesis_emission_chain_id()
                .map(str::to_string)
                // determinism-ok: identity FALLBACK for the reward-evidence API response only (the state's genesis emission chain id is preferred); read-only handler, never hashed, signed or applied to state
                .or_else(|| std::env::var("WRFCOIN_CHAIN_ID").ok().filter(|v| !v.trim().is_empty())),
            genesis_hash: state.genesis_hash.get(),
            height: tip,
            finalized_height,
        };

        // In-memory window, newest first; the first gap marks the window floor.
        let scan_floor = tip.saturating_sub(scan_blocks).max(1);
        let mut block = None;
        let mut memory_floor = tip.saturating_add(1);
        if tip >= 1 {
            for h in (scan_floor..=tip).rev() {
                let Some(candidate) = blockchain.block_at_height(h) else { break };
                memory_floor = h;
                if block_carries_reward_for(candidate, &commit_id) {
                    block = Some(reward_block_evidence(candidate, finalized_height));
                    break;
                }
            }
        }
        (contribution, reward, account, chain, block, tip, scan_floor, memory_floor)
    };

    // Durable archive for the part of the window the in-memory chain no longer
    // holds: chunked, byte-bounded, newest chunk first, off the async lock.
    let mut archive_consulted = false;
    let mut complete = true;
    if block.is_none() && memory_floor > scan_floor && scanned_to >= 1 {
        archive_consulted = true;
        let storage = state.storage.read().await.clone();
        let mut hi = memory_floor - 1;
        let finalized_height = chain.finalized_height;
        let wanted = commit_id.clone();
        while hi >= scan_floor && block.is_none() {
            let lo = hi.saturating_sub(REWARD_EVIDENCE_ARCHIVE_CHUNK_BLOCKS - 1).max(scan_floor);
            let handle = storage.clone();
            let chunk = tokio::task::spawn_blocking(move || {
                handle.load_blocks_range_bounded(lo, hi, REWARD_EVIDENCE_ARCHIVE_CHUNK_BYTES)
            })
            .await;
            let Ok(Ok((blocks, _))) = chunk else {
                complete = false;
                break;
            };
            // A short chunk means the byte budget stopped it early or the
            // archive has gaps; either way the range was not fully inspected.
            if blocks.len() as u64 != hi - lo + 1 {
                complete = false;
            }
            if let Some(found) = blocks.iter().rev().find(|b| block_carries_reward_for(b, &wanted)) {
                block = Some(reward_block_evidence(found, finalized_height));
            }
            if lo == scan_floor || lo == 0 {
                break;
            }
            hi = lo - 1;
        }
    }
    let block_search = BlockSearchEvidence {
        scanned_from: scan_floor.min(scanned_to.max(1)),
        scanned_to,
        archive_consulted,
        complete,
    };

    let verdict = reward_evidence_verdict(reward.as_ref(), block.as_ref(), block_search.complete, account.as_ref());
    HttpResponse::Ok().json(RewardEvidenceResponse {
        commit_id,
        chain,
        contribution,
        reward,
        block,
        block_search,
        account,
        rewarded: verdict.is_ok(),
        rewarded_blocker: verdict.err(),
    })
}

pub(crate) fn receipt_in_block(
    block: &wrfcoin_native_chain::blockchain::block::Block,
    commit_id: &str,
) -> Option<ComputeReceipt> {
    block.transactions.iter()
        .filter(|tx| tx.tx_type == TransactionType::ContributionReveal)
        .filter_map(Transaction::parse_reveal_payload)
        .find(|payload| payload.commit_id == commit_id)
        .and_then(|payload| payload.compute_receipt)
}

pub async fn get_commit_status(state: web::Data<AppState>, path: web::Path<String>) -> impl Responder {
    let commit_id = path.into_inner();
    let blockchain = state.blockchain.read().await;
    let mut status = contribution_status(&blockchain.state, &commit_id);
    if status.status == "not_found" {
        return HttpResponse::NotFound().json(status);
    }
    if let Some(h) = status.revealed_at.filter(|_| blockchain.state.station_scaled_settlement()) {
        if let Some(block) = blockchain.block_at_height(h) {
            status.compute_receipt = receipt_in_block(block, &commit_id);
        } else {
            // Never scan the archive for untrusted input. Only the retained
            // canonical reveal height can authorize one bounded point read.
            drop(blockchain);
            let storage = state.storage.read().await.clone();
            let read = tokio::task::spawn_blocking(move || {
                storage.load_blocks_range_bounded(h, h, REWARD_EVIDENCE_ARCHIVE_CHUNK_BYTES)
            }).await;
            if let Ok(Ok((blocks, _))) = read {
                let chain = state.blockchain.read().await;
                let fresh = contribution_status(&chain.state, &commit_id);
                if fresh.revealed_at != Some(h) || !chain.state.station_scaled_settlement() {
                    return HttpResponse::ServiceUnavailable().finish();
                }
                status = fresh;
                status.compute_receipt = blocks.iter().find(|b| b.height == h)
                    .and_then(|block| receipt_in_block(block, &commit_id));
            }
        }
    }
    HttpResponse::Ok().json(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrfcoin_native_chain::blockchain::state::{
        ContributionRewardRecord, State, StateTransition,
    };
    use wrfcoin_native_chain::common::types::{Address, Balance};

    #[test]
    fn durable_reward_status_survives_commit_and_reveal_pruning() {
        let commit_id = "status-pruned-synthetic";
        let mut state = State::new();
        state
            .apply_transition(StateTransition::ApplyContributionRewardDecision {
                record: ContributionRewardRecord {
                    address: Address([0x24; 20]),
                    amount: Balance::new(0),
                    reason: format!("contribution:{commit_id}"),
                    station_id: "station-status-synthetic".to_string(),
                    provenance_class: ContributionProvenanceClass::Synthetic,
                },
                current_block: 0,
            })
            .unwrap();
        assert!(state.pending_commits.is_empty());
        assert!(state.pending_reveals.is_empty());

        let status = contribution_status(&state, commit_id);
        assert_eq!(status.status, "reward_finalized");
        assert_eq!(
            status.station_id.as_deref(),
            Some("station-status-synthetic")
        );
        assert_eq!(
            status.provenance_class,
            Some(ContributionProvenanceClass::Synthetic)
        );
        assert_eq!(status.reward_amount, Some(0));
        assert!(status.reward_finalized);
        assert_eq!(status.reward_status, "excluded_non_real");
    }
}

/// Humidity and dew point of one reveal as the station recorded them, for display only.
///
/// The live collectors commit `humidity_pct` and `dew_point_c`, names the shared weather
/// parser does not know, so `values` carries null for both. `values` stays as it is: the
/// forecast scorers take their truth from it, and scoring on humidity is a separate,
/// dated decision. This goes out beside it, as `display_values`.
///
/// The parser's value wins when there is one. Humidity must be above 0 and at most 100: the
/// phone app commits exactly 0 as filler beside the pressure it measured. The dew point is
/// the recorded number, unchecked, so a station owner can be told when it is impossible.
fn display_values(
    data: &serde_json::Value,
    parsed: &wrfcoin_shared_protocol::weather::validation::WeatherObservation,
) -> serde_json::Value {
    let recorded = |key: &str| data.get(key).and_then(serde_json::Value::as_f64);
    let humidity = parsed.humidity_percent.or_else(|| {
        // determinism-ok: range check in a read-only API projection; never consensus arithmetic
        recorded("humidity_pct").filter(|value| *value > 0.0 && *value <= 100.0)
    });
    serde_json::json!({
        "humidity_percent": humidity,
        "dewpoint_c": parsed.dewpoint_c.or_else(|| recorded("dew_point_c")),
    })
}

/// Whether a phone station's temperature, humidity, wind and rain are filler, for read-only answers.
///
/// A phone with only a barometer still signs five fields, so the other four arrive as 0. When all
/// four are 0 they were not measured. If any is not 0, or missing, the reading counts as it is. The
/// `mob-` ids are reserved for phones: a weather station's 0 C is always a reading.
fn phone_filler(station_id: &str, data: &serde_json::Value) -> bool {
    station_id.trim().to_ascii_lowercase().starts_with("mob-")
        && ["temperature_c", "humidity_pct", "wind_mps", "rainfall_mm"].iter().all(|key| {
            // determinism-ok: zero test in a read-only API projection; never consensus arithmetic
            data.get(key).and_then(serde_json::Value::as_f64) == Some(0.0)
        })
}

/// `after` is the last fully scanned height; `offset` resumes within after+1.
/// Copy both returned cursor fields. Work is bounded even for sparse stations.
#[derive(Debug, Deserialize)]
pub struct ObservationQuery {
    pub after: Option<u64>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

pub async fn get_station_observations(
    req: HttpRequest,
    state: web::Data<AppState>,
    station: web::Path<String>,
    query: web::Query<ObservationQuery>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Reader) { return resp; }
    if let Err(resp) = validate_station_id(&req, &station, "station_id") { return resp; }
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let mut after = query.after.unwrap_or(0);
    let mut offset = query.offset.unwrap_or(0);
    let chain = state.blockchain.read().await;
    let mut items = Vec::new();
    let mut scanned = 0usize;
    let mut heights = 0usize;
    while after < chain.height && items.len() < limit && scanned < 1000 && heights < 64 {
        let height = after + 1;
        let block = match chain.block_at_height(height) {
            Some(block) => block.clone(),
            None => {
                let storage = state.storage.read().await;
                match storage.load_blocks_range(height, height) {
                    Ok(mut blocks) if blocks.len() == 1 => blocks.remove(0),
                    _ => return envelope_error(&req, StatusCode::SERVICE_UNAVAILABLE,
                        "OBSERVATION_HISTORY_UNAVAILABLE", "requested block history is unavailable"),
                }
            },
        };
        if offset > block.transactions.len() {
            return envelope_error(&req, StatusCode::BAD_REQUEST,
                "INVALID_CURSOR", "offset exceeds the next block's transaction count");
        }
        heights += 1;
        while offset < block.transactions.len() && items.len() < limit && scanned < 1000 {
            let Some(tx) = block.transactions.get(offset) else { break; };
            offset += 1;
            scanned += 1;
            if tx.tx_type != TransactionType::ContributionReveal { continue; }
            let Some(reveal) = tx.parse_reveal_payload() else { continue; };
            if reveal.station_id != *station || reveal.contribution_type != "contribution" { continue; }
            let Ok(Some(parsed)) = wrfcoin_shared_protocol::weather::schema::parse_weather_payload(&reveal.data)
                else { continue; };
            let mut observation = parsed.observation;
            let phone_filler = phone_filler(&reveal.station_id, &reveal.data);
            if phone_filler {
                observation.temperature_c = None;
            }
            let display_values = display_values(&reveal.data, &observation);
            // Explicit numeric allowlist: never echo arbitrary payload keys,
            // provenance blobs, radio/MAC metadata, owners or account balances.
            let values = serde_json::json!({
                "temperature_c": observation.temperature_c,
                "humidity_percent": observation.humidity_percent,
                "pressure_hpa": observation.pressure_hpa,
                "wind_speed_ms": observation.wind_speed_ms,
                "precipitation_mm": observation.precipitation_mm,
                "dewpoint_c": observation.dewpoint_c,
            });
            let provenance = chain.state.pending_reveals.get(&reveal.commit_id)
                .map(|record| record.provenance_class)
                .or_else(|| chain.state.contribution_reward_records.get(&reveal.commit_id)
                    .map(|record| record.provenance_class));
            let attestation = chain.state.attestations.get(&reveal.commit_id).map(|summary| {
                serde_json::json!({"approvals": summary.approvals(),
                    "has_quorum": summary.has_quorum(chain.state.oracle_quorum)})
            });
            items.push(serde_json::json!({
                "commit_id": reveal.commit_id, "station_id": reveal.station_id,
                "height": height, "observed_at": reveal.timestamp, "values": values,
                "display_values": display_values, "phone_filler": phone_filler,
                "provenance_class": provenance, "attestation": attestation,
            }));
        }
        if offset == block.transactions.len() { after = height; offset = 0; }
    }
    envelope_success(&req, StatusCode::OK, serde_json::json!({
        "items": items, "limit": limit, "next_after": after, "next_offset": offset,
        "has_more": after < chain.height, "chain_height": chain.height,
        "state_tip": chain.tip.to_string(), "scanned_transactions": scanned,
    }))
}

/// Internal all-stations observation cursor query (backend daily-release
/// materializer only; gated by `ApiRole::Reader`, never public or edge-exposed).
/// `after` is the last fully scanned height; `offset` resumes within `after + 1`.
#[derive(Debug, Deserialize)]
pub struct AllObservationsQuery {
    pub after: Option<u64>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    /// When `true` (default), caps the scan at `settled_height`
    /// (`max(chain.height - MAX_REORG_DEPTH, chain.finalized_height())`) so
    /// callers only consume irreversible finalized blocks.
    pub finalized_only: Option<bool>,
}

/// Internal, Reader-gated all-stations observation cursor for the backend
/// daily-release materializer.
///
/// NOT public and must never be admitted on the edge or public route ledger:
/// each item pairs `station_id`, `owner_address` and the public 0.1-degree
/// grid cell (`lat_e1`, `lon_e1`, never fine coordinates) so the materializer
/// can enforce the 5-distinct-owner k-anonymity rule per 0.1-degree cell
/// without holding an Operator token or storing raw observations.
///
/// Read-only and non-consensus. Bounded to `<= 64` heights, `<= 1000` scanned
/// transactions and `<= 100` returned items per call.
pub async fn get_all_contribution_observations(
    req: HttpRequest,
    state: web::Data<AppState>,
    query: web::Query<AllObservationsQuery>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Reader) {
        return resp;
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let finalized_only = query.finalized_only.unwrap_or(true);
    let mut after = query.after.unwrap_or(0);
    let mut offset = query.offset.unwrap_or(0);
    let chain = state.blockchain.read().await;
    let probabilistic_floor = chain
        .height
        .saturating_sub(wrfcoin_shared_protocol::blockchain::chain::MAX_REORG_DEPTH);
    let settled_height = probabilistic_floor.max(chain.finalized_height());
    let scan_ceiling = if finalized_only { settled_height } else { chain.height };

    let settled_block_timestamp = if settled_height == 0 {
        None
    } else if let Some(block) = chain.block_at_height(settled_height) {
        Some(block.timestamp.to_rfc3339())
    } else {
        let storage = state.storage.read().await;
        match storage.load_blocks_range(settled_height, settled_height) {
            Ok(mut blocks) if blocks.len() == 1 => Some(blocks.remove(0).timestamp.to_rfc3339()),
            _ => None,
        }
    };

    let mut items = Vec::new();
    let mut scanned = 0usize;
    let mut heights = 0usize;
    while after < scan_ceiling && items.len() < limit && scanned < 1000 && heights < 64 {
        let height = after + 1;
        let block = match chain.block_at_height(height) {
            Some(block) => block.clone(),
            None => {
                let storage = state.storage.read().await;
                match storage.load_blocks_range(height, height) {
                    Ok(mut blocks) if blocks.len() == 1 => blocks.remove(0),
                    _ => {
                        return envelope_error(
                            &req,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "OBSERVATION_HISTORY_UNAVAILABLE",
                            "requested block history is unavailable",
                        );
                    },
                }
            },
        };
        if offset > block.transactions.len() {
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "INVALID_CURSOR",
                "offset exceeds the next block's transaction count",
            );
        }
        heights += 1;
        let block_timestamp = block.timestamp.to_rfc3339();
        while offset < block.transactions.len() && items.len() < limit && scanned < 1000 {
            let Some(tx) = block.transactions.get(offset) else {
                break;
            };
            offset += 1;
            scanned += 1;
            if tx.tx_type != TransactionType::ContributionReveal {
                continue;
            }
            let Some(reveal) = tx.parse_reveal_payload() else {
                continue;
            };
            if reveal.contribution_type != "contribution" {
                continue;
            }
            let Ok(Some(parsed)) =
                wrfcoin_shared_protocol::weather::schema::parse_weather_payload(&reveal.data)
            else {
                continue;
            };
            let Some(temperature_c) = parsed.observation.temperature_c else {
                continue;
            };
            // This feed carries temperatures only, so a phone that measured none has no item.
            if phone_filler(&reveal.station_id, &reveal.data) {
                continue;
            }
            if !temperature_c.is_finite() {
                continue;
            }
            let Some(station) = chain.state.station_registry.get(&reveal.station_id) else {
                continue;
            };
            // determinism-ok: read-only API projection on the public 0.1 degree grid; never consensus arithmetic
            let Some(lat_e1) =
                wrfcoin_native_chain::weather::public_location::tenth_degree_cell(
                    station.location.latitude,
                )
            else {
                continue;
            };
            // determinism-ok: read-only API projection on the public 0.1 degree grid; never consensus arithmetic
            let Some(lon_e1) =
                wrfcoin_native_chain::weather::public_location::tenth_degree_cell(
                    station.location.longitude,
                )
            else {
                continue;
            };
            let provenance = chain
                .state
                .pending_reveals
                .get(&reveal.commit_id)
                .map(|record| record.provenance_class)
                .or_else(|| {
                    chain
                        .state
                        .contribution_reward_records
                        .get(&reveal.commit_id)
                        .map(|record| record.provenance_class)
                });
            let has_quorum = chain
                .state
                .attestations
                .get(&reveal.commit_id)
                .is_some_and(|summary| summary.has_quorum(chain.state.oracle_quorum));
            items.push(serde_json::json!({
                "commit_id": reveal.commit_id,
                "station_id": reveal.station_id,
                "owner_address": station.owner_address,
                "lat_e1": lat_e1,
                "lon_e1": lon_e1,
                "height": height,
                "block_timestamp": block_timestamp,
                "observed_at": reveal.timestamp,
                "temperature_c": temperature_c,
                // Never true here; tells the reader this node applied the phone filler rule.
                "phone_filler": false,
                "provenance_class": provenance.map(|p| p.as_str()),
                "has_quorum": has_quorum,
            }));
        }
        if offset == block.transactions.len() {
            after = height;
            offset = 0;
        }
    }

    envelope_success(
        &req,
        StatusCode::OK,
        serde_json::json!({
            "items": items,
            "limit": limit,
            "next_after": after,
            "next_offset": offset,
            "has_more": after < scan_ceiling,
            "chain_height": chain.height,
            "settled_height": settled_height,
            "settled_block_timestamp": settled_block_timestamp,
            "state_tip": chain.tip.to_string(),
            "scanned_transactions": scanned,
        }),
    )
}
