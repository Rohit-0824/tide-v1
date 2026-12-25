//! Scale-invariant skewness, raw kurtosis, and Sharpe ratio (V6-16 Slice 2).
//!
//! Uses population central moments (`m3 / m2^(3/2)` and **raw** `m4 / m2^2`,
//! where Gaussian kurtosis = `3.0`, NOT excess `0.0`) as required by
//! Bailey & López de Prado (2012, 2014) PSR/DSR formulas.

use super::dispersion::{mean, scaled_centered, std_dev};
use super::{
    canonical_zero, neumaier_sum, validate_all_finite, MathError, MetricOutcome,
    UnavailableReason, VarianceKind,
};

/// Scale-invariant population skewness `m3 / m2^(3/2)` (requires `n >= 3`).
pub fn skewness(xs: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let n = xs.len();
    if n < 3 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 3,
                actual: n,
            },
        ));
    }
    let (_, s_z, u) = scaled_centered(xs);
    if s_z == 0.0 {
        return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
            series: "values",
        }));
    }
    let nf = n as f64;
    let m2 = neumaier_sum(u.iter().map(|&v| v * v)) / nf;
    if m2 == 0.0 {
        return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
            series: "values",
        }));
    }
    let m3 = neumaier_sum(u.iter().map(|&v| v * v * v)) / nf;
    let out = m3 / (m2 * m2.sqrt());
    if !out.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(out)))
}

/// Scale-invariant **raw** (non-excess) population kurtosis `m4 / m2^2` (normal = `3.0`, `n >= 4`).
pub fn raw_kurtosis(xs: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let n = xs.len();
    if n < 4 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 4,
                actual: n,
            },
        ));
    }
    let (_, s_z, u) = scaled_centered(xs);
    if s_z == 0.0 {
        return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
            series: "values",
        }));
    }
    let nf = n as f64;
    let m2 = neumaier_sum(u.iter().map(|&v| v * v)) / nf;
    if m2 == 0.0 {
        return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
            series: "values",
        }));
    }
    let m4 = neumaier_sum(u.iter().map(|&v| {
        let v2 = v * v;
        v2 * v2
    })) / nf;
    let out = m4 / (m2 * m2);
    if !out.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(out)))
}

/// Scale-safe Sharpe ratio over excess returns `r_i - risk_free_rate`.
///
/// Reuses Slice 1 `mean` and `std_dev`. Optional `annualization_factor` (e.g. `Some(252.0)`)
/// multiplies by `sqrt(annualization_factor)` and must be finite and strictly positive.
pub fn sharpe_ratio(
    returns: &[f64],
    risk_free_rate: f64,
    kind: VarianceKind,
    annualization_factor: Option<f64>,
) -> Result<MetricOutcome<f64>, MathError> {
    if returns.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(returns)?;
    if !risk_free_rate.is_finite() {
        return Err(MathError::InvalidParameter {
            name: "risk_free_rate",
        });
    }
    let ann_mult = match annualization_factor {
        None => 1.0,
        Some(k) if k.is_finite() && k > 0.0 => k.sqrt(),
        Some(_) => {
            return Err(MathError::InvalidParameter {
                name: "annualization_factor",
            })
        }
    };
    let n = returns.len();
    if matches!(kind, VarianceKind::Sample) && n < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n,
            },
        ));
    }
    let mut excess = Vec::with_capacity(n);
    for &r in returns {
        let e = r - risk_free_rate;
        if !e.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        excess.push(e);
    }
    let sd = match std_dev(&excess, kind)? {
        MetricOutcome::Available(v) => v,
        MetricOutcome::Unavailable(reason) => return Ok(MetricOutcome::Unavailable(reason)),
    };
    if sd == 0.0 {
        return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
            series: "returns",
        }));
    }
    let mu = mean(&excess)?;
    let out = (mu / sd) * ann_mult;
    if !out.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(out)))
}
