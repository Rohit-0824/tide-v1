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

/// Normalized EWMA weights plus the reliability weight `1 - sum w_i^2`.
struct EwmaWeightSet {
    weights: Vec<f64>,
    reliability: f64,
}

/// Builds normalized finite-sample geometric weights for `n >= 2` and `lambda` in `(0, 1)`.
///
/// Oldest-to-newest weights follow `w_i = (1 - lambda) * lambda^(n - 1 - i) / (1 - lambda^n)`.
/// `1 - lambda^n` is evaluated with `exp_m1`, weights are renormalized against their measured
/// Neumaier sum so they sum to one to rounding, and the reliability `1 - sum w_i^2` is computed
/// without cancellation via `(2T + T^2 - U) / S^2` where `S = sum_{k=0}^{n-1} lambda^k`,
/// `T = sum_{k=1}^{n-1} lambda^k`, `U = sum_{k=1}^{n-1} lambda^(2k)`.
fn ewma_weights(n: usize, lambda: f64) -> Result<EwmaWeightSet, MathError> {
    let nf = n as f64;
    let ln_lambda = lambda.ln();
    let one_minus_lambda = 1.0 - lambda;
    // `1 - lambda^n`, accurate even as `lambda -> 1`.
    let one_minus_pow_n = -(nf * ln_lambda).exp_m1();
    if !one_minus_pow_n.is_finite() || one_minus_pow_n <= 0.0 {
        return Err(MathError::NumericalOverflow);
    }
    // Geometric sum `S = (1 - lambda^n) / (1 - lambda) = sum_{k=0}^{n-1} lambda^k`.
    let geometric_sum = one_minus_pow_n / one_minus_lambda;
    if !geometric_sum.is_finite() || geometric_sum <= 0.0 {
        return Err(MathError::NumericalOverflow);
    }

    let mut raw = Vec::with_capacity(n);
    for i in 0..n {
        let exponent = (n - 1 - i) as f64;
        let value = (exponent * ln_lambda).exp();
        if !value.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        raw.push(value);
    }
    let mut weights = Vec::with_capacity(n);
    for &r in &raw {
        let w = r / geometric_sum;
        if !w.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        weights.push(w);
    }
    // Renormalize against the measured Neumaier sum so weights sum to one within rounding.
    let measured_sum = neumaier_sum(weights.iter().copied());
    if !measured_sum.is_finite() || measured_sum <= 0.0 {
        return Err(MathError::NumericalOverflow);
    }
    for w in &mut weights {
        *w /= measured_sum;
        if !w.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
    }

    // Reliability `1 - sum w_i^2` evaluated without catastrophic cancellation.
    let tail = -(((n - 1) as f64) * ln_lambda).exp_m1();
    let tail_sum = lambda * tail / one_minus_lambda;
    let squared_tail_sum = neumaier_sum(raw.iter().take(n - 1).map(|&r| r * r));
    let numerator = 2.0 * tail_sum + tail_sum * tail_sum - squared_tail_sum;
    if !numerator.is_finite() || numerator <= 0.0 {
        return Err(MathError::NumericalOverflow);
    }
    let denominator = geometric_sum * geometric_sum;
    if !denominator.is_finite() || denominator <= 0.0 {
        return Err(MathError::NumericalOverflow);
    }
    let reliability = numerator / denominator;
    if !reliability.is_finite() || reliability <= 0.0 {
        return Err(MathError::NumericalOverflow);
    }
    Ok(EwmaWeightSet {
        weights,
        reliability: reliability.min(1.0),
    })
}

/// Shared validation for the EWMA covariance estimators.
fn validate_ewma_inputs(xs: &[f64], ys: &[f64], lambda: f64) -> Result<(), MathError> {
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
    if !lambda.is_finite() || lambda <= 0.0 || lambda >= 1.0 {
        return Err(MathError::InvalidParameter { name: "lambda" });
    }
    Ok(())
}

/// Weighted covariance `sum w_i (x_i - mu_x) (y_i - mu_y)` over first-observation-shifted
/// deviations with Neumaier-compensated weighted means. Constant series return exact `0.0`.
fn weighted_covariance(xs: &[f64], ys: &[f64], weights: &[f64]) -> Result<f64, MathError> {
    let n = xs.len();
    let shift_x = xs[0];
    let shift_y = ys[0];
    let mut dx = Vec::with_capacity(n);
    let mut dy = Vec::with_capacity(n);
    let mut constant_x = true;
    let mut constant_y = true;
    for i in 0..n {
        let ux = xs[i] - shift_x;
        let uy = ys[i] - shift_y;
        if !ux.is_finite() || !uy.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        if ux != 0.0 {
            constant_x = false;
        }
        if uy != 0.0 {
            constant_y = false;
        }
        dx.push(ux);
        dy.push(uy);
    }
    if constant_x || constant_y {
        return Ok(0.0);
    }
    let mean_dx = neumaier_sum(weights.iter().zip(&dx).map(|(&w, &d)| w * d));
    let mean_dy = neumaier_sum(weights.iter().zip(&dy).map(|(&w, &d)| w * d));
    if !mean_dx.is_finite() || !mean_dy.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    let cov = neumaier_sum(
        weights
            .iter()
            .zip(dx.iter().zip(&dy))
            .map(|(&w, (&x, &y))| (w * (x - mean_dx)) * (y - mean_dy)),
    );
    if !cov.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(canonical_zero(cov))
}

/// Exponentially weighted covariance with normalized finite-sample geometric weights.
///
/// For `n` observations indexed oldest `i = 0` to newest `i = n - 1`, the weights are
/// `w_i = (1 - lambda) * lambda^(n - 1 - i) / (1 - lambda^n)` and sum to one.
/// `lambda` must be finite and strictly inside `(0, 1)`.
///
/// Weighted means `mu_x = sum w_i x_i`, `mu_y = sum w_i y_i` and the covariance
/// `sum w_i (x_i - mu_x)(y_i - mu_y)` use Neumaier-compensated accumulation over
/// first-observation-shifted deviations, which stays stable for large offsets such as
/// `1e9 + noise`. Constant series (all `x` equal or all `y` equal) return the canonical
/// zero exactly. Non-finite intermediate or final results return `NumericalOverflow`.
///
/// Errors: `LengthMismatch`, `EmptyInput`, `NonFiniteInput`, and
/// `InvalidParameter { name: "lambda" }` for non-finite or out-of-range `lambda`.
/// `n < 2` returns `Unavailable(InsufficientObservations { required: 2, actual: n })`.
pub fn ewma_covariance(
    xs: &[f64],
    ys: &[f64],
    lambda: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    validate_ewma_inputs(xs, ys, lambda)?;
    let n = xs.len();
    if n < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n,
            },
        ));
    }
    let weights = ewma_weights(n, lambda)?;
    let cov = weighted_covariance(xs, ys, &weights.weights)?;
    Ok(MetricOutcome::Available(cov))
}

