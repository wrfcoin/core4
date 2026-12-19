//! Mainnet-only, in base units. A node hold is authorization, not a mint.
use super::proof_of_publishing::{MAX_SUPPLY, compute_target_block_time};
use crate::blockchain::state::State;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recycling {
    pub reissued: u128,
    pub held_tail: u128,
    pub tail_left: u128,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Supply {
    pub minted: u128,
    pub burned: u128,
    pub in_existence: u128,
    pub never_issued: u128,
    pub reissuable: u128,
}

impl Recycling {
    pub fn supply(self, minted: u128, burned: u128, held: u128) -> Option<Supply> {
        let first = minted.checked_sub(self.reissued)?;
        let in_existence = minted.checked_sub(burned)?;
        let never_issued = MAX_SUPPLY.checked_sub(first)?.checked_sub(held.checked_sub(self.held_tail)?)?;
        let reissuable = burned.checked_sub(self.reissued)?.checked_sub(self.held_tail)?;
        if self.tail_left > reissuable { return None; }
        Some(Supply { minted, burned, in_existence, never_issued, reissuable })
    }

    /// Attribute realized payments to the tail allowance first. Unused
    /// allowance expires at the next opening, without consuming any burn.
    pub(crate) fn pay(&mut self, amount: u128) -> Option<()> {
        let tail = amount.min(self.tail_left);
        self.reissued = self.reissued.checked_add(tail)?;
        self.tail_left -= tail;
        Some(())
    }

    /// Aggregate node holds are fungible. Redeem tail holds first, then
    /// release unclaimed authorization, including an empty epoch at close.
    pub(crate) fn settle(&mut self, new_hold: u128, paid: u128, outstanding: u128) -> Option<()> {
        let redeemed = paid.min(self.held_tail);
        self.reissued = self.reissued.checked_add(redeemed)?;
        let tail = new_hold.min(self.tail_left);
        self.held_tail = (self.held_tail - redeemed).checked_add(tail)?.min(outstanding);
        self.tail_left -= tail;
        Some(())
    }
}

/// Numerator <= 2.1e15 * 1,753,200 * 14,400 < 2^86.
pub fn budgets(height: u64, first: u128, reserve: u128) -> (u128, u128) {
    let rate = |n: u128| n.min(MAX_SUPPLY) * 1_753_200 * u128::from(compute_target_block_time(height))
        / (21_000_000 * 31_557_600u128);
    (rate(first), rate(reserve))
}

impl State {
    pub fn mainnet_supply(&self) -> Option<Supply> {
        let config = self.genesis_emission_config.as_ref()?;
        if !config.uses_headroom() || self.supply_genesis != 0 || !self.supply_baseline_initialized {
            return None;
        }
        config.policy.as_ref()?.recycling?.supply(
            self.supply_authorized_minting, self.supply_authorized_burning, self.outstanding_node_reserves(),
        )
    }

    pub(crate) fn recycling_mut(&mut self) -> Option<&mut Recycling> {
        self.genesis_emission_config.as_mut()?.policy.as_mut()?.recycling.as_mut()
    }

    pub(crate) fn funding(&self) -> (u128, u128) {
        self.mainnet_supply().map_or((0, 0), |s| (s.never_issued, s.reissuable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn random_burn_issue_and_hold_sequences(
            actions in prop::collection::vec((any::<u64>(), any::<u64>(), any::<bool>()), 1..160)
        ) {
            let mut book = Recycling::default();
            let (mut minted, mut burned, mut held) = (MAX_SUPPLY / 2, 0u128, 0u128);
            for (i, (debit, credit, hold)) in actions.into_iter().enumerate() {
                let parent = book.supply(minted, burned, held).unwrap();
                let (base, tail) = budgets(i as u64 + 1, parent.never_issued, parent.reissuable);
                prop_assert_eq!(tail, parent.reissuable / 26_250);
                prop_assert_eq!(base, parent.never_issued / 26_250);
                book.tail_left = tail;
                let amount = u128::from(credit) % (base + tail + 1);
                let prior = book.reissued;
                let old_tail_hold = book.held_tail;
                if hold {
                    held += amount;
                    book.settle(amount, 0, held).unwrap();
                    prop_assert_eq!(book.held_tail - old_tail_hold, tail.min(amount));
                } else {
                    book.pay(amount).unwrap();
                    prop_assert_eq!(book.reissued - prior, tail.min(amount));
                    let paid = held / 2;
                    book.settle(0, paid, 0).unwrap();
                    minted += amount + paid;
                    held = 0;
                }
                prop_assert!(book.reissued - prior <= parent.reissuable + old_tail_hold);
                prop_assert!(book.reissued + book.held_tail <= burned);
                burned += u128::from(debit) % (minted - burned + 1);
                let now = book.supply(minted, burned, held).unwrap();
                prop_assert_eq!(now.in_existence, minted - burned);
                prop_assert_eq!(now.in_existence + held + now.never_issued + now.reissuable, MAX_SUPPLY);
            }
        }
    }

    #[test]
    fn zero_burn_and_fee_switch_at_the_cap() {
        let mut book = Recycling::default();
        let fee = u128::from(super::super::transfer_fee::TRANSFER_FEE_V1_BASE_UNITS);
        for n in [0, 1, 5, 6] {
            let s = book.supply(MAX_SUPPLY, n * fee, 0).unwrap();
            let (base, tail) = budgets(2, s.never_issued, s.reissuable);
            assert_eq!((base, tail), (0, u128::from(n == 6)));
        }
        book.tail_left = 1;
        book.pay(1).unwrap();
        assert_eq!(book.supply(MAX_SUPPLY + 1, 6 * fee, 0).unwrap().reissuable, 29_999);
        assert!(book.supply(MAX_SUPPLY + 2, 6 * fee, 0).is_none());
        assert!(book.supply(MAX_SUPPLY + 1, 0, 0).is_none());
    }
}

// Cross-implementation comparison of an offline policy proposal. No change
// to block validation, voting, activation, payout, or the order of issuance.
#[cfg(test)]
mod forecast_capacity_comparison {
    use super::*;
    use crate::consensus::proof_of_publishing::{EmissionPartition, EmissionRole};

    #[derive(Deserialize)]
    struct Case {
        height: u64,
        before: [u128; 7],
        share: u128,
        capacity: [u128; 2],
        split: [u128; 5],
        paid: [u128; 5],
        unused: u128,
        hold: u128,
        redeem: u128,
        release: u128,
        burn: u128,
        after: [u128; 7],
    }

    #[test]
    fn two_forecast_products_fit_one_contribution_slice_and_recycling_ledger() {
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../tests/common/forecast-capacity.json"
        )).unwrap();
        assert_eq!(cases.len(), 27);
        for c in cases {
            let [old, burns, held, reissued, held_tail, first, reserve] = c.before;
            let mut book = Recycling { reissued, held_tail, tail_left: 0 };
            let parent = book.supply(old, burns, held).unwrap();
            assert_eq!((parent.never_issued, parent.reissuable), (first, reserve));
            let (base, tail) = budgets(c.height, first, reserve);
            assert_eq!(c.capacity, [base, tail]);
            let cap = base + tail;
            let p = EmissionPartition::from_emission(cap, None);
            let denominator = p.slice(EmissionRole::Contribution);
            let a = p.slice(EmissionRole::Attester);
            let producer = p.slice(EmissionRole::Producer);
            let n = p.slice(EmissionRole::Node);
            assert_eq!(p.slice(EmissionRole::Faucet), 0);
            assert!((500..=6000).contains(&c.share));
            let f = (cap * c.share / 10_000).min(denominator);
            let station = denominator - f;
            assert_eq!(c.split, [station, f, a, producer, n]);
            let [observations, local, airports, attesters, producers] = c.paid;
            assert!(observations <= station && local + airports <= f && c.hold <= n);
            // B2 compares only observations to the ORIGINAL apportioned
            // contribution slice. Each case includes eligible attestations.
            assert_eq!(attesters, (a * observations).checked_div(denominator).unwrap_or(0));
            assert_eq!(producers, (producer * observations).checked_div(denominator).unwrap_or(0));
            let minted = c.paid.iter().sum::<u128>();
            assert_eq!(minted + c.hold + c.unused, cap);
            assert!(c.redeem + c.release <= held);
            let outstanding = held + c.hold - c.redeem - c.release;
            book.tail_left = tail;
            for amount in c.paid {
                book.pay(amount).unwrap();
            }
            book.settle(c.hold, c.redeem, outstanding).unwrap();
            let now = book.supply(old + minted + c.redeem, burns + c.burn, outstanding).unwrap();
            assert_eq!(c.after, [now.minted, now.burned, outstanding, book.reissued,
                book.held_tail, now.never_issued, now.reissuable], "height {}", c.height);
            assert_eq!(now.in_existence + outstanding + now.never_issued + now.reissuable, MAX_SUPPLY);
        }
    }
}
