//! Categorical (binary event) verification metrics: POD, FAR, CSI.
//!
//! These metrics evaluate yes/no forecasts (e.g., "will it rain?") using
//! a contingency table of hits, misses, and false alarms.

use crate::Pair;
use serde::{Deserialize, Serialize};

/// Probability of Detection (hit rate).
///
/// POD = hits / (hits + misses)
///
/// Returns 0.0 if there are no observed events (hits + misses = 0).
#[inline]
pub fn pod(hits: u64, misses: u64) -> f64 {
    let denom = u128::from(hits) + u128::from(misses);
    if denom == 0 {
        return 0.0;
    }
    hits as f64 / denom as f64
}

/// False Alarm Ratio.
///
/// FAR = false_alarms / (hits + false_alarms)
///
/// Returns 0.0 if there are no forecast events (hits + false_alarms = 0).
#[inline]
pub fn far(hits: u64, false_alarms: u64) -> f64 {
    let denom = u128::from(hits) + u128::from(false_alarms);
    if denom == 0 {
        return 0.0;
    }
    false_alarms as f64 / denom as f64
}

/// Critical Success Index (Threat Score).
///
/// CSI = hits / (hits + misses + false_alarms)
///
/// Returns 0.0 if there are no events (all three = 0).
#[inline]
pub fn csi(hits: u64, misses: u64, false_alarms: u64) -> f64 {
    let denom = u128::from(hits) + u128::from(misses) + u128::from(false_alarms);
    if denom == 0 {
        return 0.0;
    }
    hits as f64 / denom as f64
}

/// Bundle of categorical scores for a single threshold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export, export_to = "bindings/"))]
pub struct CategoricalScores {
    pub threshold: f64,
    pub hits: u64,
    pub misses: u64,
    pub false_alarms: u64,
    pub correct_negatives: u64,
    pub pod: f64,
    pub far: f64,
    pub csi: f64,
}

/// Compute categorical scores for a set of continuous forecast–observation pairs
/// at a given threshold.
///
/// A "hit" occurs when both predicted >= threshold and observed >= threshold.
/// Ported from `backend/server/services/forecast/forecast-verification-service.ts` lines 409–439.
pub fn categorical_scores(pairs: &[Pair], threshold: f64) -> CategoricalScores {
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mut false_alarms = 0u64;
    let mut correct_negatives = 0u64;

    for p in pairs {
        let forecast_yes = p.predicted >= threshold;
        let observed_yes = p.observed >= threshold;
        match (forecast_yes, observed_yes) {
            (true, true) => hits += 1,
            (false, true) => misses += 1,
            (true, false) => false_alarms += 1,
            (false, false) => correct_negatives += 1,
        }
    }

    CategoricalScores {
        threshold,
        hits,
        misses,
        false_alarms,
        correct_negatives,
        pod: pod(hits, misses),
        far: far(hits, false_alarms),
        csi: csi(hits, misses, false_alarms),
    }
}

/// Why a checked categorical computation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoricalError {
    /// The event threshold is NaN or infinite, so no pair can be classified.
    NonFiniteThreshold,
}

impl std::fmt::Display for CategoricalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CategoricalError::NonFiniteThreshold => write!(f, "threshold must be finite"),
        }
    }
}

impl std::error::Error for CategoricalError {}

/// Result of [`categorical_scores_checked`]: the contingency counts come only
/// from finite pairs, invalid pairs are counted separately, and each ratio is
/// `None` (not applicable) when its denominator is zero, so a missing
/// denominator is distinguishable from a measured `0.0`.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedCategoricalScores {
    pub threshold: f64,
    pub hits: u64,
    pub misses: u64,
    pub false_alarms: u64,
    pub correct_negatives: u64,
    /// Pairs excluded because the prediction or observation was not finite.
    pub invalid_pairs: u64,
    pub pod: Option<f64>,
    pub far: Option<f64>,
    pub csi: Option<f64>,
}

