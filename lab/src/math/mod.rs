//! Pure-`std`, zero-dependency quantitative mathematics primitives (V6-16 Slices 1 & 2).
//!
//! `SIMULATION_ONLY`: read-only numerical helpers with zero OMS, ledger, broker,
//! network, filesystem, or clock access. Floating-point research metrics must
//! never enter authoritative integer-paise financial state.
//!
//! V6-16 Slices 1 & 2 primitives plus V6-44 advanced research estimators
//! (Sortino, Net Profit Factor, Historical VaR/ES, Benjamini-Hochberg FDR, Page-Hinkley drift).

use std::error::Error;
use std::fmt;

pub mod advanced;
pub mod correlation;
pub mod dispersion;
pub mod distribution;
pub mod drawdown;
pub mod moments;
pub mod overfitting;
pub mod purged_cv;
pub mod returns;
pub mod rolling;

pub use advanced::{
    benjamini_hochberg_fdr, expected_shortfall, historical_var, median_absolute_deviation,
    median_absolute_deviation_scaled, net_profit_factor, page_hinkley_drift, sortino_ratio,
    MAD_NORMAL_CONSISTENCY,
};
pub use correlation::{covariance, pearson_correlation};
pub use dispersion::{mean, std_dev, variance};
pub use distribution::{normal_cdf, normal_ppf};
pub use drawdown::{
    drawdown_from_returns, drawdown_series_paise, drawdown_summary_f64, drawdown_summary_paise,
};
pub use moments::{raw_kurtosis, sharpe_ratio, skewness};
pub use overfitting::{dsr, min_btl, min_trl, pbo, psr, EULER_MASCHERONI};
pub use purged_cv::{
    build_purged_fold, cpcv_combination_count, cpcv_fold_stats, cpcv_path_count, fold_range_summary,
    folds_partition_intervals, generate_combinations, iter_cpcv, partition_groups, purged_k_fold,
    reconstruct_cpcv_paths, CpcvFoldStats, FoldRangeSummary, ObservationInterval, PartitionFold,
};
pub use returns::{
    arithmetic_returns, arithmetic_returns_paise, compounded_return, cumulative_log_return,
    log_returns, log_returns_paise,
};
pub use rolling::{
    rolling_correlation, rolling_covariance, rolling_std_dev, rolling_variance,
};

/// Explicit variance / covariance denominator selection (no hidden default).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VarianceKind {
    /// Unbiased sample estimator (denominator `n - 1`, requires `n >= 2`).
    Sample,
    /// Population estimator (denominator `n`, requires `n >= 1`).
    Population,
}

/// Expected mathematical unavailability distinct from invalid input or failure.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    /// Causal rolling output index is still inside its warm-up prefix (`index < window - 1`).
    Warmup { index: usize, window: usize },
    /// Sample size is below the minimum required for the estimator.
    InsufficientObservations { required: usize, actual: usize },
    /// Centered scale is exactly zero, leaving correlation/moments/Sharpe undefined.
    ZeroVariance { series: &'static str },
    /// Multiple-testing deflation requires cross-trial Sharpe variance for `N >= 2`.
    MissingTrialDistribution,
    /// Minimum track record length requires `sr_hat > sr_benchmark`.
    NonPositiveEdge,
}

/// Result wrapper separating available values from expected unavailability.
#[derive(Clone, Debug, PartialEq)]
pub enum MetricOutcome<T> {
    Available(T),
    Unavailable(UnavailableReason),
}

/// Invalid-domain or numerical-failure errors (never silently coerced to `0.0`, `NaN`, or `Inf`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MathError {
    EmptyInput,
    LengthMismatch { left: usize, right: usize },
    InvalidWindow { window: usize, series_len: usize },
    NonFiniteInput { index: usize },
    NonPositivePriceOrEquity { index: usize },
    InvalidCompoundedReturn { index: usize },
    InvalidParameter { name: &'static str },
    NumericalOverflow,
}

