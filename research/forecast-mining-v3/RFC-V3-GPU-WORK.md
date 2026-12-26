# Forecast Mining v3 — Useful GPU Work & Continuous Farm Queue RFC (PRIVATE)

**Status:** Draft engineering spec (`2026-12-20`, post-mainnet `111` — **zero changes to the 27-feature `111` launch freeze**).
**Builds on:** [RFC.md](RFC.md) (the desktop client `src/forecast/miningMath.ts` & `MiningLab.tsx`).

---

## 1. Core Design Rule: "Heavy Work Off-Chain, Cheap Scoring On-Chain"

Validators must **never** re-run a 2-hour floating-point GPU simulation during block verification:
- Float rounding differs across NVIDIA, AMD, Intel, Apple, and CPU, breaking exact-hash consensus.
- Re-running every miner's physics model costs as much as mining itself.

Instead, WRFCoin splits useful GPU work into two layers:

```mermaid
flowchart LR
  Q["Job Queue (Live 6h Cycles + 24/7 Hindcasts)"] --> W["Standalone Native GPU Worker CLI (CUDA/ROCm/Vulkan/WRF)"]
  W -->|"Chunked compute + checkpoints"| A["Quantized p10/p50/p90 Forecast Artifact"]
  A -->|"SHA-256 commit BEFORE cutoff"| C["Chain Commit-Reveal"]
  O["Verified Obs (NOAA Airports + WRFCoin Stations)"] --> S["Deterministic Integer Scorer (CRPS + Leave-One-Out)"]
  C --> S
  S -->|"Milliseconds per block"| R["Rewards + Public Regional Reports"]
```

---

## 2. Keeping GPU Farms Busy 24/7 (Two Job Classes)

Global weather models (GFS/ECMWF) only issue cycles every 6 hours. To keep GPUs productive continuously without idle gaps, the queue mixes **two** classes:

| Class | Cadence | Workloads | Why It Matters |
|---|---|---|---|
| **Live Operational Tiles** | Every 6 h (global synoptic) + hourly short-lead (1–6 h) | Regional WRF/mesoscale downscaling (1–3 km grids), 100–1,000 member perturbed ensembles, AI weather surrogate inference | Produces fresh, real-time probabilistic forecasts for severe wind, heat/frost, pressure drops, and coastal surge |
| **Continuous Hindcast Campaigns** | 24/7 continuous backlog | 40+ years of ERA5/HRRR reanalysis tiles × thousands of stations/grid cells | Builds calibrated `p10/p50/p90` skill baselines and evaluates new bias-correction / regional models without waiting on live cycles |

> **Anti-memorization rule for hindcasts:** The target date/tile holdout is drawn **after** model submission via a public verifiable seed, and workers commit **predictions (or signed model weights + inference hashes)** before the blind holdout window is scored. A farm cannot look up yesterday's weather and cheat.

---

## 3. Standard Work-Unit Envelope (`wrfcoin-job-v1`)

All work units (live or hindcast) share one strict JSON schema:

```json
{
  "schema": "wrfcoin-job-v1",
  "job_id": "gfs-20270201T00Z-sp-wind-01",
  "class": "live",
  "workload": "regional_ensemble",
  "input_dataset_sha256": "<64-hex digest of pinned GFS/HRRR/ERA5 input slice>",
  "region_bounds": {
    "lat_min": 32.0,
    "lat_max": 38.0,
    "lon_min": -102.0,
    "lon_max": -94.0,
    "grid_step_deg": 0.1
  },
  "variables": ["wind_speed_10m", "temp_2m", "mslp"],
  "lead_hours": [1, 3, 6, 12, 24, 48, 72],
  "commit_cutoff_utc": "2027-02-01T04:00:00Z",
  "reveal_open_utc": "2027-02-01T04:05:00Z",
  "valid_window_utc": ["2027-02-01T01:00:00Z", "2027-02-04T00:00:00Z"],
  "scarcity_multiplier_bps": 15000,
  "max_multiplier_bps": 30000
}
```

