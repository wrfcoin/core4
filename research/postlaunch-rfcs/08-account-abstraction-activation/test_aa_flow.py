import unittest

from aa_flow import SessionScope, SmartAccount


class TestAccountAbstractionFlow(unittest.TestCase):
    def setUp(self) -> None:
        self.acct = SmartAccount(
            account_id="wrf1alice",
            owner_key="owner-ed25519",
            guardians=frozenset({"g1", "g2", "g3"}),
            guardian_threshold=2,
            timelock_blocks=100,
            cooldown_blocks=50,
        )

    def test_session_key_is_deny_by_default_and_scoped(self) -> None:
        empty = SessionScope(frozenset(), frozenset({"forecast"}), 0, 1000, 0, 0)
        self.acct.register_session("owner-ed25519", "bad", empty)
        with self.assertRaises(PermissionError):
            self.acct.use_session("bad", "submit_forecast", "forecast", 0, height=10)

        scope = SessionScope(
            allowed_methods=frozenset({"submit_forecast"}),
            allowed_targets=frozenset({"forecast_pool"}),
            valid_from=10,
            valid_until=100,
            max_value_per_use=0,
            max_total_value=0,
            max_uses=2,
        )
        self.acct.register_session("owner-ed25519", "rig-1", scope)
        # Cannot drain wallet!
        with self.assertRaises(PermissionError):
            self.acct.use_session("rig-1", "transfer", "forecast_pool", 1, height=15)
        # Cannot self-revoke or register new key!
        with self.assertRaises(PermissionError):
            self.acct.revoke_session("rig-1", "rig-1")
        # Valid forecast submissions succeed up to max_uses
        self.acct.use_session("rig-1", "submit_forecast", "forecast_pool", 0, height=15)
        self.acct.use_session("rig-1", "submit_forecast", "forecast_pool", 0, height=16)
        with self.assertRaises(PermissionError):
            self.acct.use_session("rig-1", "submit_forecast", "forecast_pool", 0, height=17)

    def test_revocation_and_passkey_coexist(self) -> None:
        self.acct.register_passkey("owner-ed25519", "passkey-phone")
        scope = SessionScope(frozenset({"submit_obs"}), frozenset({"station"}), 0, 500, 0, 0)
        self.acct.register_session("passkey-phone", "st-1", scope)
        self.acct.revoke_session("owner-ed25519", "st-1")
        with self.assertRaises(PermissionError):
            self.acct.use_session("st-1", "submit_obs", "station", 0, height=5)

    def test_social_recovery_timelock_cancel_and_policy_guard(self) -> None:
        digest = self.acct.initiate_recovery("g1", "new-owner", height=100)
        with self.assertRaises(ValueError):
            self.acct.approve_recovery("g1", digest, height=101)  # duplicate guardian
        self.acct.approve_recovery("g2", digest, height=105)
        # Blocked by in-flight policy change
        self.acct.pending_policy_change = True
        with self.assertRaises(ValueError):
            self.acct.execute_recovery(height=300)
        self.acct.pending_policy_change = False
        # Owner cancels unconditionally during timelock
        self.acct.cancel_recovery("owner-ed25519", height=120)
        # Cooldown blocks immediate griefing
        with self.assertRaises(ValueError):
            self.acct.initiate_recovery("g1", "attacker", height=150)
        # After cooldown, legitimate recovery executes post-timelock
        d2 = self.acct.initiate_recovery("g1", "recovered-key", height=170)
        self.acct.approve_recovery("g2", d2, height=171)
        with self.assertRaises(ValueError):
            self.acct.execute_recovery(height=270)
        self.assertEqual(self.acct.execute_recovery(height=271), "recovered-key")


if __name__ == "__main__":
    unittest.main()
