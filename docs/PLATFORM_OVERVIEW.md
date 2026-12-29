# WRFCoin Platform Overview

**Last updated:** 2026-12-02
**Status:** Living document — single-page entry point for the WRFCoin platform. Sections say what
runs on the public testnet (chain 888) today; anything else is marked as roadmap.

---

## 1. What is WRFCoin?

WRFCoin is a weather-forecasting blockchain that pays contributors for environmental data
collection. The long-term goal is a decentralized substrate for climate intelligence — owned and
operated by the people who feed it data. Carbon-credit provenance, DeFi (AMM, lending) and other
items in this document are goals on the roadmap, not features of the running testnet.

The platform is a Rust Layer 1 (`core4`) surrounded by TypeScript backend services, a React
frontend, a mobile app, and an operations toolchain. A separate Solidity contracts repo exists but
its contracts are not deployed on testnet 888. See [`README.md`](../README.md) for the workspace
entry point and [`docs/README.md`](README.md) for the older feature index.

### Status on testnet 888 (as of 2026-12)

The node image for chain 888 is built with the `native-chain` Cargo features
`full-mining,p2p,hsm,upgrade-notice-fetch`. Code behind any other feature is not running there.

| Area | Status | Notes |
|------|--------|-------|
| Weather data submission and rewards | **Live** | Commit/reveal submissions, rewards in WRF |
| Consensus: proof-of-participation, three producers | **Live** | `pop_adapter` in `native-chain` |
| Ed25519 signing (transactions, blocks, producer and node keys) | **Live** | |
| HSM signing via PKCS#11 (EdDSA) | **Live** | `hsm` feature; operator opt-in |
| WebAuthn passkeys (ECDSA P-256) | **Live** | |
| P2P networking (libp2p) | **Live** | `p2p` feature |
| BFT finality gadget | Built but not enabled | Code and tests in `consensus-engines`; not attached to the node |
| ZK proofs (ark-groth16, BN254), confidential transfers | Built but not enabled | `zk` feature not in the 888 build; the default verifier rejects all proofs |
| Privacy, execution engine, EVM compatibility | Built but not enabled | `privacy`, `execution`, `evm_compatibility` features not in the 888 build |
| NFT mutation API | Built but not enabled | Off by default (`WRFCOIN_ENABLE_NFT_MUTATION_API`) |
| Layer 2 rollups | Roadmap | Types only in `shared-protocol/src/layer2`; batch submission is rejected without `zk` |
| Cross-chain bridges | Roadmap | Message types only; `/cross_chain` reports disabled; no bridge protocol integrations |
| Solidity contracts | Roadmap | In `wrfcoin/smart-contracts`; not deployed on 888 |
| DeFi (AMM, lending, derivatives, insurance) | Roadmap | Separate `defi-protocols` repo, not wired to the chain |
| Carbon credits | Roadmap | No carbon-credit logic in `core4` |
| Post-quantum cryptography | Built; opt-in | Opt-in hybrid Ed25519 + ML-DSA-65 (`pq_hybrid_sig_v1`) is implemented for eligible accounts (no live node bond, no registered weather station, not the proposed recipient of a pending station recovery) once enabled on chain. Upgraded wallets cannot receive stations under those rules; other roles can still use Ed25519. Chain 888 did not enable hybrid signing at genesis; not FIPS-validated or independently audited |
| Security certifications, third-party audit | Roadmap | No certifications held; audit planned before mainnet |

---

## 2. The problem WRFCoin solves

Weather and climate data has three structural problems that WRFCoin addresses simultaneously:

- **Centralization.** Authoritative weather data is locked inside national agencies (NOAA, ECMWF,
  Met Office, JMA) and a small number of commercial providers. Coverage is uneven, refresh
  cadences are political, and access pricing favors institutions over individuals. Anyone with a
  barometer, a GPS, an RTL-SDR, or a weather station can produce useful data — but today there
  is no global market for it.
- **Opaque models.** Modern numerical weather prediction (NWP) runs are reproducible in theory
  but rarely in practice — the input datasets, parameter choices, and post-processing steps are
  hidden behind agency walls. There is no audit trail showing _which inputs produced which
  forecast_, so consumers cannot verify accuracy or assign blame for errors.
- **Carbon-credit fraud.** Carbon-credit markets have repeatedly been embarrassed by
  double-counting, ghost projects, and unverifiable retirement claims. Without a cryptographic
  ledger that ties a credit to its measurement, its issuance, its trade history, and its
  retirement, the market cannot scale beyond voluntary buyers.

