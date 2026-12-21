import unittest

from staking_slashing import (
    MIN_SELF_BOND,
    UNBONDING_BLOCKS,
    StakingRegistry,
)


class TestPermissionlessStakingSlashing(unittest.TestCase):
    def test_committee_ranks_by_stake_and_respects_dual_role(self) -> None:
        reg = StakingRegistry(max_committee=2)
        v1 = reg.register("op-a", MIN_SELF_BOND, commission_bps=500, dual_role=True)
        reg.register("op-b", MIN_SELF_BOND * 3, commission_bps=500, dual_role=False)
        reg.register("op-c", MIN_SELF_BOND * 2, commission_bps=500, dual_role=True)
        v1.delegate("alice", 5_000)

        top2 = [v.operator_id for v in reg.select_committee(height=10)]
        self.assertEqual(top2, ["op-a", "op-b"])
        dual_only = [v.operator_id for v in reg.select_committee(height=10, dual_role_only=True)]
        self.assertEqual(dual_only, ["op-a", "op-c"])

    def test_reward_compounding_and_commission(self) -> None:
        reg = StakingRegistry()
        v = reg.register("op-1", 1_000, commission_bps=1_000)  # 10% commission
        v.delegate("alice", 1_000)
        comm = v.distribute_reward(1_000)
        self.assertEqual(comm, 100)
        # Remaining 900 splits equally (50/50 shares)
        self.assertEqual(v.stake_of("op-1"), 1_450)
        self.assertEqual(v.stake_of("alice"), 1_450)

    def test_unbonding_cannot_dodge_equivocation_slash(self) -> None:
        reg = StakingRegistry()
        v = reg.register("op-1", 2_000)
        v.delegate("bob", 2_000)
        shares_bob = v.shares_by_delegator["bob"]
        v.start_unbond("bob", shares_bob, height=10)
        # Cannot withdraw early
        self.assertEqual(v.claim_unbonded("bob", height=10 + UNBONDING_BLOCKS - 1), 0)
        # Equivocation during unbonding window slashes BOTH active stake and bob's unbonding!
        burned = reg.slash_operator("op-1", height=25, is_equivocation=True)
        self.assertEqual(burned, 200)  # 5% of 2,000 + 5% of 2,000
        self.assertEqual(reg.burned_from_slashing, 200)
        self.assertEqual(v.claim_unbonded("bob", height=10 + UNBONDING_BLOCKS), 1_900)
        # Jailed operator excluded from committee until cooldown ends
        self.assertEqual(reg.select_committee(height=25), [])
        self.assertEqual([x.operator_id for x in reg.select_committee(height=225)], ["op-1"])


if __name__ == "__main__":
    unittest.main()
