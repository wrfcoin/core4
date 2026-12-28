//! Weather cover rules. Each approved rule has a test that fails without it.

use std::cell::RefCell;
use std::collections::BTreeSet;

use rand::{Rng, SeedableRng, rngs::StdRng};
use serde_json::{Value, json};

use super::*;

const GOLDEN_OPEN_OFFER: &str = "e25949c35ff1a7be4ddc88d75920afe474d64c6842593917a1c993f1727d52ac"; // pragma: allowlist secret -- public hash
const GOLDEN_NAMED_OFFER: &str = "91ab19c20d35fb5e10d3c4096b38c1ca600f67fd08c233f8a6f471b59a51ef32"; // pragma: allowlist secret -- public hash
/// On a six-hour UTC mark.
const T0: i64 = 1_800_057_600;
const START: i64 = T0 + 20 * DAY;
const END: i64 = START + 3 * DAY;
const PLACE: (i64, i64) = (4_120_000, -7_330_000);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Balances(BTreeMap<Address, u128>);

impl Balances {
    fn total(&self) -> u128 {
        self.0.values().sum()
    }
}

impl Ledger for Balances {
    fn spendable(&self, account: &Address) -> u128 {
        self.0.get(account).copied().unwrap_or(0)
    }
    fn debit(&mut self, account: &Address, amount: u128) {
        let balance = self.0.entry(*account).or_default();
        *balance = balance.checked_sub(amount).expect("never overdrawn");
    }
    fn credit(&mut self, account: &Address, amount: u128) {
        *self.0.entry(*account).or_default() += amount;
    }
}

fn who(byte: u8) -> Address {
    Address::new([byte; 20])
}
fn seller() -> Address {
    who(0x11)
}
fn buyer() -> Address {
    who(0x22)
}
fn owner() -> Address {
    who(0x33)
}
fn stranger() -> Address {
    who(0x44)
}

#[derive(Default)]
struct Chain {
    stations: BTreeMap<String, Vec<StationPeriod>>,
    readings: BTreeMap<String, ReadingFacts>,
}

impl CoverFacts for &Chain {
    fn station_periods(&self, id: &str, since: u64) -> Vec<StationPeriod> {
        let all = self.stations.get(id).map_or(&[][..], |p| &p[..]);
        let touches = |i: usize| all.get(i + 1).is_none_or(|next| next.from_height >= since);
        (0..all.len())
            .filter(|i| touches(*i))
            .map(|i| all[i].clone())
            .collect()
    }
    fn reading(&self, commit_id: &str) -> Option<ReadingFacts> {
        self.readings.get(commit_id).cloned()
    }
}

/// A chain, balances and book, driven through the ungated engine.
struct World {
    chain: Chain,
    ledger: Balances,
    book: WeatherCoverBook,
    height: u64,
    minted: u128,
    /// How each cover ended, and in which block, as `apply` reported it.
    outcomes: BTreeMap<String, (Outcome, u64)>,
}

impl World {
    fn new() -> Self {
        let mut w = Self {
            chain: Chain::default(),
            ledger: Balances::default(),
            book: WeatherCoverBook::default(),
            height: 10,
            minted: 0,
            outcomes: BTreeMap::new(),
        };
        for id in ["station-a", "station-b"] {
            let facts = StationFacts {
                owner: owner(),
                payee: owner(),
                open: true,
                place: PLACE,
            };
            let since_ever = StationPeriod {
                from_height: 0,
                from_time: 0,
                facts,
            };
            w.chain.stations.insert(id.into(), vec![since_ever]);
        }
        for account in [seller(), buyer(), owner(), stranger()] {
            w.fund(account, 10_000 * WRF);
        }
        w
    }

    /// Change station-a in a block of its own.
    fn change(&mut self, time: i64, f: impl FnOnce(&mut StationFacts)) {
        self.height += 1;
        self.change_in_block(self.height, time, f);
    }
    fn change_in_block(&mut self, height: u64, time: i64, f: impl FnOnce(&mut StationFacts)) {
        let periods = self.chain.stations.get_mut("station-a").unwrap();
        let mut facts = periods.last().unwrap().facts.clone();
        f(&mut facts);
        periods.push(StationPeriod {
            from_height: height,
            from_time: time,
            facts,
        });
    }

    fn fund(&mut self, account: Address, amount: u128) {
        self.ledger.credit(&account, amount);
        self.minted += amount;
    }

    /// Apply, and check the promises that hold after every single action.
    fn act(
        &mut self,
        sender: Address,
        action: &CoverAction,
        time: i64,
    ) -> Result<String, CoverError> {
        let before = (self.book.clone(), self.ledger.clone());
        self.height += 1;
        let view = CoverView {
            chain_id: "888",
            network_id: "testnet",
            height: self.height,
            block_time: time,
            parse_options: WeatherPayloadParseOptions::default(),
            facts: &self.chain,
        };
        let result = self
            .book
            .apply_ungated(&mut self.ledger, &sender, action, &view);
        if result.is_err() {
            assert_eq!(
                (&self.book, &self.ledger),
                (&before.0, &before.1),
                "a refusal changed something"
            );
        }
        let held: u128 = self.book.covers.values().map(CoverRecord::held).sum();
        assert_eq!(
            self.book.escrow_total, held,
            "escrow is not what the covers hold"
        );
        assert_eq!(
            self.ledger.total() + held,
            self.minted,
            "money appeared or vanished"
        );
        let applied = result?;
        // A cover is in the book exactly as long as it is not over.
        assert_eq!(
            self.book.covers.contains_key(&applied.cover_id),
            applied.outcome.is_none()
        );
        if let Some(outcome) = applied.outcome {
            self.outcomes
                .insert(applied.cover_id.clone(), (outcome, self.height));
        }
        Ok(applied.cover_id)
    }
    fn outcome(&self, id: &str) -> Option<Outcome> {
        self.outcomes.get(id).map(|(outcome, _)| *outcome)
    }

    fn offer(&mut self, terms: &CoverTerms) -> Result<String, CoverError> {
        self.act(
            terms.seller,
            &CoverAction::Offer {
                terms: terms.clone(),
            },
            T0,
        )
    }
    fn accept(&mut self, id: &str, by: Address, time: i64) -> Result<String, CoverError> {
        self.act(
            by,
            &CoverAction::Accept {
                cover_id: id.into(),
            },
            time,
        )
    }
    fn close(&mut self, id: &str, time: i64) -> Result<String, CoverError> {
        self.act(
            stranger(),
            &CoverAction::Close {
                cover_id: id.into(),
            },
            time,
        )
    }
    fn report(
        &mut self,
        id: &str,
        reading: &RevealedReading,
        time: i64,
    ) -> Result<String, CoverError> {
        let action = CoverAction::Report {
            cover_id: id.into(),
            reading: reading.clone(),
        };
        self.act(stranger(), &action, time)
    }

    /// Put a reading on chain with the oracles' approval, and return it.
    fn reading_on(&mut self, station: &str, data: Value, timestamp: i64) -> RevealedReading {
        let reading = RevealedReading {
            data,
            nonce: "n1".into(),
            timestamp,
            contribution_type: "weather".into(),
        };
        self.height += 1;
        self.land(&reading, station);
        reading
    }
    /// Record what the chain knows of a reading that was really revealed.
    fn land(&mut self, revealed: &RevealedReading, station: &str) {
        let facts = ReadingFacts {
            station_id: station.into(),
            observed_at: revealed.timestamp,
            contribution_type: revealed.contribution_type.clone(),
            landed_at_height: self.height,
            approved: true,
            real: true,
            is_weather_reading: true,
        };
        self.chain
            .readings
            .insert(commit_id(revealed, station), facts);
    }
    /// `value` is JSON number text, as a station would send it.
    fn celsius(&mut self, value: &str, timestamp: i64) -> RevealedReading {
        self.reading_on(
            "station-a",
            raw(&format!("{{\"temperature_c\": {value}}}")),
            timestamp,
        )
    }

    /// Offer and sell the standard frost cover.
    fn sold(&mut self) -> String {
        let id = self.offer(&frost()).expect("offer");
        self.accept(&id, buyer(), T0 + HOUR).expect("accept");
        id
    }
    /// Report one mild reading in each of the first `n` blocks.
    fn mild_blocks(&mut self, id: &str, n: i64) {
        for block in 0..n {
            let r = self.celsius("5.0", START + block * BLOCK_SECS);
            self.report(id, &r, START + block * BLOCK_SECS + 60)
                .expect("report");
        }
    }
    fn balance(&self, account: Address) -> u128 {
        self.ledger.spendable(&account)
    }
}

fn raw(text: &str) -> Value {
    serde_json::from_str(text).expect("valid JSON")
}

fn commit_id(r: &RevealedReading, station: &str) -> String {
    Transaction::compute_commit_id(
        &r.data,
        &r.nonce,
        station,
        r.timestamp,
        &r.contribution_type,
    )
}

/// Pays 100 for a price of 12 when station-a reads -2.00 °C or colder.
fn frost() -> CoverTerms {
    CoverTerms {
        seller: seller(),
        named_buyer: None,
        station_id: "station-a".into(),
        variable: LateScoreVariable::TemperatureC,
        comparator: Comparator::AtOrBelow,
        threshold: -200,
        window_start: START,
        window_end: END,
        accept_by: START - WAIT_SECS,
        payout: 100 * WRF,
        price: 12 * WRF,
        nonce: 7,
    }
}
const FUNDS: u128 = 10_000 * WRF;
const OVER: i64 = END + REPORT_GRACE_SECS + 1;

// ---- Rule 1: anyone but the station's owner, on either side ----

