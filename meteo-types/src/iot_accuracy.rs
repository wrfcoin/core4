//! IoT sensor accuracy verification metrics.
//!
//! Types for representing how accurate an IoT sensor's readings are compared to
//! reference values (official weather stations or consensus of nearby sensors).
//! Used in the WRFCoin reward pipeline where more accurate sensors earn higher rewards.

use serde::{Deserialize, Serialize};

use crate::DataQualityBand;

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

/// Errors returned by IoT accuracy metric validation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IoTAccuracyError {
    /// The MAE value is not finite or is negative.
    InvalidMae,
    /// The RMSE value is not finite or is negative.
    InvalidRmse,
    /// The bias value is not finite.
    InvalidBias,
    /// The correlation value is not finite or not in \[-1.0, 1.0\].
    InvalidCorrelation,
    /// The accuracy score is not finite or not in \[0.0, 1.0\].
    InvalidAccuracyScore,
    /// The sample count is zero.
    ZeroSampleCount,
}

impl core::fmt::Display for IoTAccuracyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidMae => write!(f, "mae must be finite and non-negative"),
            Self::InvalidRmse => write!(f, "rmse must be finite and non-negative"),
            Self::InvalidBias => write!(f, "bias must be finite"),
            Self::InvalidCorrelation => write!(f, "correlation must be finite and in [-1, 1]"),
            Self::InvalidAccuracyScore => {
                write!(f, "accuracy_score must be finite and in [0, 1]")
            }
            Self::ZeroSampleCount => write!(f, "sample count must be greater than zero"),
        }
    }
}

impl std::error::Error for IoTAccuracyError {}

// ---------------------------------------------------------------------------
// SensorReferencePair
// ---------------------------------------------------------------------------

/// A single sensor reading paired with a reference (ground truth) value.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SensorReferencePair {
    /// Value reported by the IoT sensor.
    pub sensor_value: f64,
    /// Reference value from an official station or consensus.
    pub reference_value: f64,
}

impl SensorReferencePair {
    /// Create a new sensor/reference pair.
    pub fn new(sensor_value: f64, reference_value: f64) -> Self {
        Self {
            sensor_value,
            reference_value,
        }
    }

    /// Signed error (sensor minus reference). Positive means sensor reads high.
    pub fn error(&self) -> f64 {
        self.sensor_value - self.reference_value
    }

    /// Absolute error.
    pub fn abs_error(&self) -> f64 {
        (self.sensor_value - self.reference_value).abs()
    }
}

// ---------------------------------------------------------------------------
// SensorAccuracyMetrics
// ---------------------------------------------------------------------------

/// Accuracy metrics for an IoT sensor compared against reference observations.
///
/// All error metrics use the same units as the underlying measurement (e.g.,
/// degrees C for temperature sensors, hPa for pressure sensors).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorAccuracyMetrics {
    /// Mean Absolute Error. Non-negative.
    pub mae: f64,
    /// Root Mean Squared Error. Non-negative.
    pub rmse: f64,
    /// Mean signed bias (sensor - reference). Positive means sensor reads high.
    pub bias: f64,
    /// Pearson correlation coefficient. In \[-1.0, 1.0\].
    pub correlation: f64,
    /// Number of comparison pairs used to compute these metrics.
    pub sample_count: u32,
    /// Composite accuracy score in \[0.0, 1.0\] where 1.0 is perfect.
    pub accuracy_score: f64,
}

