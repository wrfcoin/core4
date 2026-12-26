import unittest

from das_proto import (
    SampleOutcome,
    choose_indices,
    commit_chunks,
    detection_confidence,
    encode_with_xor_parity,
    reconstruct_single_missing,
    sample_availability,
)


class TestDasGridArchives(unittest.TestCase):
    def test_parity_recovery_and_confidence_math(self) -> None:
        raw = [b"tile-nw-wind", b"tile-ne-temp", b"tile-sw-pres", b"tile-se-dewp"]
        ext = encode_with_xor_parity(raw)
        self.assertEqual(len(ext), 5)
        damaged = [ext[0], None, ext[2], ext[3], ext[4]]
        self.assertEqual(reconstruct_single_missing(damaged), ext[1])
        self.assertGreater(detection_confidence(0.5, 16), 0.9999)

    def test_choose_indices_uses_node_secret_and_rejects_short(self) -> None:
        root = b"\xaa" * 32
        with self.assertRaises(ValueError):
            choose_indices(b"short", 10, root, 4, 16)
        a = choose_indices(b"A" * 16, 10, root, 4, 16)
        b = choose_indices(b"B" * 16, 10, root, 4, 16)
        self.assertNotEqual(a, b)

    def test_three_valued_sampling_outcomes(self) -> None:
        chunks = encode_with_xor_parity([b"c0", b"c1", b"c2", b"c3"])
        comm = commit_chunks(chunks)
        indices = [0, 2]

        # Honest peers -> AVAILABLE
        ok_resp = [{i: chunks[i] for i in indices}, {i: chunks[i] for i in indices}]
        self.assertEqual(sample_availability(comm, indices, ok_resp), SampleOutcome.AVAILABLE)

        # Two distinct authenticated peers report missing/corrupt chunk 2 -> UNAVAILABLE
        bad_resp = [{0: chunks[0], 2: None}, {0: chunks[0], 2: b"corrupt!"}]
        self.assertEqual(
            sample_availability(comm, indices, bad_resp, distinct_peers_required=2, peer_ids=["peer-a", "peer-b"]),
            SampleOutcome.UNAVAILABLE,
        )
        # Without authenticated peer_ids, even distinct bad payloads stay INCONCLUSIVE (never fake corroboration).
        self.assertEqual(
            sample_availability(comm, indices, bad_resp, distinct_peers_required=2),
            SampleOutcome.INCONCLUSIVE,
        )
        # Same peer_id twice stays INCONCLUSIVE.
        self.assertEqual(
            sample_availability(comm, indices, bad_resp, distinct_peers_required=2, peer_ids=["peer-a", "peer-a"]),
            SampleOutcome.INCONCLUSIVE,
        )

        # Timeout (key omitted) -> INCONCLUSIVE (never false withholding!)
        timeout_resp = [{0: chunks[0]}, {0: chunks[0]}]
        self.assertEqual(sample_availability(comm, indices, timeout_resp, distinct_peers_required=2), SampleOutcome.INCONCLUSIVE)


if __name__ == "__main__":
    unittest.main()
