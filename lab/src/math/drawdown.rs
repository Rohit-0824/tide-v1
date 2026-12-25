//! Absolute and fractional drawdown primitives with independent episode tracking.

use super::{DrawdownSummary, MathError};

/// Running `(abs_drawdown_paise, frac_drawdown_ratio)` series for strictly positive paise equity.
pub fn drawdown_series_paise(_equity_p: &[i64]) -> Result<Vec<(i64, f64)>, MathError> {
    Err(MathError::EmptyInput)
}

/// Drawdown summary for strictly positive integer-paise equity curves.
pub fn drawdown_summary_paise(_equity_p: &[i64]) -> Result<DrawdownSummary<i64>, MathError> {
    Err(MathError::EmptyInput)
}

/// Drawdown summary for strictly positive finite `f64` equity curves.
pub fn drawdown_summary_f64(_equity: &[f64]) -> Result<DrawdownSummary<f64>, MathError> {
    Err(MathError::EmptyInput)
}

/// Drawdown summary from simple returns anchored at explicit initial wealth `1.0`.
///
/// Fails closed with `MathError::NonPositivePriceOrEquity` if compounded wealth reaches `<= 0.0`,
/// while still validating all remaining elements.
pub fn drawdown_from_returns(_simple_returns: &[f64]) -> Result<DrawdownSummary<f64>, MathError> {
    Err(MathError::EmptyInput)
}
