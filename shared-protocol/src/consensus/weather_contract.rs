//! Native parametric weather contracts (`ConsensusFeature::WeatherContractV1`).
//!
//! **Proof of concept.** This module is the contract engine only: types, the
//! canonical encodings, the oracle-quorum check and a deterministic state
//! machine over an abstract [`Ledger`]. Nothing in admission, block
//! classification or `State` apply calls it, the feature is registration only
//! (`has_behaviour = false`, `schedulable = false`), and no transaction type
//! or state field exists for it, so every block, transaction and `state_root`
//! is byte-identical with or without this file.
//!
//! What a policy is:
//!
//! 1. **Offer.** An insurer locks `payout` in escrow and names the trigger: a
//!    registered station, an oracle-scored variable, a comparison and an
//!    integer threshold, and an observation window `[window_start, window_end]`
//!    (unix seconds), plus the `premium` it asks.
//! 2. **Accept.** The insured pays `premium` to the insurer, strictly before
//!    `window_start`, so nobody buys cover for weather that has already
//!    happened.
//! 3. **Settle.** Anyone relays a [`TriggerAttestation`]: an oracle-quorum
//!    signed reading of the station, cited by the commit id of an on-chain
//!    reading at oracle quorum that landed after the policy was accepted. If
//!    the reading is inside the window and meets the trigger, the escrow pays
//!    the insured. The chain compares two integers; it never parses a decimal.
//! 4. **Expire.** After `window_end + SETTLE_GRACE_SECS` an active policy that
//!    was not settled refunds the insurer. An offer nobody accepted can be
//!    withdrawn by the insurer, or expired by anyone once its window opened.
//!
//! Determinism: integer arithmetic with checked operations, `BTreeMap`
//! iteration, explicit little-endian length-prefixed encodings (never serde)
//! for every signed or hashed byte, SHA3-256. There is no floating point and
//! no platform-dependent type in any consensus path, so amd64 and arm64
//! producers compute the same bytes by construction (the golden vectors in the
//! tests pin them). A refused step leaves the book and the ledger untouched.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use thiserror::Error;

use crate::common::types::Address;
pub use crate::consensus::forecast_late_score::{LateScoreVariable, ObservationSignature};
use crate::security::key_registry::{SigningKeyRegistry, SigningRole};

/// Domain tag of a policy id ([`policy_id`]).
pub const POLICY_ID_DOMAIN_TAG: &[u8] = b"wrfcoin.weather_contract.policy_id.v1";
/// Domain tag of what oracles sign for a trigger reading
/// ([`trigger_attestation_message`]).
pub const TRIGGER_ATTESTATION_DOMAIN_TAG: &[u8] =
    b"wrfcoin.weather_contract.trigger_attestation.v1";
/// Domain tag of the book's state-root material ([`WeatherContractBook::root_material`]).
pub const BOOK_ROOT_DOMAIN_TAG: &[u8] = b"wrfcoin_weather_contracts_v1";

/// Largest JSON action accepted from a transaction's `data`.
pub const MAX_ACTION_BYTES: usize = 16 * 1024;
/// Most oracle signatures on one attestation.
pub const MAX_TRIGGER_SIGNATURES: usize = 16;
/// Longest identifier (station id, commit id, oracle identity).
pub const MAX_ID_BYTES: usize = 128;
/// Shortest observation window: one hour.
pub const MIN_WINDOW_SECS: i64 = 60 * 60;
/// Longest observation window: 92 days (one season).
pub const MAX_WINDOW_SECS: i64 = 92 * 24 * 60 * 60;
/// How long after `window_end` a trigger can still be settled before the
/// policy may be expired: readings reach quorum some blocks after they land.
pub const SETTLE_GRACE_SECS: i64 = 24 * 60 * 60;
/// Most records (live and finished) the book holds at once. Finished records
/// leave through [`WeatherContractBook::prune_finished`], so this bounds the
/// state and the root material until real storage rent exists.
pub const MAX_BOOK_RECORDS: usize = 10_000;

/// How the reading is compared with the threshold. Inclusive both ways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Comparator {
    /// Pays when `observed >= threshold` (heat, high pressure).
    AtOrAbove,
    /// Pays when `observed <= threshold` (frost, low pressure).
    AtOrBelow,
}

impl Comparator {
    const fn wire_byte(self) -> u8 {
        match self {
            Self::AtOrAbove => 0,
            Self::AtOrBelow => 1,
        }
    }
}

/// Stable byte of a variable in signed and hashed encodings (the same bytes
/// as the forecast late score uses).
const fn variable_byte(variable: LateScoreVariable) -> u8 {
    match variable {
        LateScoreVariable::TemperatureC => 0,
        LateScoreVariable::PressureHpa => 1,
    }
}

/// The weather condition a policy pays on. `threshold` is a fixed-point
/// integer in the variable's unit (0.01 °C, or Pa), exactly as oracles sign
/// readings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerTerms {
    pub station_id: String,
    pub variable: LateScoreVariable,
    pub comparator: Comparator,
    pub threshold: i64,
    /// Unix seconds, inclusive.
    pub window_start: i64,
    /// Unix seconds, inclusive.
    pub window_end: i64,
}

impl TriggerTerms {
    /// Whether a reading of `observed` meets the trigger. Pure integer compare.
    pub const fn met_by(&self, observed: i64) -> bool {
        match self.comparator {
            Comparator::AtOrAbove => observed >= self.threshold,
            Comparator::AtOrBelow => observed <= self.threshold,
        }
    }

    /// Whether `time` falls inside the observation window.
    pub const fn covers(&self, time: i64) -> bool {
        time >= self.window_start && time <= self.window_end
    }
}

/// Everything two parties agree on. Hashes to the [`policy_id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyTerms {
    pub insurer: Address,
    pub insured: Address,
    pub trigger: TriggerTerms,
    /// Base units the insurer locks and the insured receives on a trigger.
    pub payout: u128,
    /// Base units the insured pays the insurer to accept.
    pub premium: u128,
    /// Insurer-chosen, so one insurer can offer the same terms twice.
    pub nonce: u64,
}

/// A policy's lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyStatus {
    /// Payout locked, waiting for the insured.
    Offered,
    /// Premium paid; payout locked until settled or expired.
    Active { accepted_at_height: u64 },
    /// Paid to the insured on this reading.
    PaidOut {
        settled_at_height: u64,
        reading_commit_id: String,
        observed: i64,
    },
    /// Window and grace passed without a trigger; refunded to the insurer.
    Expired { at_height: u64 },
    /// Never accepted; refunded to the insurer.
    Withdrawn { at_height: u64 },
}