Today WRFCoin makes contribution _incentivizable_: contributors are paid in WRF on testnet 888.
Verifiable models (forecast inputs and computation proofs on-chain) and cryptographically tracked
carbon credits are roadmap goals, not running features.

---

## 3. Architecture

### 3.1 Four-tier model

WRFCoin layers concerns from raw sensor input up to user-facing applications. This is the target
design; see the status table in section 1 for what runs today. See
[`docs/architecture-overview.md`](architecture-overview.md) lines 13–34 for the design diagram.

| Tier | Responsibility | Components |
|------|----------------|------------|
| **Application** | Climate dApps, weather APIs, carbon markets, parametric insurance | Frontend, mobile, dApp ecosystem |
| **Node OS** | Container orchestration, AI/ML inference, ETL pipelines | Backend microservices, compute agent |
| **Layer 2** (roadmap) | Sequencer, fraud proofs, state manager, bridge protocol | Types only in `shared-protocol/src/layer2`; not running |
| **Layer 1** | Consensus, data-aware blocks, computational blocks, climate oracles | `core4/native-chain/`, `core4/shared-protocol/` |

### 3.2 Proof of Climate Computation (PoCC) — roadmap

A planned consensus design, not the consensus running on testnet 888 (see 3.3). Validators would
perform real environmental computations (NWP runs, risk assessments, air-quality forecasts) and
earn rewards proportional to **data quality** and **computational accuracy**, not raw hash rate.
PoCC is designed around two specialized block shapes:

- **Data-aware blocks** carry classified climate observations with quality scores and adaptive
  routing decisions.
- **Computational blocks** carry input data, computation results, and verification proofs for a
  weather model run.

See [`docs/architecture-overview.md`](architecture-overview.md) lines 36–86 for the full struct
definitions and supported computation types (WRF, ICON, GFS, carbon, sea-level, air-quality).

### 3.3 Consensus engines

Testnet 888 runs **proof of participation** (`pop_adapter` in `native-chain`) with three block
producers. A BFT finality gadget exists in `consensus-engines/src/selection/bft_finality.rs` and is
tested, but it is not attached to the node, so there is no BFT finality on 888 today.

`core4/consensus-engines/` also contains other engines (PoW, PoS, PoI, PoU, DPoS). They are not
used on testnet 888. See [`core4/CLAUDE.md`](../CLAUDE.md) for crate-level details.

### 3.4 Microservices and port map

