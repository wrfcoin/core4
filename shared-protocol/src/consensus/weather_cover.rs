//! Weather cover: the rules engine meant to replace the proof of concept in
//! [`weather_contract`](crate::consensus::weather_contract).
//!
//! **Not connected.** No transaction type, state field, checkpoint or block
//! code uses this module, and [`WeatherCoverBook::apply`] refuses every action
//! because `weather_contract_v1_active` is `false` at every height.
//!
//! A seller locks a payout. A buyer pays a price. If the named station reads
//! the agreed level in two different six-hour UTC blocks of the window, the
//! buyer gets the payout. If the station reported in fewer than 75% of the
//! blocks, both sides get their own money back. Otherwise the seller gets
//! everything.
//!
//! Taking over the station of a live cover: a buyer who does loses the cover, and a
//! seller who does before the window ends has to pay it. A station that moved counts
//! as switched off. This is only fair where nobody can be made an owner, or the one
//! who is paid, without signing for it, so weather cover must never be active without
//! `station_owner_consent`.
//!
//! What this trusts: a reading counts when it is on chain and the oracle
//! quorum approved it. The value is not taken from anyone's word. Whoever
//! reports hands over the original reading; its commit id is recomputed, so
//! the number checked is the number the station committed.
//!
//! Integers only. A refused action leaves the book and the balances untouched.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use thiserror::Error;
use wrfcoin_forecast_score::late_score::parse_fixed_point;

use crate::blockchain::transaction::Transaction;
use crate::common::constants::WRF_UNITS_PER_COIN;
use crate::common::types::Address;
use crate::consensus::forecast_late_score::LateScoreVariable;
pub use crate::consensus::weather_contract::{Comparator, Ledger};
use crate::weather::schema::parse_weather_payload_with_options;
use crate::weather::station_reference::{PressureKind, SeaLevelPressureClaim};
use crate::weather::validation::WeatherPayloadParseOptions;

/// Domain tag of a cover id ([`cover_id`]).
pub const COVER_ID_DOMAIN_TAG: &[u8] = b"wrfcoin.weather_cover.cover_id.v1";
/// Domain tag of the book's root material ([`WeatherCoverBook::root_material`]).
pub const COVER_BOOK_ROOT_DOMAIN_TAG: &[u8] = b"wrfcoin_weather_cover_v1";

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
const WRF: u128 = WRF_UNITS_PER_COIN as u128;

/// Buying closes this long before the window, so nobody can wait for the forecast.
pub const WAIT_SECS: i64 = 14 * DAY;
/// An offer's window starts at most this far ahead.
pub const MAX_AHEAD_SECS: i64 = 90 * DAY;
pub const MIN_WINDOW_SECS: i64 = DAY;
pub const MAX_WINDOW_SECS: i64 = 7 * DAY;
/// Readings are counted per six-hour UTC block (00, 06, 12, 18).
pub const BLOCK_SECS: i64 = 6 * HOUR;
/// Different six-hour blocks that must reach the level.
pub const HITS_NEEDED: u32 = 2;
/// Share of the blocks the station must report in; below it the cover is void.
pub const MIN_REPORTED_PERCENT: u32 = 75;
/// How long after the window a reading can still be reported.
pub const REPORT_GRACE_SECS: i64 = DAY;
pub const MAX_PAYOUT: u128 = 100 * WRF;
/// Keeps the book for covers that hold real money.
pub const MIN_PAYOUT: u128 = WRF;
/// Payout of all sold, still live covers on one station. Open offers do not
/// count: what is not sold takes no room from others.
pub const MAX_STATION_PAYOUT: u128 = 500 * WRF;
/// Offered and active covers of one seller.
pub const MAX_SELLER_COVERS: usize = 50;
pub const MAX_BOOK_RECORDS: usize = 10_000;
pub const MAX_ACTION_BYTES: usize = 16 * 1024;
const MAX_ID_BYTES: usize = 128;

