# Forecast Mining v2 — Post-Launch RFC (PRIVATE)

**Status:** Draft design spec (post-mainnet `111`, does **not** touch the 27-feature `111` launch freeze).
**Companion prototype:** the desktop client branch `feat/forecast-mining-v2` (`src/forecast/miningMath.ts`, `src/forecast/MiningLab.tsx`).
**GPU farm extension:** [RFC-V3-GPU-WORK.md](RFC-V3-GPU-WORK.md) (headless native worker CLI, `wrfcoin-job-v1` envelope, continuous live + hindcast queue, public report pipeline).

## Design Principles
1. **No consensus churn before `111` launch:** Ship scoring, verification, and dry-run UX in Desktop/Web first. Promote on-chain rules only via scheduled feature gates after `111` stabilizes.
2. **Deterministic integer math:** All eventual Core4 consensus rules must mirror `pressure-profile-v1` (fixed-point integer basis points, zero floating-point variance across platforms).
3. **Anti-gaming first:** Sybil cloning, early/late leak timing, unbounded multipliers, and unverified stations must fail closed.

## The Six Upgrades

| # | Mechanism | Prototype (`miningMath.ts`) | Future Core4 feature gate |
| --- | --- | --- | --- |
| 1 | **Leave-one-out marginal contribution** | `leaveOneOutScores` (zero share for suspected clones within tolerance) | Post-`111` scoring epoch v2 |
| 2 | **Proper probabilistic scoring (p10/p50/p90)** | `scoreQuantiles` (pinball/CRPS proxy, enforces `p10 <= p50 <= p90`) | `quantile_forecast_scoring_v1` |
| 3 | **Automated local commit-reveal worker** | `nextCommitRevealAction` (strict `ready_to_commit → awaiting_reveal → ready_to_reveal → awaiting_score → settled`) | Desktop/CLI client feature (no chain change) |
| 4 | **Bounded scarcity & severe-weather multipliers** | `regimeMultiplier` (capped at `30,000 bps = 3.00×`: wind `≥15 m/s`, `ΔP ≥6 hPa/3h`, `ΔT ≥8°C/6h`) | Tied to `/coverage` scarcity map |
| 5 | **Short-lead local station blending (1–6 h)** | `blendShortLead` (exponential decay `0.6 * exp(-0.4*(h-1))`, `0` beyond `6h`, verified stations only) | Evaluated out-of-sample before reward weighting |
| 6 | **Accessible CPU-first compute policy** | `selectComputeProfile` (CPU always valid; GPU optional batch accelerator with memory cap & pause/resume) | Standing design rule |

## Rollout Phases
- **Phase A (now, pre-`111`):** Pure TypeScript workbench in Desktop (`Mining lab`), offline evaluation against the 500-airport `wrfcomp` history and ongoing Dec 2026 live checks.
- **Phase B (post-`111` testnet `888`):** Add scheduled desktop commit-reveal dry-run notifications (user-signed, zero auto-spend) and compare out-of-sample station blend gains across 30+ registered targets.
- **Phase C (consensus feature gate):** Port validated integer fixed-point versions of #1, #2, and #4 behind explicit Core4 activation heights with golden cross-platform test vectors.
