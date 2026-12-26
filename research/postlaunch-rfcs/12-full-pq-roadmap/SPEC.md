# RFC-12: End-to-End Post-Quantum Migration Blueprint

- **Tracks:** [`wrfcoin/core4#372`](https://github.com/wrfcoin/core4/issues/372)
- **Existing `core4` foundation:** `shared-protocol/src/crypto/agility.rs`, `privacy/src/ml_dsa.rs` (portable `libcrux-ml-dsa = "=0.0.12"`), `shared-protocol/src/accounts/tagged_key.rs`, `crypto_agility_v1`, `pq_hybrid_sig_v1`.
- **Goal:** Move honestly from *"opt-in hybrid PQ account signing"* to **end-to-end post-quantum** across all 6 layers without breaking existing genesis/replay pins.

## The 6 Layers

| # | Layer | Current | Target PQ State | Key Design Rule |
|---:|---|---|---|---|
| 1 | Block producers, BFT votes & governance | Raw 32-byte Ed25519 | `HybridEd25519MlDsa87` (`0x11`) + optional `HybridEd25519SlhDsa192s` (`0x14`) root backup | `bft_runtime.rs` enables `HybridCompositeSigner`; `producer_set_v2` & `block_producer_auth_v2` carry `TaggedPublicKey`. |
| 2 | User wallets & station owners | Opt-in `TaggedKeyUpgrade`; station-owner actions blocked post-upgrade | Station-owner actions accept `tagged_key_auth`; hybrid `0x10` default for new accounts | Check `AuthorizationRule::TaggedKey` across every station-owner handler before flipping default. |
| 3 | Desktop client | Classical only | `pqHybrid.ts` wire parity (`0x10`/`0x11`) + portable signing & upgrade UX | Matches backend `tagged-key-contract.js` and `core4` `tagged_key.rs` byte-for-byte. |
| 4 | P2P & encrypted payloads (HNDL) | Noise X25519 + Ristretto ECDH | Hybrid `X25519 + ML-KEM-768` (FIPS 203) KEM combiner | `SHA3-256("wrfcoin.hybrid_kem.v1|" \|\| le_u64(32) \|\| ss_x25519 \|\| le_u64(32) \|\| ss_mlkem768 \|\| le_u64(32) \|\| ct_x25519 \|\| le_u64(1088) \|\| ct_mlkem768)`; every component is length-prefixed with an 8-byte little-endian unsigned length (`struct.pack("<Q", len(part))`). Reject any other component size. Secure if *either* stays unbroken. |
| 5 | `privacy/` & `zk-circuits/` | Ristretto ECC + `ark-bn254` Groth16 (single-party setup) | Hash-based / lattice commitments & STARKs before mainnet activation | Policy gate refuses labeling ECC/BN254 as PQ-safe. |
| 6 | Unscheduled `agility.rs` suites | `0x12`, `0x13`, `0x14`, `0x20` return `SuiteNotActiveYet` | Benchmarked verify-unit budgets + staged activation | `0x14` (SLH-DSA) gives hash-based defense-in-depth if lattice assumptions weaken. |

## Prototype
- [`pq_roadmap_proto.py`](pq_roadmap_proto.py) + [`test_pq_roadmap.py`](test_pq_roadmap.py)
