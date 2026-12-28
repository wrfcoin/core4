"""Synthetic, offline qualification examples."""
import unittest
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from measure_sync import measure


class Measurements(unittest.TestCase):
    def test_first_progress_is_not_catch_up(self):
        rows = [(0, 100, 108, 1), (5, 100, 108, 0), (20, 101, 108, 1),
                (60, 108, 110, 1), (90, 110, 110, 1), (120, 110, 111, 1)]
        result = measure(rows)
        self.assertEqual(result["applied_blocks_per_minute"], 5)
        self.assertEqual(result["first_advance_seconds"], 20)
        self.assertEqual(result["first_catch_up_seconds"], 90)
        self.assertFalse(result["caught_up_at_end"])

    def test_a_lost_target_or_zero_peers_cannot_prove_catch_up(self):
        result = measure([(0, 100, 108, 1), (30, 100, 100, 1), (60, 108, 108, 0)])
        self.assertEqual(result["first_advance_seconds"], 60)
        self.assertIsNone(result["first_catch_up_seconds"])
        self.assertFalse(result["caught_up_at_end"])

    def test_stall(self):
        result = measure([(0, 100, 108, 1), (1800, 100, 108, 2)])
        self.assertEqual(result["applied_blocks_per_minute"], 0)
        self.assertIsNone(result["first_advance_seconds"])
        self.assertIsNone(result["first_catch_up_seconds"])

    def test_refuse_invalid_windows(self):
        first = (0, 100, 108, 1)
        for rows in ([], [first], [first, first], [first, (1, 99, 108, 1)],
                     [first, (3, 101, 108, -1)], [(0, 100, 0, 0), (1, 101, 0, 0)]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                measure(rows)


if __name__ == "__main__":
    unittest.main()
