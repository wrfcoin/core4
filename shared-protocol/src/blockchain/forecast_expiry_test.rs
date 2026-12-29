//! Test-only single-use forecast expiry settlement closure experiment.
//!
//! Included ONLY via `#[cfg(test)]` in `shared-protocol/src/blockchain/state.rs`
//! so it can exercise `State`'s private accounting helpers without modifying any
//! production consensus rule or `practice_forecast_issuance`.
//!
//! Global protocol installation (`install_uncut_chain_protocol`) runs ONLY in
//! a spawned child test subprocess (`WRFCOIN_B1_EXPIRY_CHILD=1`), leaving the
//! shared `wrfcoin-shared-protocol --lib` test process untouched for sibling
//! tests such as `crypto::chain_binding::tests::startup_gate_accepts_a_coherent_v2_deployment`.
//!
//! Every input, grade, roster, and closure seal here is synthetic and offline.
//! No production block type, policy threshold, or live payout authority is added.

use super::*;
use crate::blockchain::block::Block;
use crate::consensus::{
    forecast_late_score::signed_skill,
    proof_of_publishing::EmissionRole,
};
use crate::crypto::{
    chain_binding::*,
    signature::{PrivateKey, PublicKey},
};
use crate::station_registry::ContributionProvenanceClass;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use wrfcoin_forecast_score::late_score::{
    late_skill, reference_for_lead, LateScoreInput, ScoredVariable,
};

const SCALE: i64 = 1_000_000;
const AIRPORT_MIN_MATCHED: u64 = 450;
const AIRPORT_ROSTER_SIZE: usize = 500;
const AIRPORT_FIELD_COUNT: usize = 5;
const AIRPORT_COLLECTION_DELAY_SECS: u64 = 1800;
const STATION_LANE_CAP: u128 = 200_000_000;
const HEIGHT_BASE: u64 = 50_001;
const T_FROZEN: u64 = 1_700_000_000;
const T_CUTOFF: u64 = T_FROZEN + 600;
const T_TARGET: u64 = T_CUTOFF + 3600;
const T_OBS_AIRPORT: u64 = T_TARGET + AIRPORT_COLLECTION_DELAY_SECS;
const T_GRADED: u64 = T_OBS_AIRPORT + 300;
const T_NOW: u64 = T_GRADED + 60;
const NEXT_WINDOW_OFFSET: u64 = 86_400;

/// Toggle modeling the persistent cross-block intent+result identity guard.
/// Verified RED when `false` (block-spending-only probe gap allows replaying
/// a losing grade as a winner after `open_emission_block(height + 1)`), now
/// `true` for the persistent checkpointed closure.
const PERSISTENT_ID_GUARD: bool = true;

fn key(n: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[n; 32]).unwrap()
}

fn who(n: u8) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(&key(n)))
}

fn hex_digest(label: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(label.as_bytes());
    hex::encode(hasher.finalize())
}

fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn install_mainnet_111_protocol() {
    let schedule = "0:v2,2:node_share_settlement,2:reward_gross_outlier_guard,2:schedule_extension,2:station_active_reward_gate,2:station_owner_actions,2:station_owner_consent,2:station_registration_nonce,2:weather_skew_block_time_allowance,2:account_authorization_dispatch,2:passkey_p256_auth,2:station_owner_slash_identity,2:verify_unit_pricing,2:passkey_bond_payout,2:security_key_spend,2:send_allowlist,2:advisory_governance,2:forecaster_key_binding,2:bond_admission_key,2:streak_replay_recipient_parity,2:attester_pay_v2,2:station_submitter_key,2:device_submission_limit,2:station_registrar_key,2:late_data_pay,2:crypto_agility_v1,2:station_owner_upgrade_guard_v1,2:pq_hybrid_sig_v1,2:bft_finality_v1";
    install_uncut_chain_protocol(
        resolve_uncut_chain_protocol_with_schedule(
            Some(SigningProtocolVersion::V2),
            &ChainIdentity::new("111", "mainnet"),
            Some(schedule),
        )
        .unwrap(),
    );
}

fn opening_state(height: u64) -> State {
    let mut block = Block::new(3, Default::default(), vec![], 1, 1);
    block.metadata.insert("chain_id".into(), "111".into());
    block.metadata.insert("network_id".into(), "mainnet".into());
    let config = GenesisEmissionConfig::from_block(&block).unwrap();
    let mut state = State::new();
    state
        .apply_transitions_batch_at_height(
            1,
            vec![StateTransition::RecordGenesisEmissionConfig { config }],
        )
        .unwrap();
    state.open_emission_block(height);
    assert!(state.station_scaled_settlement());
    assert_eq!(state.mainnet_supply().unwrap().in_existence, 0);
    state
}

fn make_transfer(from: u8, to: u8, signer: u8, amount: u64) -> TransparentTransferPayload {
    let mut p = TransparentTransferPayload {
        from: who(from).to_hex(),
        to: who(to).to_hex(),
        amount,
        transparent_opt_out: true,
        opt_out_audit_tag: None,
        auth_pubkey: None,
        auth_signature: None,
        authority: None,
        authority_signature: None,
        passkey_auth: None,
        session_key_auth: None,
        sponsorship: None,
    };
    p.sign_authorization(&key(signer), 0);
    p
}

fn make_quorum() -> AttestationSet {
    let mut set = AttestationSet::default();
    for oracle_id in ["oracle-a", "oracle-b"] {
        set.add(AttestationRecord {
            oracle_id: oracle_id.to_string(),
            approved: true,
            confidence: 1_u8.into(),
            timestamp: T_OBS_AIRPORT as i64,
        });
    }
    assert!(set.has_quorum(2));
    set
}

fn airport_roster() -> Vec<String> {
    (0..AIRPORT_ROSTER_SIZE)
        .map(|i| format!("AIR{i:03}"))
        .collect()
}

/// One verified airport issue cycle carrying five (matched_count,
/// forecast_abs_err_sum, rolling_control_abs_err_sum) triples — one per field
/// (temperature, dew point, mean sea-level pressure, eastward wind, northward wind).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AirportIssue {
    issue_ts: u64,
    fields: [(u64, u64, u64); AIRPORT_FIELD_COUNT],
}

/// Exact per-field mirror of `wrfcomp/forecast_pilot.py:pooled_skill` (lines 248-269):
/// returns 5 signed skill values in millionths, enforcing `450 <= matched <= 500`
/// and a strictly positive control absolute-error denominator for EVERY cell.
fn pooled_airport_skill(
    slice: &[AirportIssue],
) -> Result<[i64; AIRPORT_FIELD_COUNT], &'static str> {
    if slice.is_empty() {
        return Err("empty window");
    }
    let scale_u = SCALE as u128;
    let mut out = [0i64; AIRPORT_FIELD_COUNT];
    for j in 0..AIRPORT_FIELD_COUNT {
        let mut loss_sum: u128 = 0;
        let mut ref_sum: u128 = 0;
        for issue in slice {
            let (matched, loss, control) = issue.fields[j];
            if matched < AIRPORT_MIN_MATCHED || matched > AIRPORT_ROSTER_SIZE as u64 {
                return Err("invalid matched count in airport field");
            }
            if control == 0 {
                return Err("zero control error in airport field");
            }
            loss_sum = loss_sum
                .checked_add(u128::from(loss))
                .ok_or("airport loss sum overflow")?;
            ref_sum = ref_sum
                .checked_add(u128::from(control))
                .ok_or("airport control sum overflow")?;
        }
        if ref_sum == 0 {
            return Err("zero benchmark denominator");
        }
        // Matches Python: `SCALE - min(2 * SCALE, SCALE * loss // ref)`
        let ratio = scale_u
            .checked_mul(loss_sum)
            .ok_or("airport ratio overflow")?
            / ref_sum;
        let capped = ratio.min(2 * scale_u) as i64;
        out[j] = SCALE - capped;
    }
    Ok(out)
}