impl PolicyStatus {
    const fn holds_escrow(&self) -> bool {
        matches!(self, Self::Offered | Self::Active { .. })
    }
}

/// One policy in the book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRecord {
    pub terms: PolicyTerms,
    pub offered_at_height: u64,
    pub status: PolicyStatus,
}

/// A station reading, as an oracle quorum signs it for parametric settlement.
/// Independent of any policy, so one signed reading can settle every policy
/// on that station and variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerAttestation {
    pub station_id: String,
    pub variable: LateScoreVariable,
    /// Fixed point in the variable's unit.
    pub observed: i64,
    /// Observation time, unix seconds.
    pub observed_time: i64,
    /// Commit id of the on-chain reading this value comes from.
    pub reading_commit_id: String,
}

/// What the chain knows of the reading an attestation cites (the same facts
/// the forecast late score reads from `commit_reveal_state` and the oracle
/// attestation sets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitedReading {
    pub station_id: String,
    /// Height of the block the reading's reveal landed in.
    pub landed_at_height: u64,
    pub has_quorum: bool,
    pub synthetic: bool,
    pub is_weather_reading: bool,
}

/// A contract action: `Transaction::data` of the future
/// `TransactionType::WeatherContract`. The sender is the transaction's
/// verified signer, never a field here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum WeatherContractAction {
    Offer {
        terms: PolicyTerms,
    },
    Withdraw {
        policy_id: String,
    },
    Accept {
        policy_id: String,
    },
    Settle {
        policy_id: String,
        attestation: TriggerAttestation,
        /// Strictly ascending by oracle identity.
        signatures: Vec<ObservationSignature>,
    },
    Expire {
        policy_id: String,
    },
}

impl WeatherContractAction {
    /// Parse a JSON action, refusing oversized or unknown shapes.
    pub fn parse(data: &str) -> Option<Self> {
        if data.len() > MAX_ACTION_BYTES {
            return None;
        }
        serde_json::from_str(data).ok()
    }
}

/// Why a step is refused. Every refusal leaves book and ledger untouched.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WeatherContractError {
    #[error("malformed: {0}")]
    Malformed(&'static str),
    #[error("feature weather_contract_v1 is not active")]
    Inactive,
    #[error("unknown policy")]
    UnknownPolicy,
    #[error("policy already exists")]
    DuplicatePolicy,
    #[error("the book holds the maximum number of records")]
    BookFull,
    #[error("the station is not a registered station")]
    UnknownStation,
    #[error("sender is not allowed to do this")]
    WrongSender,
    #[error("policy is not in the required state")]
    WrongStatus,
    #[error("insufficient spendable balance")]
    InsufficientFunds,
    #[error("too late: the window has opened")]
    WindowOpened,
    #[error("too early")]
    TooEarly,
    #[error("too late: settlement closed at window_end + grace; the policy can only expire")]
    SettleClosed,
    #[error("the reading does not match the policy's station or variable")]
    WrongReading,
    #[error("the reading is outside the observation window")]
    OutsideWindow,
    #[error("the reading does not meet the trigger")]
    NotTriggered,
    #[error("the cited reading is not an attested, non-synthetic on-chain reading of this station")]
    ReadingNotAttested,
    #[error("the cited reading landed before the policy was accepted")]
    ReadingBeforeAccept,
    #[error("signer is not an authorized oracle")]
    UnauthorizedOracle,
    #[error("{have} authorized oracle signatures, quorum is {need}")]
    BelowQuorum { have: usize, need: usize },
    #[error("oracle signature does not verify")]
    BadSignature,
    #[error("arithmetic overflow")]
    Overflow,
}

/// The balances a contract moves. `State` implements this over
/// `spendable_balance` in the wiring slice; the book checks every amount
/// before it calls `debit` or `credit`, so both are infallible here.
pub trait Ledger {
    fn spendable(&self, account: &Address) -> u128;
    fn debit(&mut self, account: &Address, amount: u128);
    fn credit(&mut self, account: &Address, amount: u128);
}

fn push(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn is_plain_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID_BYTES && s.bytes().all(|b| b.is_ascii_graphic())
}

fn push_terms(out: &mut Vec<u8>, terms: &PolicyTerms) {
    push(out, &terms.insurer.0);
    push(out, &terms.insured.0);
    let t = &terms.trigger;
    push(out, t.station_id.as_bytes());
    push(out, &[variable_byte(t.variable)]);
    push(out, &[t.comparator.wire_byte()]);
    push(out, &t.threshold.to_le_bytes());
    push(out, &t.window_start.to_le_bytes());
    push(out, &t.window_end.to_le_bytes());
    push(out, &terms.payout.to_le_bytes());
    push(out, &terms.premium.to_le_bytes());
    push(out, &terms.nonce.to_le_bytes());
}

/// Lowercase hex SHA3-256 of the domain tag, the chain identity and every
/// term, in a stable length-prefixed encoding.
pub fn policy_id(chain_id: &str, network_id: &str, terms: &PolicyTerms) -> String {
    let mut material = Vec::new();
    push(&mut material, POLICY_ID_DOMAIN_TAG);
    push(&mut material, chain_id.as_bytes());
    push(&mut material, network_id.as_bytes());
    push_terms(&mut material, terms);
    hex::encode(Sha3_256::digest(material))
}

/// The bytes an oracle signs for a trigger reading on this chain.
pub fn trigger_attestation_message(
    chain_id: &str,
    network_id: &str,
    attestation: &TriggerAttestation,
) -> Vec<u8> {
    let mut message = Vec::new();
    push(&mut message, TRIGGER_ATTESTATION_DOMAIN_TAG);
    push(&mut message, chain_id.as_bytes());
    push(&mut message, network_id.as_bytes());
    push(&mut message, attestation.station_id.as_bytes());
    push(&mut message, &[variable_byte(attestation.variable)]);
    push(&mut message, &attestation.observed.to_le_bytes());
    push(&mut message, &attestation.observed_time.to_le_bytes());
    push(&mut message, attestation.reading_commit_id.as_bytes());
    message
}

