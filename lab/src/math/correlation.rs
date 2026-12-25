//! Scale-normalized covariance and guarded Pearson correlation primitives.

use super::dispersion::scaled_centered;
use super::{
    canonical_zero, neumaier_sum, validate_all_finite, MathError, MetricOutcome,
    UnavailableReason, VarianceKind,
};

/// Representable ULP boundary tolerance (`16 ULP ≈ 3.55e-15`) around `[-1.0, 1.0]`.
const CORR_OVERSHOOT_GUARD: f64 = 1.0 + 16.0 * f64::EPSILON;

/// Mixed-scale-safe centered covariance using Neumaier-compensated accumulation.
pub fn covariance(
    xs: &[f64],
    ys: &[f64],
    kind: VarianceKind,
) -> Result<MetricOutcome<f64>, MathError> {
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

    let (inv_x, sx, ux) = scaled_centered(xs);
    let (inv_y, sy, uy) = scaled_centered(ys);
    if sx == 0.0 || sy == 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let q_xy = neumaier_sum(ux.iter().zip(&uy).map(|(&a, &b)| a * b)) / denom;
    if q_xy == 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }

    let inv_prod = inv_x * inv_y;
    let cov = if inv_x != inv_y && inv_prod.is_finite() && inv_prod != 0.0 {
        let prod_q = (sx * q_xy) * sy;
        if prod_q.is_finite() {
            prod_q * inv_prod
        } else {
            ((sx * inv_prod) * q_xy) * sy
        }
    } else {
        ((sx * q_xy) * inv_x) * (sy * inv_y)
    };
    if !cov.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(cov)))
}

/// Scale-normalized Pearson correlation with `1.0 + 16.0 * f64::EPSILON` boundary guard.
pub fn pearson_correlation(xs: &[f64], ys: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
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
    if xs.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: xs.len(),
            },
        ));
    }

    let (_, sx, ux) = scaled_centered(xs);
    let (_, sy, uy) = scaled_centered(ys);
    match (sx == 0.0, sy == 0.0) {
        (true, true) => {
            return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
                series: "both",
            }));
        }
        (true, false) => {
            return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
                series: "x",
            }));
        }
        (false, true) => {
            return Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance {
                series: "y",
            }));
        }
        (false, false) => {}
    }

    let c_xy = neumaier_sum(ux.iter().zip(&uy).map(|(&a, &b)| a * b));
    let c_xx = neumaier_sum(ux.iter().map(|&a| a * a));
    let c_yy = neumaier_sum(uy.iter().map(|&b| b * b));
    let denom = c_xx.sqrt() * c_yy.sqrt();
    let r = c_xy / denom;
    if !r.is_finite() || r.abs() > CORR_OVERSHOOT_GUARD {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(r.clamp(-1.0, 1.0))))
}
