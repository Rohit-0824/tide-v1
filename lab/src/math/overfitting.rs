//! Multiple-testing and overfitting estimators (V6-16 Slice 2, pure `std`).
//!
//! References:
//! - Bailey & López de Prado (2012), *The Sharpe Ratio Efficient Frontier* (PSR, MinTRL).
//! - Bailey & López de Prado (2014), *The Deflated Sharpe Ratio* (DSR).
//! - Bailey, Borwein, López de Prado & Zhu (2014), *Pseudo-Mathematics and Financial
//!   Charlatanism*, Theorem 1 (MinBTL).
//! - Bailey, Borwein, López de Prado & Zhu (2017), *The Probability of Backtest Overfitting*
//!   (CSCV PBO — strictly distinct from CPCV).

use super::dispersion::{mean, std_dev};
use super::distribution::{normal_cdf, normal_ppf};
use super::{
    canonical_zero, neumaier_sum, validate_all_finite, MathError, MetricOutcome, PboSummary,
    UnavailableReason, VarianceKind,
};

/// Euler-Mascheroni constant `gamma`.
pub const EULER_MASCHERONI: f64 = 0.577_215_664_901_532_9;

/// Validate PSR/MinTRL skewness & **raw** kurtosis (`>= 1.0`) and compute the variance factor
/// `1 - skew * sr_hat + ((raw_kurt - 1) / 4) * sr_hat^2`.
fn sr_variance_factor(sr_hat: f64, skewness: f64, raw_kurtosis: f64) -> Result<f64, MathError> {
    if !sr_hat.is_finite() {
        return Err(MathError::InvalidParameter { name: "sr_hat" });
    }
    if !skewness.is_finite() {
        return Err(MathError::InvalidParameter { name: "skewness" });
    }
    if !raw_kurtosis.is_finite() || raw_kurtosis < 1.0 {
        return Err(MathError::InvalidParameter {
            name: "raw_kurtosis",
        });
    }
    let var_term = 1.0 - skewness * sr_hat + ((raw_kurtosis - 1.0) * 0.25) * sr_hat * sr_hat;
    if !var_term.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    if var_term <= 0.0 {
        return Err(MathError::InvalidParameter {
            name: "variance_term",
        });
    }
    Ok(var_term)
}

/// Probabilistic Sharpe Ratio `PSR(SR*)` (B&LdP 2012, Eq. 12).
///
/// Expects **raw** kurtosis (Gaussian = `3.0`), NOT excess kurtosis (`0.0`).
pub fn psr(
    sr_hat: f64,
    sr_benchmark: f64,
    n_obs: usize,
    skewness: f64,
    raw_kurtosis: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    if !sr_benchmark.is_finite() {
        return Err(MathError::InvalidParameter {
            name: "sr_benchmark",
        });
    }
    let var_term = sr_variance_factor(sr_hat, skewness, raw_kurtosis)?;
    if n_obs < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n_obs,
            },
        ));
    }
    let z = (sr_hat - sr_benchmark) * ((n_obs - 1) as f64).sqrt() / var_term.sqrt();
    if !z.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(normal_cdf(z)?))
}