impl PolicyTerms {
    /// Stateless shape and range checks.
    pub fn validate(&self) -> Result<(), WeatherContractError> {
        use WeatherContractError::Malformed;
        let t = &self.trigger;
        if !is_plain_id(&t.station_id) {
            return Err(Malformed("station_id"));
        }
        if !t.variable.in_range(t.threshold) {
            return Err(Malformed("threshold is out of the variable's range"));
        }
        if t.window_start < 0 {
            return Err(Malformed("window_start"));
        }
        let span = t
            .window_end
            .checked_sub(t.window_start)
            .ok_or(Malformed("window"))?;
        if !(MIN_WINDOW_SECS..=MAX_WINDOW_SECS).contains(&span) {
            return Err(Malformed("window length"));
        }
        if t.window_end.checked_add(SETTLE_GRACE_SECS).is_none() {
            return Err(Malformed("window_end"));
        }
        if self.payout == 0 {
            return Err(Malformed("payout must be positive"));
        }
        if self.insurer == self.insured {
            return Err(Malformed("insurer and insured must differ"));
        }
        Ok(())
    }
}

impl TriggerAttestation {
    /// Stateless shape and range checks.
    pub fn validate(&self) -> Result<(), WeatherContractError> {
        use WeatherContractError::Malformed;
        if !is_plain_id(&self.station_id) || !is_plain_id(&self.reading_commit_id) {
            return Err(Malformed("attestation ids"));
        }
        if !self.variable.in_range(self.observed) {
            return Err(Malformed("observed is out of the variable's range"));
        }
        if self.observed_time < 0 {
            return Err(Malformed("observed_time"));
        }
        Ok(())
    }

    /// The consensus oracle check, in the same order as the forecast late
    /// score: shape; every signer in the chain's oracle set and a registered
    /// oracle identity; at least `quorum` of them, distinct by strict order;
    /// only then every signature verified through the registry at
    /// `signed_at`.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_quorum(
        &self,
        signatures: &[ObservationSignature],
        chain_id: &str,
        network_id: &str,
        registry: &SigningKeyRegistry,
        in_oracle_set: impl Fn(&str) -> bool,
        quorum: usize,
        signed_at: i64,
    ) -> Result<(), WeatherContractError> {
        self.validate()?;
        if signatures.is_empty() || signatures.len() > MAX_TRIGGER_SIGNATURES {
            return Err(WeatherContractError::Malformed("signature count"));
        }
        if !signatures.iter().all(|s| is_plain_id(&s.oracle))
            || !signatures
                .windows(2)
                .all(|pair| pair[0].oracle.as_bytes() < pair[1].oracle.as_bytes())
        {
            return Err(WeatherContractError::Malformed(
                "signers must be oracle identities, strictly ascending",
            ));
        }
        if !signatures.iter().all(|s| {
            in_oracle_set(&s.oracle) && registry.has_identity_role(&s.oracle, SigningRole::Oracle)
        }) {
            return Err(WeatherContractError::UnauthorizedOracle);
        }
        let need = quorum.max(1);
        if signatures.len() < need {
            return Err(WeatherContractError::BelowQuorum {
                have: signatures.len(),
                need,
            });
        }
        let message = trigger_attestation_message(chain_id, network_id, self);
        for signer in signatures {
            if !registry.verify_signature_for_identity_role(
                &signer.oracle,
                SigningRole::Oracle,
                signed_at,
                &message,
                signer.ed25519.trim(),
            ) {
                return Err(WeatherContractError::BadSignature);
            }
        }
        Ok(())
    }
}

/// Chain facts a step reads. In the wiring slice `State` implements this
/// from `oracle_set`, `commit_reveal_state`, `attestations` and the station
/// registry.
pub trait ChainFacts {
    /// Whether `oracle` is in the chain's oracle set.
    fn in_oracle_set(&self, oracle: &str) -> bool;
    /// Resolves a commit id to an applied reading.
    fn reading(&self, commit_id: &str) -> Option<CitedReading>;
    /// Whether `station_id` is a registered station.
    fn station_registered(&self, station_id: &str) -> bool;
}

/// Everything a step reads from the block and chain besides the book and the
/// ledger.
pub struct ChainView<'a, F: ChainFacts> {
    pub chain_id: &'a str,
    pub network_id: &'a str,
    pub height: u64,
    /// Block time, unix seconds.
    pub block_time: i64,
    pub registry: &'a SigningKeyRegistry,
    pub oracle_quorum: usize,
    pub facts: F,
}

/// All policies, by id. Empty until the feature is in force; an empty book
/// contributes nothing to the state root ([`Self::root_material`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeatherContractBook {
    pub policies: BTreeMap<String, PolicyRecord>,
    /// Sum of payouts held by offered and active policies.
    pub escrow_total: u128,
    /// Number of offered and active policies.
    pub live: usize,
}

