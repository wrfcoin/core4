import unittest

from fee_market_sim import (
    BASE_UNIT,
    DATA_LANE_MAX_UNITS,
    MIN_BASE_FEE,
    SUPPLY_CAP,
    TRANSFER_LANE_MAX_UNITS,
    FeeMarketSim,
    PaymasterPool,
    SupplyState,
    emission_rate,
)


class TestEip1559BurnToTail(unittest.TestCase):
    def test_exact_mainnet_emission_md_anchors(self) -> None:
        # At full headroom and height 1 (14400 s), first budget is exactly 800 WRF
        self.assertEqual(emission_rate(SUPPLY_CAP, 1), 800 * BASE_UNIT)
        # Per MAINNET_EMISSION.md: at half headroom and 600 s (height 25,000), 1,666,666,666 base units
        self.assertEqual(emission_rate(SUPPLY_CAP // 2, 25_000), 1_666_666_666)

    def test_weather_burst_does_not_spike_transfer_lane(self) -> None:
        sim = FeeMarketSim(SupplyState(minted=10_000 * BASE_UNIT))
        for h in range(1, 20):
            # Weather data lane saturated; transfer lane calm
            sim.step(h, transfer_units=100, data_units=DATA_LANE_MAX_UNITS, earned_reward_demand=0)
        self.assertEqual(sim.transfer_fee, MIN_BASE_FEE)
        self.assertGreater(sim.data_fee, MIN_BASE_FEE * 5)

    def test_transfer_spam_does_not_spike_weather_lane(self) -> None:
        sim = FeeMarketSim(SupplyState(minted=10_000 * BASE_UNIT))
        for h in range(1, 20):
            # Transfer lane saturated; weather data lane calm
            sim.step(h, transfer_units=TRANSFER_LANE_MAX_UNITS, data_units=200, earned_reward_demand=0)
        self.assertEqual(sim.data_fee, MIN_BASE_FEE)
        self.assertGreater(sim.transfer_fee, MIN_BASE_FEE * 5)

    def test_burn_recycles_into_tail_budget_first(self) -> None:
        # Almost all 21M issued; only burns fund ongoing rewards
        sim = FeeMarketSim(SupplyState(minted=SUPPLY_CAP - 1_000, burned=0))
        r1 = sim.step(1, transfer_units=1_000, data_units=0, earned_reward_demand=10_000)
        self.assertEqual(r1.tail_budget, 0)
        self.assertGreater(r1.burned_this_block, 0)
        # Next block sees non-zero burn_available and recycles tail first
        sim.supply.burned += 100 * BASE_UNIT
        r2 = sim.step(2, transfer_units=0, data_units=0, earned_reward_demand=100_000)
        self.assertGreater(r2.tail_budget, 0)
        self.assertGreater(r2.reissued_this_block, 0)
        self.assertEqual(r2.reissued_this_block, r2.minted_this_block)

    def test_paymaster_enforces_deposit_and_epoch_cap(self) -> None:
        sim = FeeMarketSim(SupplyState(minted=1_000 * BASE_UNIT))
        pm = PaymasterPool(deposit=50_000, max_per_epoch=1)
        r1 = sim.step(
            1,
            transfer_units=0,
            data_units=1_000,
            earned_reward_demand=0,
            paymaster=pm,
            sponsored_data_units=500,
        )
        # Sponsored 500 units accepted (500 * 10 = 5,000 deposit deducted)
        self.assertEqual(pm.deposit, 45_000)
        self.assertEqual(r1.burned_this_block, 10_000)
        # Second sponsored op in same epoch exceeds max_per_epoch -> dropped!
        r2 = sim.step(
            2,
            transfer_units=0,
            data_units=1_000,
            earned_reward_demand=0,
            paymaster=pm,
            sponsored_data_units=500,
        )
        self.assertEqual(pm.deposit, 45_000)
        self.assertEqual(r2.burned_this_block, 500 * r2.data_fee)


if __name__ == "__main__":
    unittest.main()