/// Deflated Sharpe Ratio `DSR` (B&LdP 2014, Eq. 8 & 10).
///
/// `n_independent_trials` must reflect independent logical trials (never execution retries).
/// For `N >= 2`, missing or zero `trials_sr_variance` fails closed as
/// `Unavailable(MissingTrialDistribution)`.
pub fn dsr(
    sr_hat: f64,
    trials_sr_variance: Option<f64>,
    n_independent_trials: usize,
    n_obs: usize,
    skewness: f64,
    raw_kurtosis: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    let _ = sr_variance_factor(sr_hat, skewness, raw_kurtosis)?;
    if n_independent_trials == 0 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 1,
                actual: 0,
            },
        ));
    }
    if n_obs < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n_obs,
            },
        ));
    }
    if let Some(val) = trials_sr_variance {
        if !val.is_finite() || val < 0.0 {
            return Err(MathError::InvalidParameter {
                name: "trials_sr_variance",
            });
        }
    }
    if n_independent_trials == 1 {
        return psr(sr_hat, 0.0, n_obs, skewness, raw_kurtosis);
    }
    let v = match trials_sr_variance {
        None => {
            return Ok(MetricOutcome::Unavailable(
                UnavailableReason::MissingTrialDistribution,
            ))
        }
        Some(val) if val == 0.0 => {
            return Ok(MetricOutcome::Unavailable(
                UnavailableReason::MissingTrialDistribution,
            ))
        }
        Some(val) => val,
    };
    let n = n_independent_trials as f64;
    // Use lower-tail symmetry (`-Phi^-1(1/N)`) to preserve full 53-bit precision for large `N`.
    let q1 = 1.0 / n;
    let q2 = 1.0 / (n * std::f64::consts::E);
    let expected_max_z =
        -((1.0 - EULER_MASCHERONI) * normal_ppf(q1)? + EULER_MASCHERONI * normal_ppf(q2)?);
    if !expected_max_z.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    let sr_zero = v.sqrt() * expected_max_z;
    if !sr_zero.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    psr(sr_hat, sr_zero, n_obs, skewness, raw_kurtosis)
}

/// Minimum Track Record Length `MinTRL` in observation periods (B&LdP 2012, Eq. 13).
///
/// Strictly distinct from `min_btl`. Returns `Unavailable(NonPositiveEdge)` if `sr_hat <= sr_benchmark`.
pub fn min_trl(
    sr_hat: f64,
    sr_benchmark: f64,
    skewness: f64,
    raw_kurtosis: f64,
    confidence_level: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    if !sr_benchmark.is_finite() {
        return Err(MathError::InvalidParameter {
            name: "sr_benchmark",
        });
    }
    if !confidence_level.is_finite() || confidence_level <= 0.5 || confidence_level >= 1.0 {
        return Err(MathError::InvalidParameter {
            name: "confidence_level",
        });
    }
    let var_term = sr_variance_factor(sr_hat, skewness, raw_kurtosis)?;
    if sr_hat <= sr_benchmark {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::NonPositiveEdge,
        ));
    }
    let z_alpha = normal_ppf(confidence_level)?;
    let ratio = z_alpha / (sr_hat - sr_benchmark);
    let trl = 1.0 + var_term * ratio * ratio;
    if !trl.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(trl)))
}

/// Minimum Backtest Length `MinBTL` in years (B&LdP et al. 2014, Theorem 1): `2 ln(N) / target_sr^2`.
///
/// Strictly distinct from `min_trl`.
pub fn min_btl(
    n_independent_trials: usize,
    target_annualized_sr: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    if !target_annualized_sr.is_finite() || target_annualized_sr <= 0.0 {
        return Err(MathError::InvalidParameter {
            name: "target_annualized_sr",
        });
    }
    if n_independent_trials < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: n_independent_trials,
            },
        ));
    }
    let btl = 2.0 * (n_independent_trials as f64).ln() / (target_annualized_sr * target_annualized_sr);
    if !btl.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(MetricOutcome::Available(canonical_zero(btl)))
}

fn cscv_score(xs: &[f64]) -> Result<f64, MathError> {
    let mu = mean(xs)?;
    let sd = match std_dev(xs, VarianceKind::Sample)? {
        MetricOutcome::Available(v) => v,
        MetricOutcome::Unavailable(_) => return Ok(0.0),
    };
    if sd == 0.0 {
        return Ok(if mu > 0.0 {
            f64::INFINITY
        } else if mu < 0.0 {
            f64::NEG_INFINITY
        } else {
            0.0
        });
    }
    Ok(mu / sd)
}

fn generate_combinations(n: usize, k: usize, start: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    if cur.len() == k {
        out.push(cur.clone());
        return;
    }
    let remaining = k - cur.len();
    for i in start..=(n - remaining) {
        cur.push(i);
        generate_combinations(n, k, i + 1, cur, out);
        cur.pop();
    }
}

