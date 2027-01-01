//! V6-44 Advanced statistical & tail-risk estimators (pure `std`, zero deps, zero `unsafe`).
//!
//! `SIMULATION_ONLY`: floating-point research diagnostics only. Never feeds
//! authoritative integer-paise OMS, ledger, or risk-control state.

use super::validate_positive_f64;
use super::{MathError, MetricOutcome, UnavailableReason};

fn validate_finite_slice(values: &[f64]) -> Result<(), MathError> {
    if values.is_empty() {
        return Err(MathError::EmptyInput);
    }
    for (index, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(MathError::NonFiniteInput { index });
        }
    }
    Ok(())
}

/// Sortino ratio against minimum acceptable return `mar`.
/// Downside deviation uses all `n` observations (`sqrt(sum(min(0, r_i - mar)^2) / n)`).
pub fn sortino_ratio(returns: &[f64], mar: f64) -> Result<MetricOutcome<f64>, MathError> {
    if returns.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_finite_slice(returns)?;
    if !mar.is_finite() {
        return Err(MathError::InvalidParameter { name: "mar" });
    }
    if returns.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: returns.len(),
            },
        ));
    }
    let n = returns.len() as f64;
    let mean_ret = returns.iter().copied().sum::<f64>() / n;
    let max_abs = returns
        .iter()
        .map(|&r| (r - mar).min(0.0).abs())
        .fold(0.0_f64, f64::max);
    if !max_abs.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    if max_abs == 0.0 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::ZeroVariance { series: "downside" },
        ));
    }
    let scaled_sq_sum: f64 = returns
        .iter()
        .map(|&r| {
            let d = (r - mar).min(0.0).abs() / max_abs;
            d * d
        })
        .sum();
    if !scaled_sq_sum.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    let downside_dev = max_abs * (scaled_sq_sum / n).sqrt();
    let ratio = (mean_ret - mar) / downside_dev;
    if !ratio.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(ratio))
}

/// Net profit factor: `sum(gains) / sum(|losses|)`.
pub fn net_profit_factor(returns: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    validate_finite_slice(returns)?;
    let mut gains = 0.0_f64;
    let mut losses = 0.0_f64;
    for &r in returns {
        if r > 0.0 {
            gains += r;
        } else if r < 0.0 {
            losses += -r;
        }
    }
    if !gains.is_finite() || !losses.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    if losses == 0.0 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::ZeroVariance { series: "losses" },
        ));
    }
    let pf = gains / losses;
    if !pf.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(pf))
}

/// Historical Value-at-Risk (VaR) returned as a non-negative loss magnitude at `confidence` in `(0, 1)`.
pub fn historical_var(returns: &[f64], confidence: f64) -> Result<MetricOutcome<f64>, MathError> {
    validate_finite_slice(returns)?;
    if !confidence.is_finite() || confidence <= 0.0 || confidence >= 1.0 {
        return Err(MathError::InvalidParameter { name: "confidence" });
    }
    if returns.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: returns.len(),
            },
        ));
    }
    let mut sorted = returns.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let tail_prob = 1.0 - confidence;
    let idx = ((tail_prob * sorted.len() as f64).floor() as usize).min(sorted.len() - 1);
    let var = (-sorted[idx]).max(0.0);
    if !var.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(var))
}

/// Historical Expected Shortfall (CVaR) as non-negative mean loss across the worst `(1 - confidence)` tail.
pub fn expected_shortfall(
    returns: &[f64],
    confidence: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    validate_finite_slice(returns)?;
    if !confidence.is_finite() || confidence <= 0.0 || confidence >= 1.0 {
        return Err(MathError::InvalidParameter { name: "confidence" });
    }
    if returns.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: returns.len(),
            },
        ));
    }
    let mut sorted = returns.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let tail_prob = 1.0 - confidence;
    let cutoff = ((tail_prob * sorted.len() as f64).floor() as usize).min(sorted.len() - 1);
    let count = cutoff + 1;
    let tail_mean = sorted[..count].iter().copied().sum::<f64>() / count as f64;
    let es = (-tail_mean).max(0.0);
    if !es.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(es))
}

/// Benjamini-Hochberg false discovery rate (FDR) step-up rejection mask.
pub fn benjamini_hochberg_fdr(p_values: &[f64], alpha: f64) -> Result<Vec<bool>, MathError> {
    validate_finite_slice(p_values)?;
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return Err(MathError::InvalidParameter { name: "alpha" });
    }
    for &p in p_values {
        if !(0.0..=1.0).contains(&p) {
            return Err(MathError::InvalidParameter { name: "p_values" });
        }
    }
    let m = p_values.len();
    let mut indexed: Vec<(usize, f64)> = p_values.iter().copied().enumerate().collect();
    indexed.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut max_passing_rank: Option<usize> = None;
    for (rank_zero, &(_, p)) in indexed.iter().enumerate() {
        let rank = rank_zero + 1;
        let threshold = (rank as f64 / m as f64) * alpha;
        if p <= threshold {
            max_passing_rank = Some(rank_zero);
        }
    }
    let mut rejected = vec![false; m];
    if let Some(k) = max_passing_rank {
        for &(orig_idx, _) in &indexed[..=k] {
            rejected[orig_idx] = true;
        }
    }
    Ok(rejected)
}

