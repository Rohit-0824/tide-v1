//! Skewness, raw kurtosis, and Sharpe ratio — TDD RED stub (V6-16 Slice 2).

use super::{MathError, MetricOutcome, VarianceKind};

pub fn skewness(xs: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    let _ = xs;
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn raw_kurtosis(xs: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    let _ = xs;
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}

pub fn sharpe_ratio(
    returns: &[f64],
    risk_free_rate: f64,
    kind: VarianceKind,
    annualization_factor: Option<f64>,
) -> Result<MetricOutcome<f64>, MathError> {
    let _ = (returns, risk_free_rate, kind, annualization_factor);
    Err(MathError::InvalidParameter {
        name: "unimplemented",
    })
}