/// Everything the seller fixes in an offer. Hashes to the [`cover_id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoverTerms {
    pub seller: Address,
    /// `None`: anyone may buy. `Some`: only this account.
    pub named_buyer: Option<Address>,
    pub station_id: String,
    pub variable: LateScoreVariable,
    pub comparator: Comparator,
    /// Fixed point: 0.01 °C, or Pa at the station (not sea level).
    pub threshold: i64,
    /// Unix seconds on a six-hour UTC mark, included.
    pub window_start: i64,
    /// Unix seconds on a six-hour UTC mark, not included.
    pub window_end: i64,
    /// Last second at which the offer can be bought.
    pub accept_by: i64,
    /// Base units the seller locks.
    pub payout: u128,
    /// Base units the buyer pays, held until the cover ends.
    pub price: u128,
    /// Lets one seller offer the same terms twice.
    pub nonce: u64,
}

/// A bought cover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveCover {
    pub buyer: Address,
    pub accepted_at_height: u64,
    /// The station's registered place when the cover was bought.
    pub place: (i64, i64),
    /// Bit `i`: the station reported in six-hour block `i` of the window.
    pub reported: u32,
    /// Bit `i`: a reading in block `i` reached the level.
    pub hits: u32,
}

/// A cover in the book. One that is over leaves the book; [`Applied`] says how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverStatus {
    Offered,
    Active(ActiveCover),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverRecord {
    pub terms: CoverTerms,
    pub status: CoverStatus,
}

impl CoverRecord {
    /// Base units the book holds for this cover.
    pub fn held(&self) -> u128 {
        match self.status {
            CoverStatus::Offered => self.terms.payout,
            CoverStatus::Active(_) => self.terms.payout + self.terms.price,
        }
    }
}

/// The original reading, as the station revealed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevealedReading {
    pub data: serde_json::Value,
    pub nonce: String,
    /// Observation time, unix seconds.
    pub timestamp: i64,
    pub contribution_type: String,
}

/// The sender is the transaction's verified signer, never a field here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum CoverAction {
    Offer {
        terms: CoverTerms,
    },
    Withdraw {
        cover_id: String,
    },
    Accept {
        cover_id: String,
    },
    /// Anyone may report.
    Report {
        cover_id: String,
        reading: RevealedReading,
    },
    /// Anyone may close a cover that is over, or an offer that ran out.
    Close {
        cover_id: String,
    },
}

impl CoverAction {
    /// Parse a JSON action, refusing oversized or unknown shapes.
    pub fn parse(data: &str) -> Option<Self> {
        if data.len() > MAX_ACTION_BYTES {
            return None;
        }
        serde_json::from_str(data).ok()
    }
}

/// Why an action is refused. Every refusal leaves book and balances untouched.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoverError {
    #[error("malformed: {0}")]
    Malformed(&'static str),
    #[error("weather cover is not active")]
    Inactive,
    #[error("unknown cover")]
    UnknownCover,
    #[error("this offer already exists")]
    DuplicateCover,
    #[error("the book is full")]
    BookFull,
    #[error("the seller has the maximum number of live covers")]
    SellerCap,
    #[error("the station has the maximum live payout")]
    StationCap,
    #[error("the station cannot decide a cover now")]
    StationNotOpen,
    #[error("the station's owner cannot take part")]
    StationOwner,
    #[error("sender is not allowed to do this")]
    WrongSender,
    #[error("the cover is not in the required state")]
    WrongStatus,
    #[error("insufficient spendable balance")]
    InsufficientFunds,
    #[error("the window starts too far ahead")]
    TooFarAhead,
    #[error("a change of ownership already decided this cover; close it")]
    Decided,
    #[error("buying has closed")]
    BuyingClosed,
    #[error("too early")]
    TooEarly,
    #[error("reporting has closed")]
    ReportingClosed,
    #[error("the reading is outside the window")]
    OutsideWindow,
    #[error("the reading is stamped later than this block")]
    FromTheFuture,
    #[error("no approved on-chain reading matches")]
    ReadingNotFound,
    #[error("the reading landed before the cover was bought")]
    ReadingBeforeAccept,
    #[error("the reading has no usable value for this cover")]
    NoValue,
    #[error("the reading adds nothing to this cover")]
    NothingNew,
    #[error("arithmetic overflow")]
    Overflow,
}

/// What the chain knows of a station.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationFacts {
    pub owner: Address,
    /// Who the station's rewards are paid to. core4 pays the registered owner
    /// today; it is a separate fact so the ban still holds if that changes.
    pub payee: Address,
    /// Registered, active, not frozen, not switched off by its owner, and Real.
    pub open: bool,
    /// Registered place in fixed point.
    pub place: (i64, i64),
}

