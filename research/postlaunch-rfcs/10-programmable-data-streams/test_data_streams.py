import unittest

from data_streams import DataStreamHub, ParametricTrigger


class TestProgrammableDataStreams(unittest.TestCase):
    def test_pull_revenue_split_and_staleness_guard(self) -> None:
        hub = DataStreamHub()
        hub.register_feed("sp-wind-500", price_per_pull=1_000, max_staleness_secs=600)
        hub.deposit("energy-desk", 2_500)
        hub.publish_attested("sp-wind-500", value=2_150, obs_utc=10_000, now_utc=10_050)

        r = hub.pull("energy-desk", "sp-wind-500", now_utc=10_200)
        self.assertEqual((r.contributor_share, r.attester_share, r.producer_share, r.burned_share), (700, 150, 100, 50))
        self.assertEqual(hub.credits["energy-desk"], 1_500)
        self.assertEqual(hub.burned_total, 50)
        # Future observation refuses paid pull
        with self.assertRaises(ValueError):
            hub.pull("energy-desk", "sp-wind-500", now_utc=9_999)
        # Stale observation refuses paid pull (no charging consumer for bad data!)
        with self.assertRaises(ValueError):
            hub.pull("energy-desk", "sp-wind-500", now_utc=10_601)
        self.assertEqual(hub.credits["energy-desk"], 1_500)

    def test_parametric_insurance_push_trigger_fires_once(self) -> None:
        hub = DataStreamHub()
        hub.register_feed("kdfw-gust", price_per_pull=100)
        # Unfunded sponsor must be rejected
        with self.assertRaises(ValueError):
            hub.register_trigger(
                ParametricTrigger("pol-1", "kdfw-gust", threshold=2_500, beneficiary="farm-a", escrow_amount=50_000),
                sponsor="insurer",
            )
        hub.deposit("insurer", 50_000)
        hub.register_trigger(
            ParametricTrigger("pol-1", "kdfw-gust", threshold=2_500, beneficiary="farm-a", escrow_amount=50_000),
            sponsor="insurer",
        )
        self.assertEqual(hub.credits["insurer"], 0)
        # Duplicate trigger_id cannot overwrite funded obligation
        with self.assertRaises(ValueError):
            hub.register_trigger(
                ParametricTrigger("pol-1", "kdfw-gust", threshold=1, beneficiary="eve", escrow_amount=1),
                sponsor="insurer",
            )
        self.assertEqual(hub.publish_attested("kdfw-gust", 2_100, obs_utc=100, now_utc=110), [])
        fired = hub.publish_attested("kdfw-gust", 2_600, obs_utc=200, now_utc=210)
        self.assertEqual(len(fired), 1)
        self.assertEqual(hub.payouts["farm-a"], 50_000)
        # Second storm reading does NOT double-pay policy
        self.assertEqual(hub.publish_attested("kdfw-gust", 3_000, obs_utc=300, now_utc=310), [])
        self.assertEqual(hub.payouts["farm-a"], 50_000)

    @unittest.expectedFailure
    def test_trigger_must_remain_pending_before_dispute_window_closes(self) -> None:
        # RFC-10 SPEC.md requires an attested reading to pass both freshness AND
        # dispute delay before settlement. Current prototype pays immediately at
        # obs_utc == now_utc with no pending state or dispute-close event.
        hub = DataStreamHub()
        hub.register_feed("s1", price_per_pull=10, max_staleness_secs=600)
        hub.deposit("sponsor", 10)
        hub.register_trigger(
            ParametricTrigger("t1", "s1", threshold=100, beneficiary="b1", escrow_amount=10),
            sponsor="sponsor",
        )
        hub.publish_attested("s1", value=100, obs_utc=1_000, now_utc=1_000)
        self.assertEqual(hub.payouts.get("b1", 0), 0)
        self.assertFalse(hub.triggers["t1"].settled)

    def test_equal_timestamp_replay_is_idempotent_and_conflict_preserves_first(self) -> None:
        # 152: identical retry has no second effect; conflict raises and preserves first record.
        hub = DataStreamHub()
        hub.register_feed("s-eq", price_per_pull=100, max_staleness_secs=600)
        hub.deposit("sp", 100)
        hub.register_trigger(
            ParametricTrigger("t-eq", "s-eq", threshold=100, beneficiary="b1", escrow_amount=100),
            sponsor="sp",
        )
        first = hub.publish_attested("s-eq", value=150, obs_utc=1_000, now_utc=1_010)
        self.assertEqual(len(first), 1)
        self.assertEqual(hub.payouts, {"b1": 100})
        retry_same = hub.publish_attested("s-eq", value=150, obs_utc=1_000, now_utc=1_020)
        self.assertEqual(retry_same, [])
        self.assertEqual(hub.payouts, {"b1": 100})
        with self.assertRaisesRegex(ValueError, "conflicting observation"):
            hub.publish_attested("s-eq", value=200, obs_utc=1_000, now_utc=1_020)
        self.assertEqual(hub.feeds["s-eq"].latest_value, 150)
        self.assertEqual(hub.payouts, {"b1": 100})

    def test_multi_trigger_settlement_failure_rolls_back_atomically_and_retry_pays_once(self) -> None:
        # 154: fault injected on second trigger must leave first trigger, payouts, feed, and events untouched.
        hub = DataStreamHub()
        hub.register_feed("s-multi", price_per_pull=100, max_staleness_secs=600)
        hub.deposit("sp", 200)
        hub.register_trigger(
            ParametricTrigger("t1", "s-multi", threshold=100, beneficiary="b1", escrow_amount=100),
            sponsor="sp",
        )
        hub.register_trigger(
            ParametricTrigger("t2", "s-multi", threshold=100, beneficiary="b2", escrow_amount=100),
            sponsor="sp",
        )
        hub.triggers["t2"].escrow_amount = -1  # type: ignore[assignment]
        with self.assertRaisesRegex(ValueError, "invalid escrow_amount"):
            hub.publish_attested("s-multi", value=150, obs_utc=1_000, now_utc=1_010)
        self.assertFalse(hub.triggers["t1"].settled)
        self.assertFalse(hub.triggers["t2"].settled)
        self.assertEqual(hub.payouts, {})
        self.assertEqual(hub.events, [])
        self.assertIsNone(hub.feeds["s-multi"].latest_obs_utc)

        hub.triggers["t2"].escrow_amount = 100
        fired = hub.publish_attested("s-multi", value=150, obs_utc=1_000, now_utc=1_010)
        self.assertEqual(len(fired), 2)
        self.assertTrue(hub.triggers["t1"].settled)
        self.assertTrue(hub.triggers["t2"].settled)
        self.assertEqual(hub.payouts, {"b1": 100, "b2": 100})

    def test_feed_reregistration_refused_while_escrow_is_pending(self) -> None:
        # 155: pending trigger escrow blocks silent price/staleness replacement of an existing feed.
        hub = DataStreamHub()
        hub.register_feed("s-lock", price_per_pull=100, max_staleness_secs=600)
        hub.deposit("sp", 500)
        hub.register_trigger(
            ParametricTrigger("t-lock", "s-lock", threshold=100, beneficiary="b1", escrow_amount=200),
            sponsor="sp",
        )
        with self.assertRaisesRegex(ValueError, "unsettled escrow"):
            hub.register_feed("s-lock", price_per_pull=9_999, max_staleness_secs=1)
        self.assertEqual(hub.feeds["s-lock"].price_per_pull, 100)
        self.assertEqual(hub.feeds["s-lock"].max_staleness_secs, 600)
        self.assertEqual(hub.credits["sp"], 300)
        self.assertEqual(hub.payouts, {})

    def test_retroactive_trigger_registration_does_not_pay_past_obs_until_replayed(self) -> None:
        # 153 Evidence: registering after a qualifying observation does not pay automatically,
        # and replaying the same timestamp is an idempotent no-op returning [].
        hub = DataStreamHub()
        hub.register_feed("s-retro", price_per_pull=100, max_staleness_secs=600)
        hub.publish_attested("s-retro", value=200, obs_utc=1_000, now_utc=1_010)
        hub.deposit("sp", 50)
        hub.register_trigger(
            ParametricTrigger("t-retro", "s-retro", threshold=100, beneficiary="b1", escrow_amount=50),
            sponsor="sp",
        )
        self.assertFalse(hub.triggers["t-retro"].settled)
        self.assertEqual(hub.payouts, {})
        self.assertEqual(hub.publish_attested("s-retro", value=200, obs_utc=1_000, now_utc=1_020), [])
        self.assertFalse(hub.triggers["t-retro"].settled)
        self.assertEqual(hub.payouts, {})

    def test_zero_timestamp_conflict_and_strict_escrow_registration(self) -> None:
        hub = DataStreamHub()
        hub.register_feed("s-zero", price_per_pull=10, max_staleness_secs=600)
        hub.deposit("sp", 100)
        for bad_escrow in (True, 1.5, 0, -5):
            with self.assertRaisesRegex(ValueError, "positive integer"):
                hub.register_trigger(
                    ParametricTrigger("t-bad", "s-zero", threshold=10, beneficiary="b1", escrow_amount=bad_escrow),  # type: ignore[arg-type]
                    sponsor="sp",
                )
        self.assertEqual(hub.credits["sp"], 100)

        hub.register_trigger(
            ParametricTrigger("t-z", "s-zero", threshold=10, beneficiary="b1", escrow_amount=10),
            sponsor="sp",
        )
        self.assertEqual(hub.publish_attested("s-zero", value=5, obs_utc=0, now_utc=1), [])
        with self.assertRaisesRegex(ValueError, "conflicting observation"):
            hub.publish_attested("s-zero", value=15, obs_utc=0, now_utc=1)
        self.assertEqual(hub.feeds["s-zero"].latest_value, 5)
        self.assertFalse(hub.triggers["t-z"].settled)
        self.assertEqual(hub.payouts, {})


if __name__ == "__main__":
    unittest.main()
