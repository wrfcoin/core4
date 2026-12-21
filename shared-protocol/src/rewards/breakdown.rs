use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::consensus::proof_of_publishing::PublishingRole;
use crate::rewards::config::BPS_SCALE;

/// Itemised breakdown of how a final reward was computed, including per-role
/// distribution and the individual adjustment factors applied.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewardBreakdown {
    /// The base emission amount before adjustments.
    pub base_emission: u64,

    /// Reward allocated to each publishing role (sums to `final_reward`).
    /// Uses BTreeMap for deterministic iteration order in consensus-critical paths.
    pub role_distribution: BTreeMap<PublishingRole, u64>,

    /// Region weight factor that was applied (BPS, 10_000 = 1.0x).
    pub region_factor_bps: u32,

    /// Accuracy adjustment factor that was applied (BPS, 10_000 = 1.0x).
    pub accuracy_factor_bps: u32,

    /// Reputation adjustment factor that was applied (BPS, 10_000 = 1.0x).
    pub reputation_factor_bps: u32,

    /// The final reward after all adjustments.
    pub final_reward: u64,
}

impl RewardBreakdown {
    /// Create a simple breakdown with all factors set to 10_000 BPS (1.0x neutral).
    pub fn simple(base_emission: u64, final_reward: u64) -> Self {
        Self {
            base_emission,
            role_distribution: BTreeMap::new(),
            region_factor_bps: BPS_SCALE,
            accuracy_factor_bps: BPS_SCALE,
            reputation_factor_bps: BPS_SCALE,
            final_reward,
        }
    }

