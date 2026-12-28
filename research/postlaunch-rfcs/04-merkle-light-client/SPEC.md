# RFC-04: Trustless Header + Merkle-Proof Light-Client Verifier

- **Tracks:** [`wrfcoin/core4#359`](https://github.com/wrfcoin/core4/issues/359)
- **Existing `core4` alignment:** `da/src/light_client.rs` & `shared-protocol/src/blockchain/light_header.rs` (`LightHeader`), `shared-protocol/src/consensus/producer_set.rs`.
- **Scope:** Post-launch client trustlessness milestone (closes two explicit gaps noted in `da/src/light_client.rs`: live `bft_finality_v1` certificate verification + safe epoch transitions + Merkle account/reward proofs).

## Problem

Desktop, Mobile, and Web currently rely on REST endpoints (like `/api/blockchain/status` or `/accounts/:addr`) to display `bftFinalizedHeight`, balances, and weather rewards. Even a compromised or buggy API node could return fabricated numbers unless the client verifies cryptographic proofs against a finalized header.

## Design

### 1. Anchored Checkpoint (Weak Subjectivity)
Client starts from one pinned, operator-verified checkpoint:
- `chain_id` (`"111"` or `"888"`), `height`, `header_hash`, `state_root`, `producer_set_epoch`, `producer_set_hash`, and `members`.

### 2. Header + Finality Certificate Verification
Every next header `(h = prev.height + 1)` is accepted **only if**:
1. `header.chain_id == pinned.chain_id`
2. `header.prev_block_hash == prev.header_hash`
3. `header.height == prev.height + 1`
4. `recompute_header_hash(header) == header.header_hash`
5. `finality_cert` carries at least `quorum(active_set) = floor(2n / 3) + 1` **distinct** valid votes over `(height, header_hash)` from members of the **currently active** producer set (note: in real Ed25519 production, each vote verifies over `"wrfcoin.bft_vote.v1|" || chain_id || height || header_hash`).
6. **Authenticated rotation (closes `da/src/light_client.rs` TODO):** if a header commits a `ProducerSetChange`, it is accepted **only** if `epoch == active.epoch + 1`, `effective_height > header.height`, and the **prior** quorum finalized that header.

### 3. Canonical Merkle State Proofs (Balances & Rewards)
- Leaves: `SHA-256("wrfcoin.state_leaf.v1|" || key_len || key || value_len || value)`
- Internal nodes (sorted pair, second-preimage resistant):
  `SHA-256("wrfcoin.merkle_node.v1|" || min(L, R) || max(L, R))`
- A client checks `verify_merkle_proof(state_root, key, value, proof)` locally in **O(log N)** (~10–20 hashes, < 1 KiB payload) and refuses any balance/reward reply that does not prove out against the **BFT-finalized** `state_root`!

### 4. Artifacts
- [`light_client_proto.py`](light_client_proto.py): pure stdlib verifier + Merkle tree/proof generator + golden vector exporter.
- [`test_light_client.py`](test_light_client.py): tamper/forgery/rotation/cross-chain rejection tests.
- [`light_client_ref.rs`](light_client_ref.rs): pure `std` Rust reference matching `golden-light-client-v1.json` bit-for-bit.
