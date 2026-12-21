import json
import pathlib
import unittest

from light_client_proto import (
    CanonicalMerkleTree,
    CommitteeEpoch,
    HeaderPacket,
    LightClientVerifier,
    demo_sig,
    export_golden_vectors,
    verify_merkle_proof,
    vote_digest,
)


def sign_header(hdr: HeaderPacket, committee: CommitteeEpoch, voters: list[str]) -> tuple[HeaderPacket, str]:
    hh = hdr.compute_hash()
    vd = vote_digest(hdr.chain_id, hdr.height, hh)
    votes = {pid: demo_sig(committee.members[pid], vd) for pid in voters}
    signed = HeaderPacket(
        chain_id=hdr.chain_id,
        height=hdr.height,
        prev_block_hash=hdr.prev_block_hash,
        state_root=hdr.state_root,
        votes=votes,
        next_committee=hdr.next_committee,
    )
    return signed, hh


class TestMerkleLightClient(unittest.TestCase):
    def setUp(self) -> None:
        self.c0 = CommitteeEpoch(0, 0, {"p1": "s1", "p2": "s2", "p3": "s3", "p4": "s4"})
        self.genesis_hash = "11" * 32
        self.state = {
            "acct:alice": "12500000000",
            "acct:bob": "420000000",
            "reward:station-001:epoch-1": "87000000",
        }
        self.tree = CanonicalMerkleTree(self.state)
        self.client = LightClientVerifier(
            "111", 10, self.genesis_hash, self.tree.root.hex(), self.c0
        )

    def test_valid_header_quorum_and_merkle_proof(self) -> None:
        # 3 of 4 votes meets n=4 quorum
        hdr, hh = sign_header(
            HeaderPacket("111", 11, self.genesis_hash, self.tree.root.hex(), {}),
            self.c0,
            ["p1", "p2", "p3"],
        )
        self.client.verify_and_advance(hdr, hh)
        self.assertEqual(self.client.finalized_height, 11)

        proof_hex = [p.hex() for p in self.tree.proof("acct:alice")]
        self.assertTrue(self.client.verify_state_value("acct:alice", "12500000000", proof_hex))
        # Forged balance from lying API fails immediately
        self.assertFalse(self.client.verify_state_value("acct:alice", "99999999999", proof_hex))
        # Wrong key fails immediately
        self.assertFalse(self.client.verify_state_value("acct:bob", "12500000000", proof_hex))

    def test_rejects_short_quorum_wrong_chain_and_tampered_hash(self) -> None:
        bad_q, hh = sign_header(
            HeaderPacket("111", 11, self.genesis_hash, self.tree.root.hex(), {}),
            self.c0,
            ["p1", "p2"],  # only 2 < 3
        )
        with self.assertRaises(ValueError):
            self.client.verify_and_advance(bad_q, hh)

        wrong_chain, hh_c = sign_header(
            HeaderPacket("888", 11, self.genesis_hash, self.tree.root.hex(), {}),
            self.c0,
            ["p1", "p2", "p3"],
        )
        with self.assertRaises(ValueError):
            self.client.verify_and_advance(wrong_chain, hh_c)

        good, hh_g = sign_header(
            HeaderPacket("111", 11, self.genesis_hash, self.tree.root.hex(), {}),
            self.c0,
            ["p1", "p2", "p3"],
        )
        with self.assertRaises(ValueError):
            self.client.verify_and_advance(good, "22" * 32)

    def test_authenticated_committee_rotation(self) -> None:
        c1 = CommitteeEpoch(1, 12, {"p1": "s1", "p2": "s2", "p3": "s3", "p4": "s4", "p5": "s5"})
        h11, hh11 = sign_header(
            HeaderPacket("111", 11, self.genesis_hash, self.tree.root.hex(), {}, next_committee=c1),
            self.c0,
            ["p1", "p2", "p3"],
        )
        self.client.verify_and_advance(h11, hh11)

        # At height 12, c1 (n=5, quorum=4) is active; 3 votes must fail, 4 votes pass!
        h12_short, hh12s = sign_header(
            HeaderPacket("111", 12, hh11, self.tree.root.hex(), {}),
            c1,
            ["p1", "p2", "p3"],
        )
        with self.assertRaises(ValueError):
            self.client.verify_and_advance(h12_short, hh12s)

        h12_ok, hh12o = sign_header(
            HeaderPacket("111", 12, hh11, self.tree.root.hex(), {}),
            c1,
            ["p1", "p2", "p3", "p5"],
        )
        self.client.verify_and_advance(h12_ok, hh12o)
        self.assertEqual(self.client.finalized_height, 12)

    def _verify_golden_file(self, gpath: pathlib.Path) -> None:
        raw_bytes = gpath.read_bytes()
        data = json.loads(raw_bytes.decode("utf-8"))
        self.assertEqual(data["schema"], "wrfcoin-light-client-golden-v1")
        root = bytes.fromhex(data["state_root"])
        for case in data["proofs"]:
            got = verify_merkle_proof(
                root,
                case["key"],
                case["value"],
                [bytes.fromhex(s) for s in case["siblings"]],
            )
            self.assertEqual(got, case["expected_valid"])

    def test_golden_vectors_match(self) -> None:
        import tempfile

        gpath = pathlib.Path(__file__).with_name("golden-light-client-v1.json")
        original_bytes = gpath.read_bytes()
        checked_in = json.loads(original_bytes.decode("utf-8"))

        with tempfile.TemporaryDirectory() as tmp:
            exported = pathlib.Path(tmp) / "exported-golden.json"
            export_golden_vectors(exported)
            exported_bytes = exported.read_bytes()
            self.assertEqual(json.loads(exported_bytes.decode("utf-8")), checked_in)
            self.assertEqual(exported_bytes, original_bytes)

            # Synthetic corruption on a disposable copy MUST be detected.
            corrupt_path = pathlib.Path(tmp) / "corrupt-golden.json"
            corrupt_doc = json.loads(original_bytes.decode("utf-8"))
            corrupt_doc["proofs"][0]["expected_valid"] = False
            corrupt_path.write_text(json.dumps(corrupt_doc), encoding="utf-8")
            with self.assertRaises(AssertionError):
                self._verify_golden_file(corrupt_path)

            corrupt_bytes_path = pathlib.Path(tmp) / "corrupt-bytes.json"
            corrupt_bytes_path.write_bytes(b"CORRUPTED")
            with self.assertRaises(ValueError):
                self._verify_golden_file(corrupt_bytes_path)

        # Verify committed fixture directly and assert it stayed byte-identical.
        self._verify_golden_file(gpath)
        self.assertEqual(gpath.read_bytes(), original_bytes)

    def test_warp_snapshot_manifest_verification(self) -> None:
        import hashlib
        from warp_sync import WarpSnapshotManifest, verify_warp_snapshot

        chunks = [b"chunk-0", b"chunk-1"]
        manifest = WarpSnapshotManifest(
            chain_id="111",
            height=10,
            header_hash=self.genesis_hash,
            state_root=self.tree.root.hex(),
            chunk_hashes=tuple(hashlib.sha256(c).hexdigest() for c in chunks),
            created_at_utc=1_000,
        )
        self.assertTrue(
            verify_warp_snapshot(
                manifest, "111", 10, self.genesis_hash, self.tree.root.hex(), chunks, self.state, now_utc=2_000
            )
        )
        with self.assertRaises(ValueError):
            verify_warp_snapshot(
                manifest, "111", 10, self.genesis_hash, self.tree.root.hex(), [b"tampered", b"chunk-1"], self.state, now_utc=2_000
            )
        with self.assertRaises(ValueError):
            verify_warp_snapshot(
                manifest, "111", 10, self.genesis_hash, self.tree.root.hex(), chunks, self.state, now_utc=2_000_000
            )


if __name__ == "__main__":
    unittest.main()