impl CheckedCategoricalScores {
    /// Pairs that entered the contingency table.
    pub fn classified_pairs(&self) -> u64 {
        self.hits + self.misses + self.false_alarms + self.correct_negatives
    }
}

fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    if denominator == 0 {
        None
    } else {
        Some(numerator as f64 / denominator as f64)
    }
}

/// Finite-value-checked counterpart of [`categorical_scores`].
///
/// A pair with a non-finite prediction or observation is excluded and counted
/// in `invalid_pairs` instead of being classified (the unchecked function
/// compares NaN as "below threshold" and so counts it as a correct negative).
/// `classified_pairs() + invalid_pairs == pairs.len()` always holds. Ordinary
/// finite input yields the same counts and ratios as [`categorical_scores`]
/// wherever a ratio is defined.
pub fn categorical_scores_checked(
    pairs: &[Pair],
    threshold: f64,
) -> Result<CheckedCategoricalScores, CategoricalError> {
    if !threshold.is_finite() {
        return Err(CategoricalError::NonFiniteThreshold);
    }
    let mut hits = 0u64;
    let mut misses = 0u64;
    let mut false_alarms = 0u64;
    let mut correct_negatives = 0u64;
    let mut invalid_pairs = 0u64;

    for p in pairs {
        if !p.predicted.is_finite() || !p.observed.is_finite() {
            invalid_pairs += 1;
            continue;
        }
        match (p.predicted >= threshold, p.observed >= threshold) {
            (true, true) => hits += 1,
            (false, true) => misses += 1,
            (true, false) => false_alarms += 1,
            (false, false) => correct_negatives += 1,
        }
    }

    Ok(CheckedCategoricalScores {
        threshold,
        hits,
        misses,
        false_alarms,
        correct_negatives,
        invalid_pairs,
        pod: ratio(hits, hits + misses),
        far: ratio(false_alarms, hits + false_alarms),
        csi: ratio(hits, hits + misses + false_alarms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(data: &[(f64, f64)]) -> Vec<Pair> {
        data.iter().map(|&(p, o)| Pair::new(p, o)).collect()
    }

    #[test]
    fn legacy_counts_nan_pairs_as_correct_negatives_characterization() {
        // Pins existing behavior of the unchecked function (unchanged).
        // (NaN, 5): forecast "no", observed "yes" -> miss; (5, NaN): forecast
        // "yes", observed "no" -> false alarm; (NaN, NaN) -> correct negative.
        let s = categorical_scores(
            &pairs(&[(f64::NAN, 5.0), (5.0, f64::NAN), (f64::NAN, f64::NAN)]),
            1.0,
        );
        assert_eq!(
            (s.hits, s.misses, s.false_alarms, s.correct_negatives),
            (0, 1, 1, 1)
        );
    }

    #[test]
    fn checked_excludes_invalid_pairs_and_reconciles_counts() {
        let data = pairs(&[
            (f64::NAN, 5.0),
            (5.0, f64::NAN),
            (f64::INFINITY, 2.0),
            (1.0, f64::NEG_INFINITY),
            (3.0, 3.0), // hit
            (0.0, 0.0), // correct negative
        ]);
        let c = categorical_scores_checked(&data, 1.0).unwrap();
        assert_eq!(c.invalid_pairs, 4);
        assert_eq!((c.hits, c.misses, c.false_alarms, c.correct_negatives), (1, 0, 0, 1));
        assert_eq!(c.classified_pairs() + c.invalid_pairs, data.len() as u64);
    }

    #[test]
    fn invalid_pairs_cannot_improve_correct_negatives_or_produce_perfect_scores() {
        let all_nan = pairs(&[(f64::NAN, f64::NAN); 50]);
        let c = categorical_scores_checked(&all_nan, 1.0).unwrap();
        assert_eq!(c.correct_negatives, 0);
        assert_eq!(c.invalid_pairs, 50);
        assert_eq!((c.pod, c.far, c.csi), (None, None, None));
        // the unchecked function would have called these 50 correct negatives
        assert_eq!(categorical_scores(&all_nan, 1.0).correct_negatives, 50);
    }

    #[test]
    fn non_finite_threshold_is_refused() {
        let d = pairs(&[(1.0, 1.0)]);
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(categorical_scores_checked(&d, t), Err(CategoricalError::NonFiniteThreshold));
        }
    }

    #[test]
    fn empty_and_no_positive_events_are_not_applicable_not_zero() {
        let e = categorical_scores_checked(&[], 1.0).unwrap();
        assert_eq!((e.pod, e.far, e.csi), (None, None, None));
        // only correct negatives: no events observed or forecast
        let n = categorical_scores_checked(&pairs(&[(0.0, 0.0), (0.5, 0.2)]), 1.0).unwrap();
        assert_eq!(n.correct_negatives, 2);
        assert_eq!((n.pod, n.far, n.csi), (None, None, None));
        // a measured zero stays Some(0.0)
        let z = categorical_scores_checked(&pairs(&[(0.0, 5.0)]), 1.0).unwrap();
        assert_eq!(z.pod, Some(0.0));
    }

    #[test]
    fn threshold_equality_and_finite_input_match_legacy() {
        let d = pairs(&[(1.0, 1.0), (1.0, 0.9), (0.9, 1.0), (0.0, 0.0), (2.0, 3.0), (4.0, 0.5)]);
        let legacy = categorical_scores(&d, 1.0);
        let c = categorical_scores_checked(&d, 1.0).unwrap();
        assert_eq!(
            (c.hits, c.misses, c.false_alarms, c.correct_negatives),
            (legacy.hits, legacy.misses, legacy.false_alarms, legacy.correct_negatives)
        );
        assert_eq!(c.pod, Some(legacy.pod));
        assert_eq!(c.far, Some(legacy.far));
        assert_eq!(c.csi, Some(legacy.csi));
        assert_eq!(c.invalid_pairs, 0);
    }

    #[test]
    fn perfect_detection() {
        assert_eq!(pod(10, 0), 1.0);
        assert_eq!(far(10, 0), 0.0);
        assert_eq!(csi(10, 0, 0), 1.0);
    }

    #[test]
    fn no_detection() {
        assert_eq!(pod(0, 10), 0.0);
        assert_eq!(csi(0, 10, 0), 0.0);
    }

    #[test]
    fn all_false_alarms() {
        assert_eq!(far(0, 10), 1.0);
        assert_eq!(csi(0, 0, 10), 0.0);
    }

    #[test]
    fn empty_contingency() {
        assert_eq!(pod(0, 0), 0.0);
        assert_eq!(far(0, 0), 0.0);
        assert_eq!(csi(0, 0, 0), 0.0);
    }

    #[test]
    fn categorical_scores_precipitation() {
        let pairs = vec![
            Pair::new(0.5, 0.3), // both above 0.01" threshold
            Pair::new(0.0, 0.2), // miss
            Pair::new(0.3, 0.0), // false alarm
            Pair::new(0.0, 0.0), // correct negative
        ];
        let scores = categorical_scores(&pairs, 0.01);
        assert_eq!(scores.hits, 1);
        assert_eq!(scores.misses, 1);
        assert_eq!(scores.false_alarms, 1);
        assert_eq!(scores.correct_negatives, 1);
        assert!((scores.pod - 0.5).abs() < 1e-10);
        assert!((scores.far - 0.5).abs() < 1e-10);
        assert!((scores.csi - 1.0 / 3.0).abs() < 1e-10);
    }

    #[test]
    fn full_u64_counts_do_not_overflow_denominators() {
        assert!((pod(u64::MAX, u64::MAX) - 0.5).abs() < 1e-12);
        assert!((far(u64::MAX, u64::MAX) - 0.5).abs() < 1e-12);
        assert!((csi(u64::MAX, u64::MAX, u64::MAX) - (1.0 / 3.0)).abs() < 1e-12);
    }
}