impl SensorAccuracyMetrics {
    /// Compute accuracy metrics from a slice of sensor/reference pairs.
    ///
    /// Returns [`IoTAccuracyError::ZeroSampleCount`] if `pairs` is empty.
    pub fn from_pairs(pairs: &[SensorReferencePair]) -> Result<Self, IoTAccuracyError> {
        if pairs.is_empty() {
            return Err(IoTAccuracyError::ZeroSampleCount);
        }

        let n = pairs.len() as f64;

        // Means
        let sum_abs_err: f64 = pairs.iter().map(|p| p.abs_error()).sum();
        let sum_sq_err: f64 = pairs.iter().map(|p| p.error() * p.error()).sum();
        let sum_err: f64 = pairs.iter().map(|p| p.error()).sum();

        let mae = sum_abs_err / n;
        let rmse = (sum_sq_err / n).sqrt();
        let bias = sum_err / n;
        if !mae.is_finite() || mae < 0.0 {
            return Err(IoTAccuracyError::InvalidMae);
        }
        if !rmse.is_finite() || rmse < 0.0 {
            return Err(IoTAccuracyError::InvalidRmse);
        }
        if !bias.is_finite() {
            return Err(IoTAccuracyError::InvalidBias);
        }

        // Reference statistics for correlation and accuracy_score using first-element
        // shift to avoid catastrophic cancellation under large common offsets.
        let ref0 = pairs[0].reference_value;
        let sen0 = pairs[0].sensor_value;
        if !ref0.is_finite() || !sen0.is_finite() {
            return Err(IoTAccuracyError::InvalidCorrelation);
        }
        let mean_dref: f64 = pairs.iter().map(|p| p.reference_value - ref0).sum::<f64>() / n;
        let mean_dsen: f64 = pairs.iter().map(|p| p.sensor_value - sen0).sum::<f64>() / n;
        if !mean_dref.is_finite() || !mean_dsen.is_finite() {
            return Err(IoTAccuracyError::InvalidCorrelation);
        }

        let var_ref: f64 = pairs
            .iter()
            .map(|p| ((p.reference_value - ref0) - mean_dref).powi(2))
            .sum::<f64>()
            / n;
        let var_sen: f64 = pairs
            .iter()
            .map(|p| ((p.sensor_value - sen0) - mean_dsen).powi(2))
            .sum::<f64>()
            / n;
        let cov: f64 = pairs
            .iter()
            .map(|p| {
                ((p.sensor_value - sen0) - mean_dsen) * ((p.reference_value - ref0) - mean_dref)
            })
            .sum::<f64>()
            / n;

        let std_ref = var_ref.sqrt();
        let std_sen = var_sen.sqrt();
        if !var_ref.is_finite()
            || !var_sen.is_finite()
            || !cov.is_finite()
            || !std_ref.is_finite()
            || !std_sen.is_finite()
        {
            return Err(IoTAccuracyError::InvalidCorrelation);
        }

        // Pearson correlation — 0.0 for degenerate (zero variance) cases
        let correlation = if std_ref > 0.0 && std_sen > 0.0 {
            let r = cov / (std_ref * std_sen);
            if !r.is_finite() {
                return Err(IoTAccuracyError::InvalidCorrelation);
            }
            r.clamp(-1.0, 1.0)
        } else {
            0.0
        };

        // Accuracy score: skill-score formula (same as forecast-score crate)
        let accuracy_score = if std_ref > 0.0 {
            (1.0 - rmse / std_ref).clamp(0.0, 1.0)
        } else if rmse == 0.0 {
            1.0
        } else {
            0.0
        };

        Ok(Self {
            mae,
            rmse,
            bias,
            correlation,
            sample_count: pairs.len() as u32,
            accuracy_score,
        })
    }

    /// Validate that all fields are finite and within expected ranges.
    #[must_use = "validation errors must be handled"]
    pub fn validate(&self) -> Result<(), IoTAccuracyError> {
        if !self.mae.is_finite() || self.mae < 0.0 {
            return Err(IoTAccuracyError::InvalidMae);
        }
        if !self.rmse.is_finite() || self.rmse < 0.0 {
            return Err(IoTAccuracyError::InvalidRmse);
        }
        if !self.bias.is_finite() {
            return Err(IoTAccuracyError::InvalidBias);
        }
        if !self.correlation.is_finite() || !(-1.0..=1.0).contains(&self.correlation) {
            return Err(IoTAccuracyError::InvalidCorrelation);
        }
        if !self.accuracy_score.is_finite() || !(0.0..=1.0).contains(&self.accuracy_score) {
            return Err(IoTAccuracyError::InvalidAccuracyScore);
        }
        if self.sample_count == 0 {
            return Err(IoTAccuracyError::ZeroSampleCount);
        }
        Ok(())
    }