#[test]
fn anyone_can_take_an_open_offer() {
    for taker in [buyer(), stranger()] {
        let mut w = World::new();
        let id = w.offer(&frost()).unwrap();
        w.accept(&id, taker, T0 + 1).unwrap();
        assert_eq!(w.balance(taker), FUNDS - 12 * WRF);
    }
}

#[test]
fn a_named_offer_is_only_for_that_buyer() {
    let mut w = World::new();
    let id = w
        .offer(&CoverTerms {
            named_buyer: Some(buyer()),
            ..frost()
        })
        .unwrap();
    assert_eq!(
        w.accept(&id, stranger(), T0 + 1),
        Err(CoverError::WrongSender)
    );
    w.accept(&id, buyer(), T0 + 1).unwrap();
}

#[test]
fn the_station_owner_cannot_buy() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    assert_eq!(
        w.accept(&id, owner(), T0 + 1),
        Err(CoverError::StationOwner)
    );
    // The same when the offer names the owner.
    let id = w
        .offer(&CoverTerms {
            named_buyer: Some(owner()),
            ..frost()
        })
        .unwrap();
    assert_eq!(
        w.accept(&id, owner(), T0 + 1),
        Err(CoverError::StationOwner)
    );
}

/// The limit the page states: the chain sees accounts, not people.
#[test]
fn an_owner_with_a_second_account_is_not_detected() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    let owners_other_account = stranger();
    assert!(w.accept(&id, owners_other_account, T0 + 1).is_ok());
}

#[test]
fn the_station_owner_cannot_sell() {
    let mut w = World::new();
    let by_owner = CoverTerms {
        seller: owner(),
        ..frost()
    };
    assert_eq!(w.offer(&by_owner), Err(CoverError::StationOwner));
}

#[test]
fn the_station_payee_can_neither_buy_nor_sell() {
    let mut w = World::new();
    w.change(T0, |s| s.payee = stranger());
    let by_payee = CoverTerms {
        seller: stranger(),
        ..frost()
    };
    assert_eq!(w.offer(&by_payee), Err(CoverError::StationOwner));
    let id = w.offer(&frost()).unwrap();
    assert_eq!(
        w.accept(&id, stranger(), T0 + 1),
        Err(CoverError::StationOwner)
    );
    w.accept(&id, buyer(), T0 + 1).unwrap();
}

#[test]
fn an_offer_cannot_be_bought_after_its_seller_takes_over_the_station() {
    let takeover: [fn(&mut StationFacts); 2] = [|s| s.owner = seller(), |s| s.payee = seller()];
    for change in takeover {
        let mut w = World::new();
        let id = w.offer(&frost()).unwrap();
        w.change(T0, change);
        assert_eq!(
            w.accept(&id, buyer(), T0 + 1),
            Err(CoverError::StationOwner)
        );
        // The seller's money is not stuck.
        let withdraw = CoverAction::Withdraw { cover_id: id };
        w.act(seller(), &withdraw, T0 + 1).unwrap();
        assert_eq!(w.balance(seller()), FUNDS);
    }
}

#[test]
fn nobody_can_offer_in_another_name() {
    let mut w = World::new();
    let offer = CoverAction::Offer { terms: frost() };
    assert_eq!(w.act(stranger(), &offer, T0), Err(CoverError::WrongSender));
}

#[test]
fn a_seller_cannot_buy_and_an_offer_sells_once() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    assert_eq!(
        w.accept(&id, seller(), T0 + 1),
        Err(CoverError::WrongSender)
    );
    w.accept(&id, buyer(), T0 + 1).unwrap();
    assert_eq!(
        w.accept(&id, stranger(), T0 + 1),
        Err(CoverError::WrongStatus)
    );
    assert_eq!(w.balance(stranger()), FUNDS);
}

#[test]
fn withdraw_and_accept_in_either_order() {
    let mut w = World::new();
    let withdraw = |id: &str| CoverAction::Withdraw {
        cover_id: id.into(),
    };
    let id = w.offer(&frost()).unwrap();
    assert_eq!(
        w.act(stranger(), &withdraw(&id), T0),
        Err(CoverError::WrongSender)
    );
    w.act(seller(), &withdraw(&id), T0).unwrap();
    assert_eq!(w.balance(seller()), FUNDS);
    assert_eq!(w.accept(&id, buyer(), T0), Err(CoverError::UnknownCover));
    let id = w
        .offer(&CoverTerms {
            nonce: 8,
            ..frost()
        })
        .unwrap();
    w.accept(&id, buyer(), T0).unwrap();
    assert_eq!(
        w.act(seller(), &withdraw(&id), T0),
        Err(CoverError::WrongStatus)
    );
}

// ---- Rule 2: two readings in two different six-hour blocks ----

#[test]
fn two_blocks_pay_and_one_does_not() {
    let mut w = World::new();
    let id = w.sold();
    // Three cold readings inside one block are one hit.
    for minutes in [0, 10, 359] {
        let r = w.celsius("-3.0", START + minutes * 60);
        let _ = w.report(&id, &r, START + BLOCK_SECS);
    }
    assert_eq!(w.outcome(&id), None);
    // One minute later is the next block.
    let r = w.celsius("-3.0", START + 360 * 60);
    w.report(&id, &r, START + BLOCK_SECS + 60).unwrap();
    assert_eq!(w.outcome(&id), Some(Outcome::Paid));
    assert_eq!(w.balance(buyer()), FUNDS - 12 * WRF + 100 * WRF);
    assert_eq!(w.balance(seller()), FUNDS - 100 * WRF + 12 * WRF);
    assert_eq!(w.book.escrow_total, 0);
}

#[test]
fn a_cover_pays_only_once() {
    let mut w = World::new();
    let id = w.sold();
    for block in 0..2 {
        let r = w.celsius("-3.0", START + block * BLOCK_SECS);
        w.report(&id, &r, END).unwrap();
    }
    let ledger = w.ledger.clone();
    let r = w.celsius("-9.0", START + 3 * BLOCK_SECS);
    assert_eq!(w.report(&id, &r, END), Err(CoverError::UnknownCover));
    assert_eq!(w.close(&id, OVER), Err(CoverError::UnknownCover));
    assert_eq!(w.accept(&id, stranger(), T0), Err(CoverError::UnknownCover));
    let withdraw = CoverAction::Withdraw { cover_id: id };
    assert_eq!(
        w.act(seller(), &withdraw, OVER),
        Err(CoverError::UnknownCover)
    );
    assert_eq!(w.ledger, ledger);
}

#[test]
fn one_cold_block_is_not_enough_when_the_window_ends() {
    let mut w = World::new();
    let id = w.sold();
    w.mild_blocks(&id, 11);
    let r = w.celsius("-3.0", START + 11 * BLOCK_SECS);
    w.report(&id, &r, END).unwrap();
    w.close(&id, OVER).unwrap();
    assert_eq!(w.outcome(&id), Some(Outcome::Ended));
}

// ---- Rule 3: temperature and pressure first ----

