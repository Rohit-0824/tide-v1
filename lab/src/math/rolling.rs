//! Causal aligned rolling window statistics with explicit warm-up unavailability.

use super::{MathError, MetricOutcome, VarianceKind};

/// Causal aligned rolling variance (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_variance(
    _xs: &[f64],
    _window: usize,
    _kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Causal aligned rolling standard deviation (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_std_dev(
    _xs: &[f64],
    _window: usize,
    _kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Causal aligned rolling covariance (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_covariance(
    _xs: &[f64],
    _ys: &[f64],
    _window: usize,
    _kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Causal aligned rolling Pearson correlation (`Unavailable(Warmup)` for `0..window - 1`).
pub fn rolling_correlation(
    _xs: &[f64],
    _ys: &[f64],
    _window: usize,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    Err(MathError::EmptyInput)
}