    /// Compute Pearson correlation, returning `None` when undefined (empty, single
    /// pair, or zero variance in either series) or when inputs are non-finite.
    pub fn checked_correlation(pairs: &[SensorReferencePair]) -> Option<f64> {
        if pairs.len() < 2
            || pairs
                .iter()
                .any(|p| !p.sensor_value.is_finite() || !p.reference_value.is_finite())
        {
            return None;
        }
        let n = pairs.len() as f64;
        let ref0 = pairs[0].reference_value;
        let sen0 = pairs[0].sensor_value;
        let mean_dref = pairs.iter().map(|p| p.reference_value - ref0).sum::<f64>() / n;
        let mean_dsen = pairs.iter().map(|p| p.sensor_value - sen0).sum::<f64>() / n;
        let var_ref = pairs
            .iter()
            .map(|p| ((p.reference_value - ref0) - mean_dref).powi(2))
            .sum::<f64>()
            / n;
        let var_sen = pairs
            .iter()
            .map(|p| ((p.sensor_value - sen0) - mean_dsen).powi(2))
            .sum::<f64>()
            / n;
        let cov = pairs
            .iter()
            .map(|p| {
                ((p.sensor_value - sen0) - mean_dsen) * ((p.reference_value - ref0) - mean_dref)
            })
            .sum::<f64>()
            / n;
        let denom = var_ref.sqrt() * var_sen.sqrt();
        if !denom.is_finite() || denom <= 0.0 {
            return None;
        }
        let r = cov / denom;
        r.is_finite().then_some(r.clamp(-1.0, 1.0))
    }

    /// Classify this accuracy into a [`SensorAccuracyBand`] after validating all fields.
    pub fn try_band(&self) -> Result<SensorAccuracyBand, IoTAccuracyError> {
        self.validate()?;
        Ok(self.band())
    }

    /// Map this accuracy to a [`DataQualityBand`] after validating all fields.
    pub fn try_quality_band(&self) -> Result<DataQualityBand, IoTAccuracyError> {
        Ok(self.try_band()?.to_quality_band())
    }

    /// Classify this accuracy into a [`SensorAccuracyBand`].
    pub fn band(&self) -> SensorAccuracyBand {
        SensorAccuracyBand::from_score(self.accuracy_score)
    }

    /// Map this accuracy to the equivalent [`DataQualityBand`].
    pub fn quality_band(&self) -> DataQualityBand {
        self.band().to_quality_band()
    }
}

// ---------------------------------------------------------------------------
// SensorAccuracyBand
// ---------------------------------------------------------------------------

/// Classification of sensor accuracy for reward calculation.
///
/// Thresholds: Excellent >= 0.90, Good >= 0.75, Marginal >= 0.50, Poor < 0.50.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SensorAccuracyBand {
    /// Excellent accuracy — full reward eligibility.
    Excellent,
    /// Good accuracy — standard reward eligibility.
    Good,
    /// Marginal accuracy — reduced rewards, flagged for calibration.
    Marginal,
    /// Poor accuracy — no rewards, may trigger slashing.
    Poor,
}

impl SensorAccuracyBand {
    /// Classify an accuracy score into a band.
    pub fn from_score(accuracy_score: f64) -> Self {
        if accuracy_score >= 0.90 {
            Self::Excellent
        } else if accuracy_score >= 0.75 {
            Self::Good
        } else if accuracy_score >= 0.50 {
            Self::Marginal
        } else {
            Self::Poor
        }
    }