/// Probability of Backtest Overfitting via Combinatorially Symmetric Cross-Validation (CSCV).
///
/// Strictly distinct from CPCV. Expects a rectangular `T x M` matrix (`M >= 2`, all finite),
/// with even `num_partitions` in `[4, 16]`, `T >= num_partitions`, and `T % num_partitions == 0`.
pub fn pbo(
    performance_matrix: &[Vec<f64>],
    num_partitions: usize,
) -> Result<MetricOutcome<PboSummary>, MathError> {
    let t_rows = performance_matrix.len();
    if t_rows == 0 {
        return Err(MathError::EmptyInput);
    }
    let m_cols = performance_matrix[0].len();
    if m_cols < 2 {
        return Err(MathError::InvalidParameter {
            name: "num_strategies",
        });
    }
    for row in performance_matrix {
        if row.len() != m_cols {
            return Err(MathError::LengthMismatch {
                left: m_cols,
                right: row.len(),
            });
        }
        validate_all_finite(row)?;
    }
    if !(4..=16).contains(&num_partitions) || num_partitions % 2 != 0 {
        return Err(MathError::InvalidParameter {
            name: "num_partitions",
        });
    }
    if t_rows < num_partitions || t_rows % num_partitions != 0 {
        return Err(MathError::InvalidParameter {
            name: "partition_alignment",
        });
    }
    let block_len = t_rows / num_partitions;
    let half = num_partitions / 2;
    let mut combos = Vec::new();
    let mut cur = Vec::with_capacity(half);
    generate_combinations(num_partitions, half, 0, &mut cur, &mut combos);

    let mut is_buf = Vec::with_capacity(half * block_len);
    let mut oos_buf = Vec::with_capacity(half * block_len);
    let mut is_scores = vec![0.0_f64; m_cols];
    let mut oos_scores = vec![0.0_f64; m_cols];
    let mut logits = Vec::with_capacity(combos.len());
    let mut overfit_count = 0usize;
    let mut loss_count = 0usize;

    for is_blocks in &combos {
        let mut in_is = vec![false; num_partitions];
        for &b in is_blocks {
            in_is[b] = true;
        }
        for m in 0..m_cols {
            is_buf.clear();
            oos_buf.clear();
            for (b, &is_member) in in_is.iter().enumerate() {
                let start = b * block_len;
                let end = start + block_len;
                if is_member {
                    for row in &performance_matrix[start..end] {
                        is_buf.push(row[m]);
                    }
                } else {
                    for row in &performance_matrix[start..end] {
                        oos_buf.push(row[m]);
                    }
                }
            }
            is_scores[m] = cscv_score(&is_buf)?;
            oos_scores[m] = cscv_score(&oos_buf)?;
        }
        // Deterministic lowest-index tie break for IS-best strategy.
        let mut best_m = 0usize;
        for m in 1..m_cols {
            if is_scores[m] > is_scores[best_m] {
                best_m = m;
            }
        }
        let target_oos = oos_scores[best_m];
        let mut lt = 0usize;
        let mut eq = 0usize;
        for &s in &oos_scores {
            if s < target_oos {
                lt += 1;
            } else if s == target_oos {
                eq += 1;
            }
        }
        // Strictly open relative rank in (0, 1) using mid-rank for ties.
        let w_bar = (lt as f64 + 0.5 * (eq as f64 + 1.0)) / (m_cols + 1) as f64;
        let logit = (w_bar / (1.0 - w_bar)).ln();
        if logit <= 0.0 {
            overfit_count += 1;
        }
        if target_oos < 0.0 {
            loss_count += 1;
        }
        logits.push(logit);
    }

    let n_splits = combos.len();
    let pbo_val = overfit_count as f64 / n_splits as f64;
    let loss_val = loss_count as f64 / n_splits as f64;
    let logit_mean = canonical_zero(neumaier_sum(logits) / n_splits as f64);
    Ok(MetricOutcome::Available(PboSummary {
        pbo: canonical_zero(pbo_val),
        prob_oos_loss: canonical_zero(loss_val),
        logit_mean,
        num_splits: n_splits,
    }))
}