/// A stretch of blocks during which a station's facts stayed the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationPeriod {
    /// Block in which these facts took effect, and its time.
    pub from_height: u64,
    pub from_time: i64,
    pub facts: StationFacts,
}

/// What the chain knows of a reading, by commit id. The station, time and type are
/// the ones of the reveal the chain accepted; a report has to repeat them exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingFacts {
    pub station_id: String,
    /// Observation time, unix seconds.
    pub observed_at: i64,
    pub contribution_type: String,
    pub landed_at_height: u64,
    /// The oracle quorum approved it.
    pub approved: bool,
    /// Provenance class is Real.
    pub real: bool,
    pub is_weather_reading: bool,
}

pub trait CoverFacts {
    /// Every period of the station that touched block `since_height` or any later
    /// block, oldest first; the last one is current. Empty if never registered.
    /// History matters: an owner counts even if the station has been passed on since.
    fn station_periods(&self, station_id: &str, since_height: u64) -> Vec<StationPeriod>;
    fn reading(&self, commit_id: &str) -> Option<ReadingFacts>;
}

/// What an action reads besides the book and the balances.
pub struct CoverView<'a, F: CoverFacts> {
    pub chain_id: &'a str,
    pub network_id: &'a str,
    pub height: u64,
    /// Block time, unix seconds.
    pub block_time: i64,
    pub parse_options: WeatherPayloadParseOptions,
    pub facts: F,
}

fn push(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn push_terms(out: &mut Vec<u8>, t: &CoverTerms) {
    push(out, &t.seller.0);
    push(out, t.named_buyer.as_ref().map_or(&[][..], |b| &b.0[..]));
    push(out, t.station_id.as_bytes());
    push(
        out,
        &[
            match t.variable {
                LateScoreVariable::TemperatureC => 0,
                LateScoreVariable::PressureHpa => 1,
            },
            match t.comparator {
                Comparator::AtOrAbove => 0,
                Comparator::AtOrBelow => 1,
            },
        ],
    );
    for n in [t.threshold, t.window_start, t.window_end, t.accept_by] {
        push(out, &n.to_le_bytes());
    }
    push(out, &t.payout.to_le_bytes());
    push(out, &t.price.to_le_bytes());
    push(out, &t.nonce.to_le_bytes());
}

/// Lowercase hex SHA3-256 of the domain tag, the chain identity and every term,
/// each length-prefixed.
pub fn cover_id(chain_id: &str, network_id: &str, terms: &CoverTerms) -> String {
    let mut material = Vec::new();
    push(&mut material, COVER_ID_DOMAIN_TAG);
    push(&mut material, chain_id.as_bytes());
    push(&mut material, network_id.as_bytes());
    push_terms(&mut material, terms);
    hex::encode(Sha3_256::digest(material))
}

impl CoverTerms {
    pub fn validate(&self) -> Result<(), CoverError> {
        use CoverError::Malformed;
        let id = &self.station_id;
        if id.is_empty() || id.len() > MAX_ID_BYTES || !id.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Malformed("station_id"));
        }
        if !self.variable.in_range(self.threshold) {
            return Err(Malformed("threshold is out of the variable's range"));
        }
        if self.window_start < 0
            || self.window_start % BLOCK_SECS != 0
            || self.window_end % BLOCK_SECS != 0
        {
            return Err(Malformed(
                "the window must start and end on a six-hour UTC mark",
            ));
        }
        let length = self
            .window_end
            .checked_sub(self.window_start)
            .ok_or(Malformed("window"))?;
        if !(MIN_WINDOW_SECS..=MAX_WINDOW_SECS).contains(&length)
            || self.window_end.checked_add(REPORT_GRACE_SECS).is_none()
        {
            return Err(Malformed("window length"));
        }
        // The 14-day rule: buying ends at `accept_by`, and `accept` checks it.
        if self.accept_by > self.window_start - WAIT_SECS {
            return Err(Malformed("buying must close 14 days before the window"));
        }
        if !(MIN_PAYOUT..=MAX_PAYOUT).contains(&self.payout) {
            return Err(Malformed("payout"));
        }
        if self.price == 0 || self.price >= self.payout {
            return Err(Malformed("price must be above zero and below the payout"));
        }
        if self.named_buyer == Some(self.seller) {
            return Err(Malformed("seller and buyer must differ"));
        }
        Ok(())
    }

    /// Number of six-hour blocks in the window (4 to 28).
    pub const fn blocks(&self) -> u32 {
        ((self.window_end - self.window_start) / BLOCK_SECS) as u32
    }

    const fn reached_by(&self, value: i64) -> bool {
        match self.comparator {
            Comparator::AtOrAbove => value >= self.threshold,
            Comparator::AtOrBelow => value <= self.threshold,
        }
    }

    const fn reports_until(&self) -> i64 {
        self.window_end + REPORT_GRACE_SECS
    }
}

