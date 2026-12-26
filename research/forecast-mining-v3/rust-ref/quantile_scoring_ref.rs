//! Post-launch Core4 reference skeleton for `quantile_forecast_scoring_v1`
//! and `marginal_contribution_v1`.
//!
//! Pure `std` + exact checked `i128` arithmetic (zero floats, zero external
//! crates, zero silent narrowing). Matches `compute-worker/worker.py` bit-for-bit
//! on every vector in `schemas/golden-vectors-v1.json`.
//!
//! Standalone reference file (NOT wired into `wrfcoin/core4` before `111` launch).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObsRegime {
    pub wind_speed_10m: i64, // 0.01 m/s
    pub delta_mslp_3h: i64,  // 0.01 hPa / 3h
    pub delta_temp_6h: i64,  // 0.01 C / 6h
}

pub const MAX_MULTIPLIER_BPS: i64 = 30_000;

fn pinball_loss_i128(obs: i64, q: i64, tau_bps: i64) -> Result<i128, &'static str> {
    if !(0..=10_000).contains(&tau_bps) {
        return Err("tau_bps out of range 0..=10000");
    }
    let diff = (obs as i128) - (q as i128);
    if diff >= 0 {
        diff.checked_mul(tau_bps as i128)
    } else {
        (-diff).checked_mul(10_000 - (tau_bps as i128))
    }
    .ok_or("pinball loss overflow")
}

/// Exact integer pinball loss scaled by 10,000 (`tau_bps` in `0..=10_000`).
/// Fails closed on out-of-range `tau_bps` or `i64` overflow (no silent narrowing).
pub fn pinball_loss_scaled(obs: i64, q: i64, tau_bps: i64) -> Result<i64, &'static str> {
    i64::try_from(pinball_loss_i128(obs, q, tau_bps)?).map_err(|_| "pinball loss exceeds i64 range")
}

/// Exact integer average pinball loss across p10/p50/p90 (scaled by 10,000).
/// Preserves full `i128` precision through averaging before narrowing to `i64`.
pub fn crps_proxy_scaled(obs: i64, p10: i64, p50: i64, p90: i64) -> Result<i64, &'static str> {
    if !(p10 <= p50 && p50 <= p90) {
        return Err("quantile ordering violated");
    }
    let l1 = pinball_loss_i128(obs, p10, 1_000)?;
    let l2 = pinball_loss_i128(obs, p50, 5_000)?;
    let l3 = pinball_loss_i128(obs, p90, 9_000)?;
    let total = l1
        .checked_add(l2)
        .and_then(|s| s.checked_add(l3))
        .ok_or("crps sum overflow")?;
    i64::try_from(total / 3).map_err(|_| "crps result exceeds i64 range")
}

/// Bounded severe-weather regime bonus in integer bps (`unsigned_abs` avoids `i64::MIN` panic).
pub fn severe_weather_bonus_bps(r: ObsRegime) -> i64 {
    let mut bonus = 0i64;
    if r.wind_speed_10m >= 1_500 {
        bonus = bonus.saturating_add(5_000);
    }
    if r.delta_mslp_3h.unsigned_abs() >= 600 {
        bonus = bonus.saturating_add(5_000);
    }
    if r.delta_temp_6h.unsigned_abs() >= 800 {
        bonus = bonus.saturating_add(5_000);
    }
    bonus
}

/// Bounded effective multiplier (`0..=MAX_MULTIPLIER_BPS`), saturating safely.
pub fn effective_multiplier_bps(scarcity_bps: i64, max_bps: i64, regime_bonus_bps: i64) -> i64 {
    let cap = max_bps.clamp(0, MAX_MULTIPLIER_BPS);
    scarcity_bps.max(0).saturating_add(regime_bonus_bps.max(0)).min(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python_pinball_golden_vectors() {
        let cases: [(i64, i64, i64, i64); 6] = [
            (1_500, 1_500, 5_000, 0),
            (1_800, 1_500, 1_000, 300_000),
            (1_200, 1_500, 1_000, 2_700_000),
            (1_800, 1_500, 9_000, 2_700_000),
            (1_200, 1_500, 9_000, 300_000),
            (-200, -500, 5_000, 1_500_000),
        ];
        for (obs, q, tau, expected) in cases {
            assert_eq!(pinball_loss_scaled(obs, q, tau), Ok(expected));
        }
        // Extreme i64 values return Err instead of silently wrapping/narrowing.
        assert!(pinball_loss_scaled(i64::MAX, i64::MIN, 5_000).is_err());
        assert_eq!(pinball_loss_scaled(10, 5, 0), Ok(0));
        assert_eq!(pinball_loss_scaled(10, 5, 10_000), Ok(50_000));
        assert!(pinball_loss_scaled(10, 5, -1).is_err());
        assert!(pinball_loss_scaled(10, 5, 10_001).is_err());
    }

    #[test]
    fn matches_python_crps_golden_vectors_and_rejects_inverted() {
        let cases: [(i64, i64, i64, i64, i64); 6] = [
            (1_500, 1_500, 1_500, 1_500, 0),
            (1_500, 1_200, 1_500, 1_800, 200_000),
            (1_950, 1_200, 1_500, 1_800, 1_450_000),
            (900, 1_200, 1_500, 1_800, 2_200_000),
            (-100, -450, -120, 230, 260_000),
            (101_325, 100_950, 101_300, 101_650, 275_000),
        ];
        for (obs, p10, p50, p90, expected) in cases {
            assert_eq!(crps_proxy_scaled(obs, p10, p50, p90), Ok(expected));
        }
        assert!(crps_proxy_scaled(1_500, 1_600, 1_500, 1_800).is_err());
    }

    #[test]
    fn handles_i64_min_regime_and_bounds_multiplier() {
        let r = ObsRegime {
            wind_speed_10m: 2_200,
            delta_mslp_3h: i64::MIN,
            delta_temp_6h: i64::MIN,
        };
        assert_eq!(severe_weather_bonus_bps(r), 15_000);
        assert_eq!(effective_multiplier_bps(20_000, 30_000, 15_000), 30_000);
        assert_eq!(effective_multiplier_bps(i64::MAX, 30_000, 15_000), 30_000);
    }
}