The Node.js backend is organized as multiple services using the Strangler Fig pattern. This is the
design port map; not every service runs on testnet 888 (see
[`backend/README.md`](https://github.com/wrfcoin/backend) lines 20–31 and
[`docs/README.md`](README.md) lines 123–134):

| Port | Service | Purpose |
|------|---------|---------|
| 4000 | API Gateway | Primary entry point and request router |
| 4001 | Main API | Core blockchain, governance, mining logic |
| 3000 | Cross-Chain Bridge | Roadmap; no bridge runs on testnet 888 |
| 3002 | IoT Data Collector | Meshtastic and environmental sensor ingestion |
| 6000 | Compute Service | Decentralized compute contribution |
| 6001 | AI/ML Service | Forecasting and AI verification |
| 7000 | Storage Service | IPFS and decentralized storage adapters |
| 8000 | Governance | DAO voting and proposal management |
| 8080 | Weather Rewards | Reward calculation and distribution |
| 9001 | Node Discovery | P2P coordination |

PostgreSQL (5432) and Redis (6379) back the services with a consolidated 26-table schema.

### 3.5 Cross-chain bridges — roadmap

There is no bridge to any other chain today. `shared-protocol/src/cross_chain` holds message types
only, and the node's `/cross_chain` endpoint reports the feature as disabled. There is no Axelar,
LayerZero, Wormhole or IBC integration in `core4`. A bridge safety manager (`/bridge/safety/*`)
exists ahead of any bridge.

### 3.6 Repository layout

The platform is split across nine sibling repositories — see the workspace
[`CLAUDE.md`](../CONTRIBUTING.md) lines 22–37 for the canonical table. Headlines:

- **`core4/`** — Rust workspace (this repo): blockchain runtime, consensus, P2P (privacy and ZK
  code exist but are not in the testnet 888 build)
- **`frontend/`** — React 19 + TypeScript dashboard
- **`backend/`** — Node.js services
- **`smart-contracts/`** — Solidity contracts (DeFi, governance, NFT); not deployed on testnet 888
- **`infra/`** — Docker, Kubernetes, Terraform, monitoring, deployment scripts
- **`security-testing/`** — Rust attack-simulation and stress-testing suite
- **`mobile/`** — Flutter app (barometer, GPS, wallet)
- **`defi-protocols/`** — DeFi primitives (issue #370, in development)
- **`storage-providers/`** — IPFS / Filecoin / Arweave adapters (issue #371, in development)
- **`blockchain-core/`** — archived original Rust blockchain (frozen, reference only)

---

## 4. Security model

WRFCoin is a public testnet. It holds **no security or compliance certifications** and has **not
yet had a third-party security audit**; one is planned before mainnet (see
[`docs/security/AUDIT_RFP.md`](security/AUDIT_RFP.md)).

| Surface | Control |
|---------|---------|
| **Producer signing** | Ed25519. Optional PKCS#11 HSM signer (EdDSA) via the `hsm` feature, which is in the 888 build; operators opt in once a token (for example SoftHSM2 or a YubiKey) is provisioned. See [`security/HSM-SECURITY-GUIDE.md`](../security/HSM-SECURITY-GUIDE.md) and [`docs/operator/hsm-migration.md`](operator/hsm-migration.md). |
| **WebSocket access** | Identity-bound ACLs — the token store carries identity and not just role, so a compromised role token cannot impersonate another validator. |
| **Slashing** | On-chain slashing for double-sign and for sustained low-quality contribution streaks (issues #1393, #1425). |
| **Fast-sync trust** | Trusted snapshot signer allow-list for fast-sync clients (issues #1390, #1413) — clients only accept snapshots signed by a known producer. |
| **Cryptography (live on 888)** | Ed25519 for transactions, blocks, and producer and node keys; ECDSA P-256 for WebAuthn passkeys; a secp256k1 path; Blake3, SHA-256 and SHA-3 hashes; optional node storage encryption (ChaCha20-Poly1305); libp2p transport security. |
| **Cryptography (optional / not enabled at genesis on 888)** | ZK proofs (ark-groth16 over BN254) exist in `zk-circuits/` and `native-chain/src/zk_service.rs` but the `zk` feature is not in the 888 build. Opt-in hybrid Ed25519 + ML-DSA-65 (`pq_hybrid_sig_v1`) is implemented for eligible accounts (no live node bond, no registered weather station, not the proposed recipient of a pending station recovery) once enabled on chain; upgraded wallets cannot receive stations under those rules, and other roles can still use Ed25519. Chain 888 did not enable hybrid signing at genesis. |
| **Compliance** | No certifications (no SOC 2, ISO 27001, PCI-DSS or ISO 14064). A third-party security audit is planned before mainnet. |
| **Arithmetic and dependencies** | Overflow-safe checked math throughout; supply-chain dep hygiene via SBOM, sigstore, dependabot, and supply-chain-security workflow. |
| **Network** | TLS 1.3, DDoS mitigation, rate limiting, helmet middleware, JWT + MFA. |

For the comprehensive security model and HSM provider matrix, read
[`security/HSM-SECURITY-GUIDE.md`](../security/HSM-SECURITY-GUIDE.md) and the security guide in
[`docs/SECURITY.md`](SECURITY.md).

---

## 5. How users interact

WRFCoin has five distinct user roles, all served by the same protocol.

- **Weather data contributors** — install the mobile app or run a contributor node. The app
  collects barometer pressure and GPS readings in the background; a node can additionally feed in
  RTL-SDR captures of consumer weather-station broadcasts. Contributions follow a commit/reveal
  protocol so submissions cannot be front-run, and rewards land in the user's wallet on every
  block. See [`infra/testnet/GETTING_STARTED.md`](https://github.com/wrfcoin/infra/blob/main/testnet/GETTING_STARTED.md).
- **Block producers and node operators** — testnet 888 has three block producers running
  `wrfcoin-native-chain` with Ed25519 keys (HSM-backed via PKCS#11 where provisioned). Anyone can
  run a sync node: see
  [`infra/testnet/JOIN_TESTNET.md`](https://github.com/wrfcoin/infra/blob/main/testnet/JOIN_TESTNET.md).
- **DeFi users (roadmap)** — an AMM, yield farms, a carbon-credit marketplace and cross-chain
  bridges are planned. None of them run on testnet 888 today.
- **Governance participants** — DAO proposals and quadratic voting are fully on-chain. The
  governance service (port 8000) handles proposal lifecycle; the frontend handles voting UX.
- **Enterprises and developers** — climate APIs, GraphQL endpoints, the WRFCoin CLI, and
  [developer kits](https://github.com/wrfcoin/core4/blob/main/sdks/README.md) that you build from source. See
  [`backend/README.md`](https://github.com/wrfcoin/backend) lines 93–101 for the weather pipeline endpoints.

---

## 6. Why WRFCoin is useful

The combination — not any one piece — is what makes WRFCoin valuable.

A direct **financial incentive for high-quality environmental data** produces datasets that
agency-funded networks cannot match. NOAA's Cooperative Observer Program is ~8,700 stations
worldwide; a network that pays per quality-scored observation can plausibly grow an order of
magnitude larger and refresh an order of magnitude faster, especially in under-instrumented
regions of the global south.

The rest of this section describes goals, not running features. **On-chain provenance for carbon
credits** could address the double-counting fraud that has dogged voluntary carbon markets.
**Decentralized weather forecasts** with on-chain inputs and computation would be harder to
quietly alter than agency forecasts. And an **AMM** could let contributors turn their work into
liquid assets without institutional intermediaries. See
[`docs/wvm_18_month_roadmap.md`](wvm_18_month_roadmap.md) for the longer-term framing.

---

## 7. Roadmap

**Now (December 2026)** — the public testnet runs as chain 888 with three block producers and
proof-of-participation consensus. See the status table in section 1. Testnet 1 is archived in
`wrfcoin/blockchain-core/testnet-1-archive/` for historical record.

**Before mainnet (planned, not implemented yet)**

- Third-party security audit (see [`docs/security/AUDIT_RFP.md`](security/AUDIT_RFP.md)).
- Post-quantum signatures: opt-in hybrid Ed25519 + ML-DSA-65 (`pq_hybrid_sig_v1`) is
  implemented for eligible accounts once enabled on chain (see section 1). Chain-wide
  post-quantum coverage and NIST FIPS 203/205 (ML-KEM, SLH-DSA) are planned and not
  implemented yet.
- BFT finality: attach the existing finality gadget to the node.

**Later (roadmap)** — ZK confidential transfers, Layer 2 rollups, cross-chain bridges, EVM
contracts on chain, DeFi (AMM, lending), and carbon-credit provenance. None of these run on
testnet 888 today.

**Hardware integration** — see [`docs/hardware-integration-roadmap.md`](hardware-integration-roadmap.md).
Tier 1 (RTL-SDR USB passthrough, testnet-ready today) is live; Tier 2 (LoRaWAN gateway + Zigbee
mesh) and Tier 3 (LTE failover, WiFi mesh, AP mode) are post-launch.

**18-month WVM (WRFCoin Virtual Machine)** — see [`docs/wvm_18_month_roadmap.md`](wvm_18_month_roadmap.md).
Phase 1 (foundation, testnet) is the current stage. Later phases (enterprise partnerships, L2
scaling, formal verification, institutional adoption) are aspirational; throughput targets in that
document are goals, not measured results.

**New repos in flight** — `defi-protocols/` (account abstraction, liquid staking, lending —
issue #370) and `storage-providers/` (IPFS, Filecoin, Arweave — issue #371) are scaffolded and
awaiting first contributions.

---

## 8. Repository map

See workspace [`CLAUDE.md`](../CONTRIBUTING.md) lines 22–37 for the canonical table; this is the
short version.

| Repo | Role |
|------|------|
| `wrfcoin/core4` | Rust blockchain (this repo) — runtime, consensus, P2P |
| `wrfcoin/frontend` | React/TypeScript dashboard |
| `wrfcoin/backend` | Node.js services |
| `wrfcoin/smart-contracts` | Solidity contracts (not deployed on testnet 888) |
| `wrfcoin/infra` | Docker / k8s / Terraform / monitoring |
| `wrfcoin/security-testing` | Attack simulation and stress tests |
| `wrfcoin/mobile` | Flutter mobile app |
| `wrfcoin/defi-protocols` | DeFi primitives (in development) |
| `wrfcoin/storage-providers` | Decentralized storage adapters (in development) |
| `wrfcoin/blockchain-core` | Archived original Rust blockchain (reference only) |

---

## Further reading

- [`README.md`](../README.md) — `core4` workspace entry
- [`docs/README.md`](README.md) — feature-level documentation index
- [`docs/architecture-overview.md`](architecture-overview.md) — full architecture deep-dive
- [`security/HSM-SECURITY-GUIDE.md`](../security/HSM-SECURITY-GUIDE.md) — HSM model
- [`docs/wvm_18_month_roadmap.md`](wvm_18_month_roadmap.md) — longer-term roadmap (aspirational)
- [`docs/hardware-integration-roadmap.md`](hardware-integration-roadmap.md) — contributor hardware
- [Workspace `CLAUDE.md`](../CONTRIBUTING.md) — multi-repo development guide