    /// Checked classification rejecting non-finite or out-of-domain scores
    /// instead of mapping them to [`Self::Poor`].
    pub fn try_from_score(accuracy_score: f64) -> Result<Self, IoTAccuracyError> {
        if !accuracy_score.is_finite() || !(0.0..=1.0).contains(&accuracy_score) {
            return Err(IoTAccuracyError::InvalidAccuracyScore);
        }
        Ok(Self::from_score(accuracy_score))
    }

    /// Convert to the corresponding [`DataQualityBand`].
    pub fn to_quality_band(self) -> DataQualityBand {
        match self {
            Self::Excellent => DataQualityBand::High,
            Self::Good => DataQualityBand::Borderline,
            Self::Marginal => DataQualityBand::WarningOnly,
            Self::Poor => DataQualityBand::Low,
        }
    }
}

impl core::fmt::Display for SensorAccuracyBand {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Excellent => write!(f, "Excellent"),
            Self::Good => write!(f, "Good"),
            Self::Marginal => write!(f, "Marginal"),
            Self::Poor => write!(f, "Poor"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_reference_scores_only_exact_readings_as_perfect() {
        let exact = [SensorReferencePair::new(5.0, 5.0); 2];
        let offset = [SensorReferencePair::new(5.5, 5.0); 2];
        let exact = SensorAccuracyMetrics::from_pairs(&exact).unwrap();
        let offset = SensorAccuracyMetrics::from_pairs(&offset).unwrap();
        assert_eq!((exact.accuracy_score, offset.accuracy_score), (1.0, 0.0),
            "a nonzero error against a constant reference must not score as perfect");
        assert_eq!((exact.correlation, offset.correlation), (0.0, 0.0));
    }

    #[test]
    fn checked_correlation_surfaces_undefined_degenerate_cases() {
        assert_eq!(SensorAccuracyMetrics::checked_correlation(&[]), None);
        assert_eq!(
            SensorAccuracyMetrics::checked_correlation(&[SensorReferencePair::new(1.0, 1.0)]),
            None
        );
        assert_eq!(
            SensorAccuracyMetrics::checked_correlation(&[
                SensorReferencePair::new(5.0, 5.0),
                SensorReferencePair::new(5.0, 5.0),
            ]),
            None
        );
        assert_eq!(
            SensorAccuracyMetrics::checked_correlation(&[
                SensorReferencePair::new(5.0, 1.0),
                SensorReferencePair::new(5.0, 3.0),
            ]),
            None
        );
        let r = SensorAccuracyMetrics::checked_correlation(&[
            SensorReferencePair::new(1.0, 1.0),
            SensorReferencePair::new(2.0, 2.0),
            SensorReferencePair::new(3.0, 3.0),
        ])
        .expect("defined correlation");
        assert!((r - 1.0).abs() < 1e-12);
    }

    #[test]
    fn large_common_offset_preserves_correlation_and_residuals() {
        let base = vec![
            SensorReferencePair::new(10.0, 10.5),
            SensorReferencePair::new(12.0, 11.8),
            SensorReferencePair::new(15.0, 15.2),
            SensorReferencePair::new(18.0, 17.5),
        ];
        let offset = 1.0e9;
        let shifted: Vec<_> = base
            .iter()
            .map(|p| SensorReferencePair::new(p.sensor_value + offset, p.reference_value + offset))
            .collect();
        let m_base = SensorAccuracyMetrics::from_pairs(&base).unwrap();
        let m_shift = SensorAccuracyMetrics::from_pairs(&shifted).unwrap();
        assert!((m_base.mae - m_shift.mae).abs() < 1e-6);
        assert!((m_base.rmse - m_shift.rmse).abs() < 1e-6);
        assert!((m_base.bias - m_shift.bias).abs() < 1e-6);
        assert!((-1.0..=1.0).contains(&m_shift.correlation));
        assert!((m_base.correlation - m_shift.correlation).abs() < 1e-6);
    }

    #[test]
    fn try_band_rejects_inconsistent_struct_and_checks_thresholds() {
        let bad_zero = SensorAccuracyMetrics {
            mae: 0.0,
            rmse: 0.0,
            bias: 0.0,
            correlation: 0.0,
            sample_count: 0,
            accuracy_score: 0.95,
        };
        assert_eq!(bad_zero.try_band(), Err(IoTAccuracyError::ZeroSampleCount));
        let bad_corr = SensorAccuracyMetrics {
            correlation: 1.5,
            sample_count: 1,
            ..bad_zero
        };
        assert_eq!(bad_corr.try_quality_band(), Err(IoTAccuracyError::InvalidCorrelation));

        assert_eq!(SensorAccuracyBand::from_score(0.90), SensorAccuracyBand::Excellent);
        assert_eq!(SensorAccuracyBand::from_score(0.90).to_quality_band(), DataQualityBand::High);
        assert_eq!(SensorAccuracyBand::from_score(0.90 - f64::EPSILON), SensorAccuracyBand::Good);
        assert_eq!(SensorAccuracyBand::from_score(0.75), SensorAccuracyBand::Good);
        assert_eq!(SensorAccuracyBand::from_score(0.75).to_quality_band(), DataQualityBand::Borderline);
        assert_eq!(SensorAccuracyBand::from_score(0.75 - f64::EPSILON), SensorAccuracyBand::Marginal);
        assert_eq!(SensorAccuracyBand::from_score(0.50), SensorAccuracyBand::Marginal);
        assert_eq!(SensorAccuracyBand::from_score(0.50).to_quality_band(), DataQualityBand::WarningOnly);
        assert_eq!(SensorAccuracyBand::from_score(0.50 - f64::EPSILON), SensorAccuracyBand::Poor);
        assert_eq!(SensorAccuracyBand::from_score(0.50 - f64::EPSILON).to_quality_band(), DataQualityBand::Low);
    }

    #[test]
    fn finite_extreme_shift_overflow_fails_instead_of_excellent() {
        let extremes = [
            SensorReferencePair::new(-f64::MAX, -f64::MAX),
            SensorReferencePair::new(f64::MAX, f64::MAX),
        ];
        assert!(SensorAccuracyMetrics::from_pairs(&extremes).is_err());

        // Genuine constant matching pairs still succeed cleanly.
        let constant = [
            SensorReferencePair::new(20.0, 20.0),
            SensorReferencePair::new(20.0, 20.0),
        ];
        let m = SensorAccuracyMetrics::from_pairs(&constant).unwrap();
        assert_eq!(m.correlation, 0.0);
        assert_eq!(m.accuracy_score, 1.0);
        assert_eq!(m.try_band(), Ok(SensorAccuracyBand::Excellent));
    }
}

#[cfg(test)]
mod checked_band_tests {
    use super::*;

    #[test]
    fn try_from_score_distinguishes_invalid_from_valid_poor() {
        assert_eq!(SensorAccuracyBand::try_from_score(0.0), Ok(SensorAccuracyBand::Poor));
        assert_eq!(SensorAccuracyBand::try_from_score(0.49), Ok(SensorAccuracyBand::Poor));
        assert_eq!(SensorAccuracyBand::try_from_score(0.50), Ok(SensorAccuracyBand::Marginal));
        assert_eq!(SensorAccuracyBand::try_from_score(0.75), Ok(SensorAccuracyBand::Good));
        assert_eq!(SensorAccuracyBand::try_from_score(0.90), Ok(SensorAccuracyBand::Excellent));
        assert_eq!(SensorAccuracyBand::try_from_score(1.0), Ok(SensorAccuracyBand::Excellent));

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01, 1.01] {
            assert_eq!(
                SensorAccuracyBand::try_from_score(bad),
                Err(IoTAccuracyError::InvalidAccuracyScore)
            );
        }
    }
}
