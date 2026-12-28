//! Opt-in, offline projection of externally graded forecast settlements.
//!
//! No chain mutation, signatures, scheduling, or on-chain payment authority. Callers
//! authenticate the cohort, clocks, control mapping, accounting inputs and grades.
//! See docs/FORECAST_SETTLEMENT_PREVIEW.md for the trust boundary.

mod journal;
mod native;
pub use journal::Journal;
pub use native::NativeGrades;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use wrfcoin_shared_protocol::consensus::proof_of_publishing::{
    EmissionPartition, EmissionRole, MAX_SUPPLY, compute_target_block_time,
};

pub type Id = [u8; 32];
pub type Payee = [u8; 20];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Product {
    Station,
    Airports,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Denominator {
    Capacity,
    Distributed,
}

/// Explicit comparison inputs. No production values or default choices.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub genesis: Id,
    pub rules: Id,
    pub heartbeat_seconds: u64,
    pub forecast_bps: u16,
    pub controller_limit_bps: u16,
    pub denominator: Denominator,
}

impl Policy {
    /// One review domain per genesis, rules digest and set of comparison inputs.
    pub fn scope(&self) -> Result<Id> {
        ensure!(
            self.genesis != [0; 32] && self.rules != [0; 32],
            "missing policy identity"
        );
        ensure!(self.heartbeat_seconds > 0, "missing heartbeat");
        ensure!(
            (500..=6000).contains(&self.forecast_bps),
            "invalid forecast share"
        );
        ensure!(
            (1..=10000).contains(&self.controller_limit_bps),
            "invalid controller limit"
        );
        let mut digest = Sha256::new();
        digest.update(b"forecast-review-v1/111/mainnet/");
        digest.update(serde_json::to_vec(self)?);
        Ok(digest.finalize().into())
    }
}

/// The owner, controller and destination are frozen before the information cutoff.
/// Round binds the benchmark, issue, lead and product-specific field definitions.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub id: Id,
    pub product: Product,
    pub round: Id,
    pub owner: Id,
    pub controller: Id,
    pub payee: Payee,
    pub prediction: Id,
    pub cutoff: u64,
    pub target: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seal {
    pub scope: Id,
    pub batch: Id,
    pub at: u64,
    pub intents: Vec<Intent>,
}

/// Adjudication supplied by the external scorer. Award amounts are base units.
/// An unresolved dispute cannot consume the opportunity.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Decision {
    Disputed,
    NoAward,
    Award(u128),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grade {
    pub intent: Id,
    pub result: Id,
    pub truth: Id,
    pub controller: Id,
    pub payee: Payee,
    pub observed: u64,
    pub graded: u64,
    pub decision: Decision,
}

/// One complete close per simulated block. Times are UTC seconds. Free fresh
/// and recycled amounts exclude holds. All monetary quantities are base units.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Close {
    pub scope: Id,
    pub batch: Id,
    pub at: u64,
    pub height: u64,
    pub parent: Id,
    pub control_evidence: Id,
    pub fresh: u128,
    pub recycled: u128,
    pub contribution_spent: u128,
    pub grades: Vec<Grade>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    Seal(Seal),
    Close(Close),
}

/// The caller retains this independently to detect an older journal on reopen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub events: u64,
    pub digest: Id,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub anchor: Anchor,
    pub projected_units: u128,
    pub by_payee: BTreeMap<Payee, u128>,
    pub forecast_envelope: u128,
    pub contribution_remaining: u128,
}

// Changing the clock cannot create a second opportunity. The first seal
// fixes the clock for every owner participating in this product and round.
type Round = (Product, Id);
type Opportunity = (Round, Id);

/// Deterministic replay engine. Use Journal for durable single-writer operation.
pub struct Review {
    policy: Policy,
    scope: Id,
    anchor: Anchor,
    at: u64,
    height: u64,
    pending: BTreeMap<Id, Seal>,
    used: BTreeSet<Id>,
    opportunities: BTreeSet<Opportunity>,
    round_times: BTreeMap<Round, (u64, u64)>,
}