/// Page-Hinkley sequential upward mean-drift detector.
/// Returns the index of the first observation where cumulative drift exceeds `threshold`.
pub fn page_hinkley_drift(
    values: &[f64],
    delta: f64,
    threshold: f64,
) -> Result<Option<usize>, MathError> {
    validate_finite_slice(values)?;
    if !delta.is_finite() || delta < 0.0 {
        return Err(MathError::InvalidParameter { name: "delta" });
    }
    if !threshold.is_finite() || threshold <= 0.0 {
        return Err(MathError::InvalidParameter { name: "threshold" });
    }
    let mut mean = 0.0_f64;
    let mut cum_sum = 0.0_f64;
    let mut min_cum = 0.0_f64;
    for (i, &x) in values.iter().enumerate() {
        let n = (i + 1) as f64;
        mean += (x - mean) / n;
        cum_sum += x - mean - delta;
        if !cum_sum.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        if cum_sum < min_cum {
            min_cum = cum_sum;
        }
        if cum_sum - min_cum > threshold {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

/// Gaussian consistency constant for MAD scaling (`1 / Phi^{-1}(0.75)`).
/// Statistical calibration only; not a regulatory rate or annualization factor.
pub const MAD_NORMAL_CONSISTENCY: f64 = 1.4826;

/// Overflow-resistant midpoint of two sorted finite values (`0.5*a + 0.5*b` cannot
/// overflow even for opposite-sign extremes, unlike `a + (b - a) / 2`).
fn safe_midpoint(a: f64, b: f64) -> Result<f64, MathError> {
    let mid = 0.5 * a + 0.5 * b;
    if !mid.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(mid)
}

/// Median of a non-empty slice sorted ascending by `total_cmp`.
fn sorted_median(sorted: &[f64]) -> Result<f64, MathError> {
    let n = sorted.len();
    if n % 2 == 1 {
        Ok(sorted[n / 2])
    } else {
        safe_midpoint(sorted[n / 2 - 1], sorted[n / 2])
    }
}

/// Raw Median Absolute Deviation: `median(|x_i - median(values)|)` in input units.
///
/// Requires `n >= 2`; fewer observations yield
/// `Unavailable(InsufficientObservations { required: 2, actual })`. Empty input is
/// `EmptyInput`, non-finite values are `NonFiniteInput { index }`, and overflow while
/// centering deviations or computing an even-length midpoint is `NumericalOverflow`.
pub fn median_absolute_deviation(values: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    validate_finite_slice(values)?;
    if values.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: values.len(),
            },
        ));
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted_median(&sorted)?;
    let mut deviations = Vec::with_capacity(values.len());
    for &v in values {
        let d = (v - median).abs();
        if !d.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        deviations.push(d);
    }
    deviations.sort_by(|a, b| a.total_cmp(b));
    let mad = sorted_median(&deviations)?;
    if !mad.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(mad))
}

/// Scaled MAD: `median_absolute_deviation(values) * scale` in input units.
///
/// `scale` must be finite and strictly positive (`InvalidParameter { name: "scale" }`),
/// e.g. [`MAD_NORMAL_CONSISTENCY`] for Gaussian-consistent scale. Input validation and
/// unavailability match [`median_absolute_deviation`]; a non-finite product is
/// `NumericalOverflow`.
pub fn median_absolute_deviation_scaled(
    values: &[f64],
    scale: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    let raw = median_absolute_deviation(values)?;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(MathError::InvalidParameter { name: "scale" });
    }
    match raw {
        MetricOutcome::Available(mad) => {
            let scaled = mad * scale;
            if !scaled.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            Ok(MetricOutcome::Available(scaled))
        }
        unavailable => Ok(unavailable),
    }
}

/// Unbiased sample variance (denominator `n - 1`) of at least two finite values.
fn sample_variance(values: &[f64]) -> Result<f64, MathError> {
    let n = values.len();
    let mean = values.iter().sum::<f64>() / n as f64;
    let mut sum_sq = 0.0_f64;
    for &v in values {
        let d = v - mean;
        sum_sq += d * d;
    }
    let var = sum_sq / (n - 1) as f64;
    if !var.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(var)
}

/// Causal aligned annualized Yang-Zhang volatility (drift-independent, gap-aware).
///
/// For return-day `i >= 1` with `H_i >= max(O_i, C_i)` and `L_i <= min(O_i, C_i)`:
/// - overnight return `u_i = ln(O_i) - ln(C_{i-1})` (equivalently `ln(O_i / C_{i-1})`),
/// - open-to-close return `c_i = ln(C_i) - ln(O_i)`,
/// - Rogers-Satchell term
///   `RS_i = ln(H_i/C_i) * ln(H_i/O_i) + ln(L_i/C_i) * ln(L_i/O_i)`.
///
/// Over each trailing window of `n = window` return-days ending at aligned index `t`:
/// `weight = 0.34 / (1.34 + (n + 1) / (n - 1))`,
/// `variance = Var_sample(u) + weight * Var_sample(c) + (1 - weight) * mean(RS)`,
/// `vol = sqrt(max(variance, 0) * periods_per_year)`.
///
/// Alignment: a window needs `window` return-days plus the prior close, so output
/// index `t` is `Available` iff `t >= window`; indices `0..window` are
/// `Unavailable(Warmup { index: t, window })`. Output length equals the input length.
///
/// Errors: `EmptyInput`; `LengthMismatch { left: opens.len(), right }` when any array
/// length differs; `NonFiniteInput { index }` / `NonPositivePriceOrEquity { index }`
/// for invalid prices; `InvalidParameter { name: "periods_per_year" }` unless finite and
/// positive; `InvalidWindow { window, series_len }` unless `window >= 2` and
/// `series_len > window`; `InvalidParameter { name: "ohlc_ordering" }` when any bar
/// violates high/low ordering (fail-closed, no negative-log NaN); `NumericalOverflow`
/// if any intermediate is non-finite.
pub fn yang_zhang_volatility(
    opens: &[f64],
    highs: &[f64],
    lows: &[f64],
    closes: &[f64],
    window: usize,
    periods_per_year: f64,
) -> Result<Vec<MetricOutcome<f64>>, MathError> {
    let len = opens.len();
    for series in [highs, lows, closes] {
        if series.len() != len {
            return Err(MathError::LengthMismatch {
                left: len,
                right: series.len(),
            });
        }
    }
    if len == 0 {
        return Err(MathError::EmptyInput);
    }
    validate_positive_f64(opens)?;
    validate_positive_f64(highs)?;
    validate_positive_f64(lows)?;
    validate_positive_f64(closes)?;
    if !periods_per_year.is_finite() || periods_per_year <= 0.0 {
        return Err(MathError::InvalidParameter {
            name: "periods_per_year",
        });
    }
    if window < 2 || len <= window {
        return Err(MathError::InvalidWindow {
            window,
            series_len: len,
        });
    }
    for i in 0..len {
        let top = opens[i].max(closes[i]);
        let floor = opens[i].min(closes[i]);
        if highs[i] < top || lows[i] > floor {
            return Err(MathError::InvalidParameter {
                name: "ohlc_ordering",
            });
        }
    }
    let mut log_open = Vec::with_capacity(len);
    let mut log_high = Vec::with_capacity(len);
    let mut log_low = Vec::with_capacity(len);
    let mut log_close = Vec::with_capacity(len);
    for i in 0..len {
        log_open.push(opens[i].ln());
        log_high.push(highs[i].ln());
        log_low.push(lows[i].ln());
        log_close.push(closes[i].ln());
    }
    let n = window as f64;
    let weight = 0.34 / (1.34 + (n + 1.0) / (n - 1.0));
    if !weight.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    let mut out = Vec::with_capacity(len);
    for t in 0..len {
        if t < window {
            out.push(MetricOutcome::Unavailable(UnavailableReason::Warmup {
                index: t,
                window,
            }));
            continue;
        }
        let start = t + 1 - window;
        let mut overnight = Vec::with_capacity(window);
        let mut open_to_close = Vec::with_capacity(window);
        let mut rs_sum = 0.0_f64;
        for i in start..=t {
            overnight.push(log_open[i] - log_close[i - 1]);
            open_to_close.push(log_close[i] - log_open[i]);
            let rs = (log_high[i] - log_close[i]) * (log_high[i] - log_open[i])
                + (log_low[i] - log_close[i]) * (log_low[i] - log_open[i]);
            if !rs.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            rs_sum += rs;
        }
        let var_overnight = sample_variance(&overnight)?;
        let var_open_close = sample_variance(&open_to_close)?;
        let mean_rs = rs_sum / n;
        if !mean_rs.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let variance = var_overnight + weight * var_open_close + (1.0 - weight) * mean_rs;
        if !variance.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let vol = (variance.max(0.0) * periods_per_year).sqrt();
        if !vol.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        out.push(MetricOutcome::Available(vol));
    }
    Ok(out)
}

