import unittest

from pq_roadmap_proto import (
    CryptoSubsystemStatus,
    check_pq_claim,
    enforce_suite_policy,
    hybrid_kem_combine,
    validate_tagged_key_length,
)


class TestFullPqRoadmap(unittest.TestCase):
    def test_exact_agility_rs_wire_lengths(self) -> None:
        self.assertEqual(validate_tagged_key_length(bytes([0x10]) + b"\x01" * (32 + 1_952)), (0x10, "HybridEd25519MlDsa65"))
        self.assertEqual(validate_tagged_key_length(bytes([0x11]) + b"\x01" * (32 + 2_592)), (0x11, "HybridEd25519MlDsa87"))
        self.assertEqual(validate_tagged_key_length(bytes([0x14]) + b"\x01" * (32 + 48)), (0x14, "HybridEd25519SlhDsa192s"))
        with self.assertRaises(ValueError):
            validate_tagged_key_length(bytes([0x10]) + b"\x01" * 32)
        with self.assertRaises(ValueError):
            validate_tagged_key_length(bytes([0x00]) + b"\x01" * 32)

    def test_downgrade_prevention_and_conservative_root_suites(self) -> None:
        with self.assertRaises(PermissionError):
            enforce_suite_policy(0x01, "user", require_pq=True)
        with self.assertRaises(PermissionError):
            enforce_suite_policy(0x03, "user", require_pq=False)
        with self.assertRaises(PermissionError):
            enforce_suite_policy(0x10, "governance", require_pq=True)
        self.assertEqual(enforce_suite_policy(0x11, "governance", require_pq=True), "HybridEd25519MlDsa87")
        # Default active-only mode refuses planned-only producer suite 0x14; explicit include_planned=True allows it.
        with self.assertRaises(PermissionError):
            enforce_suite_policy(0x14, "producer", require_pq=True)
        self.assertEqual(
            enforce_suite_policy(0x14, "producer", require_pq=True, include_planned=True),
            "HybridEd25519SlhDsa192s",
        )

    def test_hybrid_kem_combiner_binds_both_secrets_and_ciphertexts(self) -> None:
        ct_x = b"\x11" * 32
        ct_x2 = b"\x12" * 32
        ct_m = b"\x22" * 1_088
        k1 = hybrid_kem_combine(b"\xaa" * 32, b"\xbb" * 32, ct_x, ct_m)
        # Changing either secret OR ciphertext changes the combined key
        self.assertNotEqual(k1, hybrid_kem_combine(b"\xac" * 32, b"\xbb" * 32, ct_x, ct_m))
        self.assertNotEqual(k1, hybrid_kem_combine(b"\xaa" * 32, b"\xbc" * 32, ct_x, ct_m))
        self.assertNotEqual(k1, hybrid_kem_combine(b"\xaa" * 32, b"\xbb" * 32, ct_x2, ct_m))
        with self.assertRaises(ValueError):
            hybrid_kem_combine(b"\xaa" * 32, b"\xbb" * 32, b"short", ct_m)
        with self.assertRaises(ValueError):
            hybrid_kem_combine(b"\xaa" * 32, b"\xbb" * 32, ct_x, b"short")
        self.assertEqual(len(k1), 32)

    def test_fully_pq_claim_guard_rejects_active_classical_subsystems(self) -> None:
        # Complete inventory with 1 active classical subsystem MUST fail active-classical check.
        current = (
            CryptoSubsystemStatus("hybrid_user_accounts", True, True),
            CryptoSubsystemStatus("station_owner_actions", True, True),
            CryptoSubsystemStatus("desktop_client", True, True),
            CryptoSubsystemStatus("producer_hybrid_mldsa87", False, True),
            CryptoSubsystemStatus("p2p_x25519_mlkem768", True, True),
            CryptoSubsystemStatus("privacy_zk_circuits", False, False),
        )
        with self.assertRaisesRegex(ValueError, "producer_hybrid_mldsa87"):
            check_pq_claim(current, require_fully_pq=True)

        # Complete inventory with ALL mandatory subsystems inactive MUST ALSO fail!
        all_inactive = tuple(
            CryptoSubsystemStatus(s.name, True, False) for s in current
        )
        with self.assertRaisesRegex(ValueError, "not active and quantum-safe"):
            check_pq_claim(all_inactive, require_fully_pq=True)

        migrated = (
            CryptoSubsystemStatus("hybrid_user_accounts", True, True),
            CryptoSubsystemStatus("station_owner_actions", True, True),
            CryptoSubsystemStatus("desktop_client", True, True),
            CryptoSubsystemStatus("producer_hybrid_mldsa87", True, True),
            CryptoSubsystemStatus("p2p_x25519_mlkem768", True, True),
            CryptoSubsystemStatus("privacy_zk_circuits", False, False),  # inactive!
        )
        self.assertTrue(check_pq_claim(migrated, require_fully_pq=True))
        # Incomplete non-empty inventory must still fail closed.
        with self.assertRaises(ValueError):
            check_pq_claim((CryptoSubsystemStatus("hybrid_user_accounts", True, True),), require_fully_pq=True)
        # Duplicate subsystem entries must fail closed.
        dup = migrated + (CryptoSubsystemStatus("hybrid_user_accounts", False, True),)
        with self.assertRaisesRegex(ValueError, "duplicate subsystem"):
            check_pq_claim(dup, require_fully_pq=True)

    def test_fully_pq_claim_requires_exact_booleans(self) -> None:
        names = (
            "hybrid_user_accounts",
            "station_owner_actions",
            "desktop_client",
            "producer_hybrid_mldsa87",
            "p2p_x25519_mlkem768",
            "privacy_zk_circuits",
        )
        # Valid six-row control passes.
        valid = tuple(CryptoSubsystemStatus(n, True, True) for n in names)
        self.assertTrue(check_pq_claim(valid, require_fully_pq=True))
        # Non-bool values in either status field must raise ValueError.
        for field in ("quantum_safe", "active_on_mainnet"):
            for bad in ("false", 0, 1, None):
                inv = tuple(
                    CryptoSubsystemStatus(
                        n,
                        bad if field == "quantum_safe" else True,  # type: ignore[arg-type]
                        bad if field == "active_on_mainnet" else True,  # type: ignore[arg-type]
                    )
                    for n in names
                )
                with self.assertRaisesRegex(ValueError, "exact booleans"):
                    check_pq_claim(inv, require_fully_pq=True)

    def test_variable_width_lengths_and_active_vs_planned_producer_roots(self) -> None:
        from pq_roadmap_proto import (
            ACTIVE_PRODUCER_ROOT_SUITES,
            PLANNED_PRODUCER_ROOT_SUITES,
            validate_tagged_signature_length,
        )

        # 168: match agility.rs ranges for 0x02, 0x03, and 0x20 including outside neighbors.
        self.assertEqual(validate_tagged_signature_length(bytes([0x02]) + b"\x01" * 64)[0], 0x02)
        self.assertEqual(validate_tagged_signature_length(bytes([0x02]) + b"\x01" * 72)[0], 0x02)
        with self.assertRaises(ValueError):
            validate_tagged_signature_length(bytes([0x02]) + b"\x01" * 63)
        with self.assertRaises(ValueError):
            validate_tagged_signature_length(bytes([0x02]) + b"\x01" * 73)

        self.assertEqual(validate_tagged_key_length(bytes([0x03]) + b"\x01" * 33)[0], 0x03)
        self.assertEqual(validate_tagged_key_length(bytes([0x03]) + b"\x01" * 65)[0], 0x03)
        with self.assertRaises(ValueError):
            validate_tagged_key_length(bytes([0x03]) + b"\x01" * 34)
        self.assertEqual(validate_tagged_signature_length(bytes([0x03]) + b"\x01" * 64)[0], 0x03)
        self.assertEqual(validate_tagged_signature_length(bytes([0x03]) + b"\x01" * 65)[0], 0x03)
        with self.assertRaises(ValueError):
            validate_tagged_signature_length(bytes([0x03]) + b"\x01" * 63)
        with self.assertRaises(ValueError):
            validate_tagged_signature_length(bytes([0x03]) + b"\x01" * 66)

        self.assertEqual(validate_tagged_signature_length(bytes([0x20]) + b"\x01" * (64 + 3_309))[0], 0x20)
        self.assertEqual(validate_tagged_signature_length(bytes([0x20]) + b"\x01" * (72 + 3_309))[0], 0x20)
        with self.assertRaises(ValueError):
            validate_tagged_signature_length(bytes([0x20]) + b"\x01" * (63 + 3_309))
        with self.assertRaises(ValueError):
            validate_tagged_signature_length(bytes([0x20]) + b"\x01" * (73 + 3_309))

        # 169: active producer root is 0x11 alone; planned suites cannot satisfy include_planned=False.
        self.assertEqual(ACTIVE_PRODUCER_ROOT_SUITES, frozenset({0x11}))
        self.assertEqual(PLANNED_PRODUCER_ROOT_SUITES, frozenset({0x13, 0x14}))
        self.assertEqual(
            enforce_suite_policy(0x11, "producer", require_pq=True, include_planned=False),
            "HybridEd25519MlDsa87",
        )
        for planned in (0x13, 0x14):
            with self.assertRaises(PermissionError):
                enforce_suite_policy(planned, "producer", require_pq=True, include_planned=False)


if __name__ == "__main__":
    unittest.main()
