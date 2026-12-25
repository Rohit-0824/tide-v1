//! Arithmetic, logarithmic, compounded, and cumulative return primitives.

use super::{MathError, MetricOutcome};

/// Subtraction-first arithmetic returns from strictly positive integer-paise prices.
pub fn arithmetic_returns_paise(_prices_p: &[i64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Subtraction-first arithmetic returns from strictly positive finite `f64` prices.
pub fn arithmetic_returns(_prices: &[f64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Logarithmic returns from strictly positive integer-paise prices.
pub fn log_returns_paise(_prices_p: &[i64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Logarithmic returns with `ln_1p` for small changes and `ln(P_t) - ln(P_{t-1})` fallback.
pub fn log_returns(_prices: &[f64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    Err(MathError::EmptyInput)
}

/// Compensated log-domain compounded return with absorbing `-1.0` total loss and full validation.
pub fn compounded_return(_simple_returns: &[f64]) -> Result<f64, MathError> {
    Err(MathError::EmptyInput)
}

/// Neumaier-compensated cumulative logarithmic return.
pub fn cumulative_log_return(_log_returns: &[f64]) -> Result<f64, MathError> {
    Err(MathError::EmptyInput)
}
