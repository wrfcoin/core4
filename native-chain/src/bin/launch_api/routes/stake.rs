use actix_web::{HttpRequest, HttpResponse, Responder, http::StatusCode, web};
use serde::{Deserialize, Serialize};

use crate::helpers::{envelope_error, require_role};
use crate::state::{AppState, StakeMetricsSnapshot};
use wrfcoin_native_chain::blockchain::state::ContributionRewardAggregate;
use wrfcoin_native_chain::common::types::Address;
use wrfcoin_native_chain::security::api_auth::ApiRole;

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub struct StakeStatusResponse {
    pub address: String,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub stake_required: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub stake_locked: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub spendable_balance: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub earned_balance_total: u128,
    #[serde(serialize_with = "crate::routes::decimal::contribution_rewards")]
    pub contribution_rewards: ContributionRewardAggregate,
    pub maturity_percent: f64,
    #[serde(default)]
    pub account_initialized: bool,
    #[serde(default)]
    pub maturity_measured: bool,
    pub note: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StakeMetricsResponse {
    pub account_count: usize,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub total_stake_required: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub total_stake_locked: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub total_spendable_balance: u128,
    #[serde(serialize_with = "crate::routes::decimal::u128")]
    pub total_earned_balance: u128,
    pub network_stake_maturity_percent: f64,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn get_stake_status(
    req: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<String>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Reader) {
        return resp;
    }
    let address = path.into_inner();
    let parsed_address = match address.parse::<Address>() {
        Ok(addr) => addr,
        Err(_) => {
            return envelope_error(
                &req,
                StatusCode::BAD_REQUEST,
                "BAD_REQUEST",
                "Invalid address format. Expected 20-byte hex address.",
            );
        },
    };

    let blockchain = state.blockchain.read().await;
    let account = blockchain.state.get_account(&parsed_address);
    let contribution_rewards = blockchain
        .state
        .contribution_reward_aggregate(&parsed_address);
    let account_initialized = account.is_some();
    let (stake_required, stake_locked, spendable_balance, earned_balance_total, note) =
        if let Some(account) = account {
            (
                account.stake_required.into_inner(),
                account.stake_locked.into_inner(),
                account.spendable_balance.into_inner(),
                account.earned_balance_total.into_inner(),
                "State-backed account snapshot".to_string(),
            )
        } else {
            (
                0,
                0,
                0,
                0,
                "Account not initialized in state; returning default stake snapshot".to_string(),
            )
        };

    let maturity_measured = account_initialized && stake_required > 0;
    let maturity_percent = if stake_required == 0 {
        100.0
    } else {
        ((stake_locked as f64 / stake_required as f64) * 100.0).min(100.0)
    };

    HttpResponse::Ok().json(StakeStatusResponse {
        address,
        stake_required,
        stake_locked,
        spendable_balance,
        earned_balance_total,
        contribution_rewards,
        maturity_percent,
        account_initialized,
        maturity_measured,
        note,
    })
}

pub async fn get_stake_metrics(
    req: HttpRequest,
    state: web::Data<AppState>,
) -> impl Responder {
    if let Err(resp) = require_role(&req, &state, ApiRole::Reader) {
        return resp;
    }
    let blockchain = state.blockchain.read().await;
    HttpResponse::Ok().json(compute_stake_metrics_cached(&blockchain, &state.stake_metrics_cache))
}

pub(crate) fn compute_stake_metrics_cached(
    blockchain: &wrfcoin_native_chain::blockchain::chain::Blockchain,
    cache: &std::sync::Mutex<Option<StakeMetricsSnapshot>>,
) -> StakeMetricsResponse {
    let current_height = blockchain.height;
    let current_tip = blockchain.tip;

    // #1385: reuse the aggregate snapshot only when both height and tip match.
    {
        let cache = crate::state::lock_metrics_cache(cache);
        if let Some(snapshot) = cache.as_ref() {
            if snapshot.computed_at_height == current_height
                && snapshot.computed_at_tip == current_tip
            {
                return StakeMetricsResponse {
                    account_count: snapshot.account_count,
                    total_stake_required: snapshot.total_stake_required,
                    total_stake_locked: snapshot.total_stake_locked,
                    total_spendable_balance: snapshot.total_spendable_balance,
                    total_earned_balance: snapshot.total_earned_balance,
                    network_stake_maturity_percent: snapshot.network_stake_maturity_percent,
                };
            }
        }
    }

    let accounts = blockchain.state.accounts.values();

    let mut account_count = 0usize;
    let mut total_stake_required = 0u128;
    let mut total_stake_locked = 0u128;
    let mut total_spendable_balance = 0u128;
    let mut total_earned_balance = 0u128;

    for account in accounts {
        account_count += 1;
        total_stake_required =
            total_stake_required.saturating_add(account.stake_required.into_inner());
        total_stake_locked = total_stake_locked.saturating_add(account.stake_locked.into_inner());
        total_spendable_balance =
            total_spendable_balance.saturating_add(account.spendable_balance.into_inner());
        total_earned_balance =
            total_earned_balance.saturating_add(account.earned_balance_total.into_inner());
    }

    let network_stake_maturity_percent = if total_stake_required == 0 {
        100.0
    } else {
        ((total_stake_locked as f64 / total_stake_required as f64) * 100.0).min(100.0)
    };

    let response = StakeMetricsResponse {
        account_count,
        total_stake_required,
        total_stake_locked,
        total_spendable_balance,
        total_earned_balance,
        network_stake_maturity_percent,
    };

    {
        let mut cache = crate::state::lock_metrics_cache(cache);
        *cache = Some(StakeMetricsSnapshot {
            computed_at_height: current_height,
            computed_at_tip: current_tip,
            account_count: response.account_count,
            total_stake_required: response.total_stake_required,
            total_stake_locked: response.total_stake_locked,
            total_spendable_balance: response.total_spendable_balance,
            total_earned_balance: response.total_earned_balance,
            network_stake_maturity_percent: response.network_stake_maturity_percent,
        });
    }

    response
}

#[cfg(test)]
mod stake_cache_tests {
    use super::compute_stake_metrics_cached;
    use std::sync::Mutex;
    use wrfcoin_native_chain::blockchain::{chain::Blockchain, state::State};
    use wrfcoin_native_chain::common::types::{Address, Balance};
    use wrfcoin_native_chain::crypto::hash::Hash;

    #[test]
    fn same_height_changed_tip_matches_cold_stake_metrics() {
        let mut state_a = State::new();
        state_a.create_account(Address([1u8; 20]), Balance::new(100));
        let chain_a = Blockchain::from_persisted(
            5,
            Hash::from_bytes([1u8; 32]),
            state_a,
            std::collections::BTreeMap::new(),
            100,
            0,
        );

        let mut state_b = State::new();
        state_b.create_account(Address([1u8; 20]), Balance::new(100));
        state_b.create_account(Address([2u8; 20]), Balance::new(250));
        let chain_b = Blockchain::from_persisted(
            5,
            Hash::from_bytes([9u8; 32]),
            state_b,
            std::collections::BTreeMap::new(),
            100,
            0,
        );

        let cache = Mutex::new(None);
        let warm = compute_stake_metrics_cached(&chain_a, &cache);
        assert_eq!(warm.account_count, 1);

        let cold = compute_stake_metrics_cached(&chain_b, &Mutex::new(None));
        let hot = compute_stake_metrics_cached(&chain_b, &cache);
        assert_eq!(hot.account_count, cold.account_count, "stale stake metrics on changed tip at same height");
        assert_eq!(hot.total_spendable_balance, cold.total_spendable_balance);
    }
}
