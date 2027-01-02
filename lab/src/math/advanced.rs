//! V6-44 Advanced statistical & tail-risk estimators (pure `std`, zero deps, zero `unsafe`).
//!
//! `SIMULATION_ONLY`: floating-point research diagnostics only. Never feeds
//! authoritative integer-paise OMS, ledger, or risk-control state.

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

/// Conventional Gaussian consistency factor for median absolute deviation.
pub const MAD_NORMAL_CONSISTENCY: f64 = 1.4826;

fn sorted_median(values: &[f64]) -> f64 {
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        values[mid - 1].midpoint(values[mid])
    } else {
        values[mid]
    }
}

/// Median of the absolute distances from the sample median, in input units.
/// Requires at least two finite observations; unrepresentable distances are errors.
pub fn median_absolute_deviation(values: &[f64]) -> Result<MetricOutcome<f64>, MathError> {
    validate_finite_slice(values)?;
    if values.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations { required: 2, actual: values.len() },
        ));
    }

    let mut deviations = values.to_vec();
    deviations.sort_unstable_by(f64::total_cmp);
    let median = sorted_median(&deviations);
    for value in &mut deviations {
        *value = (*value - median).abs();
        if !value.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
    }
    deviations.sort_unstable_by(f64::total_cmp);
    Ok(MetricOutcome::Available(sorted_median(&deviations)))
}

/// Median absolute deviation multiplied by a finite, strictly positive scale.
pub fn median_absolute_deviation_scaled(
    values: &[f64],
    scale: f64,
) -> Result<MetricOutcome<f64>, MathError> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(MathError::InvalidParameter { name: "scale" });
    }
    match median_absolute_deviation(values)? {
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

#[cfg(test)]
mod mad_tests {
    use super::*;

    #[test]
    fn mad_is_order_independent_and_robust_to_one_outlier() {
        for sample in [[1.0, 2.0, 3.0, 4.0, 5.0], [500.0, 4.0, 2.0, 1.0, 3.0]] {
            assert_eq!(median_absolute_deviation(&sample), Ok(MetricOutcome::Available(1.0)));
            assert_eq!(
                median_absolute_deviation_scaled(&sample, MAD_NORMAL_CONSISTENCY),
                Ok(MetricOutcome::Available(1.4826))
            );
        }
    }

    #[test]
    fn mad_preserves_subnormal_midpoints_and_checks_overflow() {
        let tiny = f64::from_bits(1);
        assert_eq!(median_absolute_deviation(&[-tiny, tiny]), Ok(MetricOutcome::Available(tiny)));
        assert_eq!(
            median_absolute_deviation(&[-f64::MAX, f64::MAX]),
            Ok(MetricOutcome::Available(f64::MAX))
        );
        assert_eq!(median_absolute_deviation(&[-f64::MAX, f64::MAX, f64::MAX]), Err(MathError::NumericalOverflow));
        assert_eq!(median_absolute_deviation_scaled(&[-f64::MAX, f64::MAX], 2.0), Err(MathError::NumericalOverflow));
    }

    #[test]
    fn mad_distinguishes_invalid_and_insufficient_input() {
        assert_eq!(median_absolute_deviation(&[]), Err(MathError::EmptyInput));
        assert_eq!(median_absolute_deviation(&[1.0, f64::NAN]), Err(MathError::NonFiniteInput { index: 1 }));
        assert_eq!(median_absolute_deviation_scaled(&[1.0, 2.0], -1.0), Err(MathError::InvalidParameter { name: "scale" }));
        assert_eq!(
            median_absolute_deviation(&[1.0]),
            Ok(MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations { required: 2, actual: 1 }))
        );
    }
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
}
