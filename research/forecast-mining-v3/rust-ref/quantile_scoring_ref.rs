//! Post-launch Core4 reference skeleton for `quantile_forecast_scoring_v1`
//! and `marginal_contribution_v1`.
//!
//! Pure `std` + exact integer `i128` arithmetic (zero floats, zero external
//! crates). Matches `compute-worker/worker.py` bit-for-bit on every vector in
//! `schemas/golden-vectors-v1.json`.
//!
//! Standalone reference file (NOT wired into `wrfcoin/core4` before `111` launch).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObsRegime {
    pub wind_speed_10m: i64, // 0.01 m/s
    pub delta_mslp_3h: i64,  // 0.01 hPa / 3h
    pub delta_temp_6h: i64,  // 0.01 C / 6h
}

pub const MAX_MULTIPLIER_BPS: i64 = 30_000;

/// Exact integer pinball loss scaled by 10,000 (`tau_bps` in {1000, 5000, 9000}).
pub fn pinball_loss_scaled(obs: i64, q: i64, tau_bps: i64) -> i64 {
    let diff = (obs as i128) - (q as i128);
    let loss = if diff >= 0 {
        diff * (tau_bps as i128)
    } else {
        (-diff) * (10_000 - (tau_bps as i128))
    };
    loss as i64
}

/// Exact integer average pinball loss across p10/p50/p90 (scaled by 10,000).
/// Fails closed if `p10 <= p50 <= p90` is violated.
pub fn crps_proxy_scaled(obs: i64, p10: i64, p50: i64, p90: i64) -> Result<i64, &'static str> {
    if !(p10 <= p50 && p50 <= p90) {
        return Err("quantile ordering violated");
    }
    let total = (pinball_loss_scaled(obs, p10, 1_000) as i128)
        + (pinball_loss_scaled(obs, p50, 5_000) as i128)
        + (pinball_loss_scaled(obs, p90, 9_000) as i128);
    // Floor division matching Python `// 3` for non-negative `total`.
    Ok((total / 3) as i64)
}

/// Bounded severe-weather regime bonus in integer bps.
pub fn severe_weather_bonus_bps(r: ObsRegime) -> i64 {
    let mut bonus = 0;
    if r.wind_speed_10m >= 1_500 {
        bonus += 5_000;
    }
    if r.delta_mslp_3h.abs() >= 600 {
        bonus += 5_000;
    }
    if r.delta_temp_6h.abs() >= 800 {
        bonus += 5_000;
    }
    bonus
}

/// Bounded effective multiplier (`<= MAX_MULTIPLIER_BPS`).
pub fn effective_multiplier_bps(scarcity_bps: i64, max_bps: i64, regime_bonus_bps: i64) -> i64 {
    let cap = max_bps.min(MAX_MULTIPLIER_BPS);
    (scarcity_bps + regime_bonus_bps).min(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact parity checks copied verbatim from `schemas/golden-vectors-v1.json`.
    #[test]
    fn matches_python_pinball_golden_vectors() {
        let cases: &[(i64, i64, i64, i64)] = &[
            (1500, 1500, 5000, 0),
            (1800, 1500, 1000, 300_000),
            (1200, 1500, 1000, 2_700_000),
            (1800, 1500, 9000, 2_700_000),
            (1200, 1500, 9000, 300_000),
            (-200, -500, 5000, 1_500_000),
        ];
        for &(obs, q, tau, expected) in cases {
            assert_eq!(pinball_loss_scaled(obs, q, tau), expected);
        }
    }

    #[test]
    fn matches_python_crps_golden_vectors() {
        let cases: &[(i64, i64, i64, i64, i64)] = &[
            (1500, 1500, 1500, 1500, 0),
            (1500, 1200, 1500, 1800, 200_000),
            (1950, 1200, 1500, 1800, 1_450_000),
            (900, 1200, 1500, 1800, 2_200_000),
            (-100, -450, -120, 230, 260_000),
            (101325, 100950, 101300, 101650, 275_000),
        ];
        for &(obs, p10, p50, p90, expected) in cases {
            assert_eq!(crps_proxy_scaled(obs, p10, p50, p90), Ok(expected));
        }
        assert!(crps_proxy_scaled(500, 600, 500, 700).is_err());
    }

    #[test]
    fn matches_python_regime_and_cap_golden_vectors() {
        assert_eq!(
            severe_weather_bonus_bps(ObsRegime {
                wind_speed_10m: 400,
                delta_mslp_3h: 100,
                delta_temp_6h: 200,
            }),
            0
        );
        assert_eq!(
            severe_weather_bonus_bps(ObsRegime {
                wind_speed_10m: 1500,
                delta_mslp_3h: 0,
                delta_temp_6h: 0,
            }),
            5_000
        );
        assert_eq!(
            severe_weather_bonus_bps(ObsRegime {
                wind_speed_10m: 500,
                delta_mslp_3h: -600,
                delta_temp_6h: 0,
            }),
            5_000
        );
        assert_eq!(
            severe_weather_bonus_bps(ObsRegime {
                wind_speed_10m: 500,
                delta_mslp_3h: 0,
                delta_temp_6h: -800,
            }),
            5_000
        );
        assert_eq!(
            severe_weather_bonus_bps(ObsRegime {
                wind_speed_10m: 2200,
                delta_mslp_3h: -900,
                delta_temp_6h: 1100,
            }),
            15_000
        );
        assert_eq!(effective_multiplier_bps(15_000, 30_000, 15_000), 30_000);
        assert_eq!(effective_multiplier_bps(20_000, 30_000, 15_000), 30_000);
        assert_eq!(effective_multiplier_bps(15_000, 30_000, 10_000), 25_000);
    }
}
