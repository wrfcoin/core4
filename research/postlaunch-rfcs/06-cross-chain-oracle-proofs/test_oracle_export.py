import hashlib
import hmac
import json
import unittest

from oracle_export import (
    ExternalChainOracleVerifier,
    FinalizedHeader,
    OracleExportBundle,
    build_proof,
    bundle_digest,
    committee_hash,
    header_digest,
)


class TestCrossChainOracleProofs(unittest.TestCase):
    def setUp(self) -> None:
        self.committee = {"v1": "k1", "v2": "k2", "v3": "k3", "v4": "k4"}
        self.payload = json.dumps(
            {"obs_utc": 10_000, "wind_cm_s": 2450, "gust_cm_s": 3100, "temp_c_x100": 1820},
            sort_keys=True,
        )
        self.items = {
            "obs:kdfw:1797724800": self.payload,
            "obs:kokc:1797724800": json.dumps({"obs_utc": 10_000, "wind_cm_s": 1200}, sort_keys=True),
        }
        self.root, self.sibs = build_proof(self.items, "obs:kdfw:1797724800")

    def _make_header(
        self,
        chain: str = "111",
        height: int = 500,
        epoch: int = 0,
        committee: dict[str, str] | None = None,
        next_committee: dict[str, str] | None = None,
        voters: list[str] | None = None,
    ) -> FinalizedHeader:
        comm = self.committee if committee is None else committee
        nxt = comm if next_committee is None else next_committee
        v = voters if voters is not None else ["v1", "v2", "v3"]
        nch = committee_hash(nxt)
        hd = header_digest(chain, height, epoch, self.root.hex(), nch)
        sigs = {vid: hmac.new(comm[vid].encode(), hd, hashlib.sha256).hexdigest() for vid in v if vid in comm}
        return FinalizedHeader(chain, height, epoch, self.root.hex(), nch, sigs)

    def _make_bundle(
        self,
        chain: str = "111",
        obs_utc: int = 10_000,
        voters: list[str] | None = None,
        payload: str | None = None,
        height: int = 500,
        epoch: int = 0,
        header: FinalizedHeader | None = None,
    ) -> OracleExportBundle:
        voters = voters if voters is not None else ["v1", "v2", "v3"]
        d = bundle_digest(chain, height, self.root.hex(), "obs:kdfw:1797724800", obs_utc)
        sigs = {v: hmac.new(self.committee[v].encode(), d, hashlib.sha256).hexdigest() for v in voters}
        hdr = header if header is not None else self._make_header(chain=chain, height=height, epoch=epoch, voters=voters)
        return OracleExportBundle(
            source_chain_id=chain,
            height=height,
            state_root=self.root.hex(),
            key="obs:kdfw:1797724800",
            payload_json=self.payload if payload is None else payload,
            obs_utc=obs_utc,
            siblings_hex=tuple(s.hex() for s in self.sibs),
            quorum_sigs=sigs,
            header=hdr,
        )

    def test_accepts_valid_bundle_and_blocks_replay(self) -> None:
        ver = ExternalChainOracleVerifier("111", self.committee, max_age_secs=3600)
        b = self._make_bundle()
        fact = ver.verify_and_consume(b, now_utc=10_300)
        self.assertEqual(fact["wind_cm_s"], 2450)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(b, now_utc=10_301)

    def test_epoch_rotation_after_consuming_handoff_height_and_history_bound(self) -> None:
        ver = ExternalChainOracleVerifier(
            "111", self.committee, max_age_secs=3600, last_finalized_height=100
        )
        # Historical bundle predating earliest trusted committee height MUST be rejected.
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(height=99, epoch=0), now_utc=10_100)

        # Consuming a valid bundle at handoff height 500 advances last_finalized_height to 500,
        # which MUST NOT deadlock advancing the epoch using that same authenticated handoff header.
        next_comm = {"v1": "nk1", "v2": "nk2", "v3": "nk3", "v4": "nk4"}
        handoff = self._make_header(height=500, epoch=0, next_committee=next_comm)
        ver.verify_and_consume(self._make_bundle(height=500, epoch=0, header=handoff), now_utc=10_100)
        self.assertEqual(ver.last_finalized_height, 500)
        ver.advance_epoch(handoff, next_comm)
        self.assertEqual(ver.epoch, 1)
        self.assertEqual(ver.last_transition_height, 500)

        # Duplicate equal-height transition must still be rejected.
        with self.assertRaises(ValueError):
            ver.advance_epoch(self._make_header(height=500, epoch=1, committee=next_comm), next_comm)
        # Old epoch 0 header at post-handoff height 501 must be rejected.
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(height=501, epoch=0), now_utc=10_100)

    def test_rejects_retroactive_handoff_and_conflicting_same_height_header(self) -> None:
        # Case A: consuming height 501 first MUST block installing a retroactive epoch handoff at 500.
        ver = ExternalChainOracleVerifier(
            "111", self.committee, max_age_secs=3600, last_finalized_height=100
        )
        ver.verify_and_consume(self._make_bundle(height=501, epoch=0), now_utc=10_100)
        next_comm = {"v1": "nk1", "v2": "nk2", "v3": "nk3", "v4": "nk4"}
        handoff_500 = self._make_header(height=500, epoch=0, next_committee=next_comm)
        with self.assertRaisesRegex(ValueError, "precedes accepted finality"):
            ver.advance_epoch(handoff_500, next_comm)

        # Case B: consuming height 500 with header A MUST reject conflicting handoff header B at height 500.
        ver2 = ExternalChainOracleVerifier(
            "111", self.committee, max_age_secs=3600, last_finalized_height=100
        )
        hdr_a = self._make_header(height=500, epoch=0, next_committee=self.committee)
        ver2.verify_and_consume(self._make_bundle(height=500, epoch=0, header=hdr_a), now_utc=10_100)
        with self.assertRaisesRegex(ValueError, "conflicts with previously accepted header"):
            ver2.advance_epoch(handoff_500, next_comm)

    def test_rejects_testnet_spoof_stale_short_quorum_and_tampered_value(self) -> None:
        ver = ExternalChainOracleVerifier("111", self.committee, max_age_secs=3600)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(chain="888"), now_utc=10_100)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(obs_utc=1_000), now_utc=10_100)
        with self.assertRaises(ValueError):
            ver.verify_and_consume(self._make_bundle(voters=["v1", "v2"]), now_utc=10_100)
        with self.assertRaises(ValueError):
            tampered = json.dumps({"obs_utc": 10_000, "wind_cm_s": 9999}, sort_keys=True)
            ver.verify_and_consume(self._make_bundle(payload=tampered), now_utc=10_100)
        # Missing finalized header rejected by default
        b_no_hdr = dataclasses_replace_none(self._make_bundle())
        with self.assertRaises(ValueError):
            ver.verify_and_consume(b_no_hdr, now_utc=10_100)


def dataclasses_replace_none(b: OracleExportBundle) -> OracleExportBundle:
    import dataclasses

    return dataclasses.replace(b, header=None)


if __name__ == "__main__":
    unittest.main()
