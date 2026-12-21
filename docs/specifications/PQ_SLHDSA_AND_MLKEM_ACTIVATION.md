# Post-Quantum Activation Spec: `ML-KEM-768`, `SLH-DSA-192s`, `p2p` Transport & Desktop Signing

- **Tracks:** [`wrfcoin/core4#372`](https://github.com/wrfcoin/core4/issues/372)
- **Status:** Specification & foundation modules (no new unvendored crates added yet; existing `111`/`888` consensus unchanged).

## 1. `HybridEd25519SlhDsa192s` (`0x14`) — Hash-Based Root Fallback
- **Why:** If lattice hardness assumptions behind ML-DSA ever weaken, stateless hash-based SLH-DSA (FIPS 205, SHA-256) protects root governance and block-producer keys.
- **Wire sizes (already defined in `agility.rs`):** pubkey `80` B (`32 + 48`), signature `16,288` B (`64 + 16,224` — ~4.9× `ML-DSA-65`).
- **Crate path:** pin a portable pure-Rust FIPS 205 implementation inside `wrfcoin-privacy` (keeps `wrfcoin-shared-protocol` dependency budget at 30).
- **Pricing / limit:** charge explicit high verify-unit cost in `verify_cost.rs` so `0x14` is restricted to infrequent root/governance/producer-set envelopes rather than everyday user transfers.

## 2. `ML-KEM-768` (FIPS 203) & `p2p` Transport Evaluation
- **Payload encryption (`privacy/src/hybrid_kem.rs`):** wire framing & combiner (`wrfcoin.hybrid_kem.v1|`) already implemented and tested using `sha3` + `chacha20poly1305`. Plugging in `libcrux-ml-kem` (exact version pin, portable backend) completes end-to-end PQ payload encryption with zero envelope format change.
- **P2P transport (`p2p/src/node.rs`):** libp2p's default `noise::Config` uses classical X25519 + Ed25519. Evaluate either:
  1. Upgrading to hybrid `X25519MLKEM768` TLS 1.3 (via `rustls` PQ provider) for peer transport, or
  2. Layering an explicit `HybridKemEnvelopeV1` session handshake on top of Noise until upstream `libp2p-noise` ships standardized hybrid KEM support.

## 3. Desktop Client Signing Architecture
- Rather than adding third-party JS ML-DSA packages, **route Desktop PQ signing through a Tauri Rust command reusing `wrfcoin-privacy::ml_dsa` (`libcrux-ml-dsa` portable)** — guaranteeing identical FIPS 204 behavior across `core4` and Desktop while keeping JS dependencies zero.
- Wire contract validation (`0x10`/`0x11` lengths, suite match, station-owner warning) is already staged in the Desktop client.

## 4. Non-PQ Quarantine Rule
- `privacy/` Pedersen/MLSAG (Ristretto) and `zk-circuits/` (`ark-bn254` Groth16, single-party setup) **must remain labeled non-PQ** until replaced by hash-based/lattice commitments and PQ-friendly proofs (e.g., STARKs).
