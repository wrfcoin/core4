import unittest

from gov_multisig import (
    ActionKind,
    GovernancePolicy,
    ProposalStatus,
    TimelockedGovernance,
    compute_proposal_id,
)


class TestTimelockedGovernance(unittest.TestCase):
    def setUp(self) -> None:
        self.policy = GovernancePolicy(
            epoch=1,
            signers=frozenset({"s1", "s2", "s3"}),
            threshold=2,
            guardians=frozenset({"g1", "g2"}),
            veto_threshold=1,
            timelock_blocks=100,
            expiry_blocks=500,
        )
        self.gov = TimelockedGovernance("111", self.policy)

    def test_domain_separation_binds_chain_id(self) -> None:
        p1 = compute_proposal_id("111", 1, 1, ActionKind.SCHEDULE_EXTENSION, {"feature": "session_keys"})
        p2 = compute_proposal_id("888", 1, 1, ActionKind.SCHEDULE_EXTENSION, {"feature": "session_keys"})
        self.assertNotEqual(p1, p2)

    def test_2of3_queue_timelock_and_execute(self) -> None:
        prop = self.gov.propose(
            "s1", ActionKind.SCHEDULE_EXTENSION, {"feature": "session_keys", "height": 5000}, height=1000
        )
        self.assertEqual(prop.status, ProposalStatus.PENDING)

        with self.assertRaises(ValueError):
            self.gov.approve(prop.proposal_id, "s1", height=1001)  # duplicate signer
        with self.assertRaises(PermissionError):
            self.gov.approve(prop.proposal_id, "g1", height=1001)  # guardian cannot approve!

        self.assertEqual(self.gov.approve(prop.proposal_id, "s2", height=1010), ProposalStatus.QUEUED)
        self.assertEqual(self.gov.get_proposal(prop.proposal_id).eta_height, 1110)

        with self.assertRaises(ValueError):
            self.gov.execute(prop.proposal_id, height=1109)  # timelock not elapsed

        executed = self.gov.execute(prop.proposal_id, height=1110)
        self.assertEqual(executed.status, ProposalStatus.EXECUTED)

    def test_guardian_veto_cancels_queued_proposal(self) -> None:
        prop = self.gov.propose("s1", ActionKind.PARAMETER_UPDATE, {"k": "v"}, height=100)
        self.gov.approve(prop.proposal_id, "s2", height=101)
        self.assertEqual(self.gov.veto(prop.proposal_id, "g1"), ProposalStatus.CANCELLED)
        with self.assertRaises(ValueError):
            self.gov.execute(prop.proposal_id, height=300)

    def test_expiry_and_replay_rejection(self) -> None:
        prop = self.gov.propose("s1", ActionKind.PARAMETER_UPDATE, {"k": "v"}, height=100)
        self.gov.approve(prop.proposal_id, "s2", height=100)
        with self.assertRaises(TimeoutError):
            self.gov.execute(prop.proposal_id, height=701)  # > 100 + 100 + 500
        self.assertEqual(self.gov.get_proposal(prop.proposal_id).status, ProposalStatus.EXPIRED)
        with self.assertRaises(ValueError):
            self.gov.propose("s1", ActionKind.PARAMETER_UPDATE, {"k": "v2"}, height=702, nonce=1)

    def test_policy_rotation_invalidates_stale_pending_proposals(self) -> None:
        rot = self.gov.propose(
            "s1",
            ActionKind.ROTATE_GOV_POLICY,
            {
                "signers": ["s1", "s2", "s3", "s4", "s5"],
                "threshold": 3,
                "guardians": ["g1", "g2"],
                "veto_threshold": 2,
                "timelock_blocks": 200,
                "expiry_blocks": 600,
            },
            height=100,
        )
        stale = self.gov.propose("s1", ActionKind.PARAMETER_UPDATE, {"old": True}, height=101)
        self.gov.approve(rot.proposal_id, "s2", height=102)
        self.gov.approve(stale.proposal_id, "s2", height=102)
        self.gov.execute(rot.proposal_id, height=202)
        self.assertEqual(self.gov.policy.epoch, 2)
        self.assertEqual(self.gov.policy.threshold, 3)
        with self.assertRaises(ValueError):
            self.gov.execute(stale.proposal_id, height=202)

    def test_pause_cooldown_tracks_longer_timelock_after_rotation(self) -> None:
        # Initial timelock=100 (cooldown=200). Unilateral pause at 50 expires at 100.
        self.assertEqual(self.gov.emergency_pause("g1", height=50, duration_blocks=50, reason="init"), 100)
        # Rotate to timelock=200 (new cooldown MUST be 400 -> blocked until height 450).
        rot = self.gov.propose(
            "s1",
            ActionKind.ROTATE_GOV_POLICY,
            {
                "signers": ["s1", "s2", "s3"],
                "threshold": 2,
                "guardians": ["g1", "g2"],
                "veto_threshold": 1,
                "timelock_blocks": 200,
                "expiry_blocks": 600,
            },
            height=110,
        )
        self.gov.approve(rot.proposal_id, "s2", height=110)
        self.gov.execute(rot.proposal_id, height=210)
        self.assertEqual(self.gov.pause_cooldown_blocks, 400)
        # At height 300 (> old cooldown 250, < new cooldown 450), unilateral pause MUST fail.
        with self.assertRaises(PermissionError):
            self.gov.emergency_pause("g1", height=300, duration_blocks=50, reason="too soon")
        # At height 450, unilateral pause is permitted again.
        self.assertEqual(self.gov.emergency_pause("g1", height=450, duration_blocks=50, reason="allowed"), 500)

    def test_emergency_pause_auto_expires_and_requires_quorum_to_unpause(self) -> None:
        until = self.gov.emergency_pause("g1", height=500, duration_blocks=50, reason="paymaster anomaly")
        self.assertEqual(until, 550)
        # Repeated unilateral pause within cooldown must be refused!
        with self.assertRaises(PermissionError):
            self.gov.emergency_pause("g1", height=540, duration_blocks=50, reason="renew")
        # Extending with k-of-n signer quorum IS allowed.
        self.assertEqual(
            self.gov.emergency_pause("s1", height=540, duration_blocks=50, reason="quorum ext", co_signers={"s2"}),
            590,
        )
        self.assertTrue(self.gov.is_paused(589))
        self.assertFalse(self.gov.is_paused(590))  # auto-expires so it can't brick chain!
        with self.assertRaises(PermissionError):
            self.gov.unpause({"s1"})
        self.gov.unpause({"s1", "s2"})
        self.assertFalse(self.gov.is_paused(510))


if __name__ == "__main__":
    unittest.main()