/// Bias-adjusted exponentially weighted covariance.
///
/// Divides [`ewma_covariance`] by the reliability weight `1 - sum_i w_i^2`, the standard
/// finite-sample bias correction for weighted covariance. For `n >= 2` and `lambda` in `(0, 1)`
/// this denominator is strictly positive; it is evaluated as `(2T + T^2 - U) / S^2` with
/// `S = sum_{k=0}^{n-1} lambda^k`, `T = sum_{k=1}^{n-1} lambda^k`,
/// `U = sum_{k=1}^{n-1} lambda^(2k)` to avoid cancellation when one weight dominates.
/// A non-finite or non-positive denominator returns `NumericalOverflow`, and the adjusted
/// result must remain finite. Constant series stay exactly `Available(0.0)`.
pub fn ewma_covariance_bias_adjusted(
    xs: &[f64],
    ys: &[f64],
    lambda: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    validate_ewma_inputs(xs, ys, lambda)?;
    let n = xs.len();
    if n < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n,
            },
        ));
    }
    let weights = ewma_weights(n, lambda)?;
    let cov = weighted_covariance(xs, ys, &weights.weights)?;
    if cov == 0.0 {
        return Ok(MetricOutcome::Available(0.0));
    }
    let adjusted = cov / weights.reliability;
    if !adjusted.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(adjusted)))
}

/// Ledoit-Wolf shrunk covariance estimate toward the scaled identity target `mu * I`.
#[derive(Debug, Clone, PartialEq)]
pub struct ShrunkCovariance {
    /// Shrunk covariance `(1 - shrinkage) * S + shrinkage * mu * I`.
    pub covariance: Vec<Vec<f64>>,
    /// Sample covariance `S` with MLE denominator `n`.
    pub sample_covariance: Vec<Vec<f64>>,
    /// Scaled identity target variance `mu = trace(S) / p`.
    pub target_variance: f64,
    /// Optimal shrinkage intensity in `[0, 1]`.
    pub shrinkage: f64,
}

