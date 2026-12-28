import unittest

from intents_batch import BASE_FEE_MIN, BatchLedger, IntentOrder, LocalFeeScheduler


class TestIntentsAndBatchPayments(unittest.TestCase):
    def test_three_lane_fee_isolation(self) -> None:
        sched = LocalFeeScheduler()
        for _ in range(15):
            sched.update({"transfer": 200, "station_data": 2_000, "forecast_commit": 1_500})
        self.assertEqual(sched.fees["transfer"], BASE_FEE_MIN)
        self.assertGreater(sched.fees["station_data"], BASE_FEE_MIN * 4)
        self.assertGreater(sched.fees["forecast_commit"], BASE_FEE_MIN * 4)

    def test_atomic_batch_conserves_value_blocks_replay_and_rolls_back(self) -> None:
        led = BatchLedger({"pool": 1_000})
        root = led.apply_atomic_batch("pool", [("st-1", 300), ("st-2", 200), ("fc-1", 500)], batch_nonce=1)
        self.assertEqual(len(root), 64)
        self.assertEqual(sum(led.balances.values()), 1_000)
        self.assertEqual(led.balances["pool"], 0)
        # Replaying same batch_nonce MUST be rejected.
        with self.assertRaisesRegex(ValueError, "replayed batch nonce"):
            led.apply_atomic_batch("pool", [("st-1", 1)], batch_nonce=1)

        # Malformed recipient / non-int amount / missing nonce MUST fail without mutating state.
        led2 = BatchLedger({"pool": 500})
        with self.assertRaises(ValueError):
            led2.apply_atomic_batch("pool", [("st-1", True)], batch_nonce=1)  # type: ignore[list-item]
        with self.assertRaises(ValueError):
            led2.apply_atomic_batch("pool", [(" st-1 ", 10)], batch_nonce=1)
        with self.assertRaises(ValueError):
            led2.apply_atomic_batch("pool", [("st-1", 300), ("st-2", 300)], batch_nonce=1)
        with self.assertRaises(ValueError):
            led2.apply_atomic_batch("pool", [("st-1", 10)], batch_nonce=None)  # type: ignore[arg-type]
        self.assertEqual(led2.balances, {"pool": 500})
        self.assertEqual(len(led2.used_batch_nonces), 0)

    def test_intent_enforces_min_receive_deadline_and_separate_nonce_space(self) -> None:
        led = BatchLedger({"alice": 100, "solver": 200})
        # Same numeric nonce 1 works independently for batch and intent namespaces.
        led.apply_atomic_batch("alice", [("solver", 10)], batch_nonce=1)
        order = IntentOrder("i1", "alice", 1, pay_amount=50, min_receive=48, deadline_height=100)
        with self.assertRaises(ValueError):
            led.fill_intent(order, "solver", actual_receive=47, height=90)
        with self.assertRaises(TimeoutError):
            led.fill_intent(order, "solver", actual_receive=49, height=101)
        led.fill_intent(order, "solver", actual_receive=49, height=95)
        self.assertEqual(led.balances["alice"], 89)
        with self.assertRaisesRegex(ValueError, "replayed intent nonce"):
            led.fill_intent(order, "solver", actual_receive=49, height=96)


if __name__ == "__main__":
    unittest.main()