fn airport_mean_skill(skills: [i64; AIRPORT_FIELD_COUNT]) -> i64 {
    let sum: i128 = skills.iter().map(|&v| i128::from(v)).sum();
    (sum / (AIRPORT_FIELD_COUNT as i128)) as i64
}

/// Mirrors `wrfcomp/forecast_expiry.py:windows(history, issue_hour)` for 0/12
/// UTC cycles, returning separate 5-field airport 30- and 60-round windows.
fn airport_windows(
    history: &[AirportIssue],
    issue_hour: u64,
) -> Result<
    (
        Option<[i64; AIRPORT_FIELD_COUNT]>,
        Option<[i64; AIRPORT_FIELD_COUNT]>,
    ),
    &'static str,
> {
    if issue_hour != 0 && issue_hour != 12 {
        return Err("wrong airport cycle");
    }
    let mut last: Option<u64> = None;
    for issue in history {
        if last.is_some_and(|prev| issue.issue_ts <= prev)
            || issue.issue_ts % 86_400 != issue_hour * 3_600
        {
            return Err("mixed or repeated issue");
        }
        let _ = pooled_airport_skill(std::slice::from_ref(issue))?;
        last = Some(issue.issue_ts);
    }
    let w30 = if history.len() >= 30 {
        Some(pooled_airport_skill(&history[history.len() - 30..])?)
    } else {
        None
    };
    let w60 = if history.len() >= 60 {
        Some(pooled_airport_skill(&history[history.len() - 60..])?)
    } else {
        None
    };
    Ok((w30, w60))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Lane {
    Station,
    Airports,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ConcentrationMode {
    AvailableCapacity,
    DistributedPayments,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ExpiryGrade {
    lane: Lane,
    owner_id: u8,
    family_id: u8,
    intent_id: String,
    result_id: String,
    truth_id: Option<String>,
    frozen: u64,
    cutoff: u64,
    target: u64,
    observed: u64,
    graded: u64,
    skill: i64,
    disputed: bool,
    station_limit: Option<u128>,
    airport_roster_count: Option<usize>,
    airport_field_count: Option<usize>,
    amount: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SettlementReject {
    InvalidOrderOrTime(&'static str),
    UnresolvedOrDisputed(&'static str),
    InvalidIdentity(&'static str),
    AlreadyConsumed(&'static str),
    BlockAlreadySpent,
    ConcentrationOrCap(&'static str),
    InvalidSkill,
    ArithmeticOrCredit,
}

/// Test-only checkpointed ledger pairing `State` with durable single-use
/// intent/result identity sets that survive `bincode` serialization and block
/// rollover.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ExpiryLedger {
    state: State,
    used_ids: BTreeSet<String>,
    accepted_losses: BTreeSet<String>,
    settled_seals: BTreeSet<String>,
    closure_root: [u8; 32],
}

impl ExpiryLedger {
    fn new(state: State) -> Self {
        Self {
            state,
            used_ids: BTreeSet::new(),
            accepted_losses: BTreeSet::new(),
            settled_seals: BTreeSet::new(),
            closure_root: [0u8; 32],
        }
    }

    fn open_block(&mut self, height: u64) {
        self.state.open_emission_block(height);
    }

    fn checkpoint_round_trip(&self) -> Self {
        let bytes = bincode::serialize(self).expect("checkpoint serialize");
        bincode::deserialize(&bytes).expect("checkpoint deserialize")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SettlementOutcome {
    scores: Vec<(String, i64)>,
    decision: &'static str,
    owner_credits: BTreeMap<u8, u128>,
    balances: BTreeMap<u8, (u128, u128, u128, u128)>,
    issued_total: u128,
    observation_minted: u128,
    forecast_minted: u128,
    producer_budget: u128,
    attester_budget: u128,
    contribution_spent: u128,
    state_root_material: Vec<u8>,
    state_root: Hash,
    closure_root: [u8; 32],
}

fn compute_closure_root(
    parent_root: &Hash,
    height: u64,
    grades: &[ExpiryGrade],
    used_ids: &BTreeSet<String>,
    accepted_losses: &BTreeSet<String>,
    settled_seals: &BTreeSet<String>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"wrfcoin_test_expiry_closure_v1");
    hasher.update(parent_root.to_string().as_bytes());
    hasher.update(height.to_le_bytes());
    let encoded = bincode::serialize(grades).unwrap();
    hasher.update(encoded);
    for set in [used_ids, accepted_losses, settled_seals] {
        hasher.update((set.len() as u64).to_le_bytes());
        for item in set {
            hasher.update(item.as_bytes());
        }
    }
    hasher.finalize().into()
}

fn settle_expiry_batch(
    ledger: &ExpiryLedger,
    now: u64,
    height: u64,
    grades: &[ExpiryGrade],
    share_bps: u128,
    denom_mode: ConcentrationMode,
    check_persistent_ids: bool,
) -> Result<(ExpiryLedger, SettlementOutcome), SettlementReject> {
    if grades.is_empty() || !(500..=6000).contains(&share_bps) {
        return Err(SettlementReject::InvalidOrderOrTime("bad batch or share"));
    }
    if !check_persistent_ids
        && ledger.state.emission_ledger.spent(EmissionRole::Contribution) != 0
    {
        return Err(SettlementReject::BlockAlreadySpent);
    }

    let mut ordered = grades.to_vec();
    ordered.sort_by(|a, b| a.intent_id.cmp(&b.intent_id));

    let mut batch_ids = BTreeSet::new();
    let mut submitted = BTreeSet::new();
    let mut working = ledger.clone();
    let mut owner_credits = BTreeMap::<u8, u128>::new();
    let mut family_credits = BTreeMap::<u8, u128>::new();
    let mut scores = Vec::with_capacity(ordered.len());
    let mut station_total = 0u128;
    let mut station_limits_total = 0u128;
    let mut airport_total = 0u128;
    let mut any_paid = false;

    let cap = working
        .state
        .emission_ledger
        .partition()
        .emission()
        .checked_mul(share_bps)
        .ok_or(SettlementReject::ArithmeticOrCredit)?
        / 10_000;

    // Validate every grade before mutating balances, mints, or persistent IDs.
    for g in &ordered {
        if !is_digest(&g.intent_id) || !is_digest(&g.result_id) || g.intent_id == g.result_id {
            return Err(SettlementReject::InvalidIdentity("invalid or colliding ids"));
        }
        // Unresolved truth or active dispute fails closed without consuming the
        // opportunity as an accepted loss.
        if g.disputed || !g.truth_id.as_deref().is_some_and(is_digest) {
            return Err(SettlementReject::UnresolvedOrDisputed(
                "unresolved truth or dispute",
            ));
        }
        if !(g.frozen < g.cutoff
            && g.cutoff < g.target
            && g.target <= g.observed
            && g.observed <= g.graded
            && g.graded <= now)
        {
            return Err(SettlementReject::InvalidOrderOrTime("bad timestamp order"));
        }
        if g.lane == Lane::Airports {
            if g.observed < g.target + AIRPORT_COLLECTION_DELAY_SECS {
                return Err(SettlementReject::InvalidOrderOrTime(
                    "airport truth before collection window",
                ));
            }
            if g.airport_roster_count != Some(AIRPORT_ROSTER_SIZE)
                || g.airport_field_count != Some(AIRPORT_FIELD_COUNT)
            {
                return Err(SettlementReject::InvalidOrderOrTime(
                    "invalid airport roster or field count",
                ));
            }
        }
        if g.skill < -SCALE || g.skill > SCALE {
            return Err(SettlementReject::InvalidSkill);
        }
        if !batch_ids.insert(g.intent_id.clone())
            || !batch_ids.insert(g.result_id.clone())
            || !submitted.insert((g.owner_id, g.lane))
        {
            return Err(SettlementReject::InvalidIdentity("duplicate in batch"));
        }
        if check_persistent_ids
            && (ledger.used_ids.contains(&g.intent_id) || ledger.used_ids.contains(&g.result_id))
        {
            return Err(SettlementReject::AlreadyConsumed(
                "intent or result already consumed",
            ));
        }
        if g.skill > 0 {
            if g.amount == 0 {
                return Err(SettlementReject::ArithmeticOrCredit);
            }
            match g.lane {
                Lane::Station => {
                    let limit = g
                        .station_limit
                        .ok_or(SettlementReject::ConcentrationOrCap("missing station limit"))?;
                    station_limits_total = station_limits_total
                        .checked_add(limit)
                        .ok_or(SettlementReject::ArithmeticOrCredit)?;
                    if g.amount > limit {
                        return Err(SettlementReject::ConcentrationOrCap("exceeds station limit"));
                    }
                    station_total = station_total
                        .checked_add(g.amount)
                        .ok_or(SettlementReject::ArithmeticOrCredit)?;
                }
                Lane::Airports => {
                    airport_total = airport_total
                        .checked_add(g.amount)
                        .ok_or(SettlementReject::ArithmeticOrCredit)?;
                }
            }
            *owner_credits.entry(g.owner_id).or_default() += g.amount;
            *family_credits.entry(g.family_id).or_default() += g.amount;
            any_paid = true;
        }
        scores.push((g.intent_id.clone(), g.skill));
    }

    let forecast_total = station_total
        .checked_add(airport_total)
        .ok_or(SettlementReject::ArithmeticOrCredit)?;
    if any_paid {
        let denom = match denom_mode {
            ConcentrationMode::AvailableCapacity => cap,
            ConcentrationMode::DistributedPayments => forecast_total,
        };
        if station_limits_total > STATION_LANE_CAP
            || station_total > cap - cap / 2
            || station_total > STATION_LANE_CAP
            || airport_total > cap / 2
            || forecast_total > cap
            || owner_credits.values().any(|&v| v > denom / 10)
            || family_credits.values().any(|&v| v > denom / 5)
        {
            return Err(SettlementReject::ConcentrationOrCap(
                "lane or concentration limit exceeded",
            ));
        }
    }

    let obs_before = working.state.emission_ledger.station_minted;
    let spent_before = working.state.emission_ledger.spent(EmissionRole::Contribution);
    let mut balances = BTreeMap::new();

    for g in &ordered {
        if g.skill > 0 {
            let destination = who(g.owner_id);
            if working.state.node_protected_account(&destination) {
                return Err(SettlementReject::ConcentrationOrCap("protected account"));
            }
            let (supply, earned, balance, locked, spendable) = working
                .state
                .forecast_payment_credit(&destination, g.amount)
                .ok_or(SettlementReject::ArithmeticOrCredit)?;
            if !working
                .state
                .charge_emission_slice(EmissionRole::Contribution, g.amount)
            {
                return Err(SettlementReject::ConcentrationOrCap("slice exhausted"));
            }
            working.state.supply_authorized_minting = supply;
            let account = working.state.create_account(destination, Balance::new(0));
            account.earned_balance_total = earned;
            account.balance = balance;
            account.stake_locked = locked;
            account.spendable_balance = spendable;
            balances.insert(
                g.owner_id,
                (
                    account.spendable_balance.0,
                    account.balance.0,
                    account.earned_balance_total.0,
                    account.stake_locked.0,
                ),
            );
        } else {
            let destination = who(g.owner_id);
            let bal = working.state.get_account(&destination).map_or((0, 0, 0, 0), |a| {
                (
                    a.spendable_balance.0,
                    a.balance.0,
                    a.earned_balance_total.0,
                    a.stake_locked.0,
                )
            });
            balances.insert(g.owner_id, bal);
            if check_persistent_ids {
                working.accepted_losses.insert(g.intent_id.clone());
            }
        }
        if check_persistent_ids {
            working.used_ids.insert(g.intent_id.clone());
            working.used_ids.insert(g.result_id.clone());
        }
    }

    let seal = hex_digest(&format!(
        "seal:{height}:{}:{}",
        check_persistent_ids,
        ordered
            .iter()
            .map(|g| format!(
                "{}:{}:{}:{}",
                g.intent_id,
                g.result_id,
                g.truth_id.as_deref().unwrap_or(""),
                g.skill
            ))
            .collect::<Vec<_>>()
            .join("|")
    ));
    working.settled_seals.insert(seal);
    working.state.check_supply_conservation().unwrap();
    working.state.recalculate_state_root();
    working.closure_root = compute_closure_root(
        &working.state.state_root,
        height,
        &ordered,
        &working.used_ids,
        &working.accepted_losses,
        &working.settled_seals,
    );

    // Observation accounting must stay untouched by forecast credits.
    assert_eq!(working.state.emission_ledger.station_minted, obs_before);
    let spent_after = working.state.emission_ledger.spent(EmissionRole::Contribution);
    assert_eq!(spent_after, spent_before + forecast_total);

    let outcome = SettlementOutcome {
        scores,
        decision: if any_paid { "paid" } else { "accepted_loss" },
        owner_credits,
        balances,
        issued_total: working.state.mainnet_supply().unwrap().in_existence,
        observation_minted: working.state.emission_ledger.station_minted,
        forecast_minted: forecast_total,
        producer_budget: working.state.settlement_budget(EmissionRole::Producer),
        attester_budget: working.state.settlement_budget(EmissionRole::Attester),
        contribution_spent: spent_after,
        state_root_material: working.state.state_root_material(),
        state_root: working.state.state_root,
        closure_root: working.closure_root,
    };
    Ok((working, outcome))
}

fn station_grade_scores() -> (i64, i64) {
    let window: Vec<Option<i64>> = (0..48)
        .map(|i| Some(100 + (i % 24) * 3 + (i / 24) * 4))
        .collect();
    let daily = reference_for_lead(&window, 6).unwrap().unwrap();
    let last = window.iter().rev().flatten().next().copied().unwrap();
    let truth = 160;
    let win = late_skill(&LateScoreInput {
        variable: ScoredVariable::TemperatureC,
        forecast: 158,
        truth,
        reference: daily.reference,
        mean24: daily.mean24,
        last,
        tolerance: 5,
    })
    .unwrap();
    let lose = late_skill(&LateScoreInput {
        variable: ScoredVariable::TemperatureC,
        forecast: 240,
        truth,
        reference: daily.reference,
        mean24: daily.mean24,
        last,
        tolerance: 5,
    })
    .unwrap();
    let win_signed = signed_skill(win.err, daily.reference, win.copied.is_some());
    let lose_signed = signed_skill(lose.err, daily.reference, lose.copied.is_some());
    assert!(win_signed > 0, "expected winning station score, got {win_signed}");
    assert!(lose_signed <= 0, "expected losing station score, got {lose_signed}");
    (win_signed, lose_signed)
}

fn airport_grade_scores() -> (i64, i64) {
    // 00:00 UTC (1_700_006_400 % 86_400 == 0): contrasting older 30 vs recent 30
    // issues and 5 distinct field error ratios.
    let history_00: Vec<AirportIssue> = (0..60)
        .map(|i| {
            let fields = if i < 30 {
                [
                    (460, 900, 1000),
                    (460, 910, 1000),
                    (460, 920, 1000),
                    (460, 930, 1000),
                    (460, 940, 1000),
                ]
            } else {
                [
                    (490, 700, 1000),
                    (490, 720, 1000),
                    (490, 740, 1000),
                    (490, 760, 1000),
                    (490, 780, 1000),
                ]
            };
            AirportIssue {
                issue_ts: 1_700_006_400 + i * 86_400,
                fields,
            }
        })
        .collect();
    assert_eq!(airport_windows(&history_00[..29], 0).unwrap(), (None, None));
    assert_eq!(
        airport_windows(&history_00[..30], 0).unwrap(),
        (Some([100_000, 90_000, 80_000, 70_000, 60_000]), None)
    );
    let (w30_00, w60_00) = airport_windows(&history_00, 0).unwrap();
    let w30_00 = w30_00.unwrap();
    let w60_00 = w60_00.unwrap();
    assert_eq!(w30_00, [300_000, 280_000, 260_000, 240_000, 220_000]);
    assert_eq!(w60_00, [200_000, 185_000, 170_000, 155_000, 140_000]);
    for j in 0..AIRPORT_FIELD_COUNT {
        assert_ne!(w30_00[j], w60_00[j], "0 UTC field {j} must contrast 30 vs 60");
    }

    // 12:00 UTC (1_700_049_600 % 86_400 == 43_200): contrasting older 30 vs recent
    // 30 issues producing a losing recent window.
    let history_12: Vec<AirportIssue> = (0..60)
        .map(|i| {
            let fields = if i < 30 {
                [
                    (470, 950, 1000),
                    (470, 960, 1000),
                    (470, 970, 1000),
                    (470, 980, 1000),
                    (470, 990, 1000),
                ]
            } else {
                [
                    (480, 1100, 1000),
                    (480, 1150, 1000),
                    (480, 1200, 1000),
                    (480, 1250, 1000),
                    (480, 1300, 1000),
                ]
            };
            AirportIssue {
                issue_ts: 1_700_049_600 + i * 86_400,
                fields,
            }
        })
        .collect();
    let (w30_12, w60_12) = airport_windows(&history_12, 12).unwrap();
    let w30_12 = w30_12.unwrap();
    let w60_12 = w60_12.unwrap();
    assert_eq!(w30_12, [-100_000, -150_000, -200_000, -250_000, -300_000]);
    assert_eq!(w60_12, [-25_000, -55_000, -85_000, -115_000, -145_000]);
    for j in 0..AIRPORT_FIELD_COUNT {
        assert_ne!(w30_12[j], w60_12[j], "12 UTC field {j} must contrast 30 vs 60");
    }

    // Wrong, mixed, and repeated issue hours are rejected.
    assert!(airport_windows(&history_00[..5], 12).is_err());
    assert!(airport_windows(&history_12[..5], 0).is_err());
    assert!(airport_windows(&history_00[..5], 6).is_err());
    let mut mixed = history_00[..2].to_vec();
    mixed.push(history_12[0].clone());
    assert!(airport_windows(&mixed, 0).is_err());
    let mut repeated = history_00[..2].to_vec();
    repeated[1].issue_ts = repeated[0].issue_ts;
    assert!(airport_windows(&repeated, 0).is_err());

    // Per-cell validation: a single invalid field cannot be masked by the other 4.
    assert_eq!(pooled_airport_skill(&[]).unwrap_err(), "empty window");
    let mut low_count = history_00[0].clone();
    low_count.fields[2].0 = AIRPORT_MIN_MATCHED - 1;
    assert_eq!(
        pooled_airport_skill(std::slice::from_ref(&low_count)).unwrap_err(),
        "invalid matched count in airport field"
    );
    let mut high_count = history_00[0].clone();
    high_count.fields[4].0 = AIRPORT_ROSTER_SIZE as u64 + 1;
    assert_eq!(
        pooled_airport_skill(std::slice::from_ref(&high_count)).unwrap_err(),
        "invalid matched count in airport field"
    );
    let mut zero_control = history_00[0].clone();
    zero_control.fields[3].2 = 0;
    assert_eq!(
        pooled_airport_skill(std::slice::from_ref(&zero_control)).unwrap_err(),
        "zero control error in airport field"
    );
    // Floor cap matches `SCALE - min(2 * SCALE, SCALE * loss // ref)`.
    let extreme_loss = AirportIssue {
        issue_ts: 1_700_006_400,
        fields: [(450, 3000, 1000); AIRPORT_FIELD_COUNT],
    };
    assert_eq!(
        pooled_airport_skill(std::slice::from_ref(&extreme_loss)).unwrap(),
        [-SCALE; AIRPORT_FIELD_COUNT]
    );

    let win = airport_mean_skill(w30_00);
    let lose = airport_mean_skill(w30_12);
    assert_eq!(win, 260_000);
    assert_eq!(lose, -200_000);
    (win, lose)
}

#[allow(clippy::too_many_arguments)]
fn make_grade_at(
    lane: Lane,
    owner_id: u8,
    intent_tag: &str,
    result_tag: &str,
    truth_tag: Option<&str>,
    frozen: u64,
    cutoff: u64,
    target: u64,
    observed: u64,
    graded: u64,
    skill: i64,
    disputed: bool,
    amount: u128,
) -> ExpiryGrade {
    ExpiryGrade {
        lane,
        owner_id,
        family_id: owner_id / 2,
        intent_id: hex_digest(intent_tag),
        result_id: hex_digest(result_tag),
        truth_id: truth_tag.map(hex_digest),
        frozen,
        cutoff,
        target,
        observed,
        graded,
        skill,
        disputed,
        station_limit: (lane == Lane::Station).then_some(50_000_000),
        airport_roster_count: (lane == Lane::Airports).then_some(AIRPORT_ROSTER_SIZE),
        airport_field_count: (lane == Lane::Airports).then_some(AIRPORT_FIELD_COUNT),
        amount,
    }
}

fn make_grade(
    lane: Lane,
    owner_id: u8,
    intent_tag: &str,
    result_tag: &str,
    truth_tag: Option<&str>,
    skill: i64,
    disputed: bool,
    amount: u128,
) -> ExpiryGrade {
    let observed = if lane == Lane::Airports {
        T_OBS_AIRPORT
    } else {
        T_TARGET + 60
    };
    make_grade_at(
        lane,
        owner_id,
        intent_tag,
        result_tag,
        truth_tag,
        T_FROZEN,
        T_CUTOFF,
        T_TARGET,
        observed,
        T_GRADED,
        skill,
        disputed,
        amount,
    )
}

fn apply_observation_control(height: u64, amount: u128) -> State {
    observe(opening_state(height), height, amount)
}

fn observe(mut state: State, height: u64, amount: u128) -> State {
    let commit_id = "obs-control-1";
    let record = ContributionRewardRecord {
        address: who(90),
        amount: Balance::new(amount),
        reason: format!("contribution:{commit_id}"),
        station_id: "station-obs-control".to_string(),
        provenance_class: ContributionProvenanceClass::Real,
    };
    state
        .attestations
        .insert(commit_id.to_string(), make_quorum());
    state
        .apply_transition(StateTransition::ApplyContributionRewardDecision {
            record,
            current_block: height,
        })
        .unwrap();
    state.check_supply_conservation().unwrap();
    state.recalculate_state_root();
    state
}

fn run_expiry_closure_in_child() {
    install_mainnet_111_protocol();
    let (station_win, station_lose) = station_grade_scores();
    let (airport_win, airport_lose) = airport_grade_scores();
    assert_ne!(
        airport_win, station_win,
        "airport and station grades must be derived independently"
    );
    assert_ne!(
        airport_lose, station_lose,
        "airport and station losing grades must be derived independently"
    );

    // 1. Positive observation control & Mainnet 111 direct forecast refusal.
    let obs_amount = 10_000_000u128;
    let obs_state = apply_observation_control(HEIGHT_BASE, obs_amount);
    assert_eq!(obs_state.emission_ledger.station_minted, obs_amount);
    assert_eq!(obs_state.emission_ledger.spent(EmissionRole::Contribution), obs_amount);
    assert!(obs_state.settlement_budget(EmissionRole::Producer) > 0);
    assert!(obs_state.settlement_budget(EmissionRole::Attester) > 0);
    assert_eq!(obs_state.get_account(&who(90)).unwrap().spendable_balance.0, obs_amount);
    let mut refusal_state = opening_state(HEIGHT_BASE);
    let err = refusal_state.apply_transition(StateTransition::ApplyContributionRewardDecision {
        record: ContributionRewardRecord {
            address: who(100),
            amount: Balance::new(0),
            reason: "forecast:direct-refusal".to_string(),
            station_id: "station-refusal".to_string(),
            provenance_class: ContributionProvenanceClass::Real,
        },
        current_block: HEIGHT_BASE,
    });
    assert!(err.is_err(), "Mainnet 111 direct forecast record must remain refused even at zero");

    // 2. Airport 500-airport roster check (scoring & 0/12 UTC windows verified in airport_grade_scores()).
    let roster = airport_roster();
    assert_eq!(roster.len(), AIRPORT_ROSTER_SIZE);
    assert_eq!(roster.iter().collect::<BTreeSet<_>>().len(), AIRPORT_ROSTER_SIZE);

    // 3. Concentration denominator comparison: available capacity vs actual distributed payments.
    let fresh_cap = ExpiryLedger::new(opening_state(HEIGHT_BASE));
    let concentrated = make_grade(
        Lane::Station,
        100,
        "conc-intent",
        "conc-result",
        Some("conc-truth"),
        station_win,
        false,
        10_000_000,
    );
    assert!(
        settle_expiry_batch(
            &fresh_cap,
            T_NOW,
            HEIGHT_BASE,
            &[concentrated.clone()],
            6000,
            ConcentrationMode::AvailableCapacity,
            true,
        )
        .is_ok(),
        "single modest award fits under 10% of available capacity"
    );
    assert_eq!(
        settle_expiry_batch(
            &fresh_cap,
            T_NOW,
            HEIGHT_BASE,
            &[concentrated],
            6000,
            ConcentrationMode::DistributedPayments,
            true,
        )
        .unwrap_err(),
        SettlementReject::ConcentrationOrCap("lane or concentration limit exceeded"),
        "same single award fails 10% cap against actual distributed payments"
    );

    // 4. Losing-grade cross-block replay closure across BOTH station and airport lanes,
    // using independent lane-specific scores.
    for (lane, owner, award, win_skill, lose_skill) in [
        (Lane::Station, 101u8, 10_000_000u128, station_win, station_lose),
        (Lane::Airports, 102u8, 12_000_000u128, airport_win, airport_lose),
    ] {
        let label = format!("{lane:?}");
        let losing = make_grade(
            lane,
            owner,
            &format!("{label}-intent-loss"),
            &format!("{label}-result-loss"),
            Some(&format!("{label}-truth-loss")),
            lose_skill,
            false,
            0,
        );
        let parent = ExpiryLedger::new(opening_state(HEIGHT_BASE));
        let (after_loss, loss_out) = settle_expiry_batch(
            &parent,
            T_NOW,
            HEIGHT_BASE,
            &[losing.clone()],
            6000,
            ConcentrationMode::AvailableCapacity,
            PERSISTENT_ID_GUARD,
        )
        .expect("valid losing grade settles as accepted loss");
        assert_eq!(loss_out.decision, "accepted_loss");
        assert_eq!(loss_out.forecast_minted, 0);
        assert_eq!(loss_out.issued_total, 0);
        assert_eq!(loss_out.contribution_spent, 0);
        assert_eq!(loss_out.balances[&owner], (0, 0, 0, 0));
        assert!(after_loss.used_ids.contains(&losing.intent_id));
        assert!(after_loss.used_ids.contains(&losing.result_id));
        assert!(after_loss.accepted_losses.contains(&losing.intent_id));
        assert_ne!(after_loss.closure_root, [0u8; 32]);
        assert_ne!(after_loss.closure_root, parent.closure_root);

        // Advance one block and restore from a bincode checkpoint.
        let mut next_block = after_loss.checkpoint_round_trip();
        next_block.open_block(HEIGHT_BASE + 1);
        assert!(next_block.used_ids.contains(&losing.intent_id));
        assert!(next_block.used_ids.contains(&losing.result_id));
        assert!(next_block.accepted_losses.contains(&losing.intent_id));
        assert_eq!(next_block.closure_root, after_loss.closure_root);
        assert_eq!(next_block.settled_seals, after_loss.settled_seals);
        assert_eq!(
            next_block.state.emission_ledger.spent(EmissionRole::Contribution),
            0,
            "new block resets per-block spending counter"
        );
        let before_root = next_block.state.state_root_material();
        let before_hash = next_block.state.state_root;
        let before_closure = next_block.closure_root;

        // Explicit probe-gap control: without persistent identity checks, the
        // historical block-spending-only guard permits cross-block replay.
        let probe_replay = make_grade(
            lane,
            owner,
            &format!("{label}-intent-loss"),
            &format!("{label}-result-replay"),
            Some(&format!("{label}-truth-loss")),
            win_skill,
            false,
            award,
        );
        let (_, probe_out) = settle_expiry_batch(
            &next_block,
            T_NOW + 60,
            HEIGHT_BASE + 1,
            &[probe_replay],
            6000,
            ConcentrationMode::AvailableCapacity,
            false,
        )
        .expect("block-spending-only probe control must expose the cross-block replay gap");
        assert_eq!(probe_out.forecast_minted, award);

        // Replay as winner changing ONLY result_id.
        let replay_new_result = make_grade(
            lane,
            owner,
            &format!("{label}-intent-loss"),
            &format!("{label}-result-replay"),
            Some(&format!("{label}-truth-loss")),
            win_skill,
            false,
            award,
        );
        assert_eq!(
            settle_expiry_batch(
                &next_block,
                T_NOW + 60,
                HEIGHT_BASE + 1,
                &[replay_new_result],
                6000,
                ConcentrationMode::AvailableCapacity,
                PERSISTENT_ID_GUARD,
            )
            .unwrap_err(),
            SettlementReject::AlreadyConsumed("intent or result already consumed"),
            "{label}: replay changing only result_id must be rejected after losing grade"
        );
        assert_eq!(next_block.state.state_root_material(), before_root);
        assert_eq!(next_block.state.state_root, before_hash);
        assert_eq!(next_block.closure_root, before_closure);

        // Replay as winner changing ONLY intent_id.
        let replay_new_intent = make_grade(
            lane,
            owner,
            &format!("{label}-intent-replay"),
            &format!("{label}-result-loss"),
            Some(&format!("{label}-truth-loss")),
            win_skill,
            false,
            award,
        );
        assert_eq!(
            settle_expiry_batch(
                &next_block,
                T_NOW + 60,
                HEIGHT_BASE + 1,
                &[replay_new_intent],
                6000,
                ConcentrationMode::AvailableCapacity,
                PERSISTENT_ID_GUARD,
            )
            .unwrap_err(),
            SettlementReject::AlreadyConsumed("intent or result already consumed"),
            "{label}: replay changing only intent_id must be rejected after losing grade"
        );
        assert_eq!(next_block.state.state_root_material(), before_root);
        assert_eq!(next_block.state.state_root, before_hash);
        assert_eq!(next_block.closure_root, before_closure);

        // Same positive grade on fresh state produces the expected credit and spends cleanly.
        let fresh_win = make_grade(
            lane,
            owner,
            &format!("{label}-intent-loss"),
            &format!("{label}-result-loss"),
            Some(&format!("{label}-truth-loss")),
            win_skill,
            false,
            award,
        );
        let fresh_parent = ExpiryLedger::new(opening_state(HEIGHT_BASE));
        let (mut fresh_paid, fresh_out) = settle_expiry_batch(
            &fresh_parent,
            T_NOW,
            HEIGHT_BASE,
            &[fresh_win],
            6000,
            ConcentrationMode::AvailableCapacity,
            PERSISTENT_ID_GUARD,
        )
        .expect("fresh-state positive grade must pay");
        assert_eq!(fresh_out.decision, "paid");
        assert_eq!(fresh_out.forecast_minted, award);
        assert_eq!(fresh_out.issued_total, award);
        assert_eq!(fresh_out.balances[&owner], (award, award, award, 0));
        assert_eq!(fresh_out.producer_budget, 0);
        assert_eq!(fresh_out.attester_budget, 0);
        fresh_paid.open_block(HEIGHT_BASE + 1);
        let bad_tx = make_transfer(owner, owner + 40, 202, 1000);
        assert!(fresh_paid
            .state
            .apply_transparent_transfer(bad_tx, 0, 0, HEIGHT_BASE + 1, None, None)
            .is_err());
        let good_tx = make_transfer(owner, owner + 40, owner, 1000);
        fresh_paid
            .state
            .apply_transparent_transfer(good_tx.clone(), 0, 0, HEIGHT_BASE + 1, None, None)
            .unwrap();
        assert!(fresh_paid
            .state
            .apply_transparent_transfer(good_tx, 0, 0, HEIGHT_BASE + 1, None, None)
            .is_err());
        assert_eq!(
            fresh_paid
                .state
                .get_account(&who(owner + 40))
                .unwrap()
                .spendable_balance
                .0,
            1000
        );

        // Genuine fresh target with advanced identity AND full chronology on
        // post-loss checkpointed state remains payable.
        let fresh_frozen = T_FROZEN + NEXT_WINDOW_OFFSET;
        let fresh_cutoff = T_CUTOFF + NEXT_WINDOW_OFFSET;
        let fresh_target_ts = T_TARGET + NEXT_WINDOW_OFFSET;
        let fresh_observed = if lane == Lane::Airports {
            fresh_target_ts + AIRPORT_COLLECTION_DELAY_SECS
        } else {
            fresh_target_ts + 60
        };
        let fresh_graded = fresh_observed + 300;
        let fresh_now = fresh_graded + 60;
        let fresh_target = make_grade_at(
            lane,
            owner,
            &format!("{label}-intent-fresh-target"),
            &format!("{label}-result-fresh-target"),
            Some(&format!("{label}-truth-fresh-target")),
            fresh_frozen,
            fresh_cutoff,
            fresh_target_ts,
            fresh_observed,
            fresh_graded,
            win_skill,
            false,
            award,
        );
        assert_ne!(fresh_target.intent_id, losing.intent_id);
        assert_ne!(fresh_target.result_id, losing.result_id);
        assert!(fresh_target.frozen > losing.frozen);
        assert!(fresh_target.cutoff > losing.cutoff);
        assert!(fresh_target.target > losing.target);
        assert!(fresh_target.observed > losing.observed);
        assert!(fresh_target.graded > losing.graded);
        assert!(fresh_now > T_NOW + 60);
        let (after_fresh_target, fresh_target_out) = settle_expiry_batch(
            &next_block,
            fresh_now,
            HEIGHT_BASE + 1,
            &[fresh_target.clone()],
            6000,
            ConcentrationMode::AvailableCapacity,
            PERSISTENT_ID_GUARD,
        )
        .expect("genuine fresh target must remain payable after prior loss");
        assert_eq!(fresh_target_out.decision, "paid");
        assert_eq!(fresh_target_out.forecast_minted, award);
        assert_eq!(fresh_target_out.balances[&owner], (award, award, award, 0));
        assert!(after_fresh_target.used_ids.contains(&losing.intent_id));
        assert!(after_fresh_target.used_ids.contains(&fresh_target.intent_id));
        assert_ne!(after_fresh_target.closure_root, after_loss.closure_root);
        assert_ne!(after_fresh_target.state.state_root, after_loss.state.state_root);
    }

    // 5. Unresolved truth and disputes fail closed WITHOUT consuming intent/result IDs.
    let mut unresolved_ledger = ExpiryLedger::new(opening_state(HEIGHT_BASE));
    let before_unresolved = unresolved_ledger.state.state_root_material();
    let missing_truth = make_grade(
        Lane::Station,
        103,
        "unresolved-intent",
        "unresolved-result",
        None,
        station_lose,
        false,
        0,
    );
    let disputed = make_grade(
        Lane::Station,
        103,
        "unresolved-intent",
        "unresolved-result",
        Some("resolved-truth"),
        station_lose,
        true,
        0,
    );
    assert_eq!(
        settle_expiry_batch(
            &unresolved_ledger,
            T_NOW,
            HEIGHT_BASE,
            &[missing_truth],
            6000,
            ConcentrationMode::AvailableCapacity,
            true,
        )
        .unwrap_err(),
        SettlementReject::UnresolvedOrDisputed("unresolved truth or dispute")
    );
    assert_eq!(
        settle_expiry_batch(
            &unresolved_ledger,
            T_NOW,
            HEIGHT_BASE,
            &[disputed],
            6000,
            ConcentrationMode::AvailableCapacity,
            true,
        )
        .unwrap_err(),
        SettlementReject::UnresolvedOrDisputed("unresolved truth or dispute")
    );
    assert!(unresolved_ledger.used_ids.is_empty());
    assert!(unresolved_ledger.accepted_losses.is_empty());
    assert_eq!(unresolved_ledger.state.state_root_material(), before_unresolved);

    // Airport early observation (< target + 1800) fails closed without consuming IDs.
    let mut early_airport = make_grade(
        Lane::Airports,
        104,
        "early-airport-intent",
        "early-airport-result",
        Some("early-airport-truth"),
        airport_win,
        false,
        5_000_000,
    );
    early_airport.observed = T_TARGET + 1799;
    assert_eq!(
        settle_expiry_batch(
            &unresolved_ledger,
            T_NOW,
            HEIGHT_BASE,
            &[early_airport],
            6000,
            ConcentrationMode::AvailableCapacity,
            true,
        )
        .unwrap_err(),
        SettlementReject::InvalidOrderOrTime("airport truth before collection window")
    );
    assert!(unresolved_ledger.used_ids.is_empty());

    // Once resolved and undisputed, the SAME intent+result settles cleanly.
    unresolved_ledger.open_block(HEIGHT_BASE + 1);
    let resolved = make_grade(
        Lane::Station,
        103,
        "unresolved-intent",
        "unresolved-result",
        Some("resolved-truth"),
        station_win,
        false,
        5_000_000,
    );
    let (_, resolved_out) = settle_expiry_batch(
        &unresolved_ledger,
        T_NOW + 60,
        HEIGHT_BASE + 1,
        &[resolved],
        6000,
        ConcentrationMode::AvailableCapacity,
        true,
    )
    .expect("resolved undisputed grade must still settle");
    assert_eq!(resolved_out.decision, "paid");
    assert_eq!(resolved_out.forecast_minted, 5_000_000);

    // 6. Non-trivial independent settlement determinism, order independence,
    // checkpoint restore equivalence, and non-constant closure root / loss seal.
    let det_station = make_grade(
        Lane::Station,
        110,
        "det-station-intent",
        "det-station-result",
        Some("det-station-truth"),
        station_win,
        false,
        10_000_000,
    );
    let det_airport = make_grade(
        Lane::Airports,
        112,
        "det-airport-intent",
        "det-airport-result",
        Some("det-airport-truth"),
        airport_win,
        false,
        10_000_000,
    );
    let cohort_ab = [det_station.clone(), det_airport.clone()];
    let cohort_ba = [det_airport.clone(), det_station.clone()];

    let (det_a, out_a) = settle_expiry_batch(
        &ExpiryLedger::new(opening_state(HEIGHT_BASE)),
        T_NOW,
        HEIGHT_BASE,
        &cohort_ab,
        6000,
        ConcentrationMode::AvailableCapacity,
        PERSISTENT_ID_GUARD,
    )
    .expect("independent run A succeeds");
    let (det_b, out_b) = settle_expiry_batch(
        &ExpiryLedger::new(opening_state(HEIGHT_BASE)),
        T_NOW,
        HEIGHT_BASE,
        &cohort_ba,
        6000,
        ConcentrationMode::AvailableCapacity,
        PERSISTENT_ID_GUARD,
    )
    .expect("reversed-order run B succeeds");
    let (det_c, out_c) = settle_expiry_batch(
        &ExpiryLedger::new(opening_state(HEIGHT_BASE)).checkpoint_round_trip(),
        T_NOW,
        HEIGHT_BASE,
        &cohort_ab,
        6000,
        ConcentrationMode::AvailableCapacity,
        PERSISTENT_ID_GUARD,
    )
    .expect("checkpoint-restored run C succeeds");

    assert_eq!(out_a.scores, out_b.scores);
    assert_eq!(out_a.scores, out_c.scores);
    assert_eq!(out_a.owner_credits, out_b.owner_credits);
    assert_eq!(out_a.owner_credits, out_c.owner_credits);
    assert_eq!(out_a.balances, out_b.balances);
    assert_eq!(out_a.balances, out_c.balances);
    assert_eq!(out_a.state_root, out_b.state_root);
    assert_eq!(out_a.state_root, out_c.state_root);
    assert_eq!(out_a.state_root_material, out_b.state_root_material);
    assert_eq!(out_a.state_root_material, out_c.state_root_material);
    assert_eq!(out_a.closure_root, out_b.closure_root);
    assert_eq!(out_a.closure_root, out_c.closure_root);
    assert_eq!(det_a.settled_seals, det_b.settled_seals);
    assert_eq!(det_a.settled_seals, det_c.settled_seals);
    assert_eq!(det_a.used_ids, det_b.used_ids);
    assert_eq!(det_a.used_ids, det_c.used_ids);
    assert_eq!(det_a.accepted_losses, det_b.accepted_losses);
    assert_eq!(det_a.accepted_losses, det_c.accepted_losses);

    let restored_a = det_a.checkpoint_round_trip();
    assert_eq!(restored_a.closure_root, out_a.closure_root);
    assert_eq!(restored_a.state.state_root, out_a.state_root);
    assert_eq!(restored_a.settled_seals, det_a.settled_seals);

    // Non-constancy: distinct award/loss outcomes must change roots, seals, and accepted losses.
    let alt_station = make_grade(
        Lane::Station,
        110,
        "det-station-intent",
        "det-station-result",
        Some("det-station-truth"),
        station_win,
        false,
        9_000_000,
    );
    let alt_airport_loss = make_grade(
        Lane::Airports,
        112,
        "det-airport-intent",
        "det-airport-result",
        Some("det-airport-truth"),
        airport_lose,
        false,
        0,
    );
    let (det_d, out_d) = settle_expiry_batch(
        &ExpiryLedger::new(opening_state(HEIGHT_BASE)),
        T_NOW,
        HEIGHT_BASE,
        &[alt_station.clone(), alt_airport_loss],
        6000,
        ConcentrationMode::AvailableCapacity,
        PERSISTENT_ID_GUARD,
    )
    .expect("distinct outcome D succeeds");
    assert_ne!(out_d.closure_root, [0u8; 32]);
    assert_ne!(out_d.closure_root, out_a.closure_root);
    assert_ne!(out_d.state_root, out_a.state_root);
    assert_ne!(out_d.state_root_material, out_a.state_root_material);
    assert_ne!(det_d.settled_seals, det_a.settled_seals);
    assert_ne!(det_d.accepted_losses, det_a.accepted_losses);

    // Truth/seal sensitivity: changing only truth_id produces a distinct seal and closure root.
    let alt_airport_truth = make_grade(
        Lane::Airports,
        112,
        "det-airport-intent",
        "det-airport-result",
        Some("det-airport-truth-v2"),
        airport_lose,
        false,
        0,
    );
    let (det_e, out_e) = settle_expiry_batch(
        &ExpiryLedger::new(opening_state(HEIGHT_BASE)),
        T_NOW,
        HEIGHT_BASE,
        &[alt_station, alt_airport_truth],
        6000,
        ConcentrationMode::AvailableCapacity,
        PERSISTENT_ID_GUARD,
    )
    .expect("distinct truth E succeeds");
    assert_ne!(out_e.closure_root, out_d.closure_root);
    assert_ne!(det_e.settled_seals, det_d.settled_seals);

    println!("B1_EXPIRY_CHILD_OK");
}

#[test]
fn expiry_loss_consumes_intent_and_result() {
    const TEST_NAME: &str =
        "blockchain::state::forecast_expiry_test::expiry_loss_consumes_intent_and_result";
    const CHILD_ENV: &str = "WRFCOIN_B1_EXPIRY_CHILD";
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        run_expiry_closure_in_child();
        return;
    }

    // Isolate process-wide protocol installation inside the child test binary so
    // sibling tests requiring an uninstalled SigningProtocolVersion stay clean.
    let before = SigningProtocolVersion::try_active();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "child expiry test failed (status={}): stdout={stdout}\nstderr={stderr}",
        output.status
    );
    assert!(
        stdout.contains("B1_EXPIRY_CHILD_OK"),
        "missing child completion marker: stdout={stdout}\nstderr={stderr}"
    );
    let parent_unchanged = SigningProtocolVersion::try_active() == before;
    assert!(
        parent_unchanged,
        "spawning the child must not install any protocol global in the parent process"
    );
}

#[test]
fn expiry_mixed_close_preserves_station_accounting() {
    const NAME: &str = "blockchain::state::forecast_expiry_test::expiry_mixed_close_preserves_station_accounting";
    const CHILD: &str = "WRFCOIN_B2_MIXED_CHILD";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"]).env(CHILD, "1").output().unwrap();
        assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("B2_OK"),
            "child failure: {}", String::from_utf8_lossy(&result.stderr));
        return;
    }
    install_mainnet_111_protocol();
    let station = station_grade_scores().0;
    let airport = airport_grade_scores().0;
    for recycled in [false, true] {
        let obs = 10_000_000;
        let amount = 100_000;
        let mut state = opening_state(HEIGHT_BASE - 1);
        if recycled {
            // Synthetic balanced history. Compute the allowance through the actual block opening.
            let burned = 6_552_000_000_000;
            state.supply_authorized_minting += burned;
            state.supply_authorized_burning += burned;
        }
        state.open_emission_block(HEIGHT_BASE);
        let initial_tail = state.recycling_mut().unwrap().tail_left;
        if recycled { assert!(initial_tail > obs && initial_tail < obs + amount * 10); }
        else { assert_eq!(initial_tail, 0); }
        let mut state = observe(state, HEIGHT_BASE, obs);
        assert_eq!(state.recycling_mut().unwrap().reissued, initial_tail.min(obs));
        state.create_account(who(120), Balance::new(0)).stake_required = Balance::new(amount / 2);
        state.recalculate_state_root();
        let parent = ExpiryLedger::new(state);
        let grades: Vec<_> = (120u8..130).map(|id| {
            let (lane, score) = if id < 124 { (Lane::Station, station) } else { (Lane::Airports, airport) };
            make_grade(lane, id, &format!("intent-{id}"), &format!("result-{id}"),
                Some("observed"), score, false, amount)
        }).collect();
        let reversed: Vec<_> = grades.iter().rev().cloned().collect();
        for share in (500..=6000).step_by(500) {
            for mode in [ConcentrationMode::AvailableCapacity, ConcentrationMode::DistributedPayments] {
                let close = |g: &[ExpiryGrade]| settle_expiry_batch(&parent, T_NOW, HEIGHT_BASE, g, share, mode, true);
                let (mut child, out) = close(&grades).expect("mixed settlement");
                assert_eq!(out, close(&reversed).unwrap().1);
                assert_eq!(out.observation_minted, obs);
                assert_eq!(out.producer_budget, parent.state.settlement_budget(EmissionRole::Producer));
                assert_eq!(out.attester_budget, parent.state.settlement_budget(EmissionRole::Attester));
                assert_eq!(out.balances[&120], (amount / 2, amount, amount, amount / 2));
                assert_eq!(out.forecast_minted, amount * 10);
                assert_eq!(out.issued_total, obs + amount * 10);
                assert_eq!(out.contribution_spent, out.issued_total);
                let partition = parent.state.emission_ledger.partition();
                assert!(out.contribution_spent <= partition.slice(EmissionRole::Contribution));
                assert!(out.forecast_minted <= partition.emission() * share / 10_000);
                assert_eq!(child.state.recycling_mut().unwrap().reissued, initial_tail);
            }
        }
        let mut large = grades.clone();
        for g in &mut large { g.amount = 16_000_000; }
        for mode in [ConcentrationMode::AvailableCapacity, ConcentrationMode::DistributedPayments] {
            let settle = |bps| settle_expiry_batch(&parent, T_NOW, HEIGHT_BASE, &large, bps, mode, true);
            assert_eq!(settle(500).unwrap_err(), SettlementReject::ConcentrationOrCap("lane or concentration limit exceeded"));
            assert_eq!(settle(1000).unwrap().1.forecast_minted, 160_000_000);
        }
        if !recycled {
            let mut scarce = parent.clone();
            let issued = scarce.state.mint_headroom() - 9 * amount;
            scarce.state.supply_authorized_minting += issued;
            scarce.state.create_account(who(180), Balance::new(issued));
            scarce.state.check_supply_conservation().unwrap();
            assert_eq!(scarce.state.mint_headroom(), 9 * amount);
            let before = bincode::serialize(&scarce).unwrap();
            assert_eq!(settle_expiry_batch(&scarce, T_NOW, HEIGHT_BASE, &grades, 6000,
                ConcentrationMode::DistributedPayments, true).unwrap_err(),
                SettlementReject::ConcentrationOrCap("slice exhausted"));
            assert_eq!(before, bincode::serialize(&scarce).unwrap());
        }
        for overflow in [false, true] {
            let mut bad = parent.clone();
            if overflow {
                let last = grades.iter().max_by_key(|g| &g.intent_id).unwrap();
                bad.state.create_account(who(last.owner_id), Balance::new(0)).earned_balance_total = Balance::new(u128::MAX);
            } else {
                let limit = bad.state.emission_ledger.partition().slice(EmissionRole::Contribution);
                assert!(bad.state.charge_emission_slice(EmissionRole::Contribution, limit - obs - 9 * amount));
            }
            let before = bincode::serialize(&bad).unwrap();
            let error = settle_expiry_batch(&bad, T_NOW, HEIGHT_BASE, &grades, 6000,
                ConcentrationMode::DistributedPayments, true).unwrap_err();
            assert_eq!(error, if overflow { SettlementReject::ArithmeticOrCredit }
                else { SettlementReject::ConcentrationOrCap("slice exhausted") });
            assert_eq!(before, bincode::serialize(&bad).unwrap());
        }
    }
    println!("B2_OK");
}

/// Model-only checkpoint replay. These records are not native WAL transitions.
#[test]
fn mixed_expiry_checkpoint_replay() {
    const CHILD: &str = "WRFCOIN_MIXED_REPLAY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "blockchain::state::forecast_expiry_test::mixed_expiry_checkpoint_replay", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("MIXED_REPLAY_OK"),
            "{}", String::from_utf8_lossy(&result.stderr));
        return;
    }
    install_mainnet_111_protocol();
    // Checkpoints are block boundaries. The station credit counter is deliberately
    // block-local and must be rebuilt by applying the observation on both paths.
    let prior = ExpiryLedger::new(opening_state(HEIGHT_BASE - 1));
    let begin = |mut base: ExpiryLedger| {
        base.open_block(HEIGHT_BASE);
        base.state = observe(base.state, HEIGHT_BASE, 10_000_000);
        base
    };
    let parent = begin(prior.clone());
    let (station, loss) = station_grade_scores();
    let grades = vec![
        make_grade(Lane::Station, 110, "s-i", "s-r", Some("s-truth"), station, false, 100_000),
        make_grade(Lane::Airports, 112, "a-i", "a-r", Some("a-truth"), airport_grade_scores().0, false, 100_000),
        make_grade(Lane::Station, 114, "l-i", "l-r", Some("l-truth"), loss, false, 0),
    ];
    let settle = |base: &ExpiryLedger, entries: &[ExpiryGrade]| {
        settle_expiry_batch(base, T_NOW, HEIGHT_BASE, entries, 6000, ConcentrationMode::AvailableCapacity, true)
    };
    let (producer, expected) = settle(&parent, &grades).unwrap();
    let encoded = bincode::serialize(&grades).unwrap();
    let mut decoded: Vec<ExpiryGrade> = bincode::deserialize(&encoded).unwrap();
    let (replay, actual) = settle(&begin(prior.checkpoint_round_trip()), &decoded).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(producer.used_ids, replay.used_ids);
    assert_eq!(producer.accepted_losses, replay.accepted_losses);
    assert_eq!(producer.settled_seals, replay.settled_seals);
    assert_eq!(actual.forecast_minted, 200_000);
    assert_eq!(actual.observation_minted, 10_000_000);
    assert_eq!(replay.used_ids.len(), 6);
    assert!(replay.accepted_losses.contains(&grades[2].intent_id));

    // A dropped loss leaves balances unchanged but must change the batch commitment.
    let (_, omitted) = settle(&parent, &decoded[..2]).unwrap();
    assert_eq!(omitted.issued_total, expected.issued_total);
    assert_eq!(omitted.state_root, expected.state_root);
    assert_ne!(omitted.closure_root, expected.closure_root);
    decoded[0].owner_id = 111;
    let (_, redirected) = settle(&parent, &decoded).unwrap();
    assert_ne!(expected.closure_root, redirected.closure_root);
    assert_ne!(expected.state_root, redirected.state_root);

    let mut restarted = replay.checkpoint_round_trip();
    restarted.open_block(HEIGHT_BASE + 1);
    for grade in &grades {
        let mut regraded = grade.clone();
        regraded.skill = station;
        regraded.amount = 100_000;
        assert!(matches!(settle_expiry_batch(&restarted, T_NOW, HEIGHT_BASE + 1,
            &[regraded], 6000, ConcentrationMode::AvailableCapacity, true),
            Err(SettlementReject::AlreadyConsumed(_))));
    }
    let height = HEIGHT_BASE + 1;
    assert!(restarted.state.apply_transparent_transfer(
        make_transfer(110, 150, 202, 1000), 0, 0, height, None, None).is_err());
    restarted.state.apply_transparent_transfer(
        make_transfer(110, 150, 110, 1000), 0, 0, height, None, None).unwrap();
    assert_eq!(restarted.state.get_account(&who(150)).unwrap().spendable_balance.0, 1000);
    restarted.state.check_supply_conservation().unwrap();
    println!("MIXED_REPLAY_OK");
}
