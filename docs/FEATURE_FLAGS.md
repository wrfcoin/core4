# Feature Flags

WRFCoin uses feature flags across all four layers of the stack to separate the MVP from deferred functionality. This keeps the MVP lean while ensuring advanced features can be enabled incrementally.

## Overview

| Layer | Flag Mechanism | MVP Default |
|-------|---------------|-------------|
| Frontend | `VITE_MVP_MODE` env var | `true` |
| Backend | `MVP_MODE` env var | `true` |
| Rust Core | Cargo features (`native-chain`) | No default features |
| Docker | Compose profiles | `docker-compose.mvp.yml` |

## Frontend

The environment variable `VITE_MVP_MODE=true` controls which features are exposed in the UI.

**Configuration source:** `frontend/src/config/features.ts`

This module reads `import.meta.env.VITE_MVP_MODE` and exports a feature map that the rest of the app consumes.

**Route gating:** `App.jsx` conditionally registers routes based on the feature map. Routes for deferred features (cross-chain bridges, advanced DeFi, IoT management) are not mounted when MVP mode is active.

**Navigation gating:** `StartMenu.jsx` reads the same feature map to show or hide navigation items. Users only see menu entries for features that are enabled.

```bash
# .env (frontend)
VITE_MVP_MODE=true
```

## Backend

The environment variable `MVP_MODE=true` controls which API routes and services are registered.

**Configuration source:** `backend/server/main_api_server.ts`

When `MVP_MODE` is set to `true`, the server skips registration of non-MVP route modules. This means endpoints for cross-chain bridges, IoT sensor networks, AI/ML inference, and advanced DeFi protocols are not loaded, reducing startup time and attack surface.

```bash
# .env (backend)
MVP_MODE=true
```

## Rust Blockchain Core

Cargo features in `native-chain/Cargo.toml` control which optional modules are compiled. There is
no `default` feature set: a plain `cargo build` compiles none of them. (The older
`blockchain-core/` repo is archived; its feature list does not apply to `core4`.)

| Feature | What it adds | In the testnet 888 node image |
|---------|--------------|-------------------------------|
| `full-mining` | Wallet- and NFT-dependent mining code | Yes |
| `p2p` | libp2p networking | Yes |
| `hsm` | PKCS#11-backed block signer (operator opt-in) | Yes |
| `upgrade-notice-fetch` | Optional peer fetch of governance-signed upgrade notices | Yes |
| `attester` | Oracle attester service binary | Separate attester build stage |
| `zk` | ZK proof verification (ark-groth16, BN254) | No |
| `privacy` | Privacy crate | No |
| `execution` | Execution engine | No |
| `evm_compatibility` | EVM crate | No |
| `data-hub` | External-feed connectors | No |
| `light-node` | Light node binary | No |
| `dev-endpoints` | Debug/trace/profiling routes; never in a release build | No |
| `dhat-heap`, `tokio-console` | Profiling and debugging tools | No |
| `cut-composition-harness`, `panic-drill` | Test-only harnesses; never in a shipped build | No |

The 888 node image is built in `wrfcoin/infra` (`infra/docker/Dockerfile.core`) with
`--features "full-mining,p2p,hsm,upgrade-notice-fetch"`.

```bash
# Build with no optional features
cargo build --release -p wrfcoin-native-chain

# Build like the testnet 888 node image
cargo build --release -p wrfcoin-native-chain --bin launch_api \
  --features "full-mining,p2p,hsm,upgrade-notice-fetch"
```

## Docker

**MVP compose file:** `docker-compose.mvp.yml`

This file defines the four core services needed for the MVP:

1. Frontend (Vite dev server or nginx for production)
2. Backend API (Node.js/Express)
3. Blockchain Core (Rust binary)
4. Database (PostgreSQL + Redis)

```bash
# Start MVP services only
docker-compose -f docker-compose.mvp.yml up -d
```

**Full compose file:** `infra/docker/docker-compose.yml`

Non-MVP services in the full compose file use Docker Compose profiles. Services like cross-chain bridges, IoT ingestion, AI/ML workers, and monitoring are tagged with `profiles: ["full"]` so they do not start by default.

```bash
# Start all services including deferred features
docker compose -f infra/docker/docker-compose.yml --profile full up -d
```

## Enabling Deferred Features

To switch from MVP to the full platform:

1. **Frontend:** Set `VITE_MVP_MODE=false` in your `.env` file and restart the dev server
2. **Backend:** Remove `MVP_MODE` from your environment (or set it to any value other than `true`) and restart the server
3. **Rust Core:** Pick the `native-chain` features you need (see the table above); there is no `full` feature
4. **Docker:** Use `docker compose -f infra/docker/docker-compose.yml --profile full up -d`

Rust features are always enabled selectively, for example `--features "p2p,zk"`. There are no `cross-chain` or `quantum-crypto` Cargo features in `core4`.

## Phase Definitions

### Phase 1: MVP (Current)

The foundation. Everything needed for the core value loop.

- Dashboard with network overview
- Wallet creation and token transfers
- Block explorer
- Mining with PoP consensus
- Weather data submission and validation
- Basic governance (proposals and voting)
- Computational weather NFTs (the NFT mutation API is off by default: `WRFCOIN_ENABLE_NFT_MUTATION_API`)
- Settings and resources pages

### Phase 2: Carbon, AI/ML, Advanced DeFi (roadmap)

Planned; none of this runs on testnet 888 today. There is no carbon-credit or AMM logic in `core4`.

- Carbon credit tracking and trading
- AI/ML weather forecasting models
- Advanced DeFi: AMM liquidity pools, yield farming, staking
- Enhanced analytics and reporting
- Multi-model ensemble predictions

### Phase 3: Cross-Chain, IoT, Post-Quantum Crypto, Audit (roadmap)

Planned; none of this runs on testnet 888 today.

- Cross-chain bridges. `core4` has cross-chain message types only; there is no Axelar, LayerZero, Wormhole or IBC integration yet
- IoT sensor network integrations
- Post-quantum signatures (NIST FIPS 203/204/205: ML-KEM, ML-DSA, SLH-DSA) and crypto-agility, planned before mainnet; not implemented yet
- Third-party security audit, planned before mainnet. WRFCoin holds no compliance certifications (no SOC 2, ISO 27001 or PCI-DSS)

HSM integration (PKCS#11 signing) is no longer a later phase: the `hsm` feature is in the testnet 888 node build.
