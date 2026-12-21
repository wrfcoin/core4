import unittest

from bft_rotation_sim import (
    BftClusterSim,
    ProducerSetChange,
    bft_f,
    bft_quorum,
    make_member,
)


class TestBftN4Rotation(unittest.TestCase):
    def test_quorum_thresholds(self) -> None:
        self.assertEqual((bft_f(3), bft_quorum(3)), (0, 3))
        self.assertEqual((bft_f(4), bft_quorum(4)), (1, 3))
        self.assertEqual((bft_f(5), bft_quorum(5)), (1, 4))
        self.assertEqual((bft_f(7), bft_quorum(7)), (2, 5))

    def test_canonical_hash_is_order_independent(self) -> None:
        a, b, c = make_member("p-a", 1), make_member("p-b", 2), make_member("p-c", 3)
        s1 = ProducerSetChange(0, 0, (c, a, b))
        s2 = ProducerSetChange(0, 0, (b, c, a))
        self.assertEqual(s1.producer_set_hash(), s2.producer_set_hash())

    def test_n3_stalls_on_reboot_but_n4_keeps_finalizing(self) -> None:
        p1, p2, p3, p4 = (make_member(f"p{i}", i) for i in range(1, 5))
        sim = BftClusterSim(ProducerSetChange(0, 0, (p1, p2, p3)))

        # n=3 with 1 node down -> stalls (2 < 3)
        ok, votes, need = sim.submit_votes(10, 0, "b10", ["p1", "p2"])
        self.assertFalse(ok)
        self.assertEqual((votes, need), (2, 3))
        self.assertEqual(sim.finalized_height, 0)

        # Schedule live rotation to n=4 effective at height 15 (carried at block 11)
        sim.schedule_change(ProducerSetChange(1, 15, (p1, p2, p3, p4)), carry_height=11)

        # Before effective height, still n=3
        self.assertEqual(len(sim.active_set(14).members), 3)
        # At effective height 15, n=4; dropping ANY single node keeps finality advancing!
        for dropped in ("p1", "p2", "p3", "p4"):
            h = 15 + int(dropped[1])
            voters = [m.producer_id for m in (p1, p2, p3, p4) if m.producer_id != dropped]
            ok, votes, need = sim.submit_votes(h, 0, f"b{h}", voters)
            self.assertTrue(ok)
            self.assertEqual((votes, need), (3, 3))
            self.assertEqual(sim.finalized_height, h)

    def test_rotate_n4_to_n7_and_key_rotation_keeps_payout(self) -> None:
        members4 = [make_member(f"p{i}", i) for i in range(1, 5)]
        sim = BftClusterSim(ProducerSetChange(0, 0, tuple(members4)))
        # Rotate p1's key without changing payout_address
        p1_old = members4[0]
        p1_new = type(p1_old)(
            producer_id=p1_old.producer_id,
            payout_address=p1_old.payout_address,
            public_key=make_member("p1", 999).public_key,
        )
        members7 = [p1_new] + members4[1:] + [make_member(f"p{i}", i) for i in range(5, 8)]
        sim.schedule_change(ProducerSetChange(1, 50, tuple(members7)), carry_height=10)
        self.assertEqual(sim.active_set(50).canonical_members()[0].payout_address, p1_old.payout_address)
        self.assertNotEqual(sim.active_set(50).canonical_members()[0].public_key, p1_old.public_key)
        # Two simultaneous faults tolerated under n=7
        ok, votes, need = sim.submit_votes(55, 0, "b55", ["p1", "p2", "p3", "p4", "p5"])
        self.assertTrue(ok)
        self.assertEqual((votes, need), (5, 5))

    def test_partition_never_double_finalizes_and_equivocation_jails(self) -> None:
        p = [make_member(f"p{i}", i) for i in range(1, 5)]
        sim = BftClusterSim(ProducerSetChange(0, 0, tuple(p)))
        # 2 vs 2 partition -> neither finalizes (safety preserved)
        self.assertEqual(sim.simulate_partition(20, 0, ["p1", "p2"], ["p3", "p4"]), (False, False))
        # p1 double-signs at height 21 -> detected & jailed
        sim.submit_votes(21, 0, "b21-A", ["p1", "p2"])
        sim.submit_votes(21, 0, "b21-B", ["p1", "p3", "p4"])
        self.assertEqual(len(sim.equivocations), 1)
        self.assertEqual(sim.equivocations[0].producer_id, "p1")
        self.assertIn("p1", sim.jailed)
        # Jailed p1's vote no longer counts toward quorum
        ok, votes, need = sim.submit_votes(22, 0, "b22", ["p1", "p2", "p3"])
        self.assertFalse(ok)
        self.assertEqual((votes, need), (2, 3))

    def test_validation_rejects_bad_changes(self) -> None:
        p1, p2 = make_member("p1", 1), make_member("p2", 2)
        sim = BftClusterSim(ProducerSetChange(0, 0, (p1, p2)))
        with self.assertRaises(ValueError):
            sim.schedule_change(ProducerSetChange(1, 10, (p1, p2)), carry_height=10)  # non-causal
        with self.assertRaises(ValueError):
            sim.schedule_change(ProducerSetChange(2, 20, (p1, p2)), carry_height=10)  # skipped epoch
        with self.assertRaises(ValueError):
            sim.schedule_change(ProducerSetChange(1, 20, (p1, p1)), carry_height=10)  # duplicate


if __name__ == "__main__":
    unittest.main()
