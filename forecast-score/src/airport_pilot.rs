//! Offline numerical verifier for the five-field airport pilot.
//!
//! One predeclared method per 500-airport Desktop run. All five quantities use
//! tenths, ordered as temperature, dew point, mean sea level pressure, east and
//! north wind in deg C, deg C, hPa, m/s and m/s. All scores are in millionths.
//! Input availability, roster, evidence of origin, round order, group identity
//! and signed truth must be established by the caller. This module registers no
//! consensus feature, issues no units and never changes the station scorer.

const AIRPORTS: usize = 500;
const FIELDS: usize = 5;
const METHODS: usize = 3;
const WIDTH: usize = FIELDS * 2;
const LIMITS: [(i16, i16); FIELDS] = [
    (-800, 600),
    (-800, 600),
    (8500, 10900),
    (-900, 900),
    (-900, 900),
];
const SCALE: u64 = 1_000_000;
pub const MISSING: i16 = i16::MIN;
pub type Grid = [[i16; FIELDS]; AIRPORTS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PilotError {
    Layout,
    InvalidForecast,
    Coverage,
    ZeroReference,
    InvalidPolicy,
    Overflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Qualification {
    /// Only the two comparison windows. Neither is an activated rule.
    pub window: usize,
    pub minimum_millionths: u32,
}

/// Sufficient statistics in field order. Each row is [jointly usable count,
/// sum of absolute prediction errors, sum of absolute benchmark errors].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Losses([[u64; 3]; FIELDS]);

impl Losses {
    pub fn cells(&self) -> &[[u64; 3]; FIELDS] {
        &self.0
    }
}

/// Decode the signed little-endian [airport, method, field] export.
/// The method index is committed in advance and cannot depend on the truth.
pub fn forecast_from_desktop(points: &[u8], method: usize) -> Result<Grid, PilotError> {
    if points.len() != AIRPORTS * METHODS * WIDTH || method >= METHODS {
        return Err(PilotError::Layout);
    }
    let mut grid = [[0i16; FIELDS]; AIRPORTS];
    for (values, row) in points.chunks_exact(METHODS * WIDTH).zip(&mut grid) {
        let part = values
            .get(method * WIDTH..(method + 1) * WIDTH)
            .ok_or(PilotError::Layout)?;
        for (pair, x) in part.chunks_exact(2).zip(row) {
            *x = i16::from_le_bytes(pair.try_into().map_err(|_| PilotError::Layout)?);
        }
    }
    validate_grid(&grid)?;
    Ok(grid)
}

fn usable(row: &[i16; FIELDS]) -> [bool; FIELDS] {
    let mut ok = std::array::from_fn(|j| (LIMITS[j].0..=LIMITS[j].1).contains(&row[j]));
    if ok[0] && ok[1] && row[1] > row[0] {
        ok[0] = false;
        ok[1] = false;
    }
    // Pair components only after the individual bounds. Squaring two
    // out-of-range signed minima as i32 inputs can overflow their sum.
    let wind = ok[3] && ok[4] && i32::from(row[3]).pow(2) + i32::from(row[4]).pow(2) <= 900 * 900;
    ok[3] = wind;
    ok[4] = wind;
    ok
}

pub fn validate_grid(forecast: &Grid) -> Result<(), PilotError> {
    if forecast.iter().all(|row| usable(row).iter().all(|&ok| ok)) {
        Ok(())
    } else {
        Err(PilotError::InvalidForecast)
    }
}

/// Every contestant must provide all 2,500 values. Apply one common mask to
/// the truth alone. Missing truth voids the round below 450 pairs in a field.
/// With a perfect reference the relative score is undefined, never infinite.
pub fn evaluate(forecast: &Grid, reference: &Grid, truth: &Grid) -> Result<Losses, PilotError> {
    validate_grid(forecast)?;
    validate_grid(reference)?;
    let mut cells = [[0u64; 3]; FIELDS];
    for ((row, base), observed) in forecast.iter().zip(reference).zip(truth) {
        for (j, valid) in usable(observed).into_iter().enumerate() {
            if valid {
                // At most 500 observations, each absolute loss <= u16::MAX.
                cells[j][0] += 1;
                cells[j][1] += u64::from(row[j].abs_diff(observed[j]));
                cells[j][2] += u64::from(base[j].abs_diff(observed[j]));
            }
        }
    }
    if cells.iter().any(|c| c[0] < 450) {
        return Err(PilotError::Coverage);
    }
    if cells.iter().any(|c| c[2] == 0) {
        return Err(PilotError::ZeroReference);
    }
    Ok(Losses(cells))
}

fn pooled(history: &[Option<Losses>]) -> Result<[i64; FIELDS], PilotError> {
    let mut skills = [0i64; FIELDS];
    for (j, skill) in skills.iter_mut().enumerate() {
        let (mut loss, mut reference) = (0u64, 0u64);
        for record in history {
            let c = record.as_ref().ok_or(PilotError::Coverage)?.0[j];
            loss = loss.checked_add(c[1]).ok_or(PilotError::Overflow)?;
            reference = reference.checked_add(c[2]).ok_or(PilotError::Overflow)?;
        }
        let ratio = loss
            .checked_mul(SCALE)
            .ok_or(PilotError::Overflow)?
            .checked_div(reference)
            .ok_or(PilotError::ZeroReference)?;
        *skill = SCALE as i64 - ratio.min(2 * SCALE) as i64;
    }
    Ok(skills)
}

/// The last observation is the current valid target. The caller must append
/// None for a participant's missed reveal and retain an authenticated ledger
/// of void rounds separately. Only a positive current improvement counts.
pub fn qualify(
    history: &[Option<Losses>],
    rules: Qualification,
) -> Result<Option<[i64; FIELDS]>, PilotError> {
    if !matches!(rules.window, 30 | 60) || u64::from(rules.minimum_millionths) > SCALE {
        return Err(PilotError::InvalidPolicy);
    }
    let Some(start) = history.len().checked_sub(rules.window) else {
        return Ok(None);
    };
    let window = &history[start..];
    if window.iter().any(Option::is_none) {
        return Ok(None);
    }
    let skills = pooled(window)?;
    let current = pooled(&window[rules.window - 1..])?;
    let accepted = skills.iter().all(|&n| n >= -50_000)
        && skills.iter().sum::<i64>() > i64::from(rules.minimum_millionths) * FIELDS as i64
        && current.iter().sum::<i64>() >= FIELDS as i64;
    Ok(accepted.then_some(skills))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uniform_loss(pred_err: u64, ref_err: u64) -> Losses {
        Losses([[500, pred_err, ref_err]; FIELDS])
    }

    #[test]
    fn pooled_metric_is_ratio_of_sums_not_equal_weight_average() {
        // Round 1: 1/10 (per-run skill 0.9); Round 2: 90/100 (per-run skill 0.1).
        // Equal-weight mean would be 0.5 (500_000). Ratio-of-sums is 1 - 91/110 = 172_728.
        let history = [Some(uniform_loss(1, 10)), Some(uniform_loss(90, 100))];
        let got = pooled(&history).unwrap();
        let expected = (SCALE as i64) - ((91u64 * SCALE) / 110u64) as i64;
        assert_eq!(got, [expected; FIELDS]);
        assert_ne!(got[0], 500_000);
    }

    #[test]
    fn qualify_distinguishes_short_history_missed_round_and_poor_skill() {
        let rules = Qualification {
            window: 30,
            minimum_millionths: 100_000,
        };
        let good = Some(uniform_loss(50, 100)); // skill = 500_000
        let poor = Some(uniform_loss(120, 100)); // skill = -200_000

        // Short history (< 30) -> Ok(None)
        assert_eq!(qualify(&vec![good; 29], rules).unwrap(), None);

        // Missed round (None inside window) -> Ok(None)
        let mut with_gap = vec![good; 30];
        with_gap[10] = None;
        assert_eq!(qualify(&with_gap, rules).unwrap(), None);

        // Genuine poor skill -> Ok(None)
        assert_eq!(qualify(&vec![poor; 30], rules).unwrap(), None);

        // Full qualifying window -> Ok(Some(_))
        let ok = qualify(&vec![good; 30], rules).unwrap();
        assert_eq!(ok, Some([500_000; FIELDS]));

        // Invalid policy window -> Err(InvalidPolicy)
        let bad = Qualification {
            window: 15,
            minimum_millionths: 100_000,
        };
        assert_eq!(qualify(&vec![good; 30], bad), Err(PilotError::InvalidPolicy));
    }

    #[test]
    fn evaluate_enforces_449_vs_450_truth_coverage_threshold() {
        let row_ok = [200i16, 100, 10130, 10, 5];
        let row_base = [210i16, 110, 10140, 20, 15];
        let row_truth = [205i16, 105, 10135, 15, 10];
        let row_missing = [MISSING; FIELDS];

        let forecast: Grid = [row_ok; AIRPORTS];
        let reference: Grid = [row_base; AIRPORTS];

        let mut truth_450: Grid = [row_truth; AIRPORTS];
        for r in &mut truth_450[450..] {
            *r = row_missing;
        }
        assert!(evaluate(&forecast, &reference, &truth_450).is_ok());

        let mut truth_449 = truth_450;
        truth_449[449] = row_missing;
        assert_eq!(
            evaluate(&forecast, &reference, &truth_449),
            Err(PilotError::Coverage)
        );
    }
}
