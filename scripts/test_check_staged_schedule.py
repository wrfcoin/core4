"""Mutation controls for the non-deployable station schedule example."""

import copy
from pathlib import Path
import sys
import unittest
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_staged_schedule as check


class Schedule(unittest.TestCase):
    def setUp(self):
        self.source = check.source()
        self.packet = check.read(check.FIXTURE)
        self.heights = check.check(self.packet, self.source)

    def refuse(self, old, new, why):
        changed = copy.deepcopy(self.packet)
        fields = changed["entries"]
        fields[fields.index(old)] = new
        with self.assertRaisesRegex(ValueError, why):
            check.check(changed, self.source)

    def test_each_source_digest_rejects_drift(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for name in check.SOURCES:
                target = root / "shared-protocol" / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes((check.ROOT / "shared-protocol" / name).read_bytes())
            self.assertEqual(check.source(root), self.source)
            for name in check.SOURCES:
                target = root / "shared-protocol" / name
                original = target.read_bytes()
                target.write_bytes(original + b"\n")
                with self.assertRaisesRegex(ValueError, "review source drift"):
                    check.source(root)
                target.write_bytes(original)

    def test_exact_delta(self):
        self.assertEqual(
            {n: h for n, h in self.heights.items() if h != 2},
            {"device_submission_limit": 2002, "late_data_pay": 4002},
        )
        self.assertEqual(self.heights["station_submitter_key"], 2)
        self.assertEqual(len(self.heights), 27)

    def test_effective_vs_scheduled(self):
        original = dict.fromkeys(self.source, 2)
        for h in range(1, 4004):
            self.assertEqual(check.flags(original, h), (h >= 2, h >= 2, h >= 2002, h >= 2))
            self.assertEqual(
                check.flags(self.heights, h), (h >= 2, h >= 2002, h >= 2002, h >= 4002)
            )

    def test_short_device_window(self):
        self.refuse("2002:device_submission_limit", "2001:device_submission_limit", "device lead")

    def test_short_pay_window(self):
        self.refuse("4002:late_data_pay", "4001:late_data_pay", "late pay lead")

    def test_valid_but_different_lead(self):
        self.refuse("4002:late_data_pay", "4003:late_data_pay", "unexpected activation")

    def test_unchanged_members(self):
        self.refuse("2:node_share_settlement", "3:node_share_settlement", "unexpected activation")
        self.refuse("2:station_submitter_key", "3:station_submitter_key", "device lead")

    def test_duplicate_even_across_heights(self):
        self.refuse("2:station_registrar_key", "30:station_submitter_key", "duplicate")
        with self.assertRaises(ValueError):
            check.unique([("entries", []), ("entries", [])])

    def test_invalid_shapes(self):
        for name in ("02:node_share_settlement", "-1:node_share_settlement", "2:unknown", True):
            self.refuse("2:node_share_settlement", name, "entry format|roster")
        self.refuse("0:v2", "0:v1", "version")
        self.packet["entries"].pop()
        with self.assertRaisesRegex(ValueError, "count"):
            check.check(self.packet, self.source)

    def test_fee_pair(self):
        for feature in check.DEFERRED:
            self.refuse("2:station_registrar_key", "2:" + feature, "deferred")
        self.packet["entries"].extend("2:" + f for f in check.DEFERRED)
        with self.assertRaisesRegex(ValueError, "count"):
            check.check(self.packet, self.source)

    def test_identity_and_scope(self):
        for key, value in [
            ("purpose", "live"),
            ("source_commit", "0" * 40),
            ("chain_id", 111),
            ("network_id", "testnet"),
            ("deferred", []),
        ]:
            with self.assertRaises(ValueError):
                check.check(dict(self.packet, **{key: value}), self.source)

    def test_order(self):
        entries = self.packet["entries"]
        entries[1], entries[2] = entries[2], entries[1]
        with self.assertRaisesRegex(ValueError, "order"):
            check.check(self.packet, self.source)


if __name__ == "__main__":
    unittest.main()