/// The reading's value as the integer covers compare, or `None` if it has none.
///
/// The field and its unit come from the parser that admits readings. The number
/// becomes an integer through its shortest exact decimal text, rounded to two
/// places half away from zero, as forecasts do; no float is ever compared.
/// A pressure counts only when the reading says it was measured at the station:
/// a sea-level value is a different quantity.
pub fn reading_value(
    data: &serde_json::Value,
    variable: LateScoreVariable,
    options: WeatherPayloadParseOptions,
) -> Option<i64> {
    let observation = parse_weather_payload_with_options(data, options)
        .ok()??
        .observation;
    let value = match variable {
        LateScoreVariable::TemperatureC => observation.temperature_c?,
        LateScoreVariable::PressureHpa => {
            if SeaLevelPressureClaim::from_reveal(data).kind != Some(PressureKind::Station) {
                return None;
            }
            observation.pressure_hpa?
        },
    };
    // `Display` of a finite float never uses an exponent.
    let text = value.to_string();
    // Only the third decimal decides the rounding, so later ones may be cut.
    let end = text
        .find('.')
        .map_or(text.len(), |dot| text.len().min(dot + 21));
    parse_fixed_point(&text[..end]).filter(|v| variable.in_range(*v))
}

/// Whoever owns a station, or is paid for it, may neither buy nor sell cover on
/// it. The chain sees accounts, not people: a second account is not detected.
fn refuse_owner(station: &StationFacts, party: &Address) -> Result<(), CoverError> {
    if [station.owner, station.payee].contains(party) {
        return Err(CoverError::StationOwner);
    }
    Ok(())
}

/// The station's place, if it can decide a new cover and no `party` owns it or
/// is paid for it at any moment of this block.
fn place_for_new_cover<F: CoverFacts>(
    chain: &CoverView<'_, F>,
    station_id: &str,
    parties: &[&Address],
) -> Result<(i64, i64), CoverError> {
    let periods = chain.facts.station_periods(station_id, chain.height);
    let place = periods
        .last()
        .map(|p| p.facts.place)
        .ok_or(CoverError::StationNotOpen)?;
    for period in &periods {
        if !period.facts.open || period.facts.place != place {
            return Err(CoverError::StationNotOpen);
        }
        for party in parties {
            refuse_owner(&period.facts, party)?;
        }
    }
    Ok(place)
}

/// Whether the station was open, at its `place`, at some moment of block `height`.
fn open_in_block(periods: &[StationPeriod], height: u64, place: (i64, i64)) -> bool {
    periods.iter().enumerate().any(|(i, p)| {
        p.facts.open
            && p.facts.place == place
            && p.from_height <= height
            && periods
                .get(i + 1)
                .is_none_or(|next| next.from_height >= height)
    })
}

/// How a cover ended, and so who was paid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The buyer got the payout, the seller the price.
    Paid,
    /// The seller got both.
    Ended,
    /// Each side got its own money back.
    Void,
    /// Never bought; the seller got the payout back.
    Withdrawn,
}

/// What an accepted action did. The book keeps nothing of a cover that ended, so
/// whoever wants to show the outcome has to take it from here, block by block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub cover_id: String,
    pub outcome: Option<Outcome>,
}

impl Applied {
    fn still_open(cover_id: impl Into<String>) -> Self {
        Self {
            cover_id: cover_id.into(),
            outcome: None,
        }
    }
}

/// All offers and sold covers that are not over, by id. Every record holds at least
/// [`MIN_PAYOUT`], so filling the book always takes money. An empty book adds nothing
/// to a state root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeatherCoverBook {
    pub covers: BTreeMap<String, CoverRecord>,
    /// Always the sum of [`CoverRecord::held`].
    pub escrow_total: u128,
}

