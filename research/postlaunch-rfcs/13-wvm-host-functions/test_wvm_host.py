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
            slh_cost = ctx.charge_pq_verify(0xF4)  # experimental pure SLH-DSA-192s
            return score, slh_cost

        ok, res, fuel = execute_atomic(self.world, "policy-1", 25_000, call)
        self.assertTrue(ok)
        self.assertEqual(res, (200_000, 20_100))
        self.assertEqual(fuel, 40 + 20_100)

        # Native hybrid tags (0x10, 0x11, 0x14) and unknown tags must be rejected
        # by pure WVM charge_pq_verify; pure tags (0x12, 0x13, 0xF4) match Rust.
        for tag, expected_cost in ((0x12, 600), (0x13, 900), (0xF4, 20_100)):
            ok_pure, cost, fuel_pure = execute_atomic(
                self.world, "policy-1", 25_000, lambda ctx, t=tag: ctx.charge_pq_verify(t)
            )
            self.assertTrue(ok_pure, msg=f"0x{tag:02x}")
            self.assertEqual((cost, fuel_pure), (expected_cost, expected_cost))
        for bad_tag in (0x10, 0x11, 0x14, 0x01, 0x99):
            ok_bad, err_bad, _ = execute_atomic(
                self.world, "policy-1", 25_000, lambda ctx, t=bad_tag: ctx.charge_pq_verify(t)
            )
            self.assertFalse(ok_bad, msg=f"0x{bad_tag:02x}")
            self.assertIsInstance(err_bad, HostTrap)

    def test_rejected_nested_reentrancy_preserves_parent_lock(self) -> None:
        shared: set[str] = set()

        def parent(ctx: WvmHostContext) -> str:
            ok1, err1, _ = execute_atomic(self.world, "policy-1", 100, lambda _: "bad", active_lock=shared)
            self.assertFalse(ok1)
            self.assertIsInstance(err1, ReentrancyBlocked)
            self.assertIn("policy-1", shared)  # parent lock MUST still be held!
            ok2, err2, _ = execute_atomic(self.world, "policy-1", 100, lambda _: "bad2", active_lock=shared)
            self.assertFalse(ok2)
            self.assertIsInstance(err2, ReentrancyBlocked)
            return "safe"

        ok, res, _ = execute_atomic(self.world, "policy-1", 500, parent, active_lock=shared)
        self.assertTrue(ok)
        self.assertEqual(res, "safe")
        self.assertNotIn("policy-1", shared)

    def test_self_transfer_traps_and_preserves_balances(self) -> None:
        # 161: matches Rust transfer_escrow self-transfer trap.
        before = dict(self.world.balances)
        ok, err, fuel = execute_atomic(
            self.world, "policy-1", 500, lambda ctx: ctx.transfer_escrow("policy-1", 100)
        )
        self.assertFalse(ok)
        self.assertIsInstance(err, HostTrap)
        self.assertIn("self-transfer", str(err))
        self.assertEqual(fuel, 80)
        self.assertEqual(self.world.balances, before)

    def test_score_crps_enforces_signed_64_bit_return_range(self) -> None:
        # 162: matches Rust i64::try_from(crps) boundary check.
        i64_max = (1 << 63) - 1
        # Choose d such that average pinball = (d*1000 + d*5000 + d*9000)//3 = d*5000.
        max_d = i64_max // 5_000
        ok_hi, val_hi, _ = execute_atomic(
            self.world, "policy-1", 500, lambda ctx: ctx.score_crps_i128(max_d, 0, 0, 0)
        )
        self.assertTrue(ok_hi)
        self.assertEqual(val_hi, max_d * 5_000)

        # First input pushing crps strictly beyond i64::MAX must trap.
        ok_ov, err_ov, _ = execute_atomic(
            self.world, "policy-1", 500, lambda ctx: ctx.score_crps_i128(max_d + 1, 0, 0, 0)
        )
        self.assertFalse(ok_ov)
        self.assertIsInstance(err_ov, HostTrap)
        self.assertIn("crps overflow", str(err_ov))


if __name__ == "__main__":
    unittest.main()
