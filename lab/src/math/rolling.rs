//! Causal aligned rolling window statistics with explicit warm-up unavailability.

use super::{
    covariance, pearson_correlation, std_dev, validate_all_finite, variance, MathError,
    MetricOutcome, UnavailableReason, VarianceKind,
};

#[inline]
fn validate_window(window: usize, series_len: usize, min_window: usize) -> Result<(), MathError> {
    if window < min_window || window > series_len {
        return Err(MathError::InvalidWindow { window, series_len });
    }
    Ok(())
}

/// Causal aligned rolling variance (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_variance(
    xs: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let min_w = match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    };
    validate_window(window, xs.len(), min_w)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(variance(&xs[(t + 1 - window)..=t], kind)?);
        }
    }
    Ok(out)
}

/// Causal aligned rolling standard deviation (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_std_dev(
    xs: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let min_w = match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    };
    validate_window(window, xs.len(), min_w)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(std_dev(&xs[(t + 1 - window)..=t], kind)?);
        }
    }
    Ok(out)
}

/// Causal aligned rolling covariance (`Unavailable(Warmup)` for indices `0..window - 1`).
pub fn rolling_covariance(
    xs: &[f64],
    ys: &[f64],
    window: usize,
    kind: VarianceKind,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.len() != ys.len() {
        return Err(MathError::LengthMismatch {
            left: xs.len(),
            right: ys.len(),
        });
    }
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_all_finite(ys)?;
    let min_w = match kind {
        VarianceKind::Sample => 2,
        VarianceKind::Population => 1,
    };
    validate_window(window, xs.len(), min_w)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(covariance(
                &xs[(t + 1 - window)..=t],
                &ys[(t + 1 - window)..=t],
                kind,
            )?);
        }
    }
    Ok(out)
}

/// Causal aligned rolling Pearson correlation (`Unavailable(Warmup)` for `0..window - 1`).
pub fn rolling_correlation(
    xs: &[f64],
    ys: &[f64],
    window: usize,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    if xs.len() != ys.len() {
        return Err(MathError::LengthMismatch {
            left: xs.len(),
            right: ys.len(),
        });
    }
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    validate_all_finite(ys)?;
    validate_window(window, xs.len(), 2)?;

    let mut out = Vec::with_capacity(xs.len());
    for t in 0..xs.len() {
        if t + 1 < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
        } else {
            out.push(pearson_correlation(
                &xs[(t + 1 - window)..=t],
                &ys[(t + 1 - window)..=t],
            )?);
        }
    }
    Ok(out)
}