struct Prepared {
    event: Event,
    bytes: Vec<u8>,
    receipt: Receipt,
}

impl Review {
    pub fn new(policy: Policy) -> Result<Self> {
        let scope = policy.scope()?;
        Ok(Self {
            policy,
            scope,
            anchor: Anchor {
                events: 0,
                digest: scope,
            },
            at: 0,
            height: 0,
            pending: BTreeMap::new(),
            used: BTreeSet::new(),
            opportunities: BTreeSet::new(),
            round_times: BTreeMap::new(),
        })
    }

    pub fn anchor(&self) -> Anchor {
        self.anchor
    }

    /// Verify a complete event before mutating any index. No network or clock reads.
    pub fn apply(&mut self, event: Event) -> Result<Receipt> {
        let prepared = self.prepare(event)?;
        Ok(self.commit(prepared))
    }

    fn prepare(&self, mut event: Event) -> Result<Prepared> {
        let mut receipt = Receipt {
            anchor: self.anchor,
            projected_units: 0,
            by_payee: BTreeMap::new(),
            forecast_envelope: 0,
            contribution_remaining: 0,
        };
        match &mut event {
            Event::Seal(batch) => {
                batch.intents.sort_by_key(|i| i.id);
                self.validate_seal(batch)?;
            },
            Event::Close(batch) => {
                batch.grades.sort_by_key(|g| g.intent);
                self.validate_close(batch, &mut receipt)?;
            },
        }
        let bytes = serde_json::to_vec(&event)?;
        ensure!(bytes.len() <= journal::MAX_EVENT_BYTES, "event too large");
        let events = self
            .anchor
            .events
            .checked_add(1)
            .context("sequence overflow")?;
        let mut hash = Sha256::new();
        hash.update(self.anchor.digest);
        hash.update(events.to_be_bytes());
        hash.update(&bytes);
        receipt.anchor = Anchor {
            events,
            digest: hash.finalize().into(),
        };
        Ok(Prepared {
            event,
            bytes,
            receipt,
        })
    }

    fn validate_seal(&self, batch: &Seal) -> Result<()> {
        ensure!(
            batch.scope == self.scope && batch.batch != [0; 32],
            "scope or batch"
        );
        ensure!(
            batch.at > 0 && batch.at >= self.at && !batch.intents.is_empty(),
            "invalid seal time or empty batch"
        );
        ensure!(!self.used.contains(&batch.batch), "batch already used");
        let mut ids = BTreeSet::from([batch.batch]);
        let mut slots = BTreeSet::new();
        let mut times = BTreeMap::new();
        let mut owners = BTreeMap::new();
        let mut payees = BTreeMap::new();
        for i in &batch.intents {
            ensure!(
                [i.id, i.round, i.owner, i.controller, i.prediction]
                    .iter()
                    .all(|id| *id != [0; 32])
                    && i.payee != [0; 20],
                "missing intent evidence"
            );
            ensure!(
                batch.at < i.cutoff && i.cutoff < i.target,
                "late or invalid intent"
            );
            ensure!(
                ids.insert(i.id) && !self.used.contains(&i.id),
                "reused intent"
            );
            let round = (i.product, i.round);
            let clock = (i.cutoff, i.target);
            ensure!(
                self.round_times.get(&round).is_none_or(|old| *old == clock)
                    && times.insert(round, clock).is_none_or(|old| old == clock),
                "inconsistent round timing"
            );
            let slot = (round, i.owner);
            ensure!(
                !self.opportunities.contains(&slot) && slots.insert(slot),
                "repeated opportunity"
            );
            ensure!(
                owners
                    .insert(i.owner, (i.controller, i.payee))
                    .is_none_or(|prior| prior == (i.controller, i.payee))
                    && payees
                        .insert(i.payee, i.controller)
                        .is_none_or(|prior| prior == i.controller),
                "ambiguous controller or beneficiary"
            );
        }
        Ok(())
    }

