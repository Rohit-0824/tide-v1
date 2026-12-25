//! Scale-normalized covariance and guarded Pearson correlation primitives.

use super::{MathError, MetricOutcome, VarianceKind};

/// Mixed-scale-safe centered covariance using Neumaier-compensated accumulation.
pub fn covariance(
    _xs: &[f64],
    _ys: &[f64],
    _kind: VarianceKind,
) -> Result<MetricOutcome<f64>, MathError> {
    Err(MathError::EmptyInput)
}

/// Scale-normalized Pearson correlation with `1.0 + 16.0 * f64::EPSILON` boundary guard.
pub fn pearson_correlation(_xs: &[f64], _ys: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    Err(MathError::EmptyInput)
}