#[test]
fn only_temperature_and_station_pressure_have_a_value() {
    let o = WeatherPayloadParseOptions::default();
    let t = LateScoreVariable::TemperatureC;
    let p = LateScoreVariable::PressureHpa;
    assert_eq!(
        reading_value(&raw(r#"{"temperature_c": -2.0}"#), t, o),
        Some(-200)
    );
    assert_eq!(
        reading_value(&raw(r#"{"precipitation_mm": 9.0}"#), t, o),
        None
    );
    // Only the admitted Celsius fields; a Fahrenheit field is not a temperature here.
    assert_eq!(reading_value(&json!({"temperature_f": 20}), t, o), None);
    assert_eq!(reading_value(&json!({"temperature": -2}), t, o), Some(-200));
    let at_station = raw(r#"{"pressure_hpa": 845.2, "pressure_kind": "station"}"#);
    assert_eq!(reading_value(&at_station, p, o), Some(84_520));
    // Sea-level, undeclared and unknown kinds are a different quantity.
    for kind in [json!("relative"), json!("sea"), json!(1), Value::Null] {
        let data = json!({"pressure_hpa": 1015, "pressure_kind": kind});
        assert_eq!(reading_value(&data, p, o), None, "{data}");
    }
    assert_eq!(
        reading_value(&raw(r#"{"pressure_hpa": 1015.0}"#), p, o),
        None
    );
}

/// At 1,500 m a normal day is about 845 hPa at the station, so a level taken
/// from a sea-level forecast is always reached. The engine compares what it is
/// given; the page must show the station's usual reading.
#[test]
fn a_sea_level_threshold_at_1500_m_always_pays() {
    let pressure = |threshold| CoverTerms {
        variable: LateScoreVariable::PressureHpa,
        threshold,
        ..frost()
    };
    for (threshold, pays) in [(98_500, true), (82_000, false)] {
        let mut w = World::new();
        let id = w.offer(&pressure(threshold)).unwrap();
        w.accept(&id, buyer(), T0).unwrap();
        for block in 0..2 {
            let data = raw(r#"{"pressure_hpa": 845.56, "pressure_kind": "station"}"#);
            let r = w.reading_on("station-a", data, START + block * BLOCK_SECS);
            w.report(&id, &r, END).unwrap();
        }
        assert_eq!(w.outcome(&id) == Some(Outcome::Paid), pays);
    }
}

// ---- Rule 4: buying closes 14 days before the window ----

#[test]
fn buying_closes_14_days_before_the_window() {
    let limit = START - 14 * DAY;
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    assert_eq!(
        w.accept(&id, buyer(), limit + 1),
        Err(CoverError::BuyingClosed)
    );
    w.accept(&id, buyer(), limit).unwrap();
    // A seller cannot set a later limit.
    let late = CoverTerms {
        accept_by: limit + 1,
        nonce: 8,
        ..frost()
    };
    assert!(matches!(w.offer(&late), Err(CoverError::Malformed(_))));
    // An offer already past its limit is refused, and an earlier limit holds.
    let early = CoverTerms {
        accept_by: T0 + 5,
        nonce: 9,
        ..frost()
    };
    let id = w.offer(&early).unwrap();
    assert_eq!(
        w.accept(&id, buyer(), T0 + 6),
        Err(CoverError::BuyingClosed)
    );
    let passed = CoverTerms {
        accept_by: T0 - 1,
        nonce: 10,
        ..frost()
    };
    assert_eq!(w.offer(&passed), Err(CoverError::BuyingClosed));
}

#[test]
fn an_unsold_offer_can_always_be_released() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    let limit = frost().accept_by;
    assert_eq!(w.close(&id, limit), Err(CoverError::TooEarly));
    w.close(&id, limit + 1).unwrap();
    assert_eq!(w.balance(seller()), FUNDS);
}

#[test]
fn an_offer_that_was_never_sold_leaves_no_record() {
    let mut w = World::new();
    for time in [T0, frost().accept_by + 1] {
        let id = w.offer(&frost()).unwrap();
        if time == T0 {
            let withdraw = CoverAction::Withdraw { cover_id: id };
            w.act(seller(), &withdraw, time).unwrap();
        } else {
            w.close(&id, time).unwrap();
        }
        assert_eq!(w.book, WeatherCoverBook::default());
    }
}

#[test]
fn a_payout_is_at_least_1_wrf() {
    let mut w = World::new();
    for (payout, ok) in [(WRF - 1, false), (WRF, true)] {
        let terms = CoverTerms {
            payout,
            price: 1,
            ..frost()
        };
        assert_eq!(w.offer(&terms).is_ok(), ok, "{payout}");
    }
}

// ---- Rule 5: a silent station returns everyone's money ----

#[test]
fn below_75_percent_everyone_gets_their_own_money_back() {
    // 12 blocks: 9 is 75%.
    for (reported, void) in [(0, true), (8, true), (9, false), (12, false)] {
        let mut w = World::new();
        let id = w.sold();
        w.mild_blocks(&id, reported);
        w.close(&id, OVER).unwrap();
        if void {
            assert_eq!(w.outcome(&id), Some(Outcome::Void), "{reported}");
            assert_eq!((w.balance(seller()), w.balance(buyer())), (FUNDS, FUNDS));
        } else {
            assert_eq!(w.outcome(&id), Some(Outcome::Ended), "{reported}");
            assert_eq!(w.balance(seller()), FUNDS + 12 * WRF);
            assert_eq!(w.balance(buyer()), FUNDS - 12 * WRF);
        }
    }
}

#[test]
fn a_seven_day_window_needs_21_of_28_blocks() {
    for (reported, expected) in [(20, (FUNDS, FUNDS)), (21, ENDED)] {
        let mut w = World::new();
        let week = CoverTerms {
            window_end: START + 7 * DAY,
            ..frost()
        };
        let id = w.offer(&week).unwrap();
        w.accept(&id, buyer(), T0).unwrap();
        w.mild_blocks(&id, reported);
        w.close(&id, week.reports_until() + 1).unwrap();
        assert_eq!(both(&w), expected, "{reported}");
    }
}

#[test]
fn the_price_is_held_and_not_paid_to_the_seller_at_sale() {
    let mut w = World::new();
    w.sold();
    assert_eq!(w.balance(seller()), FUNDS - 100 * WRF);
    assert_eq!(w.book.escrow_total, 112 * WRF);
}

#[test]
fn a_silent_station_still_pays_what_it_already_showed() {
    let mut w = World::new();
    let id = w.sold();
    for block in 0..2 {
        let r = w.celsius("-3.0", START + block * BLOCK_SECS);
        w.report(&id, &r, END).unwrap();
    }
    assert_eq!(w.outcome(&id), Some(Outcome::Paid));
}

// ---- Rule 6: caps and length ----

#[test]
fn payout_per_cover_is_at_most_100() {
    let mut w = World::new();
    let over = CoverTerms {
        payout: 100 * WRF + 1,
        ..frost()
    };
    assert_eq!(w.offer(&over), Err(CoverError::Malformed("payout")));
    w.offer(&frost()).unwrap();
}

#[test]
fn sold_payout_per_station_is_at_most_500_and_open_offers_do_not_count() {
    let mut w = World::new();
    let nth = |nonce| CoverTerms { nonce, ..frost() };
    // Seven open offers fit; only five can be sold.
    let ids: Vec<_> = (0..7).map(|n| w.offer(&nth(n)).unwrap()).collect();
    for id in &ids[..5] {
        w.accept(id, buyer(), T0).unwrap();
    }
    let before = w.balance(stranger());
    assert_eq!(
        w.accept(&ids[5], stranger(), T0),
        Err(CoverError::StationCap)
    );
    assert_eq!(
        w.balance(stranger()),
        before,
        "a refused buyer pays nothing"
    );
    // Another station has its own room, and an offer stays open after a refusal.
    let other = CoverTerms {
        station_id: "station-b".into(),
        ..nth(8)
    };
    let other = w.offer(&other).unwrap();
    w.accept(&other, stranger(), T0).unwrap();
    // Room returns when a cover ends: this one is paid.
    for block in 0..2 {
        let r = w.celsius("-3.0", START + block * BLOCK_SECS);
        w.report(&ids[0], &r, END).unwrap();
    }
    w.accept(&ids[5], stranger(), frost().accept_by).unwrap();
    assert_eq!(
        w.accept(&ids[6], stranger(), T0),
        Err(CoverError::StationCap)
    );
}

#[test]
fn a_window_starts_at_most_90_days_ahead() {
    let mut w = World::new();
    let at = |start: i64| CoverTerms {
        window_start: start,
        window_end: start + DAY,
        accept_by: start - WAIT_SECS,
        ..frost()
    };
    let limit = T0 + 90 * DAY;
    assert_eq!(
        w.offer(&at(limit + BLOCK_SECS)),
        Err(CoverError::TooFarAhead)
    );
    w.offer(&at(limit)).unwrap();
}

#[test]
fn a_seller_has_at_most_50_live_covers() {
    let mut w = World::new();
    let nth = |nonce| CoverTerms {
        nonce,
        payout: WRF,
        price: 1,
        ..frost()
    };
    let ids: Vec<_> = (0..50).map(|n| w.offer(&nth(n)).unwrap()).collect();
    assert_eq!(w.offer(&nth(50)), Err(CoverError::SellerCap));
    w.offer(&CoverTerms {
        seller: stranger(),
        ..nth(50)
    })
    .unwrap();
    // Sold covers still count; ended ones do not.
    w.accept(&ids[0], buyer(), T0).unwrap();
    assert_eq!(w.offer(&nth(51)), Err(CoverError::SellerCap));
    w.act(
        seller(),
        &CoverAction::Withdraw {
            cover_id: ids[1].clone(),
        },
        T0,
    )
    .unwrap();
    w.offer(&nth(51)).unwrap();
}

#[test]
fn a_window_is_1_to_7_days_on_six_hour_marks() {
    let ok = |start: i64, end: i64| {
        CoverTerms {
            window_start: start,
            window_end: end,
            ..frost()
        }
        .validate()
        .is_ok()
    };
    assert!(ok(START, START + DAY));
    assert!(ok(START, START + 7 * DAY));
    assert!(!ok(START, START + DAY - BLOCK_SECS));
    assert!(!ok(START, START + 7 * DAY + BLOCK_SECS));
    assert!(!ok(START + 1, START + DAY + 1));
    assert!(!ok(START, START + DAY + 1));
    assert!(!ok(i64::MIN, i64::MAX));
    assert!(!ok(
        i64::MAX - i64::MAX % BLOCK_SECS - DAY,
        i64::MAX - i64::MAX % BLOCK_SECS
    ));
}

#[test]
fn price_and_level_limits() {
    let bad = [
        CoverTerms {
            price: 0,
            ..frost()
        },
        CoverTerms {
            price: 100 * WRF,
            ..frost()
        },
        CoverTerms {
            payout: 0,
            ..frost()
        },
        CoverTerms {
            threshold: 10_001,
            ..frost()
        },
        CoverTerms {
            station_id: "a b".into(),
            ..frost()
        },
        CoverTerms {
            named_buyer: Some(seller()),
            ..frost()
        },
    ];
    for terms in bad {
        assert!(
            matches!(terms.validate(), Err(CoverError::Malformed(_))),
            "{terms:?}"
        );
    }
}

// ---- Readings: late, missing, repeated, corrected, wrong ----

#[test]
fn the_number_is_checked_against_the_commit_id() {
    let mut w = World::new();
    let id = w.sold();
    let good = w.celsius("5.0", START);
    let forged = [
        RevealedReading {
            data: raw(r#"{"temperature_c": -30.0}"#),
            ..good.clone()
        },
        RevealedReading {
            timestamp: START + 1,
            ..good.clone()
        },
        RevealedReading {
            nonce: "n2".into(),
            ..good.clone()
        },
        RevealedReading {
            contribution_type: "forecast".into(),
            ..good.clone()
        },
    ];
    for reading in forged {
        assert_eq!(
            w.report(&id, &reading, END),
            Err(CoverError::ReadingNotFound)
        );
    }
    w.report(&id, &good, END).unwrap();
}

#[test]
fn the_commit_id_is_the_one_the_chain_computes_for_a_reveal() {
    use crate::blockchain::transaction::{CommitPayload, RevealPayload};
    use crate::contributions::commit_reveal::CommitRevealState;
    let data = raw(r#"{"temperature_c": -3.5, "humidity_percent": 80.0}"#);
    let id = Transaction::compute_commit_id(&data, "n1", "station-a", START, "weather");
    let mut state = CommitRevealState::default();
    let commit: CommitPayload = serde_json::from_value(json!({
        "commit_id": id, "station_id": "station-a", "timestamp": START, "contribution_type": "weather",
    }))
    .unwrap();
    state.register_commit(&commit, 5).unwrap();
    let reveal: RevealPayload = serde_json::from_value(json!({
        "commit_id": id, "station_id": "station-a", "timestamp": START,
        "contribution_type": "weather", "data": data, "nonce": "n1",
    }))
    .unwrap();
    state.apply_reveal_with_elevation(&reveal, 6, None).unwrap();
    assert!(state.has_applied_reveal(&id));
}

#[test]
fn readings_that_must_not_count() {
    let mut w = World::new();
    let id = w.sold();
    let other_station = w.reading_on("station-b", raw(r#"{"temperature_c": -3.0}"#), START);
    assert_eq!(
        w.report(&id, &other_station, END),
        Err(CoverError::ReadingNotFound)
    );
    let spoil: [fn(&mut ReadingFacts); 6] = [
        |r| r.observed_at += 1,
        |r| r.contribution_type = "contribution".into(),
        |r| r.approved = false,
        |r| r.real = false,
        |r| r.is_weather_reading = false,
        |r| r.station_id = "station-b".into(),
    ];
    for f in spoil {
        let r = w.celsius("-3.0", START);
        f(w.chain
            .readings
            .get_mut(&commit_id(&r, "station-a"))
            .unwrap());
        assert_eq!(w.report(&id, &r, END), Err(CoverError::ReadingNotFound));
    }
    let r = w.celsius("-3.0", START);
    w.chain
        .readings
        .get_mut(&commit_id(&r, "station-a"))
        .unwrap()
        .landed_at_height = 12;
    assert_eq!(w.report(&id, &r, END), Err(CoverError::ReadingBeforeAccept));
    let wet = w.reading_on("station-a", raw(r#"{"humidity_percent": 80.0}"#), START);
    assert_eq!(w.report(&id, &wet, END), Err(CoverError::NoValue));
}

#[test]
fn a_reading_stamped_later_than_the_block_is_refused() {
    let mut w = World::new();
    let id = w.sold();
    let r = w.celsius("-3.0", START + 1);
    assert_eq!(w.report(&id, &r, START), Err(CoverError::FromTheFuture));
    w.report(&id, &r, START + 1).unwrap();
}

#[test]
fn window_edges() {
    let mut w = World::new();
    let id = w.sold();
    for (time, inside) in [
        (START - 1, false),
        (START, true),
        (END - 1, true),
        (END, false),
    ] {
        let r = w.celsius("5.0", time);
        let result = w.report(&id, &r, END + 1);
        assert_eq!(result.is_ok(), inside, "{time}: {result:?}");
    }
}

#[test]
fn a_late_report_counts_until_closing_opens_and_never_after() {
    let last = END + REPORT_GRACE_SECS;
    let mut w = World::new();
    let id = w.sold();
    let r = w.celsius("-3.0", START);
    w.report(&id, &r, last).unwrap();
    assert_eq!(w.close(&id, last), Err(CoverError::TooEarly));
    let r = w.celsius("-3.0", START + BLOCK_SECS);
    assert_eq!(
        w.report(&id, &r, last + 1),
        Err(CoverError::ReportingClosed)
    );
    w.close(&id, last + 1).unwrap();
}

#[test]
fn a_repeated_reading_counts_once() {
    let mut w = World::new();
    let id = w.sold();
    let r = w.celsius("-3.0", START);
    w.report(&id, &r, END).unwrap();
    assert_eq!(w.report(&id, &r, END), Err(CoverError::NothingNew));
}

/// There is no "correction" on chain, only another approved reading. A colder
/// one in the same block adds a hit; a milder one never takes a hit away.
#[test]
fn a_corrected_reading_adds_but_never_removes() {
    let mut w = World::new();
    let id = w.sold();
    for (value, hits) in [("5.0", 0), ("-3.0", 1)] {
        let r = w.celsius(value, START);
        w.report(&id, &r, END).unwrap();
        let CoverStatus::Active(a) = &w.book.covers[&id].status else {
            panic!()
        };
        assert_eq!((a.reported, a.hits), (1, hits));
    }
    let r = w.celsius("6.0", START);
    assert_eq!(w.report(&id, &r, END), Err(CoverError::NothingNew));
}

#[test]
fn one_reading_serves_every_cover_and_nobody_can_use_it_up() {
    let mut w = World::new();
    let first = w.sold();
    let second = w
        .offer(&CoverTerms {
            nonce: 8,
            ..frost()
        })
        .unwrap();
    w.accept(&second, stranger(), T0).unwrap();
    for block in 0..2 {
        let r = w.celsius("-3.0", START + block * BLOCK_SECS);
        // The seller of the first cover reports first.
        let action = CoverAction::Report {
            cover_id: first.clone(),
            reading: r.clone(),
        };
        w.act(seller(), &action, END).unwrap();
        w.report(&second, &r, END).unwrap();
    }
    for id in [first, second] {
        assert_eq!(w.outcome(&id), Some(Outcome::Paid));
    }
}

/// The chain forgets a reading after 10,000 blocks; a recorded hit stays.
#[test]
fn a_hit_survives_the_reading_being_forgotten() {
    let mut w = World::new();
    let id = w.sold();
    let r = w.celsius("-3.0", START);
    w.report(&id, &r, START + 60).unwrap();
    w.chain.readings.clear();
    let r = w.celsius("-3.0", END - 1);
    w.report(&id, &r, END).unwrap();
    assert_eq!(w.outcome(&id), Some(Outcome::Paid));
}

// ---- The decimal rule ----

#[test]
fn decimals_become_integers_by_one_exact_rule() {
    // Raw JSON text, as a station would send it.
    let cases = [
        ("-2", Some(-200)),
        ("-2.0", Some(-200)),
        ("-2.000000", Some(-200)),
        ("-0", Some(0)),
        ("-0.0", Some(0)),
        ("-0.004", Some(0)),
        ("0.005", Some(1)),
        ("-0.005", Some(-1)),
        // Rounding at a trigger of -2.00.
        ("-1.99", Some(-199)),
        ("-1.994", Some(-199)),
        ("-1.9949999", Some(-199)),
        ("-1.995", Some(-200)),
        ("-2.004", Some(-200)),
        ("-2.005", Some(-201)),
        // Exponents are the same number written differently.
        ("-2e0", Some(-200)),
        ("-20e-1", Some(-200)),
        ("-0.2E1", Some(-200)),
        ("1e-7", Some(0)),
        ("1.2345678901234567e-5", Some(0)),
        ("5e-324", Some(0)),
        // Outside the variable's range, or not a number.
        ("100.01", None),
        ("1e300", None),
        ("null", None),
        ("true", None),
        ("[]", None),
    ];
    for (text, expect) in cases {
        let data = raw(&format!("{{\"temperature_c\": {text}}}"));
        let got = reading_value(
            &data,
            LateScoreVariable::TemperatureC,
            WeatherPayloadParseOptions::default(),
        );
        assert_eq!(got, expect, "{text}");
    }
}

#[test]
fn the_level_itself_counts() {
    for (value, hit) in [
        ("-1.994", false),
        ("-1.995", true),
        ("-2.0", true),
        ("-1.99", false),
    ] {
        let mut w = World::new();
        let id = w.sold();
        let r = w.celsius(value, START);
        w.report(&id, &r, END).unwrap();
        let CoverStatus::Active(a) = &w.book.covers[&id].status else {
            panic!()
        };
        assert_eq!(a.hits == 1, hit, "{value}");
    }
    let heat = CoverTerms {
        comparator: Comparator::AtOrAbove,
        threshold: 3_500,
        ..frost()
    };
    assert!(heat.reached_by(3_500) && !heat.reached_by(3_499));
}

// ---- Stations ----

#[test]
fn a_closed_station_takes_no_new_covers() {
    let mut w = World::new();
    let offered = w.offer(&frost()).unwrap();
    w.change(T0, |s| s.open = false);
    let next = CoverTerms {
        nonce: 9,
        ..frost()
    };
    assert_eq!(w.offer(&next), Err(CoverError::StationNotOpen));
    assert_eq!(
        w.accept(&offered, buyer(), T0),
        Err(CoverError::StationNotOpen)
    );
    w.change(T0, |s| s.open = true);
    w.accept(&offered, buyer(), T0).unwrap();
}

/// Rule: a reading that landed while the station was open counts, whenever it
/// is reported.
#[test]
fn switching_the_station_off_does_not_erase_readings() {
    let mut w = World::new();
    let id = w.sold();
    let cold: Vec<_> = (0..2)
        .map(|b| w.celsius("-3.0", START + b * BLOCK_SECS))
        .collect();
    w.change(START + DAY, |s| s.open = false);
    for r in &cold {
        w.report(&id, r, END).unwrap();
    }
    assert_eq!(w.outcome(&id), Some(Outcome::Paid));
}

#[test]
fn a_reading_that_landed_while_the_station_was_off_never_counts() {
    let mut w = World::new();
    let id = w.sold();
    w.change(START, |s| s.open = false);
    let off = w.celsius("-3.0", START);
    w.change(START + 60, |s| s.open = true);
    let on = w.celsius("-3.0", START + 120);
    assert_eq!(w.report(&id, &off, END), Err(CoverError::StationNotOpen));
    w.report(&id, &on, END).unwrap();
    // In the very block of the switch-off the station was still open.
    let same = w.celsius("-3.0", START + BLOCK_SECS);
    w.change_in_block(w.height, START + BLOCK_SECS, |s| s.open = false);
    w.report(&id, &same, END).unwrap();
    assert_eq!(w.outcome(&id), Some(Outcome::Paid));
}

#[test]
fn a_station_that_disappears_never_locks_the_money() {
    let mut w = World::new();
    let id = w.sold();
    w.chain.stations.clear();
    w.close(&id, OVER).unwrap();
    assert_eq!((w.balance(seller()), w.balance(buyer())), (FUNDS, FUNDS));
}

#[test]
fn a_new_owner_who_is_neither_side_changes_nothing() {
    let mut w = World::new();
    let id = w.sold();
    w.change(START, |s| (s.owner, s.payee) = (stranger(), stranger()));
    assert_eq!(w.close(&id, END), Err(CoverError::TooEarly));
    for block in 0..2 {
        let r = w.celsius("-3.0", START + block * BLOCK_SECS);
        w.report(&id, &r, END).unwrap();
    }
    assert_eq!(w.outcome(&id), Some(Outcome::Paid));
}

/// Sell a cover, let `takers` own the station one after the other from `START`,
/// and optionally hand it back to its first owner.
fn after_takeover(takers: &[Address], hand_back: bool) -> (World, String) {
    let mut w = World::new();
    let id = w.sold();
    for party in takers {
        w.change(START, |s| (s.owner, s.payee) = (*party, *party));
    }
    if hand_back {
        w.change(START + 60, |s| (s.owner, s.payee) = (owner(), owner()));
    }
    (w, id)
}
/// What seller and buyer hold after a payout, and after the seller won.
const PAID: (u128, u128) = (FUNDS - 88 * WRF, FUNDS + 88 * WRF);
const ENDED: (u128, u128) = (FUNDS + 12 * WRF, FUNDS - 12 * WRF);
fn both(w: &World) -> (u128, u128) {
    (w.balance(seller()), w.balance(buyer()))
}

#[test]
fn a_buyer_who_takes_over_the_station_loses_the_cover() {
    for hand_back in [false, true] {
        let (mut w, id) = after_takeover(&[buyer()], hand_back);
        // Readings made under the new owner decide nothing any more.
        let r = w.celsius("-3.0", START + 5 * BLOCK_SECS);
        assert_eq!(w.report(&id, &r, END), Err(CoverError::Decided));
        w.close(&id, END).unwrap();
        assert_eq!(both(&w), ENDED);
        assert_eq!(w.close(&id, OVER), Err(CoverError::UnknownCover));
    }
}

#[test]
fn a_seller_who_takes_over_the_station_has_to_pay() {
    for hand_back in [false, true] {
        for reported in [0, 9] {
            let mut w = World::new();
            let id = w.sold();
            w.mild_blocks(&id, reported);
            w.change(END - 1, |s| s.owner = seller());
            if hand_back {
                w.change(END - 1, |s| s.owner = owner());
            }
            // A reading made after the takeover decides nothing any more.
            let r = w.celsius("5.0", START + 10 * BLOCK_SECS);
            assert_eq!(w.report(&id, &r, END), Err(CoverError::Decided));
            w.close(&id, END).unwrap();
            assert_eq!(both(&w), PAID);
        }
    }
}

/// The seller's side counts only until the window ends, the buyer's to the end of
/// reporting.
#[test]
fn a_seller_takeover_counts_until_the_last_second_of_the_window() {
    for (party, time, reported, expected) in [
        (seller(), END - 1, 12, PAID),
        (seller(), END, 12, ENDED),
        (seller(), OVER - 1, 12, ENDED),
        (seller(), END, 8, (FUNDS, FUNDS)),
        (buyer(), END, 8, ENDED),
        (buyer(), OVER - 1, 8, ENDED),
    ] {
        let mut w = World::new();
        let id = w.sold();
        w.mild_blocks(&id, reported);
        w.change(time, |s| (s.owner, s.payee) = (party, party));
        w.close(&id, OVER).unwrap();
        assert_eq!(both(&w), expected, "{time} {reported}");
    }
}

/// After the window the takeover does not decide the cover, but readings that land
/// from then on no longer count.
#[test]
fn readings_that_land_after_a_late_seller_takeover_do_not_count() {
    for hand_back in [false, true] {
        let mut w = World::new();
        let id = w.sold();
        w.mild_blocks(&id, 8);
        w.change(END, |s| s.owner = seller());
        let takeover = w.height;
        if hand_back {
            w.change(END + 60, |s| s.owner = owner());
        }
        let mut late = w.celsius("5.0", END - 1_800);
        assert_eq!(
            w.report(&id, &late, END + 120),
            Err(CoverError::StationOwner)
        );
        // In the very block of the takeover it is no different.
        late.nonce = "n2".into();
        w.land(&late, "station-a");
        let landed = commit_id(&late, "station-a");
        w.chain.readings.get_mut(&landed).unwrap().landed_at_height = takeover;
        assert_eq!(
            w.report(&id, &late, END + 120),
            Err(CoverError::StationOwner)
        );
        w.close(&id, OVER).unwrap();
        assert_eq!(both(&w), (FUNDS, FUNDS));
    }
}

/// Before the window ends the takeover itself decides.
#[test]
fn a_seller_takeover_in_the_last_second_of_the_window_decides_before_new_readings() {
    let mut w = World::new();
    let id = w.sold();
    w.mild_blocks(&id, 8);
    w.change(END - 1, |s| s.owner = seller());
    let r = w.celsius("5.0", END - 1);
    assert_eq!(w.report(&id, &r, END), Err(CoverError::Decided));
    w.close(&id, END).unwrap();
    assert_eq!(both(&w), PAID);
}

/// What was on chain before the takeover stays, good or bad for the seller.
#[test]
fn a_late_seller_takeover_does_not_remove_earlier_readings() {
    let mut w = World::new();
    let id = w.sold();
    w.mild_blocks(&id, 8);
    let ninth = w.celsius("5.0", END - 1);
    w.change(END, |s| s.owner = seller());
    w.report(&id, &ninth, END + 60).unwrap();
    w.close(&id, OVER).unwrap();
    assert_eq!(both(&w), ENDED);
}

/// After the window a seller takeover does not stop cold readings from paying.
#[test]
fn a_late_seller_takeover_does_not_stop_reports() {
    let mut w = World::new();
    let id = w.sold();
    let cold: Vec<_> = (0..2)
        .map(|b| w.celsius("-3.0", START + b * BLOCK_SECS))
        .collect();
    w.change(END, |s| s.owner = seller());
    assert_eq!(w.close(&id, END), Err(CoverError::TooEarly));
    for r in &cold {
        w.report(&id, r, END).unwrap();
    }
    assert_eq!(both(&w), PAID);
}

/// Becoming owner after the window has the same effect for a seller as the station being
/// switched off at that moment: what landed before counts, what lands later does not.
#[test]
fn a_late_seller_takeover_has_the_effect_of_a_switch_off() {
    let change = |w: &mut World, how: &str, time: i64| match how {
        "takeover" => w.change(time, |s| (s.owner, s.payee) = (seller(), seller())),
        "off" => w.change(time, |s| s.open = false),
        _ => {},
    };
    let mut a_later_reading_would_have_decided = false;
    for time in [END, END + HOUR / 2, END + HOUR, OVER - 1] {
        for reported in 0..=11 {
            for hit in [false, true] {
                for pending in [None, Some("-3.0"), Some("5.0")] {
                    let [unchanged, takeover, off] = ["none", "takeover", "off"].map(|how| {
                        let mut w = World::new();
                        let id = w.sold();
                        w.mild_blocks(&id, reported);
                        if hit {
                            let r = w.celsius("-3.0", START + 60);
                            w.report(&id, &r, END - 60).unwrap();
                        }
                        change(&mut w, how, time);
                        if let Some(value) = pending {
                            // From the last block of the window, landing only now.
                            let r = w.celsius(value, END - 60);
                            let _ = w.report(&id, &r, time);
                        }
                        // Too late only where the second hit has already paid.
                        let closed = w.close(&id, OVER);
                        assert!(closed.is_ok() || w.outcome(&id) == Some(Outcome::Paid));
                        both(&w)
                    });
                    let case = format!("{} {reported} {hit} {pending:?}", time - END);
                    assert_eq!(takeover, off, "{case}");
                    // The buyer never gets more by it than the own money back.
                    assert!(takeover.1 <= unchanged.1.max(FUNDS), "{case}");
                    a_later_reading_would_have_decided |= unchanged == PAID && takeover != PAID;
                }
            }
        }
    }
    assert!(a_later_reading_would_have_decided);
}

#[test]
fn a_buyer_takeover_costs_the_cover_whatever_the_seller_did() {
    for takers in [[buyer(), seller()], [seller(), buyer()]] {
        for hand_back in [false, true] {
            let (mut w, id) = after_takeover(&takers, hand_back);
            w.change(START + 90, |s| s.place.0 += 1);
            w.close(&id, START + 120).unwrap();
            assert_eq!(both(&w), ENDED);
        }
    }
}

#[test]
fn a_takeover_after_reporting_has_closed_changes_nothing() {
    for party in [buyer(), seller()] {
        let mut w = World::new();
        let id = w.sold();
        w.change(OVER, |s| s.owner = party);
        w.close(&id, OVER + 60).unwrap();
        assert_eq!(w.outcome(&id), Some(Outcome::Void));
    }
}

#[test]
fn a_takeover_in_the_last_second_of_reporting_still_counts() {
    let mut w = World::new();
    let id = w.sold();
    w.change(OVER - 1, |s| s.owner = buyer());
    w.close(&id, OVER).unwrap();
    assert_eq!(both(&w), ENDED);
}

#[test]
fn a_takeover_inside_the_block_of_the_sale_counts() {
    let mut w = World::new();
    let id = w.sold();
    let sale = w.height;
    w.change_in_block(sale, T0 + HOUR, |s| s.owner = buyer());
    w.change_in_block(sale, T0 + HOUR, |s| s.owner = owner());
    let r = w.celsius("-3.0", START);
    assert_eq!(w.report(&id, &r, END), Err(CoverError::Decided));
    w.close(&id, END).unwrap();
    assert_eq!(both(&w), ENDED);
}

#[test]
fn a_station_that_moves_inside_the_block_cannot_be_sold_in_it() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    let next = w.height + 1;
    w.change_in_block(next, T0, |s| s.place.0 += 1);
    assert_eq!(w.accept(&id, buyer(), T0), Err(CoverError::StationNotOpen));
    w.accept(&id, buyer(), T0).unwrap();
}

#[test]
fn a_move_after_reporting_has_closed_changes_nothing() {
    let mut w = World::new();
    let id = w.sold();
    w.mild_blocks(&id, 9);
    w.change(OVER, |s| s.place.0 += 1);
    w.close(&id, OVER + 60).unwrap();
    assert_eq!(both(&w), ENDED);
}

#[test]
fn an_owner_cannot_pass_the_station_on_and_trade_in_the_same_block() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    w.change(T0, |s| (s.owner, s.payee) = (buyer(), buyer()));
    // `act` runs in the next block, the one in which the buyer passes it on.
    let next = w.height + 1;
    w.change_in_block(next, T0, |s| (s.owner, s.payee) = (owner(), owner()));
    assert_eq!(w.accept(&id, buyer(), T0), Err(CoverError::StationOwner));
    w.accept(&id, buyer(), T0).unwrap();
}

#[test]
fn readings_from_before_a_move_still_count() {
    let mut w = World::new();
    let id = w.sold();
    let cold: Vec<_> = (0..2)
        .map(|b| w.celsius("-3.0", START + b * BLOCK_SECS))
        .collect();
    w.change(START + DAY, |s| s.place.0 += 1);
    for r in &cold {
        w.report(&id, r, END).unwrap();
    }
    assert_eq!(both(&w), PAID);
}

#[test]
fn a_move_after_the_window_does_not_undo_the_result() {
    let mut w = World::new();
    let id = w.sold();
    w.mild_blocks(&id, 12);
    w.change(END + 60, |s| s.place.0 += 1);
    assert_eq!(w.close(&id, OVER - 1), Err(CoverError::TooEarly));
    w.close(&id, OVER).unwrap();
    assert_eq!(both(&w), ENDED);
}

#[test]
fn readings_from_another_place_never_count() {
    let mut w = World::new();
    let id = w.sold();
    w.change(START, |s| s.place.0 += 1);
    let moved = w.celsius("-3.0", START);
    assert_eq!(w.report(&id, &moved, END), Err(CoverError::StationNotOpen));
    // Back at its place it can be used again, as after a switch-off.
    w.change(START, |s| s.place.0 -= 1);
    let back = w.celsius("-3.0", START + BLOCK_SECS);
    w.report(&id, &back, END).unwrap();
    assert_eq!(w.report(&id, &moved, END), Err(CoverError::StationNotOpen));
    w.close(&id, OVER).unwrap();
    assert_eq!(both(&w), (FUNDS, FUNDS));
}

/// Away from its place the station counts as switched off, back at it as on again.
#[test]
fn a_station_that_moves_several_times_counts_only_at_its_place() {
    // Blocks are 0 to 11; the station is away in the listed ones. 9 of 12 are needed.
    for (away, expected) in [(vec![1, 5, 9], ENDED), (vec![0, 3, 7, 11], (FUNDS, FUNDS))] {
        let mut w = World::new();
        let id = w.sold();
        for block in 0..12 {
            let time = START + block * BLOCK_SECS;
            let is_away = away.contains(&block);
            if is_away {
                w.change(time, |s| s.place.0 += 1 + block);
            }
            // Cold only while away, so nothing may ever pay.
            let r = w.celsius(if is_away { "-3.0" } else { "5.0" }, time);
            if is_away {
                w.change(time + 60, |s| s.place = PLACE);
                assert_eq!(w.report(&id, &r, END), Err(CoverError::StationNotOpen));
            } else {
                w.report(&id, &r, END).unwrap();
            }
        }
        w.close(&id, OVER).unwrap();
        assert_eq!(both(&w), expected);
    }
}

// ---- Money, over many random actions ----

#[test]
fn random_actions_never_create_lose_or_strand_money() {
    let accounts = [seller(), buyer(), owner(), stranger()];
    let mut finished = [0u32; 4];
    // By the buyer, and by the seller only.
    let mut takeovers = [0u32; 2];
    for seed in 0..40 {
        let rng = RefCell::new(StdRng::seed_from_u64(seed));
        let pick = |n: usize| rng.borrow_mut().gen_range(0..n);
        // Half the runs are cold and busy. The others are mild, with fewer changes
        // at the station and more readings, so that a seller can also win.
        let (coldest, station_events, step_kinds, pace) = if seed % 2 == 0 {
            (5, 12, 12, 9_000)
        } else {
            (1, 40, 24, 14_000)
        };
        let mut w = World::new();
        let mut ids: Vec<String> = Vec::new();
        // Who bought each cover, and in which block.
        let mut sales: BTreeMap<String, (Address, u64, CoverTerms)> = BTreeMap::new();
        let mut time = T0;
        for step in 0..500u64 {
            time += pick(pace) as i64;
            let sender = accounts[pick(4)];
            let some_id =
                |ids: &[String]| ids.get(pick(ids.len().max(1))).cloned().unwrap_or_default();
            let action = match pick(step_kinds) {
                0..=2 => {
                    let start =
                        (time / BLOCK_SECS + 1) * BLOCK_SECS + WAIT_SECS + pick(3) as i64 * DAY;
                    let payout = (1 + pick(110) as u128) * WRF;
                    CoverAction::Offer {
                        terms: CoverTerms {
                            seller: sender,
                            window_start: start,
                            window_end: start + (1 + pick(3) as i64) * DAY,
                            accept_by: start - WAIT_SECS,
                            payout,
                            price: 1 + payout / 9,
                            nonce: step,
                            ..frost()
                        },
                    }
                },
                3 | 4 => CoverAction::Accept {
                    cover_id: some_id(&ids),
                },
                5 => CoverAction::Withdraw {
                    cover_id: some_id(&ids),
                },
                6 | 7 => CoverAction::Close {
                    cover_id: some_id(&ids),
                },
                8 => {
                    // The new owner can be anyone, a party included.
                    let (kind, new_owner) = (pick(station_events), accounts[pick(4)]);
                    match kind {
                        0..=2 => w.change(time, |s| (s.owner, s.payee) = (new_owner, new_owner)),
                        3 => w.change(time, |s| s.place.0 += 1),
                        4 | 5 => w.change(time, |s| s.open = false),
                        _ => w.change(time, |s| s.open = true),
                    }
                    continue;
                },
                _ => {
                    // Every live cover hears about a new reading.
                    let r = w.celsius(&(pick(12) as i64 - coldest).to_string(), time);
                    for id in ids.clone() {
                        let _ = w.report(&id, &r, time);
                    }
                    continue;
                },
            };
            match (w.act(sender, &action, time), &action) {
                (Ok(id), CoverAction::Offer { .. }) => ids.push(id),
                (Ok(id), CoverAction::Accept { .. }) => {
                    let terms = w.book.covers[&id].terms.clone();
                    sales.insert(id, (sender, w.height, terms));
                },
                _ => {},
            }
            let sold = |c: &&CoverRecord| matches!(c.status, CoverStatus::Active(_));
            let sold: u128 = w
                .book
                .covers
                .values()
                .filter(sold)
                .map(|c| c.terms.payout)
                .sum();
            assert!(sold <= MAX_STATION_PAYOUT);
        }
        // Whatever happened, everything can be released in the end.
        time += 60 * DAY;
        for id in &ids {
            if w.book.covers.contains_key(id) {
                w.close(id, time).expect("no cover can be stuck");
            }
            match w.outcome(id).expect("over") {
                Outcome::Paid => finished[0] += 1,
                Outcome::Ended => finished[1] += 1,
                Outcome::Void => finished[2] += 1,
                Outcome::Withdrawn => finished[3] += 1,
            }
        }
        // Whoever took the station over during a live cover never gained by it.
        for (id, (bought_by, sold_at, terms)) in &sales {
            let (outcome, ended_at) = w.outcomes[id];
            let took_over = |party: &Address, last: i64| {
                w.chain.stations["station-a"].iter().any(|p| {
                    p.from_height > *sold_at
                        && p.from_height < ended_at
                        && p.from_time <= last
                        && p.facts.owner == *party
                })
            };
            if took_over(bought_by, terms.window_end + REPORT_GRACE_SECS) {
                takeovers[0] += 1;
                assert_eq!(outcome, Outcome::Ended);
            } else if took_over(&terms.seller, terms.window_end - 1) {
                takeovers[1] += 1;
                assert_eq!(outcome, Outcome::Paid);
            }
        }
        assert_eq!((w.book.escrow_total, w.ledger.total()), (0, w.minted));
        assert_eq!(w.book, WeatherCoverBook::default());
    }
    assert!(
        finished.iter().all(|n| *n > 0),
        "every ending must occur: {finished:?}"
    );
    assert!(
        takeovers.iter().all(|n| *n >= 5),
        "every takeover must occur: {takeovers:?}"
    );
}

/// The rules written a second time, as plain bookkeeping for one standard cover. It
/// shares no code with the engine and works from the events in their order.
struct RuleTable {
    owner: Address,
    open: bool,
    at_its_place: bool,
    buyer_was_owner: bool,
    seller_was_owner_in_time: bool,
    seller_was_ever_owner: bool,
    reported: BTreeSet<i64>,
    hits: BTreeSet<i64>,
}

impl RuleTable {
    fn new() -> Self {
        Self {
            owner: owner(),
            open: true,
            at_its_place: true,
            buyer_was_owner: false,
            seller_was_owner_in_time: false,
            seller_was_ever_owner: false,
            reported: BTreeSet::new(),
            hits: BTreeSet::new(),
        }
    }
    fn station_changed(&mut self, time: i64) {
        self.buyer_was_owner |= self.owner == buyer() && time < OVER;
        self.seller_was_owner_in_time |= self.owner == seller() && time < END;
        self.seller_was_ever_owner |= self.owner == seller();
    }
    /// Whether a reading that lands now can count.
    fn reading_counts(&self) -> bool {
        self.open && self.at_its_place && !self.seller_was_ever_owner
    }
    /// Whether the report is accepted.
    fn report(&mut self, reading: &Landed, time: i64) -> bool {
        let observed = reading.revealed.timestamp;
        if self.buyer_was_owner
            || self.seller_was_owner_in_time
            || time >= OVER
            || !(START..END).contains(&observed)
            || !reading.counts
        {
            return false;
        }
        let block = (observed - START) / BLOCK_SECS;
        let first = self.reported.insert(block);
        (reading.cold && self.hits.insert(block)) || first
    }
    /// How closing ends the cover now, or `None` while it is too early.
    fn close(&self, time: i64) -> Option<Outcome> {
        if self.buyer_was_owner {
            Some(Outcome::Ended)
        } else if self.seller_was_owner_in_time {
            Some(Outcome::Paid)
        } else if time < OVER {
            None
        } else if self.reported.len() >= 9 {
            // 75% of the 12 blocks.
            Some(Outcome::Ended)
        } else {
            Some(Outcome::Void)
        }
    }
}

struct Landed {
    revealed: RevealedReading,
    cold: bool,
    counts: bool,
}

/// 20,000 covers with random station changes, readings, reports and closings. The seeds
/// are fixed, so every run is the same.
#[test]
fn the_engine_agrees_with_the_rule_table() {
    // By ending: all covers, and those whose seller became owner after the window.
    let mut endings: BTreeMap<String, u32> = BTreeMap::new();
    // Readings of a new block, refused only because the seller had become owner.
    let mut refused_for_the_owner = 0;
    for case in 0..20_000u64 {
        let mut rng = StdRng::seed_from_u64(case);
        let mut w = World::new();
        let id = w.sold();
        let mut table = RuleTable::new();
        let mut waiting: Vec<Landed> = Vec::new();
        // In every fourth cover the station is busy, and only the seller can become its
        // owner, only after the window.
        let busy = case % 4 == 0;
        let party_percent = [0, 3, 12][case as usize % 3];
        let cold_percent = [5, 20, 50][case as usize / 3 % 3];
        let mut time = if rng.gen_bool(0.3) { T0 + DAY } else { START };
        let mut ended = None;
        for step in 0.. {
            let longest = if time < START {
                5 * DAY
            } else if !busy {
                5 * HOUR
            } else if (END - HOUR..END + HOUR).contains(&time) {
                HOUR / 6
            } else {
                2 * HOUR
            };
            time += rng.gen_range(1..longest);
            match rng.gen_range(0..100) {
                0..=11 => {
                    let roll = rng.gen_range(0..100);
                    if busy {
                        if time >= END {
                            table.owner = seller();
                        }
                    } else if roll < party_percent {
                        table.owner = [buyer(), seller()][rng.gen_range(0..2)];
                    } else if roll < 40 {
                        table.owner = [owner(), stranger()][rng.gen_range(0..2)];
                    } else if roll < 60 {
                        table.open = !table.open;
                    } else if roll < 80 {
                        table.at_its_place = !table.at_its_place;
                    } else {
                        (table.open, table.at_its_place) = (true, true);
                    }
                    table.station_changed(time);
                    w.change(time, |s| {
                        (s.owner, s.payee, s.open) = (table.owner, table.owner, table.open);
                        s.place = if table.at_its_place { PLACE } else { (1, 1) };
                    });
                },
                12..=54 => {
                    let cold = rng.gen_range(0..100) < cold_percent;
                    let revealed = RevealedReading {
                        data: json!({ "temperature_c": if cold { -3 } else { 5 } }),
                        nonce: format!("n{step}"),
                        timestamp: time - rng.gen_range(0..HOUR),
                        contribution_type: "weather".into(),
                    };
                    w.height += 1;
                    w.land(&revealed, "station-a");
                    let counts = table.reading_counts();
                    waiting.push(Landed {
                        revealed,
                        cold,
                        counts,
                    });
                },
                // In any order, some late, some never.
                55..=92 if !waiting.is_empty() => {
                    let reading = waiting.swap_remove(rng.gen_range(0..waiting.len()));
                    let observed = reading.revealed.timestamp;
                    let new_block = !table.reported.contains(&((observed - START) / BLOCK_SECS));
                    let in_time = time < OVER && (START..END).contains(&observed);
                    if busy && in_time && new_block && !reading.counts {
                        refused_for_the_owner += 1;
                    }
                    let accepted = table.report(&reading, time);
                    let result = w.report(&id, &reading.revealed, time);
                    assert_eq!(result.is_ok(), accepted, "case {case}: {result:?}");
                    if table.hits.len() >= 2 {
                        ended = Some(Outcome::Paid);
                    }
                },
                _ => {
                    ended = table.close(time);
                    let result = w.close(&id, time);
                    assert_eq!(result.is_ok(), ended.is_some(), "case {case}: {result:?}");
                },
            }
            assert_eq!(w.outcome(&id), ended, "case {case}");
            if ended.is_some() {
                break;
            }
        }
        let ending = ended.expect("every cover ends");
        let balances = match ending {
            Outcome::Paid => PAID,
            Outcome::Ended => ENDED,
            Outcome::Void | Outcome::Withdrawn => (FUNDS, FUNDS),
        };
        assert_eq!(both(&w), balances, "case {case}");
        *endings.entry(format!("{ending:?}")).or_default() += 1;
        if table.seller_was_ever_owner && !table.seller_was_owner_in_time {
            *endings.entry(format!("{ending:?}, late")).or_default() += 1;
        }
    }
    // Every ending must really occur, or the comparison says little.
    assert_eq!(endings.len(), 6, "{endings:?}");
    assert!(endings.values().all(|n| *n >= 50), "{endings:?}");
    assert!(refused_for_the_owner >= 50, "{refused_for_the_owner}");
}

#[test]
fn not_enough_money_is_refused() {
    let mut w = World::new();
    let poor = who(0x55);
    w.fund(poor, 12 * WRF - 1);
    let id = w.offer(&frost()).unwrap();
    assert_eq!(w.accept(&id, poor, T0), Err(CoverError::InsufficientFunds));
    let offer = CoverTerms {
        seller: poor,
        ..frost()
    };
    assert_eq!(w.offer(&offer), Err(CoverError::InsufficientFunds));
}

// ---- Encoding, size limits and the closed gate ----

#[test]
fn golden_cover_ids() {
    // Computed by a separate Python implementation of the encoding.
    assert_eq!(cover_id("888", "testnet", &frost()), GOLDEN_OPEN_OFFER);
    let named = CoverTerms {
        named_buyer: Some(buyer()),
        ..frost()
    };
    assert_eq!(cover_id("888", "testnet", &named), GOLDEN_NAMED_OFFER);
}

#[test]
fn an_offer_cannot_be_repeated_and_the_book_has_a_limit() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    assert_eq!(w.offer(&frost()), Err(CoverError::DuplicateCover));
    let record = CoverRecord {
        terms: CoverTerms {
            seller: stranger(),
            ..frost()
        },
        status: CoverStatus::Offered,
    };
    for n in 1..MAX_BOOK_RECORDS {
        w.book.covers.insert(format!("other-{n}"), record.clone());
    }
    let others = (MAX_BOOK_RECORDS as u128 - 1) * record.held();
    w.book.escrow_total += others;
    w.minted += others;
    let next = CoverTerms {
        nonce: 8,
        ..frost()
    };
    assert_eq!(w.offer(&next), Err(CoverError::BookFull));
    // Room returns at once.
    w.act(seller(), &CoverAction::Withdraw { cover_id: id }, T0)
        .unwrap();
    w.offer(&next).unwrap();
}

/// More covers than the book can hold at once, sold and ended in turn.
#[test]
fn ended_covers_never_take_up_room_in_the_book() {
    let mut w = World::new();
    let sellers: Vec<Address> = (0..10).map(|i| who(0x60 + i)).collect();
    for s in &sellers {
        w.fund(*s, 50 * WRF);
    }
    // `World::act` copies the book for its checks, too slow for this many covers.
    let run = |w: &mut World, height: u64, by: Address, action: CoverAction| {
        let view = CoverView {
            chain_id: "888",
            network_id: "testnet",
            height,
            block_time: T0 + height as i64,
            parse_options: WeatherPayloadParseOptions::default(),
            facts: &w.chain,
        };
        w.book
            .apply_ungated(&mut w.ledger, &by, &action, &view)
            .map(|applied| applied.cover_id)
    };
    for round in 0..21u64 {
        let height = 100 + round * 3;
        let mut ids = Vec::new();
        for (i, s) in sellers.iter().enumerate() {
            for n in 0..50 {
                let terms = CoverTerms {
                    seller: *s,
                    payout: WRF,
                    price: 1,
                    nonce: round * 1_000 + i as u64 * 50 + n,
                    ..frost()
                };
                let id = run(&mut w, height, *s, CoverAction::Offer { terms })
                    .unwrap_or_else(|e| panic!("round {round}: {e}"));
                let accept = CoverAction::Accept {
                    cover_id: id.clone(),
                };
                run(&mut w, height, buyer(), accept).unwrap();
                ids.push(id);
            }
        }
        w.change_in_block(height + 1, T0 + height as i64 + 1, |s| s.owner = buyer());
        for id in ids {
            run(
                &mut w,
                height + 1,
                buyer(),
                CoverAction::Close { cover_id: id },
            )
            .unwrap();
        }
        w.change_in_block(height + 2, T0 + height as i64 + 2, |s| s.owner = owner());
    }
    assert_eq!((w.book.escrow_total, w.ledger.total()), (0, w.minted));
}

#[test]
fn root_material_covers_every_field_that_can_change() {
    assert_eq!(WeatherCoverBook::default().root_material(), None);
    let mut w = World::new();
    let mut seen = Vec::new();
    let mut note = |w: &World| {
        let bytes = w.book.root_material().unwrap();
        assert!(
            !seen.contains(&bytes),
            "a change left the material the same"
        );
        seen.push(bytes);
    };
    let id = w.offer(&frost()).unwrap();
    note(&w);
    w.accept(&id, buyer(), T0).unwrap();
    note(&w);
    for value in ["5.0", "-3.0"] {
        let r = w.celsius(value, START);
        w.report(&id, &r, END).unwrap();
        note(&w);
    }
    // Once it is over, the book is as if the cover had never been there.
    let r = w.celsius("-3.0", START + BLOCK_SECS);
    w.report(&id, &r, END).unwrap();
    assert_eq!(w.book.root_material(), None);
}

#[test]
fn root_material_tells_buyer_place_and_escrow_apart() {
    let mut w = World::new();
    let id = w.sold();
    let original = w.book.root_material();
    let change = |f: fn(&mut ActiveCover)| {
        let mut book = w.book.clone();
        if let CoverStatus::Active(a) = &mut book.covers.get_mut(&id).unwrap().status {
            f(a);
        }
        book.root_material()
    };
    assert_ne!(change(|a| a.buyer = stranger()), original);
    assert_ne!(change(|a| a.place.0 += 1), original);
    assert_ne!(change(|a| a.place.1 += 1), original);
    let mut book = w.book.clone();
    book.escrow_total += 1;
    assert_ne!(book.root_material(), original);
}

#[test]
fn a_payment_that_would_overflow_a_balance_is_refused() {
    let mut w = World::new();
    let id = w.offer(&frost()).unwrap();
    w.ledger.0.insert(seller(), u128::MAX);
    let before = (w.book.clone(), w.ledger.clone());
    assert_eq!(
        w.book.withdraw(&mut w.ledger, &seller(), &id),
        Err(CoverError::Overflow)
    );
    assert_eq!((w.book, w.ledger), before);
}

/// Every way a cover can end, as a list of actions on the standard cover.
fn whole_lives() -> Vec<(World, Vec<(Address, CoverAction, i64)>, Outcome)> {
    let close = |id: &str, time| {
        let cover_id = id.to_string();
        (stranger(), CoverAction::Close { cover_id }, time)
    };
    let id = cover_id("888", "testnet", &frost());
    [
        Outcome::Paid,
        Outcome::Ended,
        Outcome::Void,
        Outcome::Withdrawn,
    ]
    .into_iter()
    .map(|outcome| {
        let mut w = World::new();
        let mut steps = vec![(seller(), CoverAction::Offer { terms: frost() }, T0)];
        // Readings land after the sale, which happens in block 12.
        w.height = 100;
        let (value, blocks) = match outcome {
            Outcome::Paid => ("-3.0", 2),
            Outcome::Ended => ("5.0", 9),
            Outcome::Void => ("5.0", 8),
            Outcome::Withdrawn => ("5.0", 0),
        };
        let cover_id = id.clone();
        if outcome == Outcome::Withdrawn {
            steps.push((seller(), CoverAction::Withdraw { cover_id }, T0));
        } else {
            steps.push((buyer(), CoverAction::Accept { cover_id }, T0));
        }
        for block in 0..blocks {
            let reading = w.celsius(value, START + block * BLOCK_SECS);
            let cover_id = id.clone();
            steps.push((stranger(), CoverAction::Report { cover_id, reading }, END));
        }
        if matches!(outcome, Outcome::Ended | Outcome::Void) {
            steps.push(close(&id, OVER));
        }
        w.height = 10;
        (w, steps, outcome)
    })
    .collect()
}

/// Nothing needs the record of an ended cover: stopping before any step, going
/// through stored bytes (restart, snapshot) or taking the step back first (undo)
/// gives the same book, balances and root as running straight through.
#[test]
fn restart_and_undo_at_any_step_end_the_same() {
    for (mut w, steps, outcome) in whole_lives() {
        let id = cover_id("888", "testnet", &frost());
        let start = w.height;
        let mut points = Vec::new();
        for (by, action, time) in &steps {
            points.push((w.book.clone(), w.ledger.clone()));
            w.act(*by, action, *time).unwrap();
        }
        assert_eq!(w.outcome(&id), Some(outcome));
        assert_eq!(
            (&w.book, w.book.root_material()),
            (&WeatherCoverBook::default(), None)
        );
        let end = (w.book.clone(), w.ledger.clone());
        for (from, (book, ledger)) in points.into_iter().enumerate() {
            let stored = serde_json::to_string(&book).unwrap();
            w.book = serde_json::from_str(&stored).unwrap();
            assert_eq!(w.book.root_material(), book.root_material());
            w.ledger = ledger.clone();
            w.height = start + from as u64;
            w.outcomes.clear();
            for (i, (by, action, time)) in steps.iter().enumerate().skip(from) {
                w.act(*by, action, *time).unwrap();
                if i == from {
                    // Undo restores the state from before the block; then apply again.
                    (w.book, w.ledger, w.height) = (book.clone(), ledger.clone(), w.height - 1);
                    w.act(*by, action, *time).unwrap();
                }
            }
            assert_eq!(
                (&w.book, &w.ledger),
                (&end.0, &end.1),
                "{outcome:?} from {from}"
            );
            assert_eq!(w.outcome(&id), Some(outcome));
        }
    }
}

/// The same terms can be offered again after an early end. The new cover shares the
/// id, but nothing of the old one counts for it.
#[test]
fn the_same_terms_again_start_clean() {
    let mut w = World::new();
    let id = w.sold();
    w.change(T0 + 2 * HOUR, |s| s.owner = buyer());
    w.close(&id, T0 + 2 * HOUR).unwrap();
    w.change(T0 + 3 * HOUR, |s| s.owner = owner());
    let early = w.celsius("-3.0", START);
    let time = T0 + 4 * HOUR;
    let again = w.act(seller(), &CoverAction::Offer { terms: frost() }, time);
    assert_eq!(again, Ok(id.clone()));
    w.accept(&id, buyer(), time).unwrap();
    // The earlier takeover is not held against the new cover.
    assert_eq!(w.close(&id, time), Err(CoverError::TooEarly));
    assert_eq!(
        w.report(&id, &early, END),
        Err(CoverError::ReadingBeforeAccept)
    );
    w.close(&id, OVER).unwrap();
    assert_eq!(w.outcome(&id), Some(Outcome::Void));
}

#[test]
fn actions_round_trip_and_unknown_fields_are_refused() {
    let action = CoverAction::Offer { terms: frost() };
    let text = serde_json::to_string(&action).unwrap();
    assert_eq!(CoverAction::parse(&text), Some(action));
    assert_eq!(
        CoverAction::parse(&text.replacen("\"nonce\"", "\"extra\":1,\"nonce\"", 1)),
        None
    );
    let huge = format!(
        "{{\"close\":{{\"cover_id\":\"{}\"}}}}",
        "x".repeat(MAX_ACTION_BYTES)
    );
    assert_eq!(CoverAction::parse(&huge), None);
}

#[test]
fn the_public_entry_refuses_every_action_at_every_height() {
    let mut w = World::new();
    let reading = w.celsius("-3.0", START);
    let id = || "x".to_string();
    let actions = [
        CoverAction::Offer { terms: frost() },
        CoverAction::Withdraw { cover_id: id() },
        CoverAction::Accept { cover_id: id() },
        CoverAction::Report {
            cover_id: id(),
            reading,
        },
        CoverAction::Close { cover_id: id() },
    ];
    let before = w.ledger.clone();
    for height in [0, 1, 70_000, u64::MAX] {
        for action in &actions {
            let view = CoverView {
                chain_id: "888",
                network_id: "testnet",
                height,
                block_time: T0,
                parse_options: WeatherPayloadParseOptions::default(),
                facts: &w.chain,
            };
            assert_eq!(
                w.book.apply(&mut w.ledger, &seller(), action, &view),
                Err(CoverError::Inactive)
            );
        }
    }
    assert_eq!((w.book, w.ledger), (WeatherCoverBook::default(), before));
}