    fn validate_close(&self, batch: &Close, receipt: &mut Receipt) -> Result<()> {
        ensure!(
            batch.scope == self.scope
                && batch.parent != [0; 32]
                && batch.control_evidence != [0; 32],
            "missing close evidence"
        );
        ensure!(
            batch.height > self.height && batch.at >= self.at,
            "repeated height or time regression"
        );
        let sealed = self
            .pending
            .get(&batch.batch)
            .context("unknown or consumed batch")?;
        ensure!(
            batch.grades.len() == sealed.intents.len(),
            "incomplete cohort"
        );
        let mut results = BTreeSet::new();
        let mut totals = BTreeMap::<Id, u128>::new();
        for (intent, g) in sealed.intents.iter().zip(&batch.grades) {
            ensure!(
                g.intent == intent.id
                    && g.controller == intent.controller
                    && g.payee == intent.payee,
                "grade does not match frozen intent"
            );
            ensure!(
                g.truth != [0; 32] && g.result != [0; 32],
                "missing truth or grade"
            );
            ensure!(
                results.insert(g.result) && !self.used.contains(&g.result),
                "reused result"
            );
            ensure!(
                intent.target <= g.observed && g.observed <= g.graded && g.graded <= batch.at,
                "grade timing"
            );
            let amount = match g.decision {
                Decision::Disputed => anyhow::bail!("disputed result"),
                Decision::NoAward => continue,
                Decision::Award(n) => {
                    ensure!(n > 0, "empty award");
                    n
                },
            };
            add(&mut receipt.projected_units, amount)?;
            add(receipt.by_payee.entry(intent.payee).or_default(), amount)?;
            add(totals.entry(intent.controller).or_default(), amount)?;
        }

        ensure!(
            batch
                .fresh
                .checked_add(batch.recycled)
                .is_some_and(|n| n <= MAX_SUPPLY),
            "invalid headroom"
        );
        let (first, tail) = projected_budgets(
            batch.height,
            self.policy.heartbeat_seconds,
            batch.fresh,
            batch.recycled,
        );
        let capacity = first + tail;
        let contribution =
            EmissionPartition::from_emission(capacity, None).slice(EmissionRole::Contribution);
        let available = contribution
            .checked_sub(batch.contribution_spent)
            .context("overdrawn contribution slice")?;
        let envelope = available.min(capacity * u128::from(self.policy.forecast_bps) / 10_000);
        ensure!(
            receipt.projected_units <= envelope,
            "forecast envelope exceeded"
        );
        let denominator = match self.policy.denominator {
            Denominator::Capacity => envelope,
            Denominator::Distributed => receipt.projected_units,
        };
        let limit = denominator * u128::from(self.policy.controller_limit_bps) / 10_000;
        ensure!(
            totals.values().all(|value| *value <= limit),
            "controller limit exceeded"
        );
        receipt.forecast_envelope = envelope;
        receipt.contribution_remaining = available - receipt.projected_units;
        Ok(())
    }

    fn commit(&mut self, prepared: Prepared) -> Receipt {
        match prepared.event {
            Event::Seal(batch) => {
                self.at = batch.at;
                self.used.insert(batch.batch);
                for i in &batch.intents {
                    self.used.insert(i.id);
                    let round = (i.product, i.round);
                    self.round_times
                        .entry(round)
                        .or_insert((i.cutoff, i.target));
                    self.opportunities.insert((round, i.owner));
                }
                self.pending.insert(batch.batch, batch);
            },
            Event::Close(batch) => {
                self.at = batch.at;
                self.height = batch.height;
                self.pending.remove(&batch.batch);
                self.used.extend(batch.grades.into_iter().map(|g| g.result));
            },
        }
        self.anchor = prepared.receipt.anchor;
        prepared.receipt
    }
}

// The caller has checked that both sources fit in the supply ceiling.
fn projected_budgets(height: u64, heartbeat: u64, fresh: u128, recycled: u128) -> (u128, u128) {
    let seconds = compute_target_block_time(height).min(heartbeat);
    let rate = |n: u128| n * u128::from(seconds) / 378_000_000;
    (rate(fresh), rate(recycled))
}

fn add(total: &mut u128, amount: u128) -> Result<()> {
    *total = total.checked_add(amount).context("award overflow")?;
    Ok(())
}

#[cfg(test)]
mod tests;