impl WeatherCoverBook {
    /// Apply one action by `sender`. Refused at every height while
    /// `weather_contract_v1_active` is the constant `false`.
    pub fn apply<L: Ledger, F: CoverFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        action: &CoverAction,
        chain: &CoverView<'_, F>,
    ) -> Result<Applied, CoverError> {
        if !crate::crypto::chain_binding::weather_contract_v1_active(chain.height) {
            return Err(CoverError::Inactive);
        }
        self.apply_ungated(ledger, sender, action, chain)
    }

    fn apply_ungated<L: Ledger, F: CoverFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        action: &CoverAction,
        chain: &CoverView<'_, F>,
    ) -> Result<Applied, CoverError> {
        match action {
            CoverAction::Offer { terms } => self.offer(ledger, sender, terms, chain),
            CoverAction::Withdraw { cover_id } => self.withdraw(ledger, sender, cover_id),
            CoverAction::Accept { cover_id } => self.accept(ledger, sender, cover_id, chain),
            CoverAction::Report { cover_id, reading } => {
                self.report(ledger, cover_id, reading, chain)
            },
            CoverAction::Close { cover_id } => self.close(ledger, cover_id, chain),
        }
    }

    fn record(&self, id: &str) -> Result<&CoverRecord, CoverError> {
        self.covers.get(id).ok_or(CoverError::UnknownCover)
    }

    fn offer<L: Ledger, F: CoverFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        terms: &CoverTerms,
        chain: &CoverView<'_, F>,
    ) -> Result<Applied, CoverError> {
        terms.validate()?;
        if *sender != terms.seller {
            return Err(CoverError::WrongSender);
        }
        place_for_new_cover(chain, &terms.station_id, &[sender])?;
        if chain.block_time > terms.accept_by {
            return Err(CoverError::BuyingClosed);
        }
        if terms.window_start - chain.block_time > MAX_AHEAD_SECS {
            return Err(CoverError::TooFarAhead);
        }
        let id = cover_id(chain.chain_id, chain.network_id, terms);
        if self.covers.contains_key(&id) {
            return Err(CoverError::DuplicateCover);
        }
        if self.covers.len() >= MAX_BOOK_RECORDS {
            return Err(CoverError::BookFull);
        }
        let covers = self.covers.values();
        if covers.filter(|c| c.terms.seller == *sender).count() >= MAX_SELLER_COVERS {
            return Err(CoverError::SellerCap);
        }
        if ledger.spendable(sender) < terms.payout {
            return Err(CoverError::InsufficientFunds);
        }
        let escrow = self
            .escrow_total
            .checked_add(terms.payout)
            .ok_or(CoverError::Overflow)?;
        ledger.debit(sender, terms.payout);
        self.escrow_total = escrow;
        self.covers.insert(
            id.clone(),
            CoverRecord {
                terms: terms.clone(),
                status: CoverStatus::Offered,
            },
        );
        Ok(Applied::still_open(id))
    }

    fn withdraw<L: Ledger>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        id: &str,
    ) -> Result<Applied, CoverError> {
        let record = self.record(id)?;
        if *sender != record.terms.seller {
            return Err(CoverError::WrongSender);
        }
        if record.status != CoverStatus::Offered {
            return Err(CoverError::WrongStatus);
        }
        self.finish(ledger, id, Outcome::Withdrawn)
    }

    fn accept<L: Ledger, F: CoverFacts>(
        &mut self,
        ledger: &mut L,
        sender: &Address,
        id: &str,
        chain: &CoverView<'_, F>,
    ) -> Result<Applied, CoverError> {
        let record = self.record(id)?;
        let terms = &record.terms;
        if record.status != CoverStatus::Offered {
            return Err(CoverError::WrongStatus);
        }
        if *sender == terms.seller || terms.named_buyer.is_some_and(|b| b != *sender) {
            return Err(CoverError::WrongSender);
        }
        if chain.block_time > terms.accept_by {
            return Err(CoverError::BuyingClosed);
        }
        // The seller too: they may have taken over the station since the offer.
        let place = place_for_new_cover(chain, &terms.station_id, &[sender, &terms.seller])?;
        let sold: u128 = self
            .covers
            .values()
            .filter(|c| c.terms.station_id == terms.station_id)
            .filter(|c| matches!(c.status, CoverStatus::Active(_)))
            .map(|c| c.terms.payout)
            .sum();
        if sold + terms.payout > MAX_STATION_PAYOUT {
            return Err(CoverError::StationCap);
        }
        let price = terms.price;
        if ledger.spendable(sender) < price {
            return Err(CoverError::InsufficientFunds);
        }
        let escrow = self
            .escrow_total
            .checked_add(price)
            .ok_or(CoverError::Overflow)?;
        ledger.debit(sender, price);
        self.escrow_total = escrow;
        if let Some(record) = self.covers.get_mut(id) {
            record.status = CoverStatus::Active(ActiveCover {
                buyer: *sender,
                accepted_at_height: chain.height,
                place,
                reported: 0,
                hits: 0,
            });
        }
        Ok(Applied::still_open(id))
    }

    /// Whether `party` owned the station, or was paid for it, at any time from the
    /// sale to `last`. Passing it on or handing it back changes nothing.
    fn took_over(periods: &[StationPeriod], party: &Address, last: i64) -> bool {
        periods
            .iter()
            .any(|p| p.from_time <= last && refuse_owner(&p.facts, party).is_err())
    }

    /// The end that a takeover forces on a live cover at once. Whoever did it
    /// carries the disadvantage; if both did, the buyer does. The buyer's side counts
    /// to the end of reporting, the seller's only until the window ends: after that a
    /// change of owner no longer decides the cover.
    fn forced_end(
        terms: &CoverTerms,
        active: &ActiveCover,
        periods: &[StationPeriod],
    ) -> Option<Outcome> {
        if Self::took_over(periods, &active.buyer, terms.reports_until()) {
            Some(Outcome::Ended)
        } else if Self::took_over(periods, &terms.seller, terms.window_end - 1) {
            Some(Outcome::Paid)
        } else {
            None
        }
    }

    fn report<L: Ledger, F: CoverFacts>(
        &mut self,
        ledger: &mut L,
        id: &str,
        reading: &RevealedReading,
        chain: &CoverView<'_, F>,
    ) -> Result<Applied, CoverError> {
        let record = self.record(id)?;
        let terms = &record.terms;
        let CoverStatus::Active(active) = &record.status else {
            return Err(CoverError::WrongStatus);
        };
        // Reporting ends exactly when closing begins, so both are never valid at once.
        if chain.block_time > terms.reports_until() {
            return Err(CoverError::ReportingClosed);
        }
        if reading.timestamp < terms.window_start || reading.timestamp >= terms.window_end {
            return Err(CoverError::OutsideWindow);
        }
        let periods = chain
            .facts
            .station_periods(&terms.station_id, active.accepted_at_height);
        if Self::forced_end(terms, active, &periods).is_some() {
            return Err(CoverError::Decided);
        }
        if reading.timestamp > chain.block_time {
            return Err(CoverError::FromTheFuture);
        }
        // The report must match the accepted reveal in every field, see `ReadingFacts`.
        let commit_id = Transaction::compute_commit_id(
            &reading.data,
            &reading.nonce,
            &terms.station_id,
            reading.timestamp,
            &reading.contribution_type,
        );
        let facts = chain
            .facts
            .reading(&commit_id)
            .filter(|r| {
                r.approved
                    && r.real
                    && r.is_weather_reading
                    && r.station_id == terms.station_id
                    && r.observed_at == reading.timestamp
                    && r.contribution_type == reading.contribution_type
            })
            .ok_or(CoverError::ReadingNotFound)?;
        if facts.landed_at_height <= active.accepted_at_height {
            return Err(CoverError::ReadingBeforeAccept);
        }
        // What counts is the block the reading landed in, not when it is reported:
        // switching the station off or moving it later cannot erase it. A station
        // at another place counts as switched off.
        if !open_in_block(&periods, facts.landed_at_height, active.place) {
            return Err(CoverError::StationNotOpen);
        }
        // From the block of a seller takeover on, new readings count for nothing, also
        // after handing the station back.
        if periods.iter().any(|p| {
            p.from_height <= facts.landed_at_height
                && refuse_owner(&p.facts, &terms.seller).is_err()
        }) {
            return Err(CoverError::StationOwner);
        }
        let value = reading_value(&reading.data, terms.variable, chain.parse_options)
            .ok_or(CoverError::NoValue)?;
        let bit = 1u32 << ((reading.timestamp - terms.window_start) / BLOCK_SECS);
        let reported = active.reported | bit;
        let hits = if terms.reached_by(value) {
            active.hits | bit
        } else {
            active.hits
        };
        if (reported, hits) == (active.reported, active.hits) {
            return Err(CoverError::NothingNew);
        }
        if hits.count_ones() >= HITS_NEEDED {
            return self.finish(ledger, id, Outcome::Paid);
        }
        if let Some(CoverRecord {
            status: CoverStatus::Active(active),
            ..
        }) = self.covers.get_mut(id)
        {
            active.reported = reported;
            active.hits = hits;
        }
        Ok(Applied::still_open(id))
    }

    fn close<L: Ledger, F: CoverFacts>(
        &mut self,
        ledger: &mut L,
        id: &str,
        chain: &CoverView<'_, F>,
    ) -> Result<Applied, CoverError> {
        let record = self.record(id)?;
        let terms = &record.terms;
        let end = match &record.status {
            CoverStatus::Offered if chain.block_time > terms.accept_by => Outcome::Withdrawn,
            CoverStatus::Offered => return Err(CoverError::TooEarly),
            CoverStatus::Active(a) => {
                let periods = chain
                    .facts
                    .station_periods(&terms.station_id, a.accepted_at_height);
                if let Some(end) = Self::forced_end(terms, a, &periods) {
                    end
                } else if chain.block_time <= terms.reports_until() {
                    return Err(CoverError::TooEarly);
                } else if a.reported.count_ones() * 100 >= terms.blocks() * MIN_REPORTED_PERCENT {
                    Outcome::Ended
                } else {
                    Outcome::Void
                }
            },
        };
        self.finish(ledger, id, end)
    }

    /// The only way money leaves the book: pay out what this cover holds and delete it.
    fn finish<L: Ledger>(
        &mut self,
        ledger: &mut L,
        id: &str,
        end: Outcome,
    ) -> Result<Applied, CoverError> {
        let record = self.record(id)?;
        let (seller, payout, price) =
            (record.terms.seller, record.terms.payout, record.terms.price);
        let buyer = match &record.status {
            CoverStatus::Offered => None,
            CoverStatus::Active(a) => Some(a.buyer),
        };
        let (to_buyer, to_seller) = match end {
            Outcome::Paid => (payout, price),
            Outcome::Ended => (0, payout + price),
            Outcome::Void => (price, payout),
            Outcome::Withdrawn => (0, payout),
        };
        let escrow = self
            .escrow_total
            .checked_sub(record.held())
            .ok_or(CoverError::Overflow)?;
        let fits =
            |who: &Address, amount: u128| ledger.spendable(who).checked_add(amount).is_some();
        if !fits(&seller, to_seller) || !buyer.is_none_or(|b| fits(&b, to_buyer)) {
            return Err(CoverError::Overflow);
        }
        ledger.credit(&seller, to_seller);
        if let Some(buyer) = buyer.filter(|_| to_buyer > 0) {
            ledger.credit(&buyer, to_buyer);
        }
        self.escrow_total = escrow;
        self.covers.remove(id);
        Ok(Applied {
            cover_id: id.to_string(),
            outcome: Some(end),
        })
    }

    /// State-root material for a later connection, or `None` for an empty book.
    /// Nothing calls this outside tests today.
    pub fn root_material(&self) -> Option<Vec<u8>> {
        if self.covers.is_empty() {
            return None;
        }
        let mut out = COVER_BOOK_ROOT_DOMAIN_TAG.to_vec();
        out.extend_from_slice(&(self.covers.len() as u64).to_le_bytes());
        for (id, record) in &self.covers {
            push(&mut out, id.as_bytes());
            push_terms(&mut out, &record.terms);
            let (tag, at_height) = match &record.status {
                CoverStatus::Offered => (0u8, 0),
                CoverStatus::Active(a) => (1, a.accepted_at_height),
            };
            out.push(tag);
            out.extend_from_slice(&at_height.to_le_bytes());
            if let CoverStatus::Active(a) = &record.status {
                push(&mut out, &a.buyer.0);
                out.extend_from_slice(&a.place.0.to_le_bytes());
                out.extend_from_slice(&a.place.1.to_le_bytes());
                out.extend_from_slice(&a.reported.to_le_bytes());
                out.extend_from_slice(&a.hits.to_le_bytes());
            }
        }
        out.extend_from_slice(&self.escrow_total.to_le_bytes());
        Some(out)
    }
}

#[cfg(test)]
#[path = "weather_cover_tests.rs"]
mod tests;