impl WeatherContractBook {
    /// Apply one action by `sender` at this block. Refused with
    /// [`WeatherContractError::Inactive`] unless
    /// `chain_binding::weather_contract_v1_active` holds at the block height,
    /// which in this proof of concept is never (it fails closed even if an
    /// applied schedule overlay names the feature). Checks everything first,
    /// writes last.
    pub fn apply<L: Ledger, F: ChainFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        action: &WeatherContractAction,
        chain: &ChainView<'_, F>,
    ) -> Result<String, WeatherContractError> {
        if !crate::crypto::chain_binding::weather_contract_v1_active(chain.height) {
            return Err(WeatherContractError::Inactive);
        }
        self.apply_ungated(ledger, sender, action, chain)
    }

    /// Drop finished (paid, expired, withdrawn) records whose
    /// `window_end + SETTLE_GRACE_SECS` is before `block_time`. Called once per
    /// block by the wiring slice, never inside an action, so a refused action
    /// still changes nothing. Safe for duplicate ids: identical terms can
    /// never be offered again once their window has opened, so a pruned id
    /// cannot come back. Returns how many records were dropped.
    pub fn prune_finished(&mut self, block_time: i64) -> usize {
        let before = self.policies.len();
        self.policies.retain(|_, record| {
            record.status.holds_escrow()
                || block_time
                    <= record
                        .terms
                        .trigger
                        .window_end
                        .saturating_add(SETTLE_GRACE_SECS)
        });
        before - self.policies.len()
    }

    fn apply_ungated<L: Ledger, F: ChainFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        action: &WeatherContractAction,
        chain: &ChainView<'_, F>,
    ) -> Result<String, WeatherContractError> {
        match action {
            WeatherContractAction::Offer { terms } => self.offer(ledger, sender, terms, chain),
            WeatherContractAction::Withdraw { policy_id } => {
                self.withdraw(ledger, sender, policy_id, chain.height)
            },
            WeatherContractAction::Accept { policy_id } => {
                self.accept(ledger, sender, policy_id, chain)
            },
            WeatherContractAction::Settle {
                policy_id,
                attestation,
                signatures,
            } => self.settle(ledger, policy_id, attestation, signatures, chain),
            WeatherContractAction::Expire { policy_id } => {
                self.expire(ledger, policy_id, chain.height, chain.block_time)
            },
        }
    }

    fn offer<L: Ledger, F: ChainFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        terms: &PolicyTerms,
        chain: &ChainView<'_, F>,
    ) -> Result<String, WeatherContractError> {
        terms.validate()?;
        if *sender != terms.insurer {
            return Err(WeatherContractError::WrongSender);
        }
        if !chain.facts.station_registered(&terms.trigger.station_id) {
            return Err(WeatherContractError::UnknownStation);
        }
        if chain.block_time >= terms.trigger.window_start {
            return Err(WeatherContractError::WindowOpened);
        }
        let id = policy_id(chain.chain_id, chain.network_id, terms);
        if self.policies.contains_key(&id) {
            return Err(WeatherContractError::DuplicatePolicy);
        }
        if self.policies.len() >= MAX_BOOK_RECORDS {
            return Err(WeatherContractError::BookFull);
        }
        if ledger.spendable(sender) < terms.payout {
            return Err(WeatherContractError::InsufficientFunds);
        }
        let escrow = self
            .escrow_total
            .checked_add(terms.payout)
            .ok_or(WeatherContractError::Overflow)?;
        ledger.debit(sender, terms.payout);
        self.escrow_total = escrow;
        self.live += 1;
        self.policies.insert(
            id.clone(),
            PolicyRecord {
                terms: terms.clone(),
                offered_at_height: chain.height,
                status: PolicyStatus::Offered,
            },
        );
        Ok(id)
    }

    fn withdraw<L: Ledger>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        id: &str,
        height: u64,
    ) -> Result<String, WeatherContractError> {
        let record = self
            .policies
            .get(id)
            .ok_or(WeatherContractError::UnknownPolicy)?;
        if *sender != record.terms.insurer {
            return Err(WeatherContractError::WrongSender);
        }
        if record.status != PolicyStatus::Offered {
            return Err(WeatherContractError::WrongStatus);
        }
        self.release(
            ledger,
            id,
            PolicyStatus::Withdrawn { at_height: height },
            false,
        )
    }

    fn accept<L: Ledger, F: ChainFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        id: &str,
        chain: &ChainView<'_, F>,
    ) -> Result<String, WeatherContractError> {
        let (height, block_time) = (chain.height, chain.block_time);
        let record = self
            .policies
            .get(id)
            .ok_or(WeatherContractError::UnknownPolicy)?;
        let terms = &record.terms;
        if *sender != terms.insured {
            return Err(WeatherContractError::WrongSender);
        }
        if record.status != PolicyStatus::Offered {
            return Err(WeatherContractError::WrongStatus);
        }
        if block_time >= terms.trigger.window_start {
            return Err(WeatherContractError::WindowOpened);
        }
        // A station deregistered after the offer cannot be bought.
        if !chain.facts.station_registered(&terms.trigger.station_id) {
            return Err(WeatherContractError::UnknownStation);
        }
        if ledger.spendable(sender) < terms.premium {
            return Err(WeatherContractError::InsufficientFunds);
        }
        ledger
            .spendable(&terms.insurer)
            .checked_add(terms.premium)
            .ok_or(WeatherContractError::Overflow)?;
        let (insurer, premium) = (terms.insurer, terms.premium);
        ledger.debit(sender, premium);
        ledger.credit(&insurer, premium);
        if let Some(record) = self.policies.get_mut(id) {
            record.status = PolicyStatus::Active {
                accepted_at_height: height,
            };
        }
        Ok(id.to_string())
    }

    fn settle<L: Ledger, F: ChainFacts>(
        &mut self,
        ledger: &mut L,
        id: &str,
        attestation: &TriggerAttestation,
        signatures: &[ObservationSignature],
        chain: &ChainView<'_, F>,
    ) -> Result<String, WeatherContractError> {
        let record = self
            .policies
            .get(id)
            .ok_or(WeatherContractError::UnknownPolicy)?;
        let PolicyStatus::Active { accepted_at_height } = record.status else {
            return Err(WeatherContractError::WrongStatus);
        };
        let trigger = &record.terms.trigger;
        attestation.validate()?;
        if attestation.station_id != trigger.station_id || attestation.variable != trigger.variable
        {
            return Err(WeatherContractError::WrongReading);
        }
        // Settlement closes exactly when expiry opens, so the two can never
        // both be valid in one block (no expire front-running a late settle).
        if chain.block_time > trigger.window_end.saturating_add(SETTLE_GRACE_SECS) {
            return Err(WeatherContractError::SettleClosed);
        }
        if !trigger.covers(attestation.observed_time) {
            return Err(WeatherContractError::OutsideWindow);
        }
        if !trigger.met_by(attestation.observed) {
            return Err(WeatherContractError::NotTriggered);
        }
        let cited = chain
            .facts
            .reading(&attestation.reading_commit_id)
            .filter(|r| {
                r.has_quorum
                    && r.is_weather_reading
                    && !r.synthetic
                    && r.station_id == attestation.station_id
            })
            .ok_or(WeatherContractError::ReadingNotAttested)?;
        if cited.landed_at_height <= accepted_at_height {
            return Err(WeatherContractError::ReadingBeforeAccept);
        }
        attestation.verify_quorum(
            signatures,
            chain.chain_id,
            chain.network_id,
            chain.registry,
            |oracle: &str| chain.facts.in_oracle_set(oracle),
            chain.oracle_quorum,
            chain.block_time,
        )?;
        self.release(
            ledger,
            id,
            PolicyStatus::PaidOut {
                settled_at_height: chain.height,
                reading_commit_id: attestation.reading_commit_id.clone(),
                observed: attestation.observed,
            },
            true,
        )
    }

    fn expire<L: Ledger>(
        &mut self,
        ledger: &mut L,
        id: &str,
        height: u64,
        block_time: i64,
    ) -> Result<String, WeatherContractError> {
        let record = self
            .policies
            .get(id)
            .ok_or(WeatherContractError::UnknownPolicy)?;
        let trigger = &record.terms.trigger;
        let ready = match record.status {
            // An offer nobody took before the window opened can never be accepted.
            PolicyStatus::Offered => block_time >= trigger.window_start,
            PolicyStatus::Active { .. } => {
                // validate() proved this does not overflow.
                block_time > trigger.window_end.saturating_add(SETTLE_GRACE_SECS)
            },
            _ => return Err(WeatherContractError::WrongStatus),
        };
        if !ready {
            return Err(WeatherContractError::TooEarly);
        }
        self.release(
            ledger,
            id,
            PolicyStatus::Expired { at_height: height },
            false,
        )
    }

    /// Release a live policy's escrow to the insured (`to_insured`) or back
    /// to the insurer, and set its final status.
    fn release<L: Ledger>(
        &mut self,
        ledger: &mut L,
        id: &str,
        final_status: PolicyStatus,
        to_insured: bool,
    ) -> Result<String, WeatherContractError> {
        let record = self
            .policies
            .get(id)
            .ok_or(WeatherContractError::UnknownPolicy)?;
        debug_assert!(record.status.holds_escrow());
        let payout = record.terms.payout;
        let payee = if to_insured {
            record.terms.insured
        } else {
            record.terms.insurer
        };
        let escrow = self
            .escrow_total
            .checked_sub(payout)
            .ok_or(WeatherContractError::Overflow)?;
        let live = self
            .live
            .checked_sub(1)
            .ok_or(WeatherContractError::Overflow)?;
        ledger
            .spendable(&payee)
            .checked_add(payout)
            .ok_or(WeatherContractError::Overflow)?;
        ledger.credit(&payee, payout);
        self.escrow_total = escrow;
        self.live = live;
        if let Some(record) = self.policies.get_mut(id) {
            record.status = final_status;
        }
        Ok(id.to_string())
    }

    /// State-root material, or `None` for an empty book so that a chain that
    /// never used contracts keeps its root byte for byte (the same
    /// conditional rule as `send_allowlists`).
    pub fn root_material(&self) -> Option<Vec<u8>> {
        if self.policies.is_empty() {
            return None;
        }
        let mut material = Vec::new();
        material.extend_from_slice(BOOK_ROOT_DOMAIN_TAG);
        material.extend_from_slice(&(self.policies.len() as u64).to_le_bytes());
        for (id, record) in &self.policies {
            push(&mut material, id.as_bytes());
            push_terms(&mut material, &record.terms);
            material.extend_from_slice(&record.offered_at_height.to_le_bytes());
            match &record.status {
                PolicyStatus::Offered => material.push(0),
                PolicyStatus::Active { accepted_at_height } => {
                    material.push(1);
                    material.extend_from_slice(&accepted_at_height.to_le_bytes());
                },
                PolicyStatus::PaidOut {
                    settled_at_height,
                    reading_commit_id,
                    observed,
                } => {
                    material.push(2);
                    material.extend_from_slice(&settled_at_height.to_le_bytes());
                    push(&mut material, reading_commit_id.as_bytes());
                    material.extend_from_slice(&observed.to_le_bytes());
                },
                PolicyStatus::Expired { at_height } => {
                    material.push(3);
                    material.extend_from_slice(&at_height.to_le_bytes());
                },
                PolicyStatus::Withdrawn { at_height } => {
                    material.push(4);
                    material.extend_from_slice(&at_height.to_le_bytes());
                },
            }
        }
        material.extend_from_slice(&self.escrow_total.to_le_bytes());
        Some(material)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::signature::PrivateKey;
    use rand::{SeedableRng, rngs::StdRng};

    const CHAIN: &str = "888";
    const NET: &str = "wrfcoin-testnet";
    const T0: i64 = 1_800_000_000;
    const HOUR: i64 = 3_600;

    #[derive(Default)]
    struct TestLedger(BTreeMap<Address, u128>);

    impl Ledger for TestLedger {
        fn spendable(&self, account: &Address) -> u128 {
            self.0.get(account).copied().unwrap_or(0)
        }
        fn debit(&mut self, account: &Address, amount: u128) {
            let entry = self.0.entry(*account).or_default();
            *entry = entry.checked_sub(amount).expect("book checked the debit");
        }
        fn credit(&mut self, account: &Address, amount: u128) {
            let entry = self.0.entry(*account).or_default();
            *entry = entry.checked_add(amount).expect("book checked the credit");
        }
    }

    impl TestLedger {
        fn total(&self) -> u128 {
            self.0.values().sum()
        }
    }

    fn insurer() -> Address {
        Address::new([0x11; 20])
    }
    fn insured() -> Address {
        Address::new([0x22; 20])
    }
    fn stranger() -> Address {
        Address::new([0x33; 20])
    }

    fn frost_terms() -> PolicyTerms {
        PolicyTerms {
            insurer: insurer(),
            insured: insured(),
            trigger: TriggerTerms {
                station_id: "station-frost-01".into(),
                variable: LateScoreVariable::TemperatureC,
                comparator: Comparator::AtOrBelow,
                threshold: -200, // -2.00 °C
                window_start: T0 + 24 * HOUR,
                window_end: T0 + 7 * 24 * HOUR,
            },
            payout: 1_000_000,
            premium: 50_000,
            nonce: 7,
        }
    }

    struct Oracles {
        registry: SigningKeyRegistry,
        keys: Vec<(String, PrivateKey)>,
    }

    fn oracles(n: usize) -> Oracles {
        let mut rng = StdRng::seed_from_u64(888);
        let mut registry = SigningKeyRegistry::default();
        let mut keys = Vec::new();
        for i in 0..n {
            let sk = PrivateKey::generate(&mut rng);
            let id = format!("oracle-{i}");
            let pk = crate::crypto::signature::PublicKey::from_private_key(&sk).to_hex();
            registry
                .register_key_epoch(&id, SigningRole::Oracle, 0, pk, 0)
                .expect("register");
            keys.push((id, sk));
        }
        Oracles { registry, keys }
    }

    fn sign(o: &Oracles, a: &TriggerAttestation, n: usize) -> Vec<ObservationSignature> {
        let message = trigger_attestation_message(CHAIN, NET, a);
        o.keys
            .iter()
            .take(n)
            .map(|(id, sk)| ObservationSignature {
                oracle: id.clone(),
                ed25519: sk.sign(&message).to_hex(),
            })
            .collect()
    }

    struct TestFacts {
        landed: u64,
    }

    impl ChainFacts for TestFacts {
        fn in_oracle_set(&self, oracle: &str) -> bool {
            oracle.starts_with("oracle-")
        }
        fn reading(&self, commit_id: &str) -> Option<CitedReading> {
            (commit_id == "reveal-abc").then(|| CitedReading {
                station_id: "station-frost-01".into(),
                landed_at_height: self.landed,
                has_quorum: true,
                synthetic: false,
                is_weather_reading: true,
            })
        }
        fn station_registered(&self, station_id: &str) -> bool {
            station_id == "station-frost-01"
        }
    }

    fn view(o: &Oracles, height: u64, block_time: i64, landed: u64) -> ChainView<'_, TestFacts> {
        ChainView {
            chain_id: CHAIN,
            network_id: NET,
            height,
            block_time,
            registry: &o.registry,
            oracle_quorum: 2,
            facts: TestFacts { landed },
        }
    }

    fn frost_reading(observed: i64, time: i64) -> TriggerAttestation {
        TriggerAttestation {
            station_id: "station-frost-01".into(),
            variable: LateScoreVariable::TemperatureC,
            observed,
            observed_time: time,
            reading_commit_id: "reveal-abc".into(),
        }
    }

    fn funded() -> TestLedger {
        let mut l = TestLedger::default();
        l.credit(&insurer(), 5_000_000);
        l.credit(&insured(), 100_000);
        l
    }

    /// Offer at height 10, accept at 11. Returns (book, ledger, id).
    fn active(o: &Oracles) -> (WeatherContractBook, TestLedger, String) {
        let mut book = WeatherContractBook::default();
        let mut ledger = funded();
        let id = book
            .apply_ungated(
                &mut ledger,
                &insurer(),
                &WeatherContractAction::Offer {
                    terms: frost_terms(),
                },
                &view(o, 10, T0, 0),
            )
            .expect("offer");
        book.apply_ungated(
            &mut ledger,
            &insured(),
            &WeatherContractAction::Accept {
                policy_id: id.clone(),
            },
            &view(o, 11, T0 + 60, 0),
        )
        .expect("accept");
        (book, ledger, id)
    }

    // Golden vectors: these exact bytes must come out on every platform.
    #[test]
    fn golden_policy_id_and_trigger_message() {
        assert_eq!(
            policy_id(CHAIN, NET, &frost_terms()),
            GOLDEN_POLICY_ID,
            "policy id encoding changed"
        );
        let a = frost_reading(-350, T0 + 30 * HOUR);
        assert_eq!(
            hex::encode(Sha3_256::digest(trigger_attestation_message(
                CHAIN, NET, &a
            ))),
            GOLDEN_TRIGGER_MESSAGE_SHA3,
            "trigger attestation encoding changed"
        );
    }
    // Derived independently from the encoding spec (a separate Python
    // implementation of `push`/SHA3-256), not copied from this code's output.
    const GOLDEN_POLICY_ID: &str =
        "53cba688803c995be4bba8422aa7d528917c294c11ccfbdbb1efbae6cf9a55d9"; // pragma: allowlist secret -- public SHA3-256 golden vector, not key material
    const GOLDEN_TRIGGER_MESSAGE_SHA3: &str =
        "2bdae2b37e197d6ba515f24f811d14a3670ea4aaef626c0cd1593ec1fdfe44b3"; // pragma: allowlist secret -- public SHA3-256 golden vector, not key material

    #[test]
    fn trigger_pays_the_insured_once_and_conserves_value() {
        let o = oracles(3);
        let (mut book, mut ledger, id) = active(&o);
        let total = ledger.total() + book.escrow_total;
        assert_eq!(ledger.spendable(&insurer()), 5_000_000 - 1_000_000 + 50_000);
        assert_eq!(ledger.spendable(&insured()), 100_000 - 50_000);
        let a = frost_reading(-350, T0 + 30 * HOUR);
        let settle = WeatherContractAction::Settle {
            policy_id: id.clone(),
            attestation: a.clone(),
            signatures: sign(&o, &a, 2),
        };
        book.apply_ungated(
            &mut ledger,
            &stranger(),
            &settle,
            &view(&o, 50, T0 + 31 * HOUR, 40),
        )
        .expect("settle");
        assert_eq!(ledger.spendable(&insured()), 50_000 + 1_000_000);
        assert_eq!(book.escrow_total, 0);
        assert_eq!(book.live, 0);
        assert_eq!(ledger.total() + book.escrow_total, total);
        assert!(matches!(
            book.policies[&id].status,
            PolicyStatus::PaidOut { observed: -350, .. }
        ));
        // A second settle and an expiry are both refused.
        let before = (book.clone(), ledger.0.clone());
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &stranger(),
                &settle,
                &view(&o, 51, T0 + 32 * HOUR, 40)
            ),
            Err(WeatherContractError::WrongStatus)
        );
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &stranger(),
                &WeatherContractAction::Expire { policy_id: id },
                &view(&o, 99, T0 + 30 * 24 * HOUR, 40)
            ),
            Err(WeatherContractError::WrongStatus)
        );
        assert_eq!((book, ledger.0), before);
    }

    #[test]
    fn refusals_leave_book_and_ledger_untouched() {
        let o = oracles(3);
        let (mut book, mut ledger, id) = active(&o);
        let ok = frost_reading(-350, T0 + 30 * HOUR);
        let cases: Vec<(TriggerAttestation, usize, i64, u64, WeatherContractError)> = vec![
            // Not cold enough: -1.99 °C is above -2.00 °C.
            (
                frost_reading(-199, T0 + 30 * HOUR),
                2,
                T0 + 31 * HOUR,
                40,
                WeatherContractError::NotTriggered,
            ),
            // Exactly at the threshold pays (inclusive), checked below; just outside the window does not.
            (
                frost_reading(-350, T0 + 24 * HOUR - 1),
                2,
                T0 + 31 * HOUR,
                40,
                WeatherContractError::OutsideWindow,
            ),
            (
                frost_reading(-350, T0 + 7 * 24 * HOUR + 1),
                2,
                T0 + 8 * 24 * HOUR,
                40,
                WeatherContractError::OutsideWindow,
            ),
            // One oracle is below a quorum of two.
            (
                ok.clone(),
                1,
                T0 + 31 * HOUR,
                40,
                WeatherContractError::BelowQuorum { have: 1, need: 2 },
            ),
            // A reading that landed at or before acceptance (height 11) cannot settle.
            (
                ok.clone(),
                2,
                T0 + 31 * HOUR,
                11,
                WeatherContractError::ReadingBeforeAccept,
            ),
        ];
        for (a, n, time, landed, want) in cases {
            let before = (book.clone(), ledger.0.clone());
            let action = WeatherContractAction::Settle {
                policy_id: id.clone(),
                signatures: sign(&o, &a, n),
                attestation: a,
            };
            assert_eq!(
                book.apply_ungated(
                    &mut ledger,
                    &stranger(),
                    &action,
                    &view(&o, 50, time, landed)
                ),
                Err(want)
            );
            assert_eq!((book.clone(), ledger.0.clone()), before);
        }
        // Wrong station.
        let mut wrong = ok.clone();
        wrong.station_id = "station-other".into();
        let action = WeatherContractAction::Settle {
            policy_id: id.clone(),
            signatures: sign(&o, &wrong, 2),
            attestation: wrong,
        };
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &stranger(),
                &action,
                &view(&o, 50, T0 + 31 * HOUR, 40)
            ),
            Err(WeatherContractError::WrongReading)
        );
        // A signature over a different value does not verify.
        let mut forged = sign(&o, &frost_reading(-100, T0 + 30 * HOUR), 2);
        forged.sort_by(|a, b| a.oracle.cmp(&b.oracle));
        let action = WeatherContractAction::Settle {
            policy_id: id.clone(),
            signatures: forged,
            attestation: ok.clone(),
        };
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &stranger(),
                &action,
                &view(&o, 50, T0 + 31 * HOUR, 40)
            ),
            Err(WeatherContractError::BadSignature)
        );
        // A signer outside the oracle set.
        let mut sigs = sign(&o, &ok, 2);
        sigs[1].oracle = "zz-not-oracle".into();
        let action = WeatherContractAction::Settle {
            policy_id: id.clone(),
            signatures: sigs,
            attestation: ok.clone(),
        };
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &stranger(),
                &action,
                &view(&o, 50, T0 + 31 * HOUR, 40)
            ),
            Err(WeatherContractError::UnauthorizedOracle)
        );
        // The threshold itself pays.
        let edge = frost_reading(-200, T0 + 24 * HOUR);
        let action = WeatherContractAction::Settle {
            policy_id: id.clone(),
            signatures: sign(&o, &edge, 3),
            attestation: edge,
        };
        book.apply_ungated(
            &mut ledger,
            &stranger(),
            &action,
            &view(&o, 50, T0 + 31 * HOUR, 40),
        )
        .expect("threshold is inclusive");
    }

    #[test]
    fn expiry_refunds_the_insurer_only_after_window_and_grace() {
        let o = oracles(2);
        let (mut book, mut ledger, id) = active(&o);
        let expire = WeatherContractAction::Expire {
            policy_id: id.clone(),
        };
        let end = frost_terms().trigger.window_end;
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &stranger(),
                &expire,
                &view(&o, 90, end + SETTLE_GRACE_SECS, 0)
            ),
            Err(WeatherContractError::TooEarly)
        );
        book.apply_ungated(
            &mut ledger,
            &stranger(),
            &expire,
            &view(&o, 91, end + SETTLE_GRACE_SECS + 1, 0),
        )
        .expect("expire");
        assert_eq!(ledger.spendable(&insurer()), 5_000_000 + 50_000);
        assert_eq!(book.escrow_total, 0);
    }

    #[test]
    fn settle_closes_exactly_when_expiry_opens() {
        let o = oracles(2);
        let (mut book, mut ledger, id) = active(&o);
        let deadline = frost_terms().trigger.window_end + SETTLE_GRACE_SECS;
        let a = frost_reading(-350, T0 + 30 * HOUR);
        let settle = WeatherContractAction::Settle {
            policy_id: id.clone(),
            signatures: sign(&o, &a, 2),
            attestation: a,
        };
        let expire = WeatherContractAction::Expire { policy_id: id };
        // One second after the deadline: settle refused, expire allowed.
        let before = (book.clone(), ledger.0.clone());
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insured(),
                &settle,
                &view(&o, 90, deadline + 1, 40)
            ),
            Err(WeatherContractError::SettleClosed)
        );
        assert_eq!((book.clone(), ledger.0.clone()), before);
        // At the deadline: expire refused, settle allowed.
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &expire,
                &view(&o, 90, deadline, 40)
            ),
            Err(WeatherContractError::TooEarly)
        );
        book.apply_ungated(
            &mut ledger,
            &insured(),
            &settle,
            &view(&o, 90, deadline, 40),
        )
        .expect("settle at the deadline");
    }

    #[test]
    fn offers_accept_and_withdraw_rules() {
        let o = oracles(2);
        let mut book = WeatherContractBook::default();
        let mut ledger = funded();
        let offer = WeatherContractAction::Offer {
            terms: frost_terms(),
        };
        // Only the insurer can offer, only before the window, only with funds.
        assert_eq!(
            book.apply_ungated(&mut ledger, &stranger(), &offer, &view(&o, 1, T0, 0)),
            Err(WeatherContractError::WrongSender)
        );
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &offer,
                &view(&o, 1, T0 + 24 * HOUR, 0)
            ),
            Err(WeatherContractError::WindowOpened)
        );
        let mut rich = frost_terms();
        rich.payout = 10_000_000;
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &WeatherContractAction::Offer { terms: rich },
                &view(&o, 1, T0, 0)
            ),
            Err(WeatherContractError::InsufficientFunds)
        );
        let id = book
            .apply_ungated(&mut ledger, &insurer(), &offer, &view(&o, 1, T0, 0))
            .expect("offer");
        assert_eq!(
            book.apply_ungated(&mut ledger, &insurer(), &offer, &view(&o, 2, T0, 0)),
            Err(WeatherContractError::DuplicatePolicy)
        );
        // Only the insured accepts; never after the window opened.
        let accept = WeatherContractAction::Accept {
            policy_id: id.clone(),
        };
        assert_eq!(
            book.apply_ungated(&mut ledger, &stranger(), &accept, &view(&o, 2, T0, 0)),
            Err(WeatherContractError::WrongSender)
        );
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insured(),
                &accept,
                &view(&o, 2, T0 + 24 * HOUR, 0)
            ),
            Err(WeatherContractError::WindowOpened)
        );
        // The insurer withdraws an unaccepted offer and gets the escrow back.
        let withdraw = WeatherContractAction::Withdraw {
            policy_id: id.clone(),
        };
        assert_eq!(
            book.apply_ungated(&mut ledger, &insured(), &withdraw, &view(&o, 3, T0, 0)),
            Err(WeatherContractError::WrongSender)
        );
        book.apply_ungated(&mut ledger, &insurer(), &withdraw, &view(&o, 3, T0, 0))
            .expect("withdraw");
        assert_eq!(ledger.spendable(&insurer()), 5_000_000);
        assert_eq!(
            book.apply_ungated(&mut ledger, &insured(), &accept, &view(&o, 4, T0, 0)),
            Err(WeatherContractError::WrongStatus)
        );
    }

    #[test]
    fn terms_validation() {
        let mut t = frost_terms();
        t.trigger.threshold = 20_000; // 200 °C
        assert!(t.validate().is_err());
        let mut t = frost_terms();
        t.trigger.window_end = t.trigger.window_start + MIN_WINDOW_SECS - 1;
        assert!(t.validate().is_err());
        let mut t = frost_terms();
        t.trigger.window_end = t.trigger.window_start + MAX_WINDOW_SECS + 1;
        assert!(t.validate().is_err());
        let mut t = frost_terms();
        t.insured = t.insurer;
        assert!(t.validate().is_err());
        let mut t = frost_terms();
        t.payout = 0;
        assert!(t.validate().is_err());
        assert!(frost_terms().validate().is_ok());
    }

    #[test]
    fn empty_book_adds_nothing_to_the_state_root() {
        assert_eq!(WeatherContractBook::default().root_material(), None);
        let o = oracles(2);
        let (book, _, _) = active(&o);
        let m = book.root_material().expect("non-empty");
        assert!(m.starts_with(BOOK_ROOT_DOMAIN_TAG));
    }

    #[test]
    fn action_json_round_trips_and_refuses_unknown_fields() {
        let action = WeatherContractAction::Offer {
            terms: frost_terms(),
        };
        let json = serde_json::to_string(&action).unwrap();
        assert_eq!(WeatherContractAction::parse(&json), Some(action));
        assert_eq!(
            WeatherContractAction::parse(r#"{"expire":{"policy_id":"x","extra":1}}"#),
            None
        );
        assert_eq!(
            WeatherContractAction::parse(&"x".repeat(MAX_ACTION_BYTES + 1)),
            None
        );
    }

    #[test]
    fn public_apply_is_inert_in_the_proof_of_concept() {
        let o = oracles(2);
        let mut book = WeatherContractBook::default();
        let mut ledger = funded();
        let before = ledger.0.clone();
        let offer = WeatherContractAction::Offer {
            terms: frost_terms(),
        };
        for height in [0, 1, 60_000, u64::MAX] {
            assert_eq!(
                book.apply(&mut ledger, &insurer(), &offer, &view(&o, height, T0, 0)),
                Err(WeatherContractError::Inactive)
            );
        }
        assert_eq!(book, WeatherContractBook::default());
        assert_eq!(ledger.0, before);
    }

    #[test]
    fn an_unregistered_station_cannot_be_offered_and_nothing_moves() {
        let o = oracles(2);
        let mut book = WeatherContractBook::default();
        let mut ledger = funded();
        let before = ledger.0.clone();
        let mut terms = frost_terms();
        terms.trigger.station_id = "station-typo-01".into();
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &WeatherContractAction::Offer { terms },
                &view(&o, 1, T0, 0)
            ),
            Err(WeatherContractError::UnknownStation)
        );
        assert_eq!(book, WeatherContractBook::default());
        assert_eq!(ledger.0, before);
    }

    #[test]
    fn finished_records_are_pruned_after_the_deadline_and_cannot_return() {
        let o = oracles(2);
        let (mut book, mut ledger, id) = active(&o);
        let deadline = frost_terms().trigger.window_end + SETTLE_GRACE_SECS;
        // A live policy is never pruned, however late.
        assert_eq!(book.prune_finished(i64::MAX), 0);
        let expire = WeatherContractAction::Expire {
            policy_id: id.clone(),
        };
        book.apply_ungated(
            &mut ledger,
            &stranger(),
            &expire,
            &view(&o, 99, deadline + 1, 0),
        )
        .expect("expire");
        // A finished record stays until its deadline has passed, then goes.
        assert_eq!(book.prune_finished(deadline), 0);
        assert_eq!(book.prune_finished(deadline + 1), 1);
        assert!(book.policies.is_empty());
        assert_eq!(book.root_material(), None);
        // The same terms can never be offered again: the window has opened.
        let offer = WeatherContractAction::Offer {
            terms: frost_terms(),
        };
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &offer,
                &view(&o, 100, deadline + 2, 0)
            ),
            Err(WeatherContractError::WindowOpened)
        );
    }

    #[test]
    fn the_book_caps_total_records() {
        let o = oracles(2);
        let mut book = WeatherContractBook::default();
        let mut ledger = TestLedger::default();
        ledger.credit(&insurer(), u128::from(u64::MAX));
        for nonce in 0..MAX_BOOK_RECORDS as u64 {
            let mut terms = frost_terms();
            terms.nonce = nonce;
            terms.payout = 1;
            let id = book
                .apply_ungated(
                    &mut ledger,
                    &insurer(),
                    &WeatherContractAction::Offer { terms },
                    &view(&o, 1, T0, 0),
                )
                .expect("offer");
            // Withdrawn records still count until pruned.
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &WeatherContractAction::Withdraw { policy_id: id },
                &view(&o, 1, T0, 0),
            )
            .expect("withdraw");
        }
        let mut terms = frost_terms();
        terms.nonce = u64::MAX;
        assert_eq!(
            book.apply_ungated(
                &mut ledger,
                &insurer(),
                &WeatherContractAction::Offer { terms },
                &view(&o, 1, T0, 0)
            ),
            Err(WeatherContractError::BookFull)
        );
    }
}
