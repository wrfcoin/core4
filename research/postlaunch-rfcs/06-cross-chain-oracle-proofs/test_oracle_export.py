import hashlib
import hmac
import json
import unittest

from oracle_export import (
    ExternalChainOracleVerifier,
    OracleExportBundle,
    build_proof,
    bundle_digest,
)


class TestCrossChainOracleProofs(unittest.TestCase):
    def setUp(self) -> None:
        self.committee = {"v1": "k1", "v2": "k2", "v3": "k3", "v4": "k4"}
        self.payload = json.dumps({"wind_cm_s": 2450, "gust_cm_s": 3100, "temp_c_x100": 1820}, sort_keys=True)
        self.items = {
            "obs:kdfw:1797724800": self.payload,
            "obs:kokc:1797724800": json.dumps({"wind_cm_s": 1200}, sort_keys=True),
        }
        self.root, self.sibs = build_proof(self.items, "obs:kdfw:1797724800")

    def _make_bundle(self, chain: str = "111", obs_utc: int = 10_000, voters: list[str] | None = None, payload: str | None = None) -> OracleExportBundle:
        voters = voters if voters is not None else ["v1", "v2", "v3"]
        d = bundle_digest(chain, 500, self.root.hex(), "obs:kdfw:1797724800", obs_utc)
        sigs = {v: hmac.new(self.committee[v].encode(), d, hashlib.sha256).hexdigest() for v in voters}
        return OracleExportBundle(
            source_chain_id=chain,
            height=500,
            state_root=self.root.hex(),
            key="obs:kdfw:1797724800",
            payload_json=self.payload if payload is None else payload,
            obs_utc=obs_utc,
            siblings_hex=tuple(s.hex() for s in self.sibs),
            quorum_sigs=sigs,
        )

    def test_accepts_valid_bundle_and_blocks_replay(self) -> None:
        ver = ExternalChainOracleVerifier("111", self.committee, max_age_secs=3600)
        b = self._make_bundle()
        fact = ver.verify_and_consume(b, now_utc=10_300)
        self.assertEqual(fact["wind_cm_s"], 2450)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(b, now_utc=10_301)

    def test_rejects_testnet_spoof_stale_short_quorum_and_tampered_value(self) -> None:
        ver = ExternalChainOracleVerifier("111", self.committee, max_age_secs=3600)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(chain="888"), now_utc=10_100)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(obs_utc=1_000), now_utc=10_100)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(voters=["v1", "v2"]), now_utc=10_100)
        with self.assertRaises(ValueError):
            tampered = json.dumps({"wind_cm_s": 9999}, sort_keys=True)
            ver.verify_and_consume(self._make_bundle(payload=tampered), now_utc=10_100)


if __name__ == "__main__":
    unittest.main()