*(Grid rounded to `0.1°` (~11 km) everywhere to stay consistent with WRFCoin's public station-location privacy rule.)*

---

## 4. Artifact Format (Compact, Quantized, Integer-Scorable)

Workers submit **quantized integer quantiles** (`p10`, `p50`, `p90`) per `(tile, lead_hour, variable)` — **never** raw gigabyte dumps on chain:
- Units scaled to fixed-point integers:
  - `wind_speed_10m`: `0.01 m/s` (`u32`)
  - `temp_2m`: `0.01 °C` (`i32`)
  - `mslp`: `0.01 hPa` (`u32`)
- Hard ordering invariant: **`p10 <= p50 <= p90`** (reject malformed entries before scoring).
- Full raw NetCDF/Zarr grids stay off-chain (content-addressed by SHA-256) so external researchers and report builders can inspect or archive them without bloating chain state.

---

## 5. Deterministic Verification & Anti-Gaming

1. **Proper Scoring Rule (Integer Pinball / CRPS proxy):**
   Reuses `scoreQuantiles` semantics from `src/forecast/miningMath.ts` — rewards honest uncertainty rather than hedging toward the mean. Exact integer arithmetic (`i128` intermediate math, zero floats on chain).
2. **Leave-One-Out Marginal Contribution (Anti-Clone / Sybil Defense):**
   Measures how much the ensemble degrades if submission `i` is removed.
   - If a GPU farm runs **10 identical copies** of raw GFS, all 10 have zero marginal diversity beyond the first (splitting the base share, never multiplying rewards).
   - A farm running genuinely different physics/AI/station-blended ensembles that catch systematic bias or tail gusts earns proportionally more.
3. **Strict Anti-Leak Commit–Reveal:**
   `commit(SHA-256(job_id || miner_pubkey || salt || artifact_bytes))` **before** `commit_cutoff_utc`; reveal **after** `reveal_open_utc` and **before** `valid_window_utc[0]` (or observation release for hindcasts). Late commits and early reveals fail closed.
4. **Bounded Multipliers (`<= 30,000 bps = 3.00×`):**
   Tied to `/coverage` scarcity and verified severe-weather regimes (`wind >= 15 m/s`, `ΔP >= 6 hPa/3h`, `ΔT >= 8°C/6h`).
5. **CPU-Always-Valid Policy:**
   Smaller single-region/short-lead tiles stay competitive on CPU. GPU acceleration unlocks larger ensemble sizes and multi-tile throughput without locking out hobbyists.

---

## 6. Standalone Native Worker CLI (`wrfcoin-compute-worker`)

Unlike Desktop's Tauri WebView (limited by ~2 s Windows TDR shader watchdogs and `2 GiB` buffer caps):
- Runs **headless** as a native Rust/Python CLI with **CUDA / ROCm / Vulkan / PyTorch / WRF** backends.
- Executes work in **chunked, checkpointable tiles** (pause/resume, survive reboot, `--max-vram-gb`, `--max-gpu-util`).
- Signs commit/reveal receipts with a **dedicated `forecaster` role key** (never the wallet spend key!).
- Emits structured progress JSON so WRFCoin Desktop can monitor local/farm workers cleanly without running heavy compute inside WebView.

---

## 7. Valuable Public Reports (Real External Demand)

Every verified cycle feeds an automated report generator turning miner outputs into practical artifacts people actually read:
1. **Severe-Wind & High-Impact Corridor Briefings** (exceedance probabilities for airports, transmission lines, and coastal ports).
2. **Regional Skill Scorecards** (rolling 30/90-day CRPS and bias vs raw GFS/seasonal baseline — extending the Dec 18 `+8.70%` and Dec 20 `+4.37%` verified airport checks).
3. **Coverage & Station-Blend Impact Reports** (measuring whether local Ambient/Ecowitt/phone barometer stations measurably improve 1–6 h skill out-of-sample — WRFCoin's defensible data moat).

---

## 8. Staged Rollout (Zero Impact on Mainnet `111` Launch)

| Phase | Timing | Deliverable | Chain Risk |
|---|---|---|---|
| **Phase 0 (now)** | Pre-`111` | This RFC + standalone CPU/GPU headless `compute-worker` prototype running on public airport/reanalysis tiles with checkpoint/resume & integer CRPS report | **None (100% off-chain)** |
| **Phase 1** | Post-`111` (`888` testnet) | Live dry-run queue publishing signed commit receipts + downloadable regional probability reports; validate across 30+ registered targets | **None (read-only / practice)** |
| **Phase 2** | Post-`111` governance gate | Fixed-point integer Rust consensus module (`quantile_forecast_scoring_v1` + `marginal_contribution_v1`) with cross-platform golden vectors and scheduled activation height | Gated behind `E3`-style review & feature switch |

## 9. Formal Schemas, Queue Leasing & Signed Receipts (Phase 0 Built)
- **JSON Schemas** (shared contract for Python, Rust, and TypeScript workers):
  - [`schemas/job-v1.schema.json`](schemas/job-v1.schema.json)
  - [`schemas/artifact-v1.schema.json`](schemas/artifact-v1.schema.json)
  - [`schemas/commit-receipt-v1.schema.json`](schemas/commit-receipt-v1.schema.json)
- **Queue Leasing & Preemption ([`compute-worker/farm_queue.py`](compute-worker/farm_queue.py)):**
  - Priority order: **`live` operational cycles always preempt `hindcast` backlog**, then highest `scarcity_multiplier_bps`, then earliest `commit_cutoff_utc`.
  - Workers lease a job for `lease_secs` (default `300 s`); expired leases are automatically reclaimed so crashed rigs never stall a cycle.
  - Emits throughput telemetry (`chunks/sec`, `members/sec`) and honors `--max-vram-gb` / `--max-workers` resource caps.
- **Role-Key Commit Receipts:** optional `signature` block uses `role: "forecaster"` (never the wallet spend key). Production uses `alg: "ed25519"`; offline prototypes without a hardware/OpenSSL Ed25519 key explicitly label simulated tags `alg: "hmac-sha256-offline-sim"`.
- **Blind Hindcast Holdout Seed:** `holdout_seed = SHA-256(job_id || finalized_block_hash_at_round)` drawn **after** `commit_cutoff_utc` so farms cannot memorize past ERA5 dates.
- **Public Report Generator ([`compute-worker/report.py`](compute-worker/report.py)):** emits Markdown + standalone printable HTML combining regional `p10/p50/p90` briefings, `0.1°` equirectangular SVG map, verified airport scorecards (real **Dec 18 `+8.70%`** and **Dec 20 `+4.37%` / `+4.52%`** runs), and anti-clone leave-one-out ensemble tables.

## 10. Next Step (Phase 1, Post-`111`)
Plug a real regional ERA5/NOAA/WRF or PyTorch CUDA/ROCm backend into `compute_chunk()` and validate across 30+ registered live targets before proposing any Core4 feature gate.