/// Ledoit-Wolf covariance shrinkage toward the scaled identity `mu * I`.
///
/// `observations` is `n` time observations (rows) by `p` assets (columns). The MLE sample
/// covariance is `S_ij = (1/n) sum_t x_ti x_tj` over demeaned columns `x_ti = obs[t][i] - mean_i`
/// (shifted two-pass compensated mean). With `mu = trace(S) / p` and `X` the demeaned matrix:
/// `pi = sum_{i,j} (1/n) sum_t (x_ti x_tj - S_ij)^2`,
/// `rho = sum_i (1/n) sum_t (x_ti^2 - S_ii)^2`,
/// `gamma = sum_{i,j} (S_ij - mu * delta_ij)^2`, and
/// `shrinkage = (pi - rho) / (n * gamma)` clamped to `[0, 1]` (exactly `0` when `gamma == 0`).
/// The output is `(1 - shrinkage) * S + shrinkage * mu * I`, constructed symmetrically.
///
/// Validation order: empty observations (`EmptyInput`), zero asset dimension
/// (`InvalidParameter { name: "assets" }`), non-rectangular rows (`LengthMismatch` with `left`
/// the reference asset count `p` established by row 0 and `right` the offending row length),
/// non-finite values (`NonFiniteInput` with flattened row-major index `t * p + j`), then
/// `n < 2` (`Unavailable(InsufficientObservations { required: 2, actual: n })`). `p > n` is
/// accepted. `mu` is mathematically non-negative (PSD); any non-positive numerical trace is
/// clamped to zero. Non-finite intermediate or output values, and negative `pi`/`rho`/`gamma`,
/// return `NumericalOverflow`.
pub fn ledoit_wolf_covariance(
    observations: &[Vec<f64>],
) -> Result<MetricOutcome<ShrunkCovariance>, MathError> {
    if observations.is_empty() {
        return Err(MathError::EmptyInput);
    }
    let n = observations.len();
    let p = observations[0].len();
    if p == 0 {
        return Err(MathError::InvalidParameter { name: "assets" });
    }
    for row in observations {
        if row.len() != p {
            return Err(MathError::LengthMismatch {
                left: p,
                right: row.len(),
            });
        }
    }
    for (t, row) in observations.iter().enumerate() {
        for (j, &value) in row.iter().enumerate() {
            if !value.is_finite() {
                return Err(MathError::NonFiniteInput { index: t * p + j });
            }
        }
    }
    if n < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n,
            },
        ));
    }
    let nf = n as f64;
    let pf = p as f64;

    // Demean every column with a shifted two-pass compensated mean; store row-major flat.
    let mut centered = vec![0.0_f64; n * p];
    for j in 0..p {
        let shift = observations[0][j];
        let mut deviations = Vec::with_capacity(n);
        for t in 0..n {
            let diff = observations[t][j] - shift;
            if !diff.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            deviations.push(diff);
        }
        let mean_dev = neumaier_sum(deviations.iter().copied()) / nf;
        if !mean_dev.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        for d in &mut deviations {
            *d -= mean_dev;
        }
        let residual = neumaier_sum(deviations.iter().copied()) / nf;
        if !residual.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        for t in 0..n {
            let x = deviations[t] - residual;
            if !x.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            centered[t * p + j] = canonical_zero(x);
        }
    }

    // Sample covariance S_ij = (1/n) sum_t x_ti x_tj, symmetric construction.
    let mut sample = vec![vec![0.0_f64; p]; p];
    for i in 0..p {
        for j in i..p {
            let mut terms = Vec::with_capacity(n);
            for t in 0..n {
                let prod = centered[t * p + i] * centered[t * p + j];
                if !prod.is_finite() {
                    return Err(MathError::NumericalOverflow);
                }
                terms.push(prod);
            }
            let value = neumaier_sum(terms.iter().copied()) / nf;
            if !value.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            let value = canonical_zero(value);
            sample[i][j] = value;
            sample[j][i] = value;
        }
    }

    // Target variance mu = trace(S) / p; PSD implies trace >= 0, clamp numerical zero.
    let trace = neumaier_sum((0..p).map(|i| sample[i][i]));
    if !trace.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    let target_variance = if trace <= 0.0 {
        0.0
    } else {
        let mu = trace / pf;
        if !mu.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        canonical_zero(mu)
    };

    // pi = sum_{i,j} (1/n) sum_t (x_ti x_tj - S_ij)^2 (symmetric off-diagonals doubled).
    let mut pi_terms = Vec::with_capacity(p * (p + 1) / 2);
    for i in 0..p {
        for j in i..p {
            let sij = sample[i][j];
            let mut terms = Vec::with_capacity(n);
            for t in 0..n {
                let prod = centered[t * p + i] * centered[t * p + j];
                if !prod.is_finite() {
                    return Err(MathError::NumericalOverflow);
                }
                let dev = prod - sij;
                let sq = dev * dev;
                if !sq.is_finite() {
                    return Err(MathError::NumericalOverflow);
                }
                terms.push(sq);
            }
            let v = neumaier_sum(terms.iter().copied()) / nf;
            if !v.is_finite() || v < 0.0 {
                return Err(MathError::NumericalOverflow);
            }
            let contribution = if i == j {
                v
            } else {
                let doubled = 2.0 * v;
                if !doubled.is_finite() {
                    return Err(MathError::NumericalOverflow);
                }
                doubled
            };
            pi_terms.push(contribution);
        }
    }
    let pi = neumaier_sum(pi_terms.iter().copied());
    if !pi.is_finite() || pi < 0.0 {
        return Err(MathError::NumericalOverflow);
    }

    // rho = sum_i (1/n) sum_t (x_ti^2 - S_ii)^2.
    let mut rho_terms = Vec::with_capacity(p);
    for i in 0..p {
        let sii = sample[i][i];
        let mut terms = Vec::with_capacity(n);
        for t in 0..n {
            let x = centered[t * p + i];
            let sq = x * x;
            if !sq.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            let dev = sq - sii;
            let sq_dev = dev * dev;
            if !sq_dev.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            terms.push(sq_dev);
        }
        let v = neumaier_sum(terms.iter().copied()) / nf;
        if !v.is_finite() || v < 0.0 {
            return Err(MathError::NumericalOverflow);
        }
        rho_terms.push(v);
    }
    let rho = neumaier_sum(rho_terms.iter().copied());
    if !rho.is_finite() || rho < 0.0 {
        return Err(MathError::NumericalOverflow);
    }

    // gamma = sum_{i,j} (S_ij - mu * delta_ij)^2 = ||S - mu I||_F^2.
    let mut gamma_terms = Vec::with_capacity(p * p);
    for i in 0..p {
        for j in 0..p {
            let target = if i == j { target_variance } else { 0.0 };
            let diff = sample[i][j] - target;
            let sq = diff * diff;
            if !sq.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            gamma_terms.push(sq);
        }
    }
    let gamma = neumaier_sum(gamma_terms.iter().copied());
    if !gamma.is_finite() || gamma < 0.0 {
        return Err(MathError::NumericalOverflow);
    }

    // shrinkage = clamp((pi - rho) / (n * gamma), 0, 1); staged division avoids n * gamma
    // overflow for very large finite gamma.
    let shrinkage = if gamma == 0.0 {
        0.0
    } else {
        let scaled = ((pi - rho) / gamma) / nf;
        if scaled.is_nan() {
            return Err(MathError::NumericalOverflow);
        }
        canonical_zero(scaled.clamp(0.0, 1.0))
    };

    // covariance = (1 - shrinkage) * S + shrinkage * mu * I, symmetric construction.
    let mut covariance = vec![vec![0.0_f64; p]; p];
    let one_minus_shrinkage = 1.0 - shrinkage;
    for i in 0..p {
        for j in i..p {
            let target = if i == j { target_variance } else { 0.0 };
            let value = one_minus_shrinkage * sample[i][j] + shrinkage * target;
            if !value.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            let value = canonical_zero(value);
            covariance[i][j] = value;
            covariance[j][i] = value;
        }
    }
    Ok(MetricOutcome::Available(ShrunkCovariance {
        covariance,
        sample_covariance: sample,
        target_variance,
        shrinkage,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic 64-bit LCG for reproducible test series and matrices.
    struct Lcg {
        state: u64,
    }

    impl Lcg {
        fn new(seed: u64) -> Self {
            Lcg { state: seed }
        }

        fn next_u64(&mut self) -> u64 {
            self.state = self
                .state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.state
        }

        fn next_unit(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
        }

        fn next_range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.next_unit()
        }
    }

    fn expect_available<T: std::fmt::Debug>(outcome: MetricOutcome<T>) -> T {
        match outcome {
            MetricOutcome::Available(value) => value,
            other => panic!("expected Available, got {other:?}"),
        }
    }

    fn assert_close(actual: f64, expected: f64, rel_tol: f64, label: &str) {
        let scale = expected.abs().max(1.0);
        let diff = (actual - expected).abs();
        assert!(
            diff <= rel_tol * scale,
            "{label}: actual={actual}, expected={expected}, diff={diff}, tolerance={}",
            rel_tol * scale
        );
    }

    /// Direct-loop naive EWMA weights using `lambda.powi`.
    fn naive_ewma_weights(n: usize, lambda: f64) -> Vec<f64> {
        let denom = 1.0 - lambda.powi(n as i32);
        (0..n)
            .map(|i| (1.0 - lambda) * lambda.powi((n - 1 - i) as i32) / denom)
            .collect()
    }

    /// Direct-loop naive EWMA covariance on raw (unshifted) values.
    fn naive_ewma_covariance(xs: &[f64], ys: &[f64], lambda: f64) -> f64 {
        let n = xs.len();
        let weights = naive_ewma_weights(n, lambda);
        let mut mx = 0.0;
        let mut my = 0.0;
        for i in 0..n {
            mx += weights[i] * xs[i];
            my += weights[i] * ys[i];
        }
        let mut cov = 0.0;
        for i in 0..n {
            cov += weights[i] * (xs[i] - mx) * (ys[i] - my);
        }
        cov
    }

    /// Shifted direct-loop EWMA covariance used as a stability oracle for large offsets.
    fn shifted_ewma_covariance(xs: &[f64], ys: &[f64], lambda: f64) -> f64 {
        let n = xs.len();
        let weights = naive_ewma_weights(n, lambda);
        let (sx, sy) = (xs[0], ys[0]);
        let mut mx = 0.0;
        let mut my = 0.0;
        for i in 0..n {
            mx += weights[i] * (xs[i] - sx);
            my += weights[i] * (ys[i] - sy);
        }
        let mut cov = 0.0;
        for i in 0..n {
            cov += weights[i] * ((xs[i] - sx) - mx) * ((ys[i] - sy) - my);
        }
        cov
    }

    /// Result of the direct triple-loop Ledoit-Wolf oracle.
    struct NaiveLedoitWolf {
        sample: Vec<Vec<f64>>,
        covariance: Vec<Vec<f64>>,
        target_variance: f64,
        shrinkage: f64,
        pi: f64,
        rho: f64,
        gamma: f64,
    }

    fn naive_ledoit_wolf(observations: &[Vec<f64>]) -> NaiveLedoitWolf {
        let n = observations.len();
        let p = observations[0].len();
        let nf = n as f64;
        let mut means = vec![0.0; p];
        for j in 0..p {
            let mut sum = 0.0;
            for t in 0..n {
                sum += observations[t][j];
            }
            means[j] = sum / nf;
        }
        let mut x = vec![vec![0.0; p]; n];
        for t in 0..n {
            for j in 0..p {
                x[t][j] = observations[t][j] - means[j];
            }
        }
        let mut sample = vec![vec![0.0; p]; p];
        for i in 0..p {
            for j in 0..p {
                let mut sum = 0.0;
                for t in 0..n {
                    sum += x[t][i] * x[t][j];
                }
                sample[i][j] = sum / nf;
            }
        }
        let mut trace = 0.0;
        for i in 0..p {
            trace += sample[i][i];
        }
        let mu = trace / p as f64;
        let mut pi = 0.0;
        for i in 0..p {
            for j in 0..p {
                let mut sum = 0.0;
                for t in 0..n {
                    let dev = x[t][i] * x[t][j] - sample[i][j];
                    sum += dev * dev;
                }
                pi += sum / nf;
            }
        }
        let mut rho = 0.0;
        for i in 0..p {
            let mut sum = 0.0;
            for t in 0..n {
                let dev = x[t][i] * x[t][i] - sample[i][i];
                sum += dev * dev;
            }
            rho += sum / nf;
        }
        let mut gamma = 0.0;
        for i in 0..p {
            for j in 0..p {
                let target = if i == j { mu } else { 0.0 };
                let diff = sample[i][j] - target;
                gamma += diff * diff;
            }
        }
        let shrinkage = if gamma == 0.0 {
            0.0
        } else {
            ((pi - rho) / (nf * gamma)).clamp(0.0, 1.0)
        };
        let mut covariance = vec![vec![0.0; p]; p];
        for i in 0..p {
            for j in 0..p {
                let target = if i == j { mu } else { 0.0 };
                covariance[i][j] = (1.0 - shrinkage) * sample[i][j] + shrinkage * target;
            }
        }
        NaiveLedoitWolf {
            sample,
            covariance,
            target_variance: mu,
            shrinkage,
            pi,
            rho,
            gamma,
        }
    }

    fn random_observations(seed: u64, n: usize, p: usize, lo: f64, hi: f64) -> Vec<Vec<f64>> {
        let mut rng = Lcg::new(seed);
        let mut observations = Vec::with_capacity(n);
        for _ in 0..n {
            let row: Vec<f64> = (0..p).map(|_| rng.next_range(lo, hi)).collect();
            observations.push(row);
        }
        observations
    }

    /// Trace-squared over determinant proxy for the condition number of a 2x2 PSD matrix.
    fn condition_proxy_2x2(m: &[[f64; 2]; 2]) -> f64 {
        let trace = m[0][0] + m[1][1];
        let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];
        trace * trace / det.abs()
    }

    #[test]
    fn ewma_weights_sum_to_one_and_match_closed_form() {
        let lambdas = [0.5, 0.94, 0.999, 0.9999, 1.0 - 1e-12];
        let lengths = [2_usize, 5, 32, 100, 500];
        for &lambda in &lambdas {
            for &n in &lengths {
                let set = ewma_weights(n, lambda).unwrap();
                let weights = &set.weights;
                assert_eq!(weights.len(), n);
                for &w in weights {
                    assert!(w.is_finite() && w >= 0.0, "bad weight {w}");
                }
                let sum = neumaier_sum(weights.iter().copied());
                assert!(
                    (sum - 1.0).abs() <= 1e-12,
                    "lambda={lambda} n={n} weight sum={sum}"
                );
                assert!(weights[n - 1] >= weights[0]);
                for i in 1..n {
                    assert!(
                        weights[i] >= weights[i - 1] - 1e-18,
                        "weights must be nondecreasing oldest to newest"
                    );
                }
                if lambda < 0.9999 {
                    let naive = naive_ewma_weights(n, lambda);
                    for i in 0..n {
                        let tol = 1e-9 * naive[i].abs() + 1e-15;
                        assert!(
                            (weights[i] - naive[i]).abs() <= tol,
                            "weight mismatch lambda={lambda} n={n} i={i}: {} vs {}",
                            weights[i],
                            naive[i]
                        );
                    }
                    let naive_reliability = 1.0 - naive.iter().map(|w| w * w).sum::<f64>();
                    assert!(
                        (set.reliability - naive_reliability).abs() <= 1e-12,
                        "reliability mismatch lambda={lambda} n={n}: {} vs {}",
                        set.reliability,
                        naive_reliability
                    );
                }
            }
        }
        // Near-one lambda: weights are nearly uniform and still sum to one.
        for &n in &[10_usize, 100, 500] {
            let lambda = 1.0 - 1e-12;
            let weights = ewma_weights(n, lambda).unwrap().weights;
            let sum = neumaier_sum(weights.iter().copied());
            assert!((sum - 1.0).abs() <= 1e-13, "near-one sum={sum}");
            let expected = 1.0 / n as f64;
            for &w in &weights {
                assert!((w - expected).abs() <= 1e-8 * expected);
            }
        }
    }

    #[test]
    fn ewma_hand_example_and_bias_adjustment() {
        let xs = [1.0, 2.0, 3.0];
        let ys = [2.0, 4.0, 6.0];
        let lambda = 0.5;
        let weights = ewma_weights(3, lambda).unwrap().weights;
        let expected_w = [1.0 / 7.0, 2.0 / 7.0, 4.0 / 7.0];
        for i in 0..3 {
            assert!((weights[i] - expected_w[i]).abs() <= 1e-15);
        }
        // mu_x = 17/7, weighted variance of x = 26/49, y = 2x => cov = 52/49.
        let cov = expect_available(ewma_covariance(&xs, &ys, lambda).unwrap());
        assert!((cov - 52.0 / 49.0).abs() <= 1e-12, "cov={cov}");
        // reliability = 1 - (1 + 4 + 16)/49 = 4/7 => adjusted cov = 13/7.
        let adjusted = expect_available(ewma_covariance_bias_adjusted(&xs, &ys, lambda).unwrap());
        assert!(
            (adjusted - 13.0 / 7.0).abs() <= 1e-12,
            "adjusted={adjusted}"
        );
        // Negative linear relation keeps magnitude and flips sign.
        let neg_ys = [-2.0, -4.0, -6.0];
        let neg = expect_available(ewma_covariance(&xs, &neg_ys, lambda).unwrap());
        assert!((neg + 52.0 / 49.0).abs() <= 1e-12);
    }

    #[test]
    fn ewma_constant_series_returns_canonical_zero() {
        let xs = [3.5; 12];
        let mut rng = Lcg::new(99);
        let ys: Vec<f64> = (0..12).map(|_| rng.next_range(-5.0, 5.0)).collect();
        for lambda in [0.5, 0.94, 0.999] {
            for (a, b) in [(&xs[..], &ys[..]), (&ys[..], &xs[..])] {
                match ewma_covariance(a, b, lambda).unwrap() {
                    MetricOutcome::Available(v) => {
                        assert_eq!(v, 0.0);
                        assert!(v.is_sign_positive());
                    }
                    other => panic!("expected Available zero, got {other:?}"),
                }
                match ewma_covariance_bias_adjusted(a, b, lambda).unwrap() {
                    MetricOutcome::Available(v) => {
                        assert_eq!(v, 0.0);
                        assert!(v.is_sign_positive());
                    }
                    other => panic!("expected Available zero, got {other:?}"),
                }
            }
        }
        let big_constant = [1.0e9 + 0.25; 8];
        let noise: Vec<f64> = (0..8).map(|_| rng.next_range(-1.0, 1.0)).collect();
        let v = expect_available(ewma_covariance(&big_constant, &noise, 0.94).unwrap());
        assert_eq!(v, 0.0);
        assert!(v.is_sign_positive());
    }

    #[test]
    fn ewma_validation_and_unavailability() {
        let xs = [1.0, 2.0, 3.0];
        let ys = [2.0, 4.0];
        assert_eq!(
            ewma_covariance(&xs, &ys, 0.5),
            Err(MathError::LengthMismatch { left: 3, right: 2 })
        );
        assert_eq!(
            ewma_covariance_bias_adjusted(&xs, &ys, 0.5),
            Err(MathError::LengthMismatch { left: 3, right: 2 })
        );
        assert_eq!(ewma_covariance(&[], &[], 0.5), Err(MathError::EmptyInput));
        assert_eq!(
            ewma_covariance_bias_adjusted(&[], &[], 0.5),
            Err(MathError::EmptyInput)
        );
        let ok = [1.0, 2.0, 3.0];
        let nan_series = [1.0, f64::NAN, 3.0];
        assert_eq!(
            ewma_covariance(&nan_series, &ok, 0.5),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            ewma_covariance_bias_adjusted(&nan_series, &ok, 0.5),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        let inf_series = [1.0, 2.0, f64::INFINITY];
        assert_eq!(
            ewma_covariance(&ok, &inf_series, 0.5),
            Err(MathError::NonFiniteInput { index: 2 })
        );
        assert_eq!(
            ewma_covariance_bias_adjusted(&ok, &inf_series, 0.5),
            Err(MathError::NonFiniteInput { index: 2 })
        );
        for lambda in [
            0.0,
            1.0,
            -0.25,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            1.000_001,
        ] {
            assert_eq!(
                ewma_covariance(&xs, &ok, lambda),
                Err(MathError::InvalidParameter { name: "lambda" }),
                "lambda={lambda}"
            );
            assert_eq!(
                ewma_covariance_bias_adjusted(&xs, &ok, lambda),
                Err(MathError::InvalidParameter { name: "lambda" }),
                "lambda={lambda}"
            );
        }
        let single = [2.0];
        let single_y = [3.0];
        let expected = Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: 1,
            },
        ));
        assert_eq!(ewma_covariance(&single, &single_y, 0.5), expected);
        assert_eq!(
            ewma_covariance_bias_adjusted(&single, &single_y, 0.5),
            expected
        );
        // Near-one lambda remains finite and approaches the equal-weight estimator.
        let lambda = 1.0 - 1e-12;
        let value = expect_available(ewma_covariance(&[0.0, 1.0], &[0.0, 2.0], lambda).unwrap());
        assert!(value.is_finite());
        assert!((value - 0.5).abs() <= 1e-6, "value={value}");
        let adjusted = expect_available(
            ewma_covariance_bias_adjusted(&[0.0, 1.0], &[0.0, 2.0], lambda).unwrap(),
        );
        assert!(adjusted.is_finite());
        assert!((adjusted - 1.0).abs() <= 1e-6, "adjusted={adjusted}");
    }

    #[test]
    fn ewma_overflow_is_rejected() {
        let xs = [1.0e300, -1.0e300, 1.0e300];
        let ys = [1.0e300, 1.0e300, -1.0e300];
        for lambda in [0.5, 0.94, 0.999] {
            assert_eq!(
                ewma_covariance(&xs, &ys, lambda),
                Err(MathError::NumericalOverflow)
            );
            assert_eq!(
                ewma_covariance_bias_adjusted(&xs, &ys, lambda),
                Err(MathError::NumericalOverflow)
            );
        }
        // Large but representable scale stays finite.
        let xs_big = [1.0e150, -1.0e150, 1.0e150];
        let ys_big = [1.0e150, 1.0e150, -1.0e150];
        let value = expect_available(ewma_covariance(&xs_big, &ys_big, 0.5).unwrap());
        assert!(value.is_finite());
        let adjusted =
            expect_available(ewma_covariance_bias_adjusted(&xs_big, &ys_big, 0.5).unwrap());
        assert!(adjusted.is_finite());
    }

    #[test]
    fn ewma_matches_naive_oracle_seeded() {
        let seeds = [1_u64, 7, 42, 2024];
        let lambdas = [0.5, 0.94, 0.999];
        let lengths = [2_usize, 5, 17, 64];
        for &seed in &seeds {
            for &n in &lengths {
                let mut rng = Lcg::new(seed ^ (n as u64));
                let xs: Vec<f64> = (0..n).map(|_| rng.next_range(-5.0, 5.0)).collect();
                let ys: Vec<f64> = (0..n).map(|_| rng.next_range(-5.0, 5.0)).collect();
                for &lambda in &lambdas {
                    let expected = naive_ewma_covariance(&xs, &ys, lambda);
                    let actual = expect_available(ewma_covariance(&xs, &ys, lambda).unwrap());
                    assert_close(actual, expected, 1e-9, "ewma covariance oracle");
                    let weights = naive_ewma_weights(n, lambda);
                    let reliability = 1.0 - weights.iter().map(|w| w * w).sum::<f64>();
                    let expected_adjusted = expected / reliability;
                    let actual_adjusted =
                        expect_available(ewma_covariance_bias_adjusted(&xs, &ys, lambda).unwrap());
                    assert_close(
                        actual_adjusted,
                        expected_adjusted,
                        1e-8,
                        "ewma bias adjusted oracle",
                    );
                }
            }
        }
        let xs = [1.5, -2.5];
        let ys = [0.25, 3.75];
        for &lambda in &lambdas {
            let expected = naive_ewma_covariance(&xs, &ys, lambda);
            let actual = expect_available(ewma_covariance(&xs, &ys, lambda).unwrap());
            assert_close(actual, expected, 1e-9, "n=2 ewma oracle");
        }
    }

    #[test]
    fn ewma_large_offset_stability_seeded() {
        let seeds = [3_u64, 11, 1234];
        let lambdas = [0.5, 0.94, 0.999];
        for &seed in &seeds {
            for &n in &[2_usize, 10, 40] {
                let mut rng = Lcg::new(seed ^ ((n as u64) << 8));
                let xs: Vec<f64> = (0..n).map(|_| 1.0e9 + rng.next_range(-1.0, 1.0)).collect();
                let ys: Vec<f64> = (0..n).map(|_| -1.0e9 + rng.next_range(-1.0, 1.0)).collect();
                for &lambda in &lambdas {
                    let stable = shifted_ewma_covariance(&xs, &ys, lambda);
                    let actual = expect_available(ewma_covariance(&xs, &ys, lambda).unwrap());
                    assert_close(actual, stable, 1e-9, "offset shifted oracle");
                    let naive = naive_ewma_covariance(&xs, &ys, lambda);
                    let diff = (actual - naive).abs();
                    assert!(
                        diff <= 1e-4,
                        "offset covariance diverged from naive: actual={actual} naive={naive}"
                    );
                    let weights = naive_ewma_weights(n, lambda);
                    let reliability = 1.0 - weights.iter().map(|w| w * w).sum::<f64>();
                    let actual_adjusted =
                        expect_available(ewma_covariance_bias_adjusted(&xs, &ys, lambda).unwrap());
                    assert_close(
                        actual_adjusted,
                        stable / reliability,
                        1e-8,
                        "offset bias adjusted oracle",
                    );
                }
            }
        }
    }

    #[test]
    fn ledoit_wolf_hand_example_collinear() {
        let observations = vec![
            vec![1.0, 2.0],
            vec![2.0, 4.0],
            vec![3.0, 6.0],
            vec![4.0, 8.0],
        ];
        let result = expect_available(ledoit_wolf_covariance(&observations).unwrap());
        let expected_sample = [[1.25, 2.5], [2.5, 5.0]];
        let expected_covariance = [[1.442, 2.244], [2.244, 4.808]];
        for i in 0..2 {
            for j in 0..2 {
                assert!((result.sample_covariance[i][j] - expected_sample[i][j]).abs() <= 1e-12);
                assert!((result.covariance[i][j] - expected_covariance[i][j]).abs() <= 1e-12);
                assert_eq!(result.covariance[i][j], result.covariance[j][i]);
                assert_eq!(
                    result.sample_covariance[i][j],
                    result.sample_covariance[j][i]
                );
            }
        }
        assert!((result.target_variance - 3.125).abs() <= 1e-12);
        assert!((result.shrinkage - 0.1024).abs() <= 1e-12);

        // Independent oracle: pi = 25, rho = 17, gamma = 19.53125, shrinkage = 0.1024.
        let oracle = naive_ledoit_wolf(&observations);
        assert!(oracle.gamma > 0.0);
        assert!((oracle.pi - 25.0).abs() <= 1e-12);
        assert!((oracle.rho - 17.0).abs() <= 1e-12);
        assert!((oracle.gamma - 19.53125).abs() <= 1e-12);
        assert!((oracle.shrinkage - result.shrinkage).abs() <= 1e-12);
        for i in 0..2 {
            for j in 0..2 {
                assert!((oracle.sample[i][j] - result.sample_covariance[i][j]).abs() <= 1e-12);
                assert!((oracle.covariance[i][j] - result.covariance[i][j]).abs() <= 1e-12);
            }
        }

        // Trace is preserved relative to S within rounding.
        let trace_sample = result.sample_covariance[0][0] + result.sample_covariance[1][1];
        let trace_covariance = result.covariance[0][0] + result.covariance[1][1];
        assert!((trace_sample - trace_covariance).abs() <= 1e-12);
    }

    #[test]
    fn ledoit_wolf_improves_conditioning_for_collinear_assets() {
        let xs = [0.5, 1.5, -0.5, 2.5, 1.0, -2.0];
        let observations: Vec<Vec<f64>> = xs.iter().map(|&x| vec![x, 3.0 * x]).collect();
        let result = expect_available(ledoit_wolf_covariance(&observations).unwrap());
        assert!(result.shrinkage > 0.0 && result.shrinkage <= 1.0);
        let sample = [
            [
                result.sample_covariance[0][0],
                result.sample_covariance[0][1],
            ],
            [
                result.sample_covariance[1][0],
                result.sample_covariance[1][1],
            ],
        ];
        let shrunk = [
            [result.covariance[0][0], result.covariance[0][1]],
            [result.covariance[1][0], result.covariance[1][1]],
        ];
        let det_sample = sample[0][0] * sample[1][1] - sample[0][1] * sample[1][0];
        let det_shrunk = shrunk[0][0] * shrunk[1][1] - shrunk[0][1] * shrunk[1][0];
        assert!(det_sample.abs() <= 1e-12, "sample det={det_sample}");
        assert!(det_shrunk > 0.0, "shrunk determinant must be positive");
        let sample_cond = condition_proxy_2x2(&sample);
        let shrunk_cond = condition_proxy_2x2(&shrunk);
        assert!(
            sample_cond > 1.0e12,
            "near-collinear sample condition proxy should be huge, got {sample_cond}"
        );
        assert!(
            shrunk_cond.is_finite() && shrunk_cond < 100.0,
            "shrinkage must improve conditioning, got {shrunk_cond}"
        );
    }

    #[test]
    fn ledoit_wolf_properties_and_edge_shapes() {
        // p = 1: gamma == 0, shrinkage 0, covariance equals sample covariance.
        let single_asset = vec![vec![1.0], vec![3.0], vec![5.0], vec![7.0]];
        let result = expect_available(ledoit_wolf_covariance(&single_asset).unwrap());
        assert_eq!(result.shrinkage, 0.0);
        assert!((result.target_variance - 5.0).abs() <= 1e-12);
        assert!((result.sample_covariance[0][0] - 5.0).abs() <= 1e-12);
        assert_eq!(result.covariance[0][0], result.sample_covariance[0][0]);
        let offset_single = vec![
            vec![1.0e9 + 1.0],
            vec![1.0e9 + 3.0],
            vec![1.0e9 + 5.0],
            vec![1.0e9 + 7.0],
        ];
        let result_offset = expect_available(ledoit_wolf_covariance(&offset_single).unwrap());
        assert_eq!(result_offset.shrinkage, 0.0);
        assert!((result_offset.covariance[0][0] - 5.0).abs() <= 1e-9);

        // S = mu * I exactly: gamma == 0 forces shrinkage 0 and covariance == S.
        let diagonal = vec![
            vec![1.0, 1.0],
            vec![1.0, -1.0],
            vec![-1.0, 1.0],
            vec![-1.0, -1.0],
        ];
        let result_diag = expect_available(ledoit_wolf_covariance(&diagonal).unwrap());
        assert_eq!(result_diag.shrinkage, 0.0);
        assert!((result_diag.target_variance - 1.0).abs() <= 1e-12);
        for i in 0..2 {
            for j in 0..2 {
                let expected = if i == j { 1.0 } else { 0.0 };
                assert!((result_diag.sample_covariance[i][j] - expected).abs() <= 1e-12);
                assert_eq!(
                    result_diag.covariance[i][j],
                    result_diag.sample_covariance[i][j]
                );
            }
        }

        // Constant asset column: zero variance row/column, canonical positive zeros.
        let constant_column = vec![vec![5.0, 0.0], vec![5.0, 2.0], vec![5.0, 4.0]];
        let result_const = expect_available(ledoit_wolf_covariance(&constant_column).unwrap());
        assert_eq!(result_const.sample_covariance[0][0], 0.0);
        assert!(result_const.sample_covariance[0][0].is_sign_positive());
        assert_eq!(result_const.sample_covariance[0][1], 0.0);
        assert_eq!(result_const.sample_covariance[1][0], 0.0);
        assert_eq!(result_const.covariance[0][0], 0.0);
        assert_eq!(result_const.covariance[0][1], 0.0);
        assert_eq!(result_const.covariance[1][0], 0.0);
        assert!((result_const.sample_covariance[1][1] - 8.0 / 3.0).abs() <= 1e-12);
        assert!(result_const.shrinkage >= 0.0 && result_const.shrinkage <= 1.0);
        let trace_sample =
            result_const.sample_covariance[0][0] + result_const.sample_covariance[1][1];
        let trace_covariance = result_const.covariance[0][0] + result_const.covariance[1][1];
        assert!((trace_covariance - trace_sample).abs() <= 1e-12);

        // Underdetermined p > n: n = 2, p = 4 fixed, then n = 3, p = 5 seeded.
        let underdetermined = vec![vec![1.0, 2.0, 3.0, 4.0], vec![2.0, -1.0, 0.5, 3.0]];
        let result_under = expect_available(ledoit_wolf_covariance(&underdetermined).unwrap());
        assert_eq!(result_under.shrinkage, 0.0);
        assert_eq!(result_under.covariance.len(), 4);
        for i in 0..4 {
            assert_eq!(result_under.covariance[i].len(), 4);
            for j in 0..4 {
                assert!(result_under.covariance[i][j].is_finite());
                assert!(result_under.sample_covariance[i][j].is_finite());
                assert_eq!(result_under.covariance[i][j], result_under.covariance[j][i]);
                assert_eq!(
                    result_under.sample_covariance[i][j],
                    result_under.sample_covariance[j][i]
                );
            }
        }
        let observations = random_observations(2024, 3, 5, -2.0, 2.0);
        let result_wide = expect_available(ledoit_wolf_covariance(&observations).unwrap());
        assert_eq!(result_wide.covariance.len(), 5);
        let mut trace_s = 0.0;
        let mut trace_c = 0.0;
        for i in 0..5 {
            assert_eq!(result_wide.covariance[i].len(), 5);
            trace_s += result_wide.sample_covariance[i][i];
            trace_c += result_wide.covariance[i][i];
            for j in 0..5 {
                assert!(result_wide.covariance[i][j].is_finite());
                assert_eq!(result_wide.covariance[i][j], result_wide.covariance[j][i]);
                assert_eq!(
                    result_wide.sample_covariance[i][j],
                    result_wide.sample_covariance[j][i]
                );
            }
        }
        assert!(result_wide.shrinkage >= 0.0 && result_wide.shrinkage <= 1.0);
        assert!((trace_c - trace_s).abs() <= 1e-9 * trace_s.abs().max(1.0));
    }

    #[test]
    fn ledoit_wolf_validation_and_unavailability() {
        assert_eq!(ledoit_wolf_covariance(&[]), Err(MathError::EmptyInput));
        assert_eq!(
            ledoit_wolf_covariance(&[vec![]]),
            Err(MathError::InvalidParameter { name: "assets" })
        );
        let ragged = vec![vec![1.0, 2.0], vec![3.0]];
        assert_eq!(
            ledoit_wolf_covariance(&ragged),
            Err(MathError::LengthMismatch { left: 2, right: 1 })
        );
        let ragged_long = vec![vec![1.0, 2.0], vec![3.0, 4.0, 5.0]];
        assert_eq!(
            ledoit_wolf_covariance(&ragged_long),
            Err(MathError::LengthMismatch { left: 2, right: 3 })
        );
        let non_finite = vec![vec![1.0, 2.0], vec![3.0, f64::NAN]];
        assert_eq!(
            ledoit_wolf_covariance(&non_finite),
            Err(MathError::NonFiniteInput { index: 3 })
        );
        let inf_row = vec![vec![1.0, 2.0], vec![3.0, 4.0], vec![f64::INFINITY, 6.0]];
        assert_eq!(
            ledoit_wolf_covariance(&inf_row),
            Err(MathError::NonFiniteInput { index: 4 })
        );
        let single = vec![vec![1.0, 2.0]];
        assert_eq!(
            ledoit_wolf_covariance(&single),
            Ok(MetricOutcome::Unavailable(
                UnavailableReason::InsufficientObservations {
                    required: 2,
                    actual: 1,
                }
            ))
        );
        // Non-finite values are rejected before the n < 2 check.
        let single_bad = vec![vec![1.0, f64::NAN]];
        assert_eq!(
            ledoit_wolf_covariance(&single_bad),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        // Asset-dimension check precedes the n < 2 check as well.
        assert_eq!(
            ledoit_wolf_covariance(&[vec![]]),
            Err(MathError::InvalidParameter { name: "assets" })
        );
    }

    #[test]
    fn ledoit_wolf_overflow_is_rejected() {
        let huge = vec![vec![1.0e300, 0.0], vec![0.0, 1.0e300]];
        assert_eq!(
            ledoit_wolf_covariance(&huge),
            Err(MathError::NumericalOverflow)
        );
        let mixed = vec![vec![-1.0e300, 1.0e300], vec![1.0e300, -1.0e300]];
        assert_eq!(
            ledoit_wolf_covariance(&mixed),
            Err(MathError::NumericalOverflow)
        );
        let difference_overflow = vec![vec![-1.0e308, 0.0], vec![1.0e308, 0.0]];
        assert_eq!(
            ledoit_wolf_covariance(&difference_overflow),
            Err(MathError::NumericalOverflow)
        );
        // Large but representable inputs stay finite (fourth-moment terms fit in range).
        let moderate = vec![
            vec![1.0e70, -0.5e70],
            vec![-1.0e70, 0.25e70],
            vec![0.5e70, 0.75e70],
        ];
        match ledoit_wolf_covariance(&moderate).unwrap() {
            MetricOutcome::Available(result) => {
                assert!(result.target_variance.is_finite());
                assert!(result.shrinkage >= 0.0 && result.shrinkage <= 1.0);
                for i in 0..2 {
                    for j in 0..2 {
                        assert!(result.covariance[i][j].is_finite());
                        assert!(result.sample_covariance[i][j].is_finite());
                    }
                }
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn ledoit_wolf_matches_naive_oracle_seeded() {
        let seeds = [1_u64, 7, 42, 2024];
        let shapes = [(5_usize, 3_usize), (8, 2), (2, 4), (12, 1), (6, 4), (3, 5)];
        for &seed in &seeds {
            for &(n, p) in &shapes {
                let observations =
                    random_observations(seed ^ ((n as u64) << 16) ^ (p as u64), n, p, -3.0, 3.0);
                let result = expect_available(ledoit_wolf_covariance(&observations).unwrap());
                let oracle = naive_ledoit_wolf(&observations);
                assert_close(
                    result.target_variance,
                    oracle.target_variance,
                    1e-9,
                    "target variance",
                );
                assert_close(result.shrinkage, oracle.shrinkage, 1e-9, "shrinkage");
                for i in 0..p {
                    for j in 0..p {
                        assert_close(
                            result.sample_covariance[i][j],
                            oracle.sample[i][j],
                            1e-9,
                            "sample covariance",
                        );
                        assert_close(
                            result.covariance[i][j],
                            oracle.covariance[i][j],
                            1e-9,
                            "covariance",
                        );
                        assert_eq!(result.covariance[i][j], result.covariance[j][i]);
                        assert_eq!(
                            result.sample_covariance[i][j],
                            result.sample_covariance[j][i]
                        );
                        assert!(result.covariance[i][j].is_finite());
                    }
                }
                assert!(result.shrinkage >= 0.0 && result.shrinkage <= 1.0);
                let trace_s: f64 = (0..p).map(|i| result.sample_covariance[i][i]).sum();
                let trace_c: f64 = (0..p).map(|i| result.covariance[i][i]).sum();
                assert!((trace_c - trace_s).abs() <= 1e-9 * trace_s.abs().max(1.0));
            }
        }
    }

    #[test]
    fn ledoit_wolf_large_offset_stability_seeded() {
        let seeds = [5_u64, 17, 99];
        let shapes = [(4_usize, 2_usize), (8, 3), (3, 4)];
        for &seed in &seeds {
            for &(n, p) in &shapes {
                let mut rng = Lcg::new(seed ^ ((n as u64) << 12) ^ (p as u64));
                let mut observations = Vec::with_capacity(n);
                for _ in 0..n {
                    let mut row = Vec::with_capacity(p);
                    for _ in 0..p {
                        row.push(1.0e9 + rng.next_range(-1.0, 1.0));
                    }
                    observations.push(row);
                }
                let result = expect_available(ledoit_wolf_covariance(&observations).unwrap());
                // Centered deviations are shift-invariant, so subtracting row 0 gives a
                // stable direct-loop oracle on the same mathematical problem.
                let shifted: Vec<Vec<f64>> = observations
                    .iter()
                    .map(|row| {
                        row.iter()
                            .enumerate()
                            .map(|(j, &value)| value - observations[0][j])
                            .collect()
                    })
                    .collect();
                let stable_oracle = naive_ledoit_wolf(&shifted);
                let raw_oracle = naive_ledoit_wolf(&observations);
                assert_close(
                    result.target_variance,
                    stable_oracle.target_variance,
                    1e-8,
                    "offset target variance",
                );
                assert_close(
                    result.shrinkage,
                    stable_oracle.shrinkage,
                    1e-8,
                    "offset shrinkage",
                );
                for i in 0..p {
                    for j in 0..p {
                        assert_close(
                            result.sample_covariance[i][j],
                            stable_oracle.sample[i][j],
                            1e-8,
                            "offset sample covariance",
                        );
                        assert_close(
                            result.covariance[i][j],
                            stable_oracle.covariance[i][j],
                            1e-8,
                            "offset covariance",
                        );
                        assert!(
                            (result.covariance[i][j] - raw_oracle.covariance[i][j]).abs() <= 1e-3,
                            "offset production diverged from naive oracle"
                        );
                    }
                }
            }
        }
    }
}
