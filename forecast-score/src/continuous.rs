//! Continuous verification metrics: MAE, RMSE, Bias.

use crate::Pair;

/// Mean Absolute Error.
///
/// MAE = (1/n) * sum(|predicted - observed|)
///
/// Returns 0.0 for empty input.
pub fn mae(pairs: &[Pair]) -> f64 {
    if pairs.is_empty() {
        return 0.0;
    }
    let sum: f64 = pairs.iter().map(|p| (p.predicted - p.observed).abs()).sum();
    sum / pairs.len() as f64
}

/// Root Mean Squared Error.
///
/// RMSE = sqrt((1/n) * sum((predicted - observed)^2))
///
/// Returns 0.0 for empty input.
pub fn rmse(pairs: &[Pair]) -> f64 {
    if pairs.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = pairs
        .iter()
        .map(|p| (p.predicted - p.observed).powi(2))
        .sum();
    (sum_sq / pairs.len() as f64).sqrt()
}

/// Mean Bias (mean signed error).
///
/// Bias = (1/n) * sum(predicted - observed)
///
/// Positive bias means over-prediction, negative means under-prediction.
/// Returns 0.0 for empty input.
pub fn bias(pairs: &[Pair]) -> f64 {
    if pairs.is_empty() {
        return 0.0;
    }
    let sum: f64 = pairs.iter().map(|p| p.predicted - p.observed).sum();
    sum / pairs.len() as f64
}

/// Errors returned by checked continuous verification metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinuousMetricError {
    /// No pairs were provided.
    EmptyInput,
    /// At least one pair contained a non-finite value.
    NonFiniteInput,
    /// An intermediate or final aggregate overflowed to a non-finite value.
    NonFiniteResult,
}

fn checked_mean_from<F>(pairs: &[Pair], term: F) -> Result<f64, ContinuousMetricError>
where
    F: Fn(&Pair) -> f64,
{
    if pairs.is_empty() {
        return Err(ContinuousMetricError::EmptyInput);
    }
    let mut sum = 0.0_f64;
    for p in pairs {
        if !p.predicted.is_finite() || !p.observed.is_finite() {
            return Err(ContinuousMetricError::NonFiniteInput);
        }
        let val = term(p);
        if !val.is_finite() {
            return Err(ContinuousMetricError::NonFiniteResult);
        }
        sum += val;
        if !sum.is_finite() {
            return Err(ContinuousMetricError::NonFiniteResult);
        }
    }
    let out = sum / pairs.len() as f64;
    if !out.is_finite() {
        return Err(ContinuousMetricError::NonFiniteResult);
    }
    Ok(out)
}

/// Checked off-chain MAE distinguishing empty/invalid input from valid zero error.
pub fn checked_mae(pairs: &[Pair]) -> Result<f64, ContinuousMetricError> {
    checked_mean_from(pairs, |p| (p.predicted - p.observed).abs())
}

/// Checked off-chain RMSE distinguishing empty/invalid input from valid zero error.
pub fn checked_rmse(pairs: &[Pair]) -> Result<f64, ContinuousMetricError> {
    let mse = checked_mean_from(pairs, |p| {
        let d = p.predicted - p.observed;
        d * d
    })?;
    let out = mse.sqrt();
    if !out.is_finite() {
        return Err(ContinuousMetricError::NonFiniteResult);
    }
    Ok(out)
}

