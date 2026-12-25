//! Scale-normalized mean, variance, and standard deviation using Neumaier compensation.

use super::{
    canonical_zero, neumaier_sum, validate_all_finite, MathError, MetricOutcome,
    UnavailableReason, VarianceKind,
};

/// Exact power-of-2 pre-scaling `(scale_in, inv_scale_in)` to keep mantissas untouched
/// while avoiding intermediate overflow (`> 1e150`) or subnormal underflow (`< 1e-150`).
#[inline]
pub(crate) fn pow2_scale(max_abs: f64) -> (f64, f64) {
    if max_abs > 1e150 {
        let s_in = f64::from_bits(((1023_i64 - 600) as u64) << 52);
        let inv_s = f64::from_bits(((1023_i64 + 600) as u64) << 52);
        (s_in, inv_s)
    } else if max_abs < 1e-150 {
        let s_in = f64::from_bits(((1023_i64 + 600) as u64) << 52);
        let inv_s = f64::from_bits(((1023_i64 - 600) as u64) << 52);
        (s_in, inv_s)
    } else {
        (1.0, 1.0)
    }
}

/// Pre-scaled shifted corrected two-pass centering.
///
/// Returns `(inv_scale, s_z, unit_deviations)` where original centered deviations satisfy
/// `d_i = unit_deviations[i] * s_z * inv_scale`. Assumes `xs` is non-empty and all finite.
pub(crate) fn scaled_centered(xs: &[f64]) -> (f64, f64, Vec<f64>) {
    let mut max_abs = 0.0_f64;
    for &x in xs {
        let a = x.abs();
        if a > max_abs {
            max_abs = a;
        }
    }
    if max_abs == 0.0 {
        return (1.0, 0.0, Vec::new());
    }
    let (s_in, inv_s) = pow2_scale(max_abs);
    let n = xs.len() as f64;
    let shift = xs[0] * s_in;

    let mut ys = Vec::with_capacity(xs.len());
    for &x in xs {
        ys.push(x * s_in - shift);
    }
    let mean_y = neumaier_sum(ys.iter().copied()) / n;

    let mut ds = Vec::with_capacity(xs.len());
    for y in ys {
        ds.push(y - mean_y);
    }
    // Second-pass residual mean correction to suppress cancellation drift.
    let corr = neumaier_sum(ds.iter().copied()) / n;
    let mut s_z = 0.0_f64;
    for d in &mut ds {
        *d -= corr;
        let a = d.abs();
        if a > s_z {
            s_z = a;
        }
    }
    if s_z == 0.0 {
        return (inv_s, 0.0, Vec::new());
    }
    for d in &mut ds {
        *d /= s_z;
    }
    (inv_s, s_z, ds)
}

/// Overflow-safe scaled Neumaier mean of finite `f64` observations.
pub fn mean(xs: &[f64]) -> Result<f64, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let mut max_abs = 0.0_f64;
    for &x in xs {
        let a = x.abs();
        if a > max_abs {
            max_abs = a;
        }
    }
    if max_abs == 0.0 {
        return Ok(0.0);
    }
    let (s_in, inv_s) = pow2_scale(max_abs);
    let scaled_mean = neumaier_sum(xs.iter().map(|&x| x * s_in)) / (xs.len() as f64);
    let out = scaled_mean * inv_s;
    if !out.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(canonical_zero(out))
}

/// Split-scale shifted corrected two-pass variance avoiding premature intermediate overflow.
///
/// Exact zero variance (`s_z == 0.0`) and legitimate subnormal underflow to `+0.0` both
/// return `Ok(MetricOutcome::Available(0.0))`; correlation separates exact zero explicitly.
pub fn variance(xs: &[f64], kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let n = xs.len();
    let denom = match kind {
        VarianceKind::Sample => {
            if n < 2 {
                return Ok(MetricOutcome::Unavailable(
                    UnavailableReason::InsufficientObservations {
                        required: 2,
                        actual: n,
                    },
                ));
            }
            (n - 1) as f64
        }
        VarianceKind::Population => {
            if n == 1 {
                return Ok(MetricOutcome::Available(0.0));
            }
            n as f64
        }
    };
    let (inv_s, s_z, u) = scaled_centered(xs);
    if s_z == 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let q = neumaier_sum(u.iter().map(|&v| v * v)) / denom;
    let a = (s_z * q) * inv_s;
    let b = s_z * inv_s;
    let var = a * b;
    if !var.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(var)))
}

/// Scale-normalized standard deviation preserving representable subnormal and extreme-scale outputs.
pub fn std_dev(xs: &[f64], kind: VarianceKind) -> Result<MetricOutcome<f64>, MathError> {
    if xs.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(xs)?;
    let n = xs.len();
    let denom = match kind {
        VarianceKind::Sample => {
            if n < 2 {
                return Ok(MetricOutcome::Unavailable(
                    UnavailableReason::InsufficientObservations {
                        required: 2,
                        actual: n,
                    },
                ));
            }
            (n - 1) as f64
        }
        VarianceKind::Population => {
            if n == 1 {
                return Ok(MetricOutcome::Available(0.0));
            }
            n as f64
        }
    };
    let (inv_s, s_z, u) = scaled_centered(xs);
    if s_z == 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let q = neumaier_sum(u.iter().map(|&v| v * v)) / denom;
    let sd = (s_z * q.sqrt()) * inv_s;
    if !sd.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(sd)))
}