    /// Distribute `final_reward` across publishing roles according to the
    /// given PPM (parts-per-million) map. Uses deterministic BTreeMap iteration
    /// order and pure integer arithmetic. The last role (by BTreeMap sort order)
    /// absorbs any rounding remainder so the distribution sums exactly to
    /// `final_reward`.
    pub fn distribute_roles(
        &mut self,
        role_percentages_ppm: &BTreeMap<PublishingRole, u32>,
    ) {
        self.role_distribution.clear();
        if role_percentages_ppm.is_empty() {
            return;
        }

        let ppm_total: u64 = role_percentages_ppm.values().map(|&p| p as u64).sum();
        if ppm_total == 0 {
            // Nonempty but all-zero weights: no valid divisor. Refuse by
            // leaving nothing allocated (same as an empty map); no payout
            // policy is invented for this case.
            return;
        }

        let mut distributed: u64 = 0;
        let last_idx = role_percentages_ppm.len() - 1;

        for (i, (&role, &ppm)) in role_percentages_ppm.iter().enumerate() {
            if i == last_idx {
                // Last role gets the remainder to avoid rounding drift.
                self.role_distribution
                    .insert(role, self.final_reward.saturating_sub(distributed));
            } else {
                // Wide intermediate: `reward * ppm` can exceed u64 for large
                // rewards. `ppm <= ppm_total`, so the quotient fits in u64.
                let Ok(share) = u64::try_from(
                    u128::from(self.final_reward) * u128::from(ppm) / u128::from(ppm_total),
                ) else {
                    self.role_distribution.clear();
                    return;
                };
                self.role_distribution.insert(role, share);
                distributed = distributed.saturating_add(share);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_breakdown_values() {
        let bd = RewardBreakdown::simple(500, 1000);
        assert_eq!(bd.base_emission, 500);
        assert_eq!(bd.final_reward, 1000);
        assert_eq!(bd.region_factor_bps, BPS_SCALE);
        assert_eq!(bd.accuracy_factor_bps, BPS_SCALE);
        assert_eq!(bd.reputation_factor_bps, BPS_SCALE);
        assert!(bd.role_distribution.is_empty());
    }

    #[test]
    fn distribute_roles_sums_correctly() {
        let mut bd = RewardBreakdown::simple(1000, 1000);
        let mut pcts = BTreeMap::new();
        pcts.insert(PublishingRole::Analyzer, 350_000u32);
        pcts.insert(PublishingRole::Collector, 300_000);
        pcts.insert(PublishingRole::Keeper, 250_000);
        pcts.insert(PublishingRole::Offsetter, 100_000);

        bd.distribute_roles(&pcts);

        let sum: u64 = bd.role_distribution.values().sum();
        assert_eq!(
            sum, 1000,
            "role distribution must sum to final_reward, got {sum}"
        );
        assert_eq!(bd.role_distribution.len(), 4);
    }

    /// Independent exact reference: floor(reward * ppm / total) per role in map
    /// order, with the last role taking the remainder.
    fn reference_split(reward: u64, ppm: &BTreeMap<PublishingRole, u32>) -> BTreeMap<PublishingRole, u64> {
        let total: u128 = ppm.values().map(|&p| u128::from(p)).sum();
        let last = ppm.len() - 1;
        let mut out = BTreeMap::new();
        let mut distributed: u128 = 0;
        for (i, (&role, &p)) in ppm.iter().enumerate() {
            if i == last {
                out.insert(role, (u128::from(reward) - distributed) as u64);
            } else {
                let share = u128::from(reward) * u128::from(p) / total;
                distributed += share;
                out.insert(role, share as u64);
            }
        }
        out
    }

    fn four_roles() -> BTreeMap<PublishingRole, u32> {
        let mut m = BTreeMap::new();
        m.insert(PublishingRole::Analyzer, 350_000u32);
        m.insert(PublishingRole::Collector, 300_000);
        m.insert(PublishingRole::Keeper, 250_000);
        m.insert(PublishingRole::Offsetter, 100_000);
        m
    }

    #[test]
    fn distribute_roles_matches_exact_reference_per_recipient_including_large_rewards() {
        let ppm = four_roles();
        // Values straddle the u64 product-overflow boundary (reward * 350_000 > u64::MAX
        // from about 5.3e13) up to the maximum representable reward.
        for reward in [
            0u64,
            1,
            3,
            999_999,
            1_000_000,
            20_000_000_000,
            u64::MAX / 350_000,
            u64::MAX / 350_000 + 1,
            1 << 62,
            u64::MAX - 1,
            u64::MAX,
        ] {
            let mut bd = RewardBreakdown::simple(0, reward);
            bd.distribute_roles(&ppm);
            assert_eq!(bd.role_distribution, reference_split(reward, &ppm), "reward {reward}");
            let sum: u128 = bd.role_distribution.values().map(|&v| u128::from(v)).sum();
            assert_eq!(sum, u128::from(reward), "total must be exact for {reward}");
        }
    }

    #[test]
    fn distribute_roles_zero_total_weights_allocate_nothing() {
        for zeros in [1usize, 2, 4] {
            let roles = [
                PublishingRole::Collector,
                PublishingRole::Analyzer,
                PublishingRole::Keeper,
                PublishingRole::Offsetter,
            ];
            let mut m = BTreeMap::new();
            for r in roles.iter().take(zeros) {
                m.insert(*r, 0u32);
            }
            let mut bd = RewardBreakdown::simple(0, 1_000);
            // pre-existing allocation must be cleared, not kept
            bd.role_distribution.insert(PublishingRole::Keeper, 5);
            bd.distribute_roles(&m);
            assert!(bd.role_distribution.is_empty(), "{zeros} zero weight(s)");
        }
    }

    #[test]
    fn distribute_roles_single_role_and_odd_remainder_are_unchanged() {
        let mut one = BTreeMap::new();
        one.insert(PublishingRole::Keeper, 1u32);
        let mut bd = RewardBreakdown::simple(0, 7);
        bd.distribute_roles(&one);
        assert_eq!(bd.role_distribution.get(&PublishingRole::Keeper), Some(&7));

        let mut two = BTreeMap::new();
        two.insert(PublishingRole::Collector, 1u32);
        two.insert(PublishingRole::Analyzer, 1);
        let mut bd = RewardBreakdown::simple(0, 7);
        bd.distribute_roles(&two);
        assert_eq!(bd.role_distribution, reference_split(7, &two));
        assert_eq!(bd.role_distribution.values().sum::<u64>(), 7);
    }
}