/// Checked off-chain bias distinguishing empty/invalid input from valid zero bias.
pub fn checked_bias(pairs: &[Pair]) -> Result<f64, ContinuousMetricError> {
    checked_mean_from(pairs, |p| p.predicted - p.observed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(data: &[(f64, f64)]) -> Vec<Pair> {
        data.iter().map(|&(p, o)| Pair::new(p, o)).collect()
    }

    #[test]
    fn checked_bias_refuses_overflow_between_finite_terms() {
        let data = pairs(&[(f64::MAX, 0.0), (f64::MAX, 0.0)]);
        assert_eq!(checked_bias(&data[..1]), Ok(f64::MAX));
        assert_eq!(
            checked_bias(&data),
            Err(ContinuousMetricError::NonFiniteResult),
            "an overflowing finite sum must not become a zero-bias score"
        );
    }

    #[test]
    fn checked_metrics_distinguish_empty_invalid_and_valid_zero() {
        assert_eq!(checked_mae(&[]), Err(ContinuousMetricError::EmptyInput));
        assert_eq!(checked_rmse(&[]), Err(ContinuousMetricError::EmptyInput));
        assert_eq!(checked_bias(&[]), Err(ContinuousMetricError::EmptyInput));

        let zero = pairs(&[(10.0, 10.0)]);
        assert_eq!(checked_mae(&zero), Ok(0.0));
        assert_eq!(checked_rmse(&zero), Ok(0.0));
        assert_eq!(checked_bias(&zero), Ok(0.0));

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let p = pairs(&[(bad, 1.0), (2.0, 1.0)]);
            assert_eq!(checked_mae(&p), Err(ContinuousMetricError::NonFiniteInput));
            assert_eq!(checked_rmse(&p), Err(ContinuousMetricError::NonFiniteInput));
            assert_eq!(checked_bias(&p), Err(ContinuousMetricError::NonFiniteInput));
        }

        let overflow = pairs(&[(f64::MAX, -f64::MAX)]);
        assert_eq!(
            checked_mae(&overflow),
            Err(ContinuousMetricError::NonFiniteResult)
        );
        assert_eq!(
            checked_rmse(&overflow),
            Err(ContinuousMetricError::NonFiniteResult)
        );

        let mixed = pairs(&[(12.0, 10.0), (18.0, 20.0)]);
        assert!((checked_mae(&mixed).unwrap() - mae(&mixed)).abs() < 1e-12);
        assert!((checked_rmse(&mixed).unwrap() - rmse(&mixed)).abs() < 1e-12);
        assert!((checked_bias(&mixed).unwrap() - bias(&mixed)).abs() < 1e-12);
    }

    #[test]
    fn empty_input() {
        assert_eq!(mae(&[]), 0.0);
        assert_eq!(rmse(&[]), 0.0);
        assert_eq!(bias(&[]), 0.0);
    }

    #[test]
    fn perfect_forecast() {
        let p = pairs(&[(10.0, 10.0), (20.0, 20.0), (30.0, 30.0)]);
        assert_eq!(mae(&p), 0.0);
        assert_eq!(rmse(&p), 0.0);
        assert_eq!(bias(&p), 0.0);
    }

    #[test]
    fn constant_error() {
        // All predictions 2.0 above observed
        let p = pairs(&[(12.0, 10.0), (22.0, 20.0), (32.0, 30.0)]);
        assert!((mae(&p) - 2.0).abs() < 1e-10);
        assert!((rmse(&p) - 2.0).abs() < 1e-10);
        assert!((bias(&p) - 2.0).abs() < 1e-10);
    }

    #[test]
    fn mixed_errors() {
        let p = pairs(&[(12.0, 10.0), (18.0, 20.0)]); // +2, -2
        assert!((mae(&p) - 2.0).abs() < 1e-10);
        assert!((rmse(&p) - 2.0).abs() < 1e-10);
        assert!((bias(&p) - 0.0).abs() < 1e-10); // errors cancel
    }

    #[test]
    fn rmse_penalizes_outliers() {
        // One big error vs many small errors
        let big = pairs(&[(10.0, 0.0)]); // error = 10
        let small = pairs(&[(1.0, 0.0), (1.0, 0.0), (1.0, 0.0)]); // errors = 1,1,1
        // MAE: big=10, small=1  |  RMSE: big=10, small=1
        // But if we combine: one big + three small
        let mixed = pairs(&[(10.0, 0.0), (1.0, 0.0), (1.0, 0.0), (1.0, 0.0)]);
        let mixed_mae = mae(&mixed); // (10+1+1+1)/4 = 3.25
        let mixed_rmse = rmse(&mixed); // sqrt((100+1+1+1)/4) = sqrt(25.75) ≈ 5.07
        assert!(mixed_rmse > mixed_mae); // RMSE always >= MAE
        assert!((mixed_mae - 3.25).abs() < 1e-10);
        // Verify RMSE > MAE relationship
        assert!(rmse(&big) >= mae(&big));
        assert!(rmse(&small) >= mae(&small));
    }
}