/// Two-sided tabular CUSUM change-point detector.
///
/// Recurrences per observation `x`:
/// `s_pos = max(0, s_pos + (x - reference) - allowance)`,
/// `s_neg = max(0, s_neg + (reference - x) - allowance)`.
/// Returns the first index where `s_pos > threshold || s_neg > threshold` (strict `>`),
/// otherwise `None`.
///
/// Errors: `EmptyInput`; `NonFiniteInput { index }` for non-finite values;
/// `InvalidParameter { name: "reference" }` unless finite;
/// `InvalidParameter { name: "allowance" }` unless finite and `>= 0`;
/// `InvalidParameter { name: "threshold" }` unless finite and `> 0`;
/// `NumericalOverflow` if an accumulator becomes non-finite.
pub fn cusum_change_point(
    values: &[f64],
    reference: f64,
    allowance: f64,
    threshold: f64,
) -> Result<Option<usize>, MathError> {
    validate_finite_slice(values)?;
    if !reference.is_finite() {
        return Err(MathError::InvalidParameter { name: "reference" });
    }
    if !allowance.is_finite() || allowance < 0.0 {
        return Err(MathError::InvalidParameter { name: "allowance" });
    }
    if !threshold.is_finite() || threshold <= 0.0 {
        return Err(MathError::InvalidParameter { name: "threshold" });
    }
    let mut s_pos = 0.0_f64;
    let mut s_neg = 0.0_f64;
    for (i, &x) in values.iter().enumerate() {
        s_pos = (s_pos + (x - reference) - allowance).max(0.0);
        s_neg = (s_neg + (reference - x) - allowance).max(0.0);
        if !s_pos.is_finite() || !s_neg.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        if s_pos > threshold || s_neg > threshold {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

type Mat2 = [[f64; 2]; 2];

fn mat2_mul(a: Mat2, b: Mat2) -> Mat2 {
    [
        [
            a[0][0] * b[0][0] + a[0][1] * b[1][0],
            a[0][0] * b[0][1] + a[0][1] * b[1][1],
        ],
        [
            a[1][0] * b[0][0] + a[1][1] * b[1][0],
            a[1][0] * b[0][1] + a[1][1] * b[1][1],
        ],
    ]
}

fn mat2_transpose(a: Mat2) -> Mat2 {
    [[a[0][0], a[1][0]], [a[0][1], a[1][1]]]
}

fn mat2_vec(a: Mat2, v: [f64; 2]) -> [f64; 2] {
    [
        a[0][0] * v[0] + a[0][1] * v[1],
        a[1][0] * v[0] + a[1][1] * v[1],
    ]
}

fn mat2_all_finite(a: Mat2) -> bool {
    a.iter().all(|row| row.iter().all(|v| v.is_finite()))
}

/// Two-state linear Kalman filter with Joseph-form covariance updates.
///
/// Model: state `x: [f64; 2]`, covariance `P: [[f64; 2]; 2]`, constant transition `F`,
/// observation row `H`, constant process noise `Q`, scalar measurement variance `R > 0`.
/// All arithmetic is floating-point research state; non-finite results are rejected
/// (`NumericalOverflow`) and failed steps leave the filter unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct KalmanFilter2 {
    x: [f64; 2],
    p: Mat2,
    f: Mat2,
    h: [f64; 2],
    q: Mat2,
    r: f64,
}

impl KalmanFilter2 {
    /// Construct a filter from `x0`, `P0`, `F`, `H`, `Q`, `R`.
    ///
    /// All inputs must be finite: non-finite entries return `NonFiniteInput { index }`
    /// using the flat layout `x0` 0..2, `P0` 2..6, `F` 6..10, `H` 10..12, `Q` 12..16,
    /// `R` 16 (row-major per 2x2 block). `P0` and `Q` must be exactly symmetric
    /// (`InvalidParameter { name: "p0_symmetry" | "q_symmetry" }`) and `R` finite
    /// positive (`InvalidParameter { name: "r" }`).
    pub fn new(
        x0: [f64; 2],
        p0: [[f64; 2]; 2],
        f: [[f64; 2]; 2],
        h: [f64; 2],
        q: [[f64; 2]; 2],
        r: f64,
    ) -> Result<Self, MathError> {
        let flat: [f64; 17] = [
            x0[0], x0[1], p0[0][0], p0[0][1], p0[1][0], p0[1][1], f[0][0], f[0][1], f[1][0],
            f[1][1], h[0], h[1], q[0][0], q[0][1], q[1][0], q[1][1], r,
        ];
        for (index, &value) in flat.iter().enumerate() {
            if !value.is_finite() {
                return Err(MathError::NonFiniteInput { index });
            }
        }
        if p0[0][1] != p0[1][0] {
            return Err(MathError::InvalidParameter {
                name: "p0_symmetry",
            });
        }
        if q[0][1] != q[1][0] {
            return Err(MathError::InvalidParameter { name: "q_symmetry" });
        }
        if r <= 0.0 {
            return Err(MathError::InvalidParameter { name: "r" });
        }
        Ok(Self {
            x: x0,
            p: p0,
            f,
            h,
            q,
            r,
        })
    }

    /// Time update: `x <- F x`, `P <- F P F^T + Q`.
    /// Non-finite results return `NumericalOverflow` and leave state untouched.
    pub fn predict(&mut self) -> Result<(), MathError> {
        let x = mat2_vec(self.f, self.x);
        let fpf = mat2_mul(mat2_mul(self.f, self.p), mat2_transpose(self.f));
        let p = [
            [fpf[0][0] + self.q[0][0], fpf[0][1] + self.q[0][1]],
            [fpf[1][0] + self.q[1][0], fpf[1][1] + self.q[1][1]],
        ];
        if !x[0].is_finite() || !x[1].is_finite() || !mat2_all_finite(p) {
            return Err(MathError::NumericalOverflow);
        }
        self.x = x;
        self.p = p;
        Ok(())
    }

    /// Measurement update with finite scalar `z`; returns the posterior `x[0]`.
    ///
    /// Innovation `y = z - H x`, `S = H P H^T + R`, gain `K = P H^T / S`,
    /// `x <- x + K y`, Joseph covariance
    /// `P <- (I - K H) P (I - K H)^T + K R K^T`, then symmetrized `(P + P^T) / 2`.
    /// Errors: `InvalidParameter { name: "z" }` for non-finite `z`;
    /// `InvalidParameter { name: "innovation_variance" }` when `S <= 0`;
    /// `NumericalOverflow` for any non-finite intermediate; failed updates leave the
    /// filter unchanged.
    pub fn update(&mut self, z: f64) -> Result<f64, MathError> {
        if !z.is_finite() {
            return Err(MathError::InvalidParameter { name: "z" });
        }
        let h = self.h;
        let ph = mat2_vec(self.p, h);
        let s = h[0] * ph[0] + h[1] * ph[1] + self.r;
        if !ph[0].is_finite() || !ph[1].is_finite() || !s.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        if s <= 0.0 {
            return Err(MathError::InvalidParameter {
                name: "innovation_variance",
            });
        }
        let hx = h[0] * self.x[0] + h[1] * self.x[1];
        let innovation = z - hx;
        if !hx.is_finite() || !innovation.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let k = [ph[0] / s, ph[1] / s];
        if !k[0].is_finite() || !k[1].is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let new_x = [self.x[0] + k[0] * innovation, self.x[1] + k[1] * innovation];
        if !new_x[0].is_finite() || !new_x[1].is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        let a = [
            [1.0 - k[0] * h[0], -k[0] * h[1]],
            [-k[1] * h[0], 1.0 - k[1] * h[1]],
        ];
        let apat = mat2_mul(mat2_mul(a, self.p), mat2_transpose(a));
        let krkt = [
            [k[0] * self.r * k[0], k[0] * self.r * k[1]],
            [k[1] * self.r * k[0], k[1] * self.r * k[1]],
        ];
        let sum = [
            [apat[0][0] + krkt[0][0], apat[0][1] + krkt[0][1]],
            [apat[1][0] + krkt[1][0], apat[1][1] + krkt[1][1]],
        ];
        if !mat2_all_finite(a) || !mat2_all_finite(apat) || !mat2_all_finite(sum) {
            return Err(MathError::NumericalOverflow);
        }
        let p01 = 0.5 * sum[0][1] + 0.5 * sum[1][0];
        let p = [[sum[0][0], p01], [p01, sum[1][1]]];
        if !mat2_all_finite(p) {
            return Err(MathError::NumericalOverflow);
        }
        self.x = new_x;
        self.p = p;
        Ok(new_x[0])
    }

    /// Current posterior state estimate `[x0, x1]`.
    pub fn state(&self) -> [f64; 2] {
        self.x
    }

    /// Current posterior covariance `[[p00, p01], [p10, p11]]` (symmetric after `update`).
    pub fn covariance(&self) -> [[f64; 2]; 2] {
        self.p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sortino_handles_normal_zero_downside_and_extreme_scale() {
        let rs = [0.02, -0.01, 0.03, -0.04, 0.01, 0.05];
        match sortino_ratio(&rs, 0.0).unwrap() {
            MetricOutcome::Available(v) => assert!(v.is_finite() && v > 0.0),
            other => panic!("expected Available, got {other:?}"),
        }
        assert_eq!(
            sortino_ratio(&[0.01, 0.02, 0.03], 0.0).unwrap(),
            MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "downside" })
        );
        let huge = [2.0e200, -1.0e200, 3.0e200, -2.0e200];
        match sortino_ratio(&huge, 0.0).unwrap() {
            MetricOutcome::Available(v) => assert!(v.is_finite() && v > 0.0),
            other => panic!("expected finite Available for huge scale, got {other:?}"),
        }
    }

    #[test]
    fn net_profit_factor_and_tail_risk_cover_edge_cases() {
        assert_eq!(
            net_profit_factor(&[0.01, 0.02]).unwrap(),
            MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "losses" })
        );
        match net_profit_factor(&[0.06, -0.02]).unwrap() {
            MetricOutcome::Available(v) => assert!((v - 3.0).abs() < 1e-12),
            other => panic!("expected Available, got {other:?}"),
        }
        assert_eq!(
            historical_var(&[-0.01], 0.95).unwrap(),
            MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
                required: 2,
                actual: 1
            })
        );
        assert_eq!(
            expected_shortfall(&[-0.01], 0.95).unwrap(),
            MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
                required: 2,
                actual: 1
            })
        );
    }

    #[test]
    fn fdr_and_page_hinkley_validate_domains_and_detect_drift() {
        assert_eq!(
            benjamini_hochberg_fdr(&[0.1, 1.2], 0.05),
            Err(MathError::InvalidParameter { name: "p_values" })
        );
        assert_eq!(
            benjamini_hochberg_fdr(&[0.001, 0.02, 0.04, 0.50], 0.05).unwrap(),
            vec![true, true, false, false]
        );
        assert_eq!(page_hinkley_drift(&[1.0; 10], 0.01, 1.0).unwrap(), None);
        let stepped = [0.0, 0.0, 0.0, 0.0, 5.0, 5.0, 5.0, 5.0];
        assert!(page_hinkley_drift(&stepped, 0.05, 2.0).unwrap().is_some());
    }

    /// Deterministic 64-bit LCG for seeded, dependency-free test data.
    struct Lcg(u64);

    impl Lcg {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }

        fn next_unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 * (1.0 / ((1_u64 << 53) as f64))
        }
    }

    fn assert_close(actual: f64, expected: f64, tol: f64) {
        let diff = (actual - expected).abs();
        let limit = tol * (1.0 + expected.abs());
        assert!(
            diff <= limit,
            "actual {actual} vs expected {expected} (diff {diff} > limit {limit})"
        );
    }

    fn generate_ohlc(len: usize, seed: u64) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
        let mut rng = Lcg::new(seed);
        let mut opens = Vec::with_capacity(len);
        let mut highs = Vec::with_capacity(len);
        let mut lows = Vec::with_capacity(len);
        let mut closes = Vec::with_capacity(len);
        let mut prior_close = 100.0_f64;
        for _ in 0..len {
            let gap = (rng.next_unit() - 0.5) * 0.04;
            let open = prior_close * (1.0 + gap).max(0.1);
            let body = (rng.next_unit() - 0.5) * 0.05;
            let close = open * (1.0 + body).max(0.1);
            let high = open.max(close) * (1.0 + 0.02 * rng.next_unit());
            let low = open.min(close) * (1.0 - 0.02 * rng.next_unit());
            opens.push(open);
            highs.push(high);
            lows.push(low);
            closes.push(close);
            prior_close = close;
        }
        (opens, highs, lows, closes)
    }

    /// Independent naive Yang-Zhang oracle computed directly from return ratios.
    fn yz_naive(
        opens: &[f64],
        highs: &[f64],
        lows: &[f64],
        closes: &[f64],
        window: usize,
        periods_per_year: f64,
        t: usize,
    ) -> f64 {
        let n = window;
        let mut overnight = Vec::new();
        let mut open_to_close = Vec::new();
        let mut rs_sum = 0.0_f64;
        for i in (t + 1 - n)..=t {
            overnight.push((opens[i] / closes[i - 1]).ln());
            open_to_close.push((closes[i] / opens[i]).ln());
            rs_sum += (highs[i] / closes[i]).ln() * (highs[i] / opens[i]).ln()
                + (lows[i] / closes[i]).ln() * (lows[i] / opens[i]).ln();
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let sample_var = |v: &[f64]| {
            let m = mean(v);
            v.iter().map(|&x| (x - m) * (x - m)).sum::<f64>() / (v.len() - 1) as f64
        };
        let weight = 0.34 / (1.34 + (n as f64 + 1.0) / (n as f64 - 1.0));
        let variance = sample_var(&overnight)
            + weight * sample_var(&open_to_close)
            + (1.0 - weight) * (rs_sum / n as f64);
        (variance.max(0.0) * periods_per_year).sqrt()
    }

    type OracleMat = [[f64; 2]; 2];

    fn oracle_mul(a: OracleMat, b: OracleMat) -> OracleMat {
        let mut out = [[0.0_f64; 2]; 2];
        for (i, row) in out.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                let mut sum = 0.0_f64;
                for k in 0..2 {
                    sum += a[i][k] * b[k][j];
                }
                *cell = sum;
            }
        }
        out
    }

    fn oracle_transpose(a: OracleMat) -> OracleMat {
        [[a[0][0], a[1][0]], [a[0][1], a[1][1]]]
    }

    fn oracle_mat_vec(a: OracleMat, v: [f64; 2]) -> [f64; 2] {
        [
            a[0][0] * v[0] + a[0][1] * v[1],
            a[1][0] * v[0] + a[1][1] * v[1],
        ]
    }

    #[test]
    fn mad_handles_median_midpoint_and_validation() {
        assert_eq!(median_absolute_deviation(&[]), Err(MathError::EmptyInput));
        assert_eq!(
            median_absolute_deviation(&[1.0]).unwrap(),
            MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
                required: 2,
                actual: 1
            })
        );
        assert_eq!(
            median_absolute_deviation(&[1.0, f64::NAN]),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        // Odd n: median 3, deviations [2, 1, 0, 1, 2] -> MAD 1.
        assert_eq!(
            median_absolute_deviation(&[1.0, 2.0, 3.0, 4.0, 5.0]).unwrap(),
            MetricOutcome::Available(1.0)
        );
        // Even n: median 2.5, deviations [1.5, 0.5, 0.5, 1.5] -> MAD 1.
        assert_eq!(
            median_absolute_deviation(&[4.0, 1.0, 3.0, 2.0]).unwrap(),
            MetricOutcome::Available(1.0)
        );
        // Opposite extremes: naive a + (b - a) / 2 overflows; midpoint must stay finite.
        match median_absolute_deviation(&[-1.7e308, 1.7e308]).unwrap() {
            MetricOutcome::Available(v) => {
                assert!(v.is_finite());
                assert_close(v, 1.7e308, 1e-12);
            }
            other => panic!("expected Available, got {other:?}"),
        }
        // Deviations overflow when the median sits at the opposite extreme.
        assert_eq!(
            median_absolute_deviation(&[1.7e308, 1.7e308, -1.7e308]),
            Err(MathError::NumericalOverflow)
        );
    }

    #[test]
    fn mad_scaled_validates_scale_and_consistency_constant() {
        let xs = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert!((MAD_NORMAL_CONSISTENCY - 1.4826).abs() < 1e-15);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                median_absolute_deviation_scaled(&xs, bad),
                Err(MathError::InvalidParameter { name: "scale" })
            );
        }
        match median_absolute_deviation_scaled(&xs, MAD_NORMAL_CONSISTENCY).unwrap() {
            MetricOutcome::Available(v) => assert_close(v, 1.4826, 1e-12),
            other => panic!("expected Available, got {other:?}"),
        }
        // Insufficient observations propagate as Unavailable, not as an error.
        assert_eq!(
            median_absolute_deviation_scaled(&[1.0], MAD_NORMAL_CONSISTENCY).unwrap(),
            MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
                required: 2,
                actual: 1
            })
        );
        // Scaling past the f64 range is rejected instead of returning Inf.
        assert_eq!(
            median_absolute_deviation_scaled(&[-1.7e308, 1.7e308], 10.0),
            Err(MathError::NumericalOverflow)
        );
    }

    #[test]
    fn yang_zhang_matches_naive_oracle_and_locks_warmup() {
        let len = 48;
        let window = 10;
        let periods_per_year = 252.0;
        let (opens, highs, lows, closes) = generate_ohlc(len, 0xC0FFEE);
        let out = yang_zhang_volatility(&opens, &highs, &lows, &closes, window, periods_per_year)
            .unwrap();
        assert_eq!(out.len(), len);
        for t in 0..len {
            if t < window {
                assert_eq!(
                    out[t],
                    MetricOutcome::Unavailable(UnavailableReason::Warmup { index: t, window })
                );
            } else {
                let expected =
                    yz_naive(&opens, &highs, &lows, &closes, window, periods_per_year, t);
                match &out[t] {
                    MetricOutcome::Available(v) => {
                        assert!(v.is_finite() && *v >= 0.0);
                        assert_close(*v, expected, 1e-10);
                    }
                    other => panic!("expected Available at {t}, got {other:?}"),
                }
            }
        }
        // First available index is exactly `window` (window return-days plus prior close).
        assert!(matches!(out[window], MetricOutcome::Available(_)));
        assert!(matches!(
            out[window - 1],
            MetricOutcome::Unavailable(UnavailableReason::Warmup { .. })
        ));
        // Causality: rewriting bars from index 11 onward leaves outputs 0..=10 untouched.
        let mut mut_opens = opens.clone();
        let mut mut_highs = highs.clone();
        let mut mut_lows = lows.clone();
        let mut mut_closes = closes.clone();
        for i in 11..len {
            mut_opens[i] = 100.0;
            mut_closes[i] = 100.0;
            mut_highs[i] = 105.0;
            mut_lows[i] = 95.0;
        }
        let mutated = yang_zhang_volatility(
            &mut_opens,
            &mut_highs,
            &mut_lows,
            &mut_closes,
            window,
            periods_per_year,
        )
        .unwrap();
        assert_eq!(&out[..=10], &mutated[..=10]);
    }

    #[test]
    fn yang_zhang_validates_inputs_and_ordering() {
        let (opens, highs, lows, closes) = generate_ohlc(12, 7);
        assert_eq!(
            yang_zhang_volatility(&[], &[], &[], &[], 3, 252.0),
            Err(MathError::EmptyInput)
        );
        assert_eq!(
            yang_zhang_volatility(&opens, &highs[..11], &lows, &closes, 3, 252.0),
            Err(MathError::LengthMismatch {
                left: 12,
                right: 11
            })
        );
        assert_eq!(
            yang_zhang_volatility(&opens, &highs, &lows, &closes, 1, 252.0),
            Err(MathError::InvalidWindow {
                window: 1,
                series_len: 12
            })
        );
        assert_eq!(
            yang_zhang_volatility(&opens, &highs, &lows, &closes, 12, 252.0),
            Err(MathError::InvalidWindow {
                window: 12,
                series_len: 12
            })
        );
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                yang_zhang_volatility(&opens, &highs, &lows, &closes, 3, bad),
                Err(MathError::InvalidParameter {
                    name: "periods_per_year"
                })
            );
        }
        let mut bad_close = closes.clone();
        bad_close[4] = 0.0;
        assert_eq!(
            yang_zhang_volatility(&opens, &highs, &lows, &bad_close, 3, 252.0),
            Err(MathError::NonPositivePriceOrEquity { index: 4 })
        );
        let mut bad_low = lows.clone();
        bad_low[2] = -1.0;
        assert_eq!(
            yang_zhang_volatility(&opens, &highs, &bad_low, &closes, 3, 252.0),
            Err(MathError::NonPositivePriceOrEquity { index: 2 })
        );
        let mut bad_open = opens.clone();
        bad_open[6] = f64::NAN;
        assert_eq!(
            yang_zhang_volatility(&bad_open, &highs, &lows, &closes, 3, 252.0),
            Err(MathError::NonFiniteInput { index: 6 })
        );
        // Bar ordering violations fail closed with a named error.
        let mut bad_high = highs.clone();
        bad_high[5] = opens[5].min(closes[5]) * 0.9;
        assert_eq!(
            yang_zhang_volatility(&opens, &bad_high, &lows, &closes, 3, 252.0),
            Err(MathError::InvalidParameter {
                name: "ohlc_ordering"
            })
        );
        let mut bad_low = lows.clone();
        bad_low[5] = opens[5].max(closes[5]) * 1.1;
        assert_eq!(
            yang_zhang_volatility(&opens, &highs, &bad_low, &closes, 3, 252.0),
            Err(MathError::InvalidParameter {
                name: "ohlc_ordering"
            })
        );
    }

    #[test]
    fn yang_zhang_handles_zero_volatility_and_wide_scale() {
        let flat = [100.0_f64; 8];
        let out = yang_zhang_volatility(&flat, &flat, &flat, &flat, 4, 252.0).unwrap();
        for t in 0..8 {
            if t < 4 {
                assert_eq!(
                    out[t],
                    MetricOutcome::Unavailable(UnavailableReason::Warmup {
                        index: t,
                        window: 4
                    })
                );
            } else {
                assert_eq!(out[t], MetricOutcome::Available(0.0));
            }
        }
        // Wide price scale stays finite and matches the ratio-based oracle.
        let base = 1.0e300_f64;
        let opens = [base, base * 1.01, base * 0.99, base * 1.02, base * 1.005];
        let highs = [
            base * 1.02,
            base * 1.03,
            base * 1.0,
            base * 1.04,
            base * 1.02,
        ];
        let lows = [
            base * 0.98,
            base * 0.99,
            base * 0.97,
            base * 1.0,
            base * 0.99,
        ];
        let closes = [
            base * 1.005,
            base * 1.02,
            base * 0.98,
            base * 1.015,
            base * 1.0,
        ];
        let out = yang_zhang_volatility(&opens, &highs, &lows, &closes, 2, 252.0).unwrap();
        for t in 2..5 {
            let expected = yz_naive(&opens, &highs, &lows, &closes, 2, 252.0, t);
            match &out[t] {
                MetricOutcome::Available(v) => {
                    assert!(v.is_finite() && *v >= 0.0);
                    assert_close(*v, expected, 1e-9);
                }
                other => panic!("expected Available at {t}, got {other:?}"),
            }
        }
    }

    #[test]
    fn cusum_detects_steps_and_respects_strict_threshold() {
        // Upward step after five quiet observations.
        let up = [0.0, 0.0, 0.0, 0.0, 0.0, 5.0, 5.0, 5.0];
        assert_eq!(cusum_change_point(&up, 0.0, 0.5, 2.0).unwrap(), Some(5));
        // Downward step mirrors on the negative accumulator.
        let down = [0.0, 0.0, 0.0, 0.0, 0.0, -5.0, -5.0, -5.0];
        assert_eq!(cusum_change_point(&down, 0.0, 0.5, 2.0).unwrap(), Some(5));
        // Flat around the reference never accumulates.
        assert_eq!(cusum_change_point(&[1.0; 10], 1.0, 0.0, 1.0).unwrap(), None);
        // Equal to threshold does not trigger (strict `>`).
        assert_eq!(cusum_change_point(&[2.0], 0.0, 0.0, 2.0).unwrap(), None);
        assert_eq!(
            cusum_change_point(&[2.0, 0.0], 0.0, 0.0, 2.0).unwrap(),
            None
        );
        assert_eq!(
            cusum_change_point(&[2.0 + 1e-9], 0.0, 0.0, 2.0).unwrap(),
            Some(0)
        );
        // Alternating noise inside the allowance slack decays to zero.
        let noise = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
        assert_eq!(cusum_change_point(&noise, 0.0, 1.0, 1.0).unwrap(), None);
    }

    #[test]
    fn cusum_matches_naive_reference_on_seeded_random_series() {
        let mut rng = Lcg::new(0x5EED_1234);
        for trial in 0..25 {
            let len = 64;
            let mut values: Vec<f64> = (0..len).map(|_| (rng.next_unit() - 0.5) * 4.0).collect();
            if trial % 2 == 1 {
                for v in values.iter_mut().skip(len / 2) {
                    *v += 1.5;
                }
            }
            let reference = (rng.next_unit() - 0.5) * 0.5;
            let allowance = rng.next_unit() * 0.4 + 0.05;
            let threshold = rng.next_unit() * 2.0 + 0.25;
            let expected = {
                let mut s_pos = 0.0_f64;
                let mut s_neg = 0.0_f64;
                let mut hit = None;
                for (i, &x) in values.iter().enumerate() {
                    s_pos = f64::max(0.0, s_pos + (x - reference) - allowance);
                    s_neg = f64::max(0.0, s_neg + (reference - x) - allowance);
                    if s_pos > threshold || s_neg > threshold {
                        hit = Some(i);
                        break;
                    }
                }
                hit
            };
            assert_eq!(
                cusum_change_point(&values, reference, allowance, threshold).unwrap(),
                expected,
                "trial {trial}"
            );
        }
    }

    #[test]
    fn cusum_validates_parameters_and_detects_overflow() {
        assert_eq!(
            cusum_change_point(&[], 0.0, 0.0, 1.0),
            Err(MathError::EmptyInput)
        );
        assert_eq!(
            cusum_change_point(&[1.0, f64::NAN], 0.0, 0.0, 1.0),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            cusum_change_point(&[1.0], f64::INFINITY, 0.0, 1.0),
            Err(MathError::InvalidParameter { name: "reference" })
        );
        for bad in [-0.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                cusum_change_point(&[1.0], 0.0, bad, 1.0),
                Err(MathError::InvalidParameter { name: "allowance" })
            );
        }
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(
                cusum_change_point(&[1.0], 0.0, 0.0, bad),
                Err(MathError::InvalidParameter { name: "threshold" })
            );
        }
        // Extreme magnitudes overflow the accumulators instead of comparing Inf.
        assert_eq!(
            cusum_change_point(&[1.7e308, 1.7e308], 0.0, 0.0, f64::MAX),
            Err(MathError::NumericalOverflow)
        );
        assert_eq!(
            cusum_change_point(&[1.7e308], -1.7e308, 0.0, f64::MAX),
            Err(MathError::NumericalOverflow)
        );
    }

    #[test]
    fn kalman_joseph_update_matches_dense_matrix_oracle() {
        let f = [[1.0, 1.0], [0.0, 1.0]];
        let h = [1.0, 0.0];
        let q = [[0.25, 0.0], [0.0, 0.01]];
        let r = 2.0;
        let x0 = [0.0, 0.0];
        let p0 = [[1.0, 0.0], [0.0, 1.0]];
        let mut kf = KalmanFilter2::new(x0, p0, f, h, q, r).unwrap();
        let mut ox = x0;
        let mut op = p0;
        for z in [1.2, 0.7, 2.5, -0.3, 1.9, 3.1] {
            kf.predict().unwrap();
            ox = oracle_mat_vec(f, ox);
            let fpf = oracle_mul(oracle_mul(f, op), oracle_transpose(f));
            op = [
                [fpf[0][0] + q[0][0], fpf[0][1] + q[0][1]],
                [fpf[1][0] + q[1][0], fpf[1][1] + q[1][1]],
            ];
            let estimate = kf.update(z).unwrap();
            let ph = oracle_mat_vec(op, h);
            let s = h[0] * ph[0] + h[1] * ph[1] + r;
            let gain = [ph[0] / s, ph[1] / s];
            let innovation = z - (h[0] * ox[0] + h[1] * ox[1]);
            ox = [ox[0] + gain[0] * innovation, ox[1] + gain[1] * innovation];
            // Dense `(I - K H) P` form.
            let i_minus_kh = [
                [1.0 - gain[0] * h[0], -(gain[0] * h[1])],
                [-(gain[1] * h[0]), 1.0 - gain[1] * h[1]],
            ];
            let simple = oracle_mul(i_minus_kh, op);
            // Joseph form via dense matrix products.
            let apat = oracle_mul(oracle_mul(i_minus_kh, op), oracle_transpose(i_minus_kh));
            let krkt = [
                [gain[0] * r * gain[0], gain[0] * r * gain[1]],
                [gain[1] * r * gain[0], gain[1] * r * gain[1]],
            ];
            let joseph = [
                [apat[0][0] + krkt[0][0], apat[0][1] + krkt[0][1]],
                [apat[1][0] + krkt[1][0], apat[1][1] + krkt[1][1]],
            ];
            for (a, b) in joseph.iter().flatten().zip(simple.iter().flatten()) {
                assert_close(*a, *b, 1e-9);
            }
            op = joseph;
            let state = kf.state();
            let cov = kf.covariance();
            assert_eq!(estimate, state[0]);
            assert_close(state[0], ox[0], 1e-9);
            assert_close(state[1], ox[1], 1e-9);
            for i in 0..2 {
                for j in 0..2 {
                    assert_close(cov[i][j], op[i][j], 1e-9);
                }
            }
            assert_eq!(cov[0][1], cov[1][0]);
            assert!(cov[0][0] >= 0.0 && cov[1][1] >= 0.0);
            let det = cov[0][0] * cov[1][1] - cov[0][1] * cov[1][0];
            let scale = (cov[0][0] * cov[1][1]).abs().max(1e-12);
            assert!(det >= -1e-12 * scale);
        }
    }

    #[test]
    fn kalman_random_sequences_preserve_symmetry_psd_and_finiteness() {
        let mut rng = Lcg::new(0xCA11_AB1E);
        let f = [[1.0, 1.0], [0.0, 1.0]];
        for trial in 0..20 {
            let theta = rng.next_unit() * 1.5 - 0.75;
            let h = [1.0, theta];
            let q = [
                [0.05 + rng.next_unit() * 0.05, 0.0],
                [0.0, 0.01 + rng.next_unit() * 0.01],
            ];
            let r = 0.1 + rng.next_unit();
            let p0 = [[1.0 + rng.next_unit(), 0.0], [0.0, 1.0 + rng.next_unit()]];
            let x0 = [rng.next_unit() - 0.5, rng.next_unit() - 0.5];
            let mut kf = KalmanFilter2::new(x0, p0, f, h, q, r).unwrap();
            for step in 0..40 {
                kf.predict().unwrap();
                let z = (rng.next_unit() - 0.5) * 10.0;
                let estimate = kf.update(z).unwrap();
                assert!(estimate.is_finite());
                let state = kf.state();
                assert!(state[0].is_finite() && state[1].is_finite());
                let cov = kf.covariance();
                assert!(cov.iter().flatten().all(|v| v.is_finite()));
                assert!(cov[0][0] >= 0.0 && cov[1][1] >= 0.0);
                assert_eq!(cov[0][1], cov[1][0]);
                let det = cov[0][0] * cov[1][1] - cov[0][1] * cov[1][0];
                let scale = (cov[0][0] * cov[1][1]).abs().max(1e-12);
                assert!(
                    det >= -1e-12 * scale,
                    "trial {trial} step {step}: det {det} scale {scale}"
                );
            }
        }
    }

    #[test]
    fn kalman_matches_scalar_closed_form_in_decoupled_limit() {
        let id = [[1.0, 0.0], [0.0, 1.0]];
        let h = [1.0, 0.0];
        let q_value = 0.3;
        let r = 1.2;
        let q = [[q_value, 0.0], [0.0, 0.0]];
        let p0 = [[0.5, 0.0], [0.0, 4.0]];
        let x0 = [0.0, 7.0];
        let mut kf = KalmanFilter2::new(x0, p0, id, h, q, r).unwrap();
        let mut ox = x0[0];
        let mut op = p0[0][0];
        let fixed_second_x = x0[1];
        let fixed_second_p = p0[1][1];
        let mut rng = Lcg::new(42);
        for _ in 0..12 {
            kf.predict().unwrap();
            op += q_value;
            let z = rng.next_unit() * 5.0;
            let estimate = kf.update(z).unwrap();
            let gain = op / (op + r);
            ox += gain * (z - ox);
            op = (1.0 - gain) * op;
            assert_close(estimate, ox, 1e-12);
            let state = kf.state();
            let cov = kf.covariance();
            assert_close(state[0], ox, 1e-12);
            assert_close(state[1], fixed_second_x, 1e-12);
            assert_close(cov[0][0], op, 1e-12);
            assert_close(cov[1][1], fixed_second_p, 1e-12);
            assert_close(cov[0][1], 0.0, 1e-12);
        }
    }

    #[test]
    fn kalman_validates_construction_and_fails_closed() {
        let id = [[1.0, 0.0], [0.0, 1.0]];
        let h = [1.0, 0.0];
        let q = [[0.1, 0.0], [0.0, 0.1]];
        let x0 = [0.0, 0.0];
        let p0 = [[1.0, 0.0], [0.0, 1.0]];
        // Zero and negative measurement variance are rejected.
        assert_eq!(
            KalmanFilter2::new(x0, p0, id, h, q, 0.0),
            Err(MathError::InvalidParameter { name: "r" })
        );
        assert_eq!(
            KalmanFilter2::new(x0, p0, id, h, q, -1.0),
            Err(MathError::InvalidParameter { name: "r" })
        );
        // Asymmetric covariances are rejected.
        assert_eq!(
            KalmanFilter2::new(x0, [[1.0, 0.1], [0.0, 1.0]], id, h, q, 1.0),
            Err(MathError::InvalidParameter {
                name: "p0_symmetry"
            })
        );
        assert_eq!(
            KalmanFilter2::new(x0, p0, id, h, [[0.1, 0.12], [0.0, 0.1]], 1.0),
            Err(MathError::InvalidParameter { name: "q_symmetry" })
        );
        // Flat-index mapping for non-finite constructor entries.
        assert_eq!(
            KalmanFilter2::new([0.0, f64::NAN], p0, id, h, q, 1.0),
            Err(MathError::NonFiniteInput { index: 1 })
        );
        assert_eq!(
            KalmanFilter2::new(x0, [[1.0, 0.0], [0.0, f64::INFINITY]], id, h, q, 1.0),
            Err(MathError::NonFiniteInput { index: 5 })
        );
        assert_eq!(
            KalmanFilter2::new(x0, p0, id, [f64::NAN, 0.0], q, 1.0),
            Err(MathError::NonFiniteInput { index: 10 })
        );
        assert_eq!(
            KalmanFilter2::new(x0, p0, id, h, q, f64::INFINITY),
            Err(MathError::NonFiniteInput { index: 16 })
        );
        // Non-finite measurements fail closed.
        let mut kf = KalmanFilter2::new(x0, p0, id, h, q, 1.0).unwrap();
        assert_eq!(
            kf.update(f64::NAN),
            Err(MathError::InvalidParameter { name: "z" })
        );
        assert_eq!(
            kf.update(f64::INFINITY),
            Err(MathError::InvalidParameter { name: "z" })
        );
        // S <= 0 fails closed (non-PSD covariance with tiny R).
        let mut negative_p =
            KalmanFilter2::new(x0, [[-1.0, 0.0], [0.0, 1.0]], id, h, q, 1e-12).unwrap();
        assert_eq!(
            negative_p.update(1.0),
            Err(MathError::InvalidParameter {
                name: "innovation_variance"
            })
        );
        // Extreme scale overflows instead of propagating Inf/NaN; state is unchanged.
        let mut big_predict =
            KalmanFilter2::new([1.7e308, 0.0], p0, [[10.0, 0.0], [0.0, 1.0]], h, q, 1.0).unwrap();
        assert_eq!(big_predict.predict(), Err(MathError::NumericalOverflow));
        assert_eq!(big_predict.state(), [1.7e308, 0.0]);
        let mut big_update =
            KalmanFilter2::new(x0, [[1.7e308, 0.0], [0.0, 1.0]], id, [1e300, 0.0], q, 1.0).unwrap();
        assert_eq!(big_update.update(1.0), Err(MathError::NumericalOverflow));
        assert_eq!(big_update.covariance(), [[1.7e308, 0.0], [0.0, 1.0]]);
    }
}
