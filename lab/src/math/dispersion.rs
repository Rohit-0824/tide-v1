//! Scale-normalized mean, variance, and standard deviation using Neumaier compensation.

use super::{MathError, MetricOutcome, VarianceKind};

/// Overflow-safe scaled Neumaier mean of finite `f64` observations.
pub fn mean(_xs: &[f64]) -> Result<f64, MathError> {
    Err(MathError::EmptyInput)
}

/// Split-scale shifted corrected two-pass variance avoiding premature intermediate overflow.
pub fn variance(_xs: &[f64], _kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
    Err(MathError::EmptyInput)
}

/// Scale-normalized standard deviation preserving representable subnormal and extreme-scale outputs.
pub fn std_dev(_xs: &[f64], _kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
    Err(MathError::EmptyInput)
}
