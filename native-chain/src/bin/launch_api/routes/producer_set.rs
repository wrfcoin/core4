//! `POST /transactions/governance/producer-set-changes`
//! (`producer_set_change_v1`): admit an owner-signed producer-set change to
//! this node's mempool.
//!
//! The body is the `ProducerSetChangePayload` exactly as `wrfcoin governance
//! producer-set sign` writes it. Every rule the apply arm runs
//! (`producer_set_tx::validate_against_state`) is run HERE first against this
//! node's canonical state at the next height, so the operator gets the reason
//! at submission instead of a silent prune at block assembly.
//!
//! Operator-only. Submit on a producing node: it reaches the chain when this
//! node mines.

use actix_web::http::StatusCode;
use actix_web::{HttpRequest, HttpResponse, Responder, web};
use serde::{Deserialize, Serialize};

use wrfcoin_native_chain::security::api_auth::ApiRole;
use wrfcoin_shared_protocol::consensus::producer_set_tx::{
    ProducerSetChangePayload, governance_context, producer_set_change_transaction,
    validate_against_state,
};

use crate::helpers::{envelope_error, require_role};
use crate::state::AppState;

#[derive(Debug, Serialize, Deserialize)]
pub struct ProducerSetChangeSubmitResponse {
    pub transaction_id: String,
    pub epoch: u64,
    pub effective_height: u64,
    /// The height the change was validated for (this node's tip + 1).
    pub validated_for_height: u64,
}

pub async fn submit_producer_set_change(
    req: HttpRequest,
    state: web::Data<AppState>,
    request: web::Json<ProducerSetChangePayload>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Operator) {
        return resp;
    }
    let payload = request.into_inner();
    let Some((identity, keys)) = governance_context() else {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            "this node has no governance authority installed, so it can apply no producer-set change",
        );
    };
    let (next_height, validity) = {
        let chain = state.blockchain.read().await;
        let next_height = chain.height.saturating_add(1);
        // The tenure rule is judged at the carrying block's header timestamp,
        // which is never earlier than the tip's; the tip's timestamp is the
        // conservative estimate (a change passing here also passes at apply).
        let tip_timestamp = chain.blocks().get(&chain.height).map_or(0, |tip| tip.timestamp.timestamp());
        (next_height, validate_against_state(&chain.state, &payload, next_height, tip_timestamp, &identity, &keys))
    };
    if let Err(e) = validity {
        return envelope_error(
            &req,
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNPROCESSABLE_ENTITY",
            format!("invalid at height {next_height}: {e}"),
        );
    }
    let (epoch, effective_height) = (payload.envelope.change.epoch, payload.envelope.change.effective_height);
    let tx = producer_set_change_transaction(payload.envelope);
    let Some(transaction_id) = tx.id.map(|id| id.to_hex()) else {
        return envelope_error(
            &req,
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL_ERROR",
            "the producer-set transaction carries no id",
        );
    };
    let admitted = state
        .mempool
        .write()
        .await
        .add_transaction_with_signing_keys_at_height(tx, None, Some(next_height - 1));
    if let Err(err) = admitted {
        return envelope_error(&req, StatusCode::BAD_REQUEST, "BAD_REQUEST", format!("rejected by mempool: {err}"));
    }
    HttpResponse::Created().json(ProducerSetChangeSubmitResponse {
        transaction_id,
        epoch,
        effective_height,
        validated_for_height: next_height,
    })
}
