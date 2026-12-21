import unittest

from wvm_host_proto import (
    AttestedObs,
    ChainWorld,
    HostTrap,
    OutOfFuel,
    ReentrancyBlocked,
    WvmHostContext,
    execute_atomic,
    parametric_wind_policy,
)


class TestWvmHostFunctions(unittest.TestCase):
    def setUp(self) -> None:
        self.world = ChainWorld(
            height=500,
            balances={"policy-1": 10_000, "farmer": 0},
            observations={"kdfw": AttestedObs("kdfw", height=495, wind_cm_s=2_600, temp_c_x100=1_900)},
        )

    def test_parametric_policy_pays_once_with_exact_fuel(self) -> None:
        ok, res, fuel = execute_atomic(
            self.world,
            "policy-1",
            1_000,
            lambda ctx: parametric_wind_policy(ctx, "kdfw", 2_500, "farmer", 5_000),
        )
        self.assertTrue(ok)
        self.assertEqual(res, "PAID")
        self.assertEqual(fuel, 20 + 100 + 50 + 80)  # get + read_obs + put + transfer
        self.assertEqual(self.world.balances["farmer"], 5_000)

        # Second call cannot double-pay.
        ok2, res2, _ = execute_atomic(
            self.world,
            "policy-1",
            1_000,
            lambda ctx: parametric_wind_policy(ctx, "kdfw", 2_500, "farmer", 5_000),
        )
        self.assertTrue(ok2)
        self.assertEqual(res2, "ALREADY_PAID")
        self.assertEqual(self.world.balances["farmer"], 5_000)

    def test_out_of_fuel_rolls_back_storage_and_escrow_atomically(self) -> None:
        ok, err, _ = execute_atomic(
            self.world,
            "policy-1",
            200,  # enough for get(20) + obs(100) + put(50) = 170, NOT transfer(80) -> 250!
            lambda ctx: parametric_wind_policy(ctx, "kdfw", 2_500, "farmer", 5_000),
        )
        self.assertFalse(ok)
        self.assertIsInstance(err, OutOfFuel)
        self.assertIsNone(self.world.storage.get(("policy-1", "paid")))
        self.assertEqual(self.world.balances["policy-1"], 10_000)
        self.assertEqual(self.world.balances["farmer"], 0)

    def test_reentrancy_blocked_and_stale_obs_rejected(self) -> None:
        def attacker(ctx: WvmHostContext) -> None:
            ctx.enter("policy-1")  # re-enter self!

        ok, err, _ = execute_atomic(self.world, "policy-1", 500, attacker)
        self.assertFalse(ok)
        self.assertIsInstance(err, ReentrancyBlocked)

        # Stale observation (> max_age_blocks) traps cleanly.
        self.world.height = 600
        ok2, err2, _ = execute_atomic(
            self.world,
            "policy-1",
            500,
            lambda ctx: parametric_wind_policy(ctx, "kdfw", 2_500, "farmer", 5_000, max_age_blocks=10),
        )
        self.assertFalse(ok2)
        self.assertIsInstance(err2, HostTrap)

    def test_native_crps_and_pq_fuel_pricing(self) -> None:
        def call(ctx: WvmHostContext) -> tuple[int, int]:
            score = ctx.score_crps_i128(1_500, 1_200, 1_500, 1_800)
            slh_cost = ctx.charge_pq_verify(0x14)
            return score, slh_cost

        ok, res, fuel = execute_atomic(self.world, "policy-1", 25_000, call)
        self.assertTrue(ok)
        self.assertEqual(res, (200_000, 20_100))
        self.assertEqual(fuel, 40 + 20_100)


if __name__ == "__main__":
    unittest.main()