impl fmt::Display for MathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MathError::EmptyInput => write!(f, "empty input series"),
            MathError::LengthMismatch { left, right } => {
                write!(f, "length mismatch: left={left}, right={right}")
            }
            MathError::InvalidWindow { window, series_len } => {
                write!(f, "invalid window {window} for series length {series_len}")
            }
            MathError::NonFiniteInput { index } => {
                write!(f, "non-finite input at index {index}")
            }
            MathError::NonPositivePriceOrEquity { index } => {
                write!(f, "non-positive price or equity at index {index}")
            }
            MathError::InvalidCompoundedReturn { index } => {
                write!(f, "invalid compounded return (< -1.0) at index {index}")
            }
            MathError::InvalidParameter { name } => {
                write!(f, "invalid parameter: {name}")
            }
            MathError::NumericalOverflow => write!(f, "numerical overflow"),
        }
    }
}

/// Summary of Combinatorially Symmetric Cross-Validation (CSCV) Probability of Backtest Overfitting.
#[derive(Clone, Debug, PartialEq)]
pub struct PboSummary {
    pub pbo: f64,
    pub prob_oos_loss: f64,
    pub logit_mean: f64,
    pub num_splits: usize,
}

impl Error for MathError {}

/// Peak, trough, recovery, and underwater observation counts for a single drawdown episode.
///
/// `peak_index` is the earliest index attaining the running peak value; `underwater_periods`
/// counts the contiguous observations strictly below `equity[peak_index]` in the spell
/// containing `trough_index` (consistent with `DrawdownSummary::max_underwater_periods`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawdownEpisode {
    pub peak_index: usize,
    pub trough_index: usize,
    pub recovery_index: Option<usize>,
    pub underwater_periods: usize,
}

/// Independent absolute and fractional drawdown summary.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawdownSummary<A> {
    pub max_drawdown_ratio: f64,
    pub ratio_episode: DrawdownEpisode,
    pub max_drawdown_abs: A,
    pub abs_episode: DrawdownEpisode,
    pub max_underwater_periods: usize,
    pub recovered_at_end: bool,
}

/// Canonicalize IEEE-754 negative zero (`-0.0`) to positive zero (`+0.0`).
#[inline]
pub(crate) fn canonical_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

/// Neumaier compensated summation for bounded rounding error across arbitrary magnitudes.
#[inline]
pub(crate) fn neumaier_sum(iter: impl IntoIterator<Item = f64>) -> f64 {
    let mut sum = 0.0_f64;
    let mut comp = 0.0_f64;
    for x in iter {
        let t = sum + x;
        if sum.abs() >= x.abs() {
            comp += (sum - t) + x;
        } else {
            comp += (x - t) + sum;
        }
        sum = t;
    }
    sum + comp
}

/// Reject any `NaN`, `+Inf`, or `-Inf` element with its exact index.
#[inline]
pub(crate) fn validate_all_finite(xs: &[f64]) -> Result<(), MathError> {
    for (i, &x) in xs.iter().enumerate() {
        if !x.is_finite() {
            return Err(MathError::NonFiniteInput { index: i });
        }
    }
    Ok(())
}

/// Reject non-finite values and non-positive (`<= 0.0`, including `-0.0`) prices or equity.
#[inline]
pub(crate) fn validate_positive_f64(xs: &[f64]) -> Result<(), MathError> {
    for (i, &x) in xs.iter().enumerate() {
        if !x.is_finite() {
            return Err(MathError::NonFiniteInput { index: i });
        }
        if x <= 0.0 {
            return Err(MathError::NonPositivePriceOrEquity { index: i });
        }
    }
    Ok(())
}

/// Reject non-positive (`<= 0`) integer-paise prices or equity.
#[inline]
pub(crate) fn validate_positive_i64(xs: &[i64]) -> Result<(), MathError> {
    for (i, &x) in xs.iter().enumerate() {
        if x <= 0 {
            return Err(MathError::NonPositivePriceOrEquity { index: i });
        }
    }
    Ok(())
}
