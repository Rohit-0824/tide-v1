#![forbid(unsafe_code)]

//! QH-10D adversarial edge contracts for `tide_lab::math`.
//!
//! Independent hand-derived and analytic-table oracles for hostile inputs,
//! extreme scales, distribution boundaries, rolling-window edges, overfitting
//! estimators, and advanced tail-risk primitives.

use std::f64::consts::LN_2;
use tide_lab::math::{
    arithmetic_returns, arithmetic_returns_paise, benjamini_hochberg_fdr, compounded_return,
    cumulative_log_return, drawdown_from_returns, drawdown_series_paise, drawdown_summary_f64,
    drawdown_summary_paise, dsr, expected_shortfall, historical_var, log_returns,
    log_returns_paise, mean, min_btl, min_trl, net_profit_factor, normal_cdf, normal_ppf,
    page_hinkley_drift, pbo, psr, raw_kurtosis, rolling_correlation, rolling_covariance,
    rolling_std_dev, rolling_variance, sharpe_ratio, skewness, sortino_ratio, std_dev, variance,
    DrawdownEpisode, MathError, MetricOutcome, UnavailableReason, VarianceKind,
};

fn assert_rel_close(actual: f64, expected: f64, rel_tol: f64, label: &str) {
    assert!(
        actual.is_finite(),
        "{label}: expected finite value near {expected:.17e}, got {actual:?}"
    );
    let denom = expected.abs().max(f64::MIN_POSITIVE);
    let rel_err = (actual - expected).abs() / denom;
    assert!(
        rel_err <= rel_tol,
        "{label}: actual={actual:.17e}, expected={expected:.17e}, rel_err={rel_err:.3e} > {rel_tol:.3e}"
    );
}

fn unwrap_available<T>(res: Result<MetricOutcome<T>, MathError>, label: &str) -> T {
    match res {
        Ok(MetricOutcome::Available(v)) => v,
        Ok(MetricOutcome::Unavailable(reason)) => {
            panic!("{label}: expected Available, got Unavailable({reason:?})")
        }
        Err(err) => panic!("{label}: expected Available, got Err({err:?})"),
    }
}

fn available_f64(outcome: &MetricOutcome<f64>, label: &str) -> f64 {
    match outcome {
        MetricOutcome::Available(v) => *v,
        MetricOutcome::Unavailable(reason) => {
            panic!("{label}: expected Available, got Unavailable({reason:?})")
        }
    }
}

#[test]
fn hostile_inputs_reject_nonfinite_and_negative_zero_across_metrics() {
    // Validation precedes arity checks: non-finite values fail with their exact index.
    assert_eq!(skewness(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        skewness(&[f64::NAN]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        skewness(&[1.0, 2.0, f64::INFINITY]),
        Err(MathError::NonFiniteInput { index: 2 })
    );
    assert_eq!(
        skewness(&[1.0, f64::NEG_INFINITY]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        skewness(&[1.0, 2.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 3,
            actual: 2,
        })
    );
    assert_eq!(
        skewness(&[-0.0, 0.0, -0.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "values" })
    );

    assert_eq!(raw_kurtosis(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        raw_kurtosis(&[1.0, 2.0, f64::NAN, 4.0]),
        Err(MathError::NonFiniteInput { index: 2 })
    );
    assert_eq!(
        raw_kurtosis(&[1.0, 2.0, 3.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 4,
            actual: 3,
        })
    );
    assert_eq!(
        raw_kurtosis(&[-0.0, 0.0, -0.0, 0.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "values" })
    );

    assert_eq!(
        sharpe_ratio(&[f64::NAN], f64::NAN, VarianceKind::Sample, Some(f64::NAN)),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        sharpe_ratio(&[0.1, 0.2], f64::INFINITY, VarianceKind::Sample, None),
        Err(MathError::InvalidParameter {
            name: "risk_free_rate"
        })
    );
    assert_eq!(
        sharpe_ratio(&[0.1, 0.2], 0.0, VarianceKind::Sample, Some(-0.0)),
        Err(MathError::InvalidParameter {
            name: "annualization_factor"
        })
    );
    assert_eq!(
        sharpe_ratio(&[f64::MAX, f64::MAX], 0.0, VarianceKind::Sample, None).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "returns" })
    );

    assert_eq!(mean(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        mean(&[1.0, f64::NEG_INFINITY]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(mean(&[-0.0]).unwrap().to_bits(), 0.0_f64.to_bits());

    assert_eq!(
        variance(&[], VarianceKind::Population),
        Err(MathError::EmptyInput)
    );
    assert_eq!(
        variance(&[f64::NAN], VarianceKind::Sample),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        variance(&[1.0, f64::NAN], VarianceKind::Population),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        std_dev(&[], VarianceKind::Sample),
        Err(MathError::EmptyInput)
    );
    assert_eq!(
        std_dev(&[f64::INFINITY, 1.0], VarianceKind::Sample),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        std_dev(&[42.0], VarianceKind::Sample).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1,
        })
    );
    assert_eq!(
        std_dev(&[42.0], VarianceKind::Population).unwrap(),
        MetricOutcome::Available(0.0)
    );
    let zero_var = unwrap_available(
        variance(&[-0.0, -0.0], VarianceKind::Sample),
        "neg-zero variance",
    );
    assert_eq!(zero_var.to_bits(), 0.0_f64.to_bits());

    assert_eq!(arithmetic_returns_paise(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        arithmetic_returns_paise(&[0]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        arithmetic_returns_paise(&[10, -1]),
        Err(MathError::NonPositivePriceOrEquity { index: 1 })
    );
    assert_eq!(
        arithmetic_returns_paise(&[100]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1,
        })
    );
    assert_eq!(log_returns_paise(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        log_returns_paise(&[0, 10]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        log_returns_paise(&[10]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1,
        })
    );

    // Finite/positivity validation precedes both arity and NaN checks.
    assert_eq!(
        arithmetic_returns(&[f64::NAN]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        arithmetic_returns(&[1.0, f64::INFINITY]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        arithmetic_returns(&[0.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        arithmetic_returns(&[-0.0, 1.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        log_returns(&[1.0, -0.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 1 })
    );
    assert_eq!(
        arithmetic_returns(&[100.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1,
        })
    );

    // compounded_return checks non-finite before r < -1 and keeps scanning past -1.0.
    assert_eq!(compounded_return(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        compounded_return(&[f64::NAN, -2.0]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        compounded_return(&[-2.0, f64::NAN]),
        Err(MathError::InvalidCompoundedReturn { index: 0 })
    );
    assert_eq!(
        compounded_return(&[f64::NEG_INFINITY]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        compounded_return(&[0.1, -1.0 - f64::EPSILON]),
        Err(MathError::InvalidCompoundedReturn { index: 1 })
    );

    assert_eq!(cumulative_log_return(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        cumulative_log_return(&[f64::INFINITY, 1.0]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    // Neumaier sum overflows to inf + (-inf) = NaN, which must surface as Overflow.
    assert_eq!(
        cumulative_log_return(&[f64::MAX, f64::MAX]),
        Err(MathError::NumericalOverflow)
    );
    let cancelled = cumulative_log_return(&[f64::MAX, -f64::MAX]).unwrap();
    assert_eq!(cancelled.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn paise_and_subnormal_extremes_pin_exact_rounding_and_overflow_paths() {
    let flat = unwrap_available(arithmetic_returns_paise(&[i64::MAX, i64::MAX]), "max->max");
    assert_eq!(flat[0].to_bits(), 0.0_f64.to_bits());

    // (1 - i64::MAX) rounds to -2^63 and i64::MAX to +2^63, so the ratio is exactly -1.0.
    let down = unwrap_available(arithmetic_returns_paise(&[i64::MAX, 1]), "max->1");
    assert_eq!(down[0], -1.0);
    // (i64::MAX - 1) as f64 rounds to 2^63, identical to i64::MAX as f64.
    let up = unwrap_available(arithmetic_returns_paise(&[1, i64::MAX]), "1->max");
    assert_eq!(up[0], 9_223_372_036_854_775_808.0_f64);

    let log_up = unwrap_available(log_returns_paise(&[1, i64::MAX]), "log 1->max");
    assert_rel_close(log_up[0], 63.0 * LN_2, 1e-14, "log 1->max == ln(2^63)");
    let log_down = unwrap_available(log_returns_paise(&[i64::MAX, 1]), "log max->1");
    assert_rel_close(log_down[0], -63.0 * LN_2, 1e-14, "log max->1 == -ln(2^63)");

    let min_sub = f64::from_bits(1);
    let two_min_sub = f64::from_bits(2);
    let sub = [min_sub, two_min_sub];
    let arith_sub = unwrap_available(arithmetic_returns(&sub), "subnormal arith");
    assert_eq!(arith_sub[0], 1.0);
    let log_sub = unwrap_available(log_returns(&sub), "subnormal log");
    // r = 1.0 leaves [-0.5, 0.5], forcing the ln(P_t) - ln(P_{t-1}) fallback on subnormals.
    assert_rel_close(log_sub[0], LN_2, 1e-11, "subnormal ln(2)");

    assert_eq!(
        compounded_return(&[1e308, 1e308]),
        Err(MathError::NumericalOverflow)
    );
    assert_eq!(compounded_return(&[-1.0]).unwrap(), -1.0);
    assert_rel_close(
        compounded_return(&[-0.5, -0.5]).unwrap(),
        -0.75,
        1e-14,
        "compounded dyadic half losses",
    );
}

#[test]
fn drawdown_degenerate_single_point_and_extreme_paise_boundaries() {
    assert_eq!(drawdown_series_paise(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        drawdown_series_paise(&[0]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        drawdown_series_paise(&[100, -5]),
        Err(MathError::NonPositivePriceOrEquity { index: 1 })
    );
    let single_series = drawdown_series_paise(&[7]).unwrap();
    assert_eq!(single_series.len(), 1);
    assert_eq!(single_series[0].0, 0);
    assert_eq!(single_series[0].1.to_bits(), 0.0_f64.to_bits());

    // Sharp edge (drawdown.rs:74-80): near i64::MAX both diff and peak round to 2^63,
    // so the fractional drawdown collapses to exactly 1.0 although the true ratio is < 1.
    let edge_series = drawdown_series_paise(&[i64::MAX, 1]).unwrap();
    assert_eq!(edge_series[1].0, i64::MAX - 1);
    assert_eq!(edge_series[1].1, 1.0);

    let zero_episode = DrawdownEpisode {
        peak_index: 0,
        trough_index: 0,
        recovery_index: Some(0),
        underwater_periods: 0,
    };
    let single = drawdown_summary_paise(&[5]).unwrap();
    assert_eq!(single.max_drawdown_ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(single.ratio_episode, zero_episode);
    assert_eq!(single.max_drawdown_abs, 0);
    assert_eq!(single.abs_episode, zero_episode);
    assert_eq!(single.max_underwater_periods, 0);
    assert!(single.recovered_at_end);

    let edge = drawdown_summary_paise(&[i64::MAX, 1]).unwrap();
    assert_eq!(edge.max_drawdown_abs, i64::MAX - 1);
    assert_eq!(edge.max_drawdown_ratio, 1.0);
    assert_eq!(edge.max_underwater_periods, 1);
    let edge_episode = DrawdownEpisode {
        peak_index: 0,
        trough_index: 1,
        recovery_index: None,
        underwater_periods: 1,
    };
    assert_eq!(edge.abs_episode, edge_episode);
    assert_eq!(edge.ratio_episode, edge_episode);
    assert!(!edge.recovered_at_end);

    assert_eq!(drawdown_summary_f64(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        drawdown_summary_f64(&[-0.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        drawdown_summary_f64(&[1.0, f64::NAN]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        drawdown_summary_f64(&[f64::INFINITY]),
        Err(MathError::NonFiniteInput { index: 0 })
    );

    let f_single = drawdown_summary_f64(&[2.5]).unwrap();
    assert_eq!(f_single.max_drawdown_abs.to_bits(), 0.0_f64.to_bits());
    assert_eq!(f_single.max_drawdown_ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(f_single.ratio_episode, zero_episode);
    assert_eq!(f_single.abs_episode, zero_episode);
    assert_eq!(f_single.max_underwater_periods, 0);
    assert!(f_single.recovered_at_end);

    let f_recovered = drawdown_summary_f64(&[100.0, 50.0, 100.0]).unwrap();
    assert_eq!(f_recovered.max_drawdown_ratio, 0.5);
    assert_eq!(f_recovered.max_drawdown_abs, 50.0);
    let dip_episode = DrawdownEpisode {
        peak_index: 0,
        trough_index: 1,
        recovery_index: Some(2),
        underwater_periods: 1,
    };
    assert_eq!(f_recovered.ratio_episode, dip_episode);
    assert_eq!(f_recovered.abs_episode, dip_episode);
    assert_eq!(f_recovered.max_underwater_periods, 1);
    assert!(f_recovered.recovered_at_end);

    assert_eq!(drawdown_from_returns(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        drawdown_from_returns(&[f64::NEG_INFINITY]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        drawdown_from_returns(&[0.1, f64::NAN]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        drawdown_from_returns(&[0.1, -1.0 - f64::EPSILON]),
        Err(MathError::InvalidCompoundedReturn { index: 1 })
    );
    assert_eq!(
        drawdown_from_returns(&[-1.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 1 })
    );
    assert_eq!(
        drawdown_from_returns(&[-1.0, 0.5]),
        Err(MathError::NonPositivePriceOrEquity { index: 1 })
    );

    let flat = drawdown_from_returns(&[0.0]).unwrap();
    assert_eq!(flat.max_drawdown_ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(flat.max_drawdown_abs.to_bits(), 0.0_f64.to_bits());
    assert_eq!(flat.max_underwater_periods, 0);
    assert_eq!(flat.ratio_episode, zero_episode);
    assert_eq!(flat.abs_episode, zero_episode);
    assert!(flat.recovered_at_end);
}

#[test]
fn normal_cdf_analytic_constants_symmetry_and_saturation() {
    // Analytic standard normal CDF table values (A&S / NIST).
    assert_eq!(normal_cdf(0.0).unwrap(), 0.5);
    assert_eq!(normal_cdf(-0.0).unwrap(), 0.5);
    assert_rel_close(
        normal_cdf(2.0).unwrap(),
        0.977_249_868_051_820_8,
        1e-12,
        "Phi(2)",
    );
    assert_rel_close(
        normal_cdf(-2.0).unwrap(),
        0.022_750_131_948_179_21,
        1e-12,
        "Phi(-2)",
    );
    assert_rel_close(
        normal_cdf(3.0).unwrap(),
        0.998_650_101_968_369_9,
        1e-12,
        "Phi(3)",
    );
    assert_rel_close(
        normal_cdf(-3.0).unwrap(),
        0.001_349_898_031_630_094_5,
        1e-11,
        "Phi(-3)",
    );
    assert_rel_close(
        normal_cdf(4.0).unwrap(),
        0.999_968_328_758_166_9,
        1e-12,
        "Phi(4)",
    );
    assert_rel_close(
        normal_cdf(-4.0).unwrap(),
        3.167_124_183_311_998e-5,
        1e-11,
        "Phi(-4)",
    );

    for &x in &[0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0] {
        let p = normal_cdf(x).unwrap();
        let q = normal_cdf(-x).unwrap();
        assert!(
            (p + q - 1.0).abs() <= 1e-13,
            "symmetry failed at x={x}: Phi(x)+Phi(-x)-1 = {}",
            p + q - 1.0
        );
    }

    let mut prev = normal_cdf(-5.0).unwrap();
    assert!((0.0..=1.0).contains(&prev));
    for k in -19..=20 {
        let x = k as f64 * 0.25;
        let cur = normal_cdf(x).unwrap();
        assert!(cur > prev, "CDF not strictly increasing at x={x}");
        assert!((0.0..=1.0).contains(&cur));
        prev = cur;
    }

    // Saturation at finite f64 extremes returns exact boundary probabilities.
    assert_eq!(normal_cdf(f64::MAX).unwrap(), 1.0);
    assert_eq!(normal_cdf(-f64::MAX).unwrap(), 0.0);
    assert_eq!(
        normal_cdf(f64::NEG_INFINITY),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        normal_cdf(f64::INFINITY),
        Err(MathError::NonFiniteInput { index: 0 })
    );
}

#[test]
fn normal_ppf_domain_symmetry_monotonicity_and_roundtrip() {
    assert_eq!(normal_ppf(0.5).unwrap().to_bits(), 0.0_f64.to_bits());

    // Known standard normal quantile constants.
    let table = [
        (0.9, 1.281_551_565_544_600_4),
        (0.95, 1.644_853_626_951_472_2),
        (0.975, 1.959_963_984_540_054),
        (0.99, 2.326_347_874_040_840_8),
        (0.995, 2.575_829_303_548_900_4),
        (0.999, 3.090_232_306_167_813),
    ];
    for (p, expected) in table {
        let z = normal_ppf(p).unwrap();
        assert_rel_close(z, expected, 1e-12, &format!("ppf({p})"));
        let lower = normal_ppf(1.0 - p).unwrap();
        assert_rel_close(lower, -expected, 1e-12, &format!("ppf(1-{p})"));
    }

    for &p in &[0.01, 0.05, 0.1, 0.25, 0.4] {
        let z1 = normal_ppf(p).unwrap();
        let z2 = normal_ppf(1.0 - p).unwrap();
        assert!(
            (z1 + z2).abs() <= 1e-12 * z1.abs().max(1.0),
            "ppf symmetry mismatch at p={p}: {z1} vs {z2}"
        );
    }

    let mut prev = normal_ppf(0.01).unwrap();
    for k in 2..=99 {
        let p = k as f64 / 100.0;
        let z = normal_ppf(p).unwrap();
        assert!(z > prev, "ppf not strictly increasing at p={p}");
        prev = z;
    }

    for &p in &[
        0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 0.99, 0.999,
    ] {
        let z = normal_ppf(p).unwrap();
        let back = normal_cdf(z).unwrap();
        assert_rel_close(back, p, 1e-11, &format!("roundtrip p={p}"));
    }

    for &bad in &[
        0.0,
        -0.0,
        -1.0,
        1.0,
        1.0 + f64::EPSILON,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(
            normal_ppf(bad),
            Err(MathError::InvalidParameter { name: "p" }),
            "expected InvalidParameter p for {bad}"
        );
    }
}

#[test]
fn rolling_windows_pin_eviction_exact_values_warmup_and_degenerate_windows() {
    let decay = [8.0, 4.0, 2.0, 1.0];
    let rv = rolling_variance(&decay, 2, VarianceKind::Population).unwrap();
    assert_eq!(rv.len(), 4);
    assert_eq!(
        rv[0],
        MetricOutcome::Unavailable(UnavailableReason::Warmup {
            index: 0,
            window: 2
        })
    );
    assert_eq!(available_f64(&rv[1], "decay pop var t=1"), 4.0);
    assert_eq!(available_f64(&rv[2], "decay pop var t=2"), 1.0);
    assert_eq!(available_f64(&rv[3], "decay pop var t=3"), 0.25);

    let rs = rolling_std_dev(&decay, 2, VarianceKind::Sample).unwrap();
    assert_eq!(available_f64(&rs[1], "decay sample sd t=1"), 8.0_f64.sqrt());
    assert_eq!(available_f64(&rs[2], "decay sample sd t=2"), 2.0_f64.sqrt());
    assert_eq!(available_f64(&rs[3], "decay sample sd t=3"), 0.5_f64.sqrt());

    let ramp = [1.0, 3.0, 5.0];
    let full_s = rolling_variance(&ramp, 3, VarianceKind::Sample).unwrap();
    assert_eq!(full_s.len(), 3);
    assert_eq!(
        full_s[0],
        MetricOutcome::Unavailable(UnavailableReason::Warmup {
            index: 0,
            window: 3
        })
    );
    assert_eq!(
        full_s[1],
        MetricOutcome::Unavailable(UnavailableReason::Warmup {
            index: 1,
            window: 3
        })
    );
    assert_eq!(available_f64(&full_s[2], "ramp full sample var"), 4.0);
    let full_sd = rolling_std_dev(&ramp, 3, VarianceKind::Sample).unwrap();
    assert_eq!(available_f64(&full_sd[2], "ramp full sample sd"), 2.0);
    let full_p = rolling_variance(&ramp, 3, VarianceKind::Population).unwrap();
    assert_rel_close(
        available_f64(&full_p[2], "ramp full pop var"),
        8.0 / 3.0,
        1e-14,
        "ramp full pop var",
    );

    // Population window=1 is defined and yields exact zero variance at every index.
    let single_win = rolling_variance(&[5.0, -3.0, 0.0], 1, VarianceKind::Population).unwrap();
    assert_eq!(single_win.len(), 3);
    for outcome in &single_win {
        assert_eq!(
            available_f64(outcome, "window=1 pop var").to_bits(),
            0.0_f64.to_bits()
        );
    }
    assert_eq!(
        rolling_variance(&[5.0, -3.0, 0.0], 1, VarianceKind::Sample),
        Err(MathError::InvalidWindow {
            window: 1,
            series_len: 3,
        })
    );

    let cv = rolling_covariance(
        &[1.0, 2.0, 3.0, 4.0],
        &[10.0, 20.0, 40.0, 80.0],
        2,
        VarianceKind::Sample,
    )
    .unwrap();
    assert_eq!(
        cv[0],
        MetricOutcome::Unavailable(UnavailableReason::Warmup {
            index: 0,
            window: 2
        })
    );
    assert_eq!(available_f64(&cv[1], "cov sample t=1"), 5.0);
    assert_eq!(available_f64(&cv[2], "cov sample t=2"), 10.0);
    assert_eq!(available_f64(&cv[3], "cov sample t=3"), 20.0);
    let cvp = rolling_covariance(
        &[1.0, 2.0, 3.0, 4.0],
        &[10.0, 20.0, 40.0, 80.0],
        2,
        VarianceKind::Population,
    )
    .unwrap();
    assert_eq!(available_f64(&cvp[1], "cov pop t=1"), 2.5);
    assert_eq!(available_f64(&cvp[2], "cov pop t=2"), 5.0);
    assert_eq!(available_f64(&cvp[3], "cov pop t=3"), 10.0);

    let rx = [5.0, 5.0, 5.0, 1.0, 2.0, 3.0];
    let ry = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    let rr = rolling_correlation(&rx, &ry, 2).unwrap();
    assert_eq!(rr.len(), 6);
    assert_eq!(
        rr[0],
        MetricOutcome::Unavailable(UnavailableReason::Warmup {
            index: 0,
            window: 2
        })
    );
    assert_eq!(
        rr[1],
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "x" })
    );
    assert_eq!(
        rr[2],
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "x" })
    );
    assert_rel_close(available_f64(&rr[3], "corr t=3"), -1.0, 1e-14, "corr t=3");
    assert_rel_close(available_f64(&rr[4], "corr t=4"), 1.0, 1e-14, "corr t=4");
    assert_rel_close(available_f64(&rr[5], "corr t=5"), 1.0, 1e-14, "corr t=5");

    assert_eq!(
        rolling_covariance(&[1.0, 2.0], &[1.0], 2, VarianceKind::Sample),
        Err(MathError::LengthMismatch { left: 2, right: 1 })
    );
    assert_eq!(
        rolling_correlation(&[1.0, 2.0, 3.0], &[1.0, 2.0], 2),
        Err(MathError::LengthMismatch { left: 3, right: 2 })
    );
    assert_eq!(
        rolling_covariance(&[], &[], 2, VarianceKind::Sample),
        Err(MathError::EmptyInput)
    );
    assert_eq!(rolling_correlation(&[], &[], 2), Err(MathError::EmptyInput));
    assert_eq!(
        rolling_covariance(
            &[1.0, 2.0, 3.0],
            &[1.0, 2.0, f64::NAN],
            2,
            VarianceKind::Sample
        ),
        Err(MathError::NonFiniteInput { index: 2 })
    );
    assert_eq!(
        rolling_covariance(
            &[1.0, 2.0, 3.0],
            &[1.0, 2.0, 3.0],
            4,
            VarianceKind::Population
        ),
        Err(MathError::InvalidWindow {
            window: 4,
            series_len: 3,
        })
    );
}

#[test]
fn psr_dsr_variance_ordering_and_exact_known_cdf_oracles() {
    // sr_variance_factor rejects invalid moments before observation-count checks.
    assert_eq!(
        psr(f64::NAN, 0.0, 10, 0.0, 3.0),
        Err(MathError::InvalidParameter { name: "sr_hat" })
    );
    assert_eq!(
        psr(0.5, f64::NAN, 10, 0.0, 3.0),
        Err(MathError::InvalidParameter {
            name: "sr_benchmark"
        })
    );
    assert_eq!(
        psr(0.5, 0.0, 10, f64::NAN, 3.0),
        Err(MathError::InvalidParameter { name: "skewness" })
    );
    assert_eq!(
        psr(0.5, 0.0, 10, 0.0, f64::NAN),
        Err(MathError::InvalidParameter {
            name: "raw_kurtosis"
        })
    );
    assert_eq!(
        psr(0.5, 0.0, 10, 0.0, 0.999),
        Err(MathError::InvalidParameter {
            name: "raw_kurtosis"
        })
    );
    // 1 - 2.0 * 0.5 + 0 == 0.0 is rejected by the <= 0 variance-term guard.
    assert_eq!(
        psr(0.5, 0.0, 10, 2.0, 1.0),
        Err(MathError::InvalidParameter {
            name: "variance_term"
        })
    );
    // sr_hat^2 overflows to +inf inside the variance term.
    assert_eq!(
        psr(f64::MAX, 0.0, 10, 0.0, 3.0),
        Err(MathError::NumericalOverflow)
    );
    // (sr_hat - sr_benchmark) * sqrt(n - 1) overflows before CDF saturation.
    assert_eq!(
        psr(0.5, -f64::MAX, 100, 0.0, 3.0),
        Err(MathError::NumericalOverflow)
    );
    assert_eq!(
        psr(0.5, 0.0, 0, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 0,
        })
    );

    // z = (0.5 - 0)*sqrt(1)/sqrt(1 - 1.5*0.5) = 1.0 -> Phi(1).
    let z1 = unwrap_available(psr(0.5, 0.0, 2, 1.5, 1.0), "psr z=+1");
    assert_rel_close(z1, 0.841_344_746_068_542_9, 1e-12, "psr z=+1");
    let zm1 = unwrap_available(psr(0.5, 1.0, 2, 1.5, 1.0), "psr z=-1");
    assert_rel_close(zm1, 0.158_655_253_931_457_07, 1e-12, "psr z=-1");
    // raw_kurtosis == 1.0 removes the quadratic term: z = sr_hat - sr_benchmark for n=2.
    let z2 = unwrap_available(psr(0.5, -1.5, 2, 0.0, 1.0), "psr z=+2");
    assert_rel_close(z2, 0.977_249_868_051_820_8, 1e-12, "psr z=+2");
    let zm2 = unwrap_available(psr(0.0, 2.0, 2, 0.0, 1.0), "psr z=-2");
    assert_rel_close(zm2, 0.022_750_131_948_179_21, 1e-12, "psr z=-2");
    let z3 = unwrap_available(psr(3.0, 0.0, 2, 0.0, 1.0), "psr z=+3");
    assert_rel_close(z3, 0.998_650_101_968_369_9, 1e-12, "psr z=+3");
    let z4 = unwrap_available(psr(4.0, 0.0, 2, 0.0, 1.0), "psr z=+4");
    assert_rel_close(z4, 0.999_968_328_758_166_9, 1e-12, "psr z=+4");
    let zm4 = unwrap_available(psr(0.0, 4.0, 2, 0.0, 1.0), "psr z=-4");
    assert_rel_close(zm4, 3.167_124_183_311_998e-5, 1e-11, "psr z=-4");
    let zero_z = unwrap_available(psr(0.5, 0.5, 50, -0.3, 4.5), "psr z=0");
    assert_eq!(zero_z, 0.5);

    // Validation order: sr_variance_factor, then N==0 / n_obs<2, then trials variance.
    assert_eq!(
        dsr(f64::NAN, None, 0, 100, 0.0, 3.0),
        Err(MathError::InvalidParameter { name: "sr_hat" })
    );
    assert_eq!(
        dsr(0.5, None, 0, 100, 0.0, 0.5),
        Err(MathError::InvalidParameter {
            name: "raw_kurtosis"
        })
    );
    // Sharp edge (overfitting.rs:91-114): N==0 and n_obs<2 return before invalid
    // trials_sr_variance is inspected, while N==1 below rejects the same value.
    assert_eq!(
        dsr(0.5, Some(-1.0), 0, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 1,
            actual: 0,
        })
    );
    assert_eq!(
        dsr(0.5, Some(f64::NAN), 0, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 1,
            actual: 0,
        })
    );
    assert_eq!(
        dsr(0.5, Some(-1.0), 10, 1, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1,
        })
    );
    assert_eq!(
        dsr(0.5, Some(-1.0), 1, 100, 0.0, 3.0),
        Err(MathError::InvalidParameter {
            name: "trials_sr_variance"
        })
    );
    assert_eq!(
        dsr(0.5, Some(-0.0), 10, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::MissingTrialDistribution)
    );
    assert_eq!(
        dsr(0.5, None, 2, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::MissingTrialDistribution)
    );

    let n1 = unwrap_available(
        dsr(0.5, Some(0.0), 1, 2, 1.5, 1.0),
        "dsr N=1 reduces to psr(0.5, 0.0, 2, 1.5, 1.0)",
    );
    assert_rel_close(n1, 0.841_344_746_068_542_9, 1e-12, "dsr N=1");

    // Huge trial variance pushes sr_zero far beyond sr_hat, saturating PSR to +0.0.
    let saturated = unwrap_available(
        dsr(0.5, Some(1e300), 2, 101, 0.0, 3.0),
        "dsr saturated trial variance",
    );
    assert_eq!(saturated.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn min_trl_and_min_btl_exact_boundaries_and_overflow_guards() {
    assert_eq!(
        min_trl(0.5, f64::NAN, 0.0, 3.0, 0.95),
        Err(MathError::InvalidParameter {
            name: "sr_benchmark"
        })
    );
    assert_eq!(
        min_trl(0.0, 0.0, 0.0, 3.0, 0.5),
        Err(MathError::InvalidParameter {
            name: "confidence_level"
        })
    );
    assert_eq!(
        min_trl(0.0, 0.0, 0.0, 3.0, 1.0),
        Err(MathError::InvalidParameter {
            name: "confidence_level"
        })
    );
    assert_eq!(
        min_trl(0.0, 0.0, 0.0, 3.0, f64::NAN),
        Err(MathError::InvalidParameter {
            name: "confidence_level"
        })
    );
    // Variance-factor validation precedes the NonPositiveEdge branch.
    assert_eq!(
        min_trl(0.0, 0.0, 0.0, 0.5, 0.95),
        Err(MathError::InvalidParameter {
            name: "raw_kurtosis"
        })
    );
    assert_eq!(
        min_trl(f64::INFINITY, 0.0, 0.0, 3.0, 0.95),
        Err(MathError::InvalidParameter { name: "sr_hat" })
    );
    assert_eq!(
        min_trl(0.0, 0.0, 0.0, 3.0, 0.95).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::NonPositiveEdge)
    );
    assert_eq!(
        min_trl(0.5, 0.5, 0.0, 3.0, 0.95).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::NonPositiveEdge)
    );

    let z975 = 1.959_963_984_540_054_f64;
    let trl975 = unwrap_available(min_trl(1.0, 0.0, 0.0, 3.0, 0.975), "min_trl 0.975");
    assert_rel_close(trl975, 1.0 + 1.5 * z975 * z975, 1e-11, "min_trl 0.975");
    let z95 = 1.644_853_626_951_472_2_f64;
    let trl95 = unwrap_available(min_trl(2.0, 1.0, -0.5, 4.0, 0.95), "min_trl 0.95");
    assert_rel_close(trl95, 1.0 + 5.0 * z95 * z95, 1e-11, "min_trl 0.95");
    assert_eq!(
        min_trl(1e-200, 0.0, 0.0, 3.0, 0.95),
        Err(MathError::NumericalOverflow)
    );

    assert_eq!(
        min_btl(0, 0.0),
        Err(MathError::InvalidParameter {
            name: "target_annualized_sr"
        })
    );
    assert_eq!(
        min_btl(10, -0.0),
        Err(MathError::InvalidParameter {
            name: "target_annualized_sr"
        })
    );
    assert_eq!(
        min_btl(10, f64::NAN),
        Err(MathError::InvalidParameter {
            name: "target_annualized_sr"
        })
    );
    assert_eq!(
        min_btl(0, 1.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 0,
        })
    );
    assert_eq!(
        min_btl(1, 1.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1,
        })
    );
    let btl4 = unwrap_available(min_btl(4, 2.0), "min_btl N=4 sr=2");
    assert_rel_close(btl4, LN_2, 1e-14, "min_btl N=4 sr=2");
    let btl2 = unwrap_available(min_btl(2, 1.0), "min_btl N=2 sr=1");
    assert_rel_close(btl2, 2.0 * LN_2, 1e-14, "min_btl N=2 sr=1");

    // Sharp edge (overfitting.rs:202-206): extreme target SR underflows the ratio to
    // Available(+0.0) instead of reporting NumericalOverflow, while the reciprocal overflows.
    let underflow = unwrap_available(min_btl(2, 1e200), "min_btl underflow");
    assert_eq!(underflow.to_bits(), 0.0_f64.to_bits());
    assert_eq!(min_btl(2, 1e-200), Err(MathError::NumericalOverflow));
}

#[test]
fn pbo_hand_derived_dominance_ties_and_error_variants() {
    // Column 1 equals column 0 + 1. Shifted centering makes sample variance identical
    // for both columns in every split while mean(column1) = mean(column0) + 1 > mean(column0),
    // so column 1 is IS-best and OOS-best in all C(4,2) = 6 splits => logit = ln(2), PBO = 0.
    let dominant: Vec<Vec<f64>> = (1..=8)
        .map(|k| {
            let x = k as f64;
            vec![x, x + 1.0]
        })
        .collect();
    match pbo(&dominant, 4).unwrap() {
        MetricOutcome::Available(summary) => {
            assert_eq!(summary.num_splits, 6);
            assert_eq!(summary.pbo.to_bits(), 0.0_f64.to_bits());
            assert_eq!(summary.prob_oos_loss.to_bits(), 0.0_f64.to_bits());
            assert_rel_close(
                summary.logit_mean,
                2.0_f64.ln(),
                1e-13,
                "dominant logit_mean",
            );
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Identical positive columns tie exactly: w_bar = (0 + 0.5*(2+1)) / 3 = 0.5,
    // logit = ln(1) = 0 <= 0 counts as overfitting; positive OOS score is not a loss.
    let tied_pos: Vec<Vec<f64>> = (1..=8).map(|k| vec![k as f64, k as f64]).collect();
    match pbo(&tied_pos, 4).unwrap() {
        MetricOutcome::Available(summary) => {
            assert_eq!(summary.num_splits, 6);
            assert_eq!(summary.pbo, 1.0);
            assert_eq!(summary.prob_oos_loss.to_bits(), 0.0_f64.to_bits());
            assert_eq!(summary.logit_mean.to_bits(), 0.0_f64.to_bits());
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Identical negative columns: same tied rank => PBO = 1, target OOS score < 0 every split.
    let tied_neg: Vec<Vec<f64>> = (1..=8)
        .map(|k| {
            let x = -(k as f64);
            vec![x, x]
        })
        .collect();
    match pbo(&tied_neg, 4).unwrap() {
        MetricOutcome::Available(summary) => {
            assert_eq!(summary.num_splits, 6);
            assert_eq!(summary.pbo, 1.0);
            assert_eq!(summary.prob_oos_loss, 1.0);
            assert_eq!(summary.logit_mean.to_bits(), 0.0_f64.to_bits());
        }
        other => panic!("expected Available, got {other:?}"),
    }

    assert_eq!(pbo(&[], 4), Err(MathError::EmptyInput));
    let one_column: Vec<Vec<f64>> = vec![vec![0.1]; 4];
    assert_eq!(
        pbo(&one_column, 4),
        Err(MathError::InvalidParameter {
            name: "num_strategies"
        })
    );
    let empty_row: Vec<Vec<f64>> = vec![vec![]; 4];
    assert_eq!(
        pbo(&empty_row, 4),
        Err(MathError::InvalidParameter {
            name: "num_strategies"
        })
    );
    let ragged: Vec<Vec<f64>> = vec![vec![0.1, 0.2], vec![0.1], vec![0.2, 0.1], vec![0.1, 0.2]];
    assert_eq!(
        pbo(&ragged, 4),
        Err(MathError::LengthMismatch { left: 2, right: 1 })
    );
    assert_eq!(
        pbo(&dominant, 3),
        Err(MathError::InvalidParameter {
            name: "num_partitions"
        })
    );
    assert_eq!(
        pbo(&dominant, 2),
        Err(MathError::InvalidParameter {
            name: "num_partitions"
        })
    );
    assert_eq!(
        pbo(&dominant, 18),
        Err(MathError::InvalidParameter {
            name: "num_partitions"
        })
    );
    assert_eq!(
        pbo(&dominant, 12),
        Err(MathError::InvalidParameter {
            name: "partition_alignment"
        })
    );
    let six_rows: Vec<Vec<f64>> = (1..=6)
        .map(|k| {
            let x = k as f64;
            vec![x, x + 1.0]
        })
        .collect();
    assert_eq!(
        pbo(&six_rows, 4),
        Err(MathError::InvalidParameter {
            name: "partition_alignment"
        })
    );
    let nan_matrix: Vec<Vec<f64>> = vec![vec![0.0, f64::NAN]; 8];
    assert_eq!(
        pbo(&nan_matrix, 4),
        Err(MathError::NonFiniteInput { index: 1 })
    );
}

#[test]
fn sortino_profit_factor_and_tail_risk_exact_dyadic_cases() {
    // mean = 0.125, downside_dev = 0.25 * sqrt(1/4) = 0.125 -> ratio = 1.0 exactly.
    let one = unwrap_available(sortino_ratio(&[0.5, 0.25, -0.25, 0.0], 0.0), "sortino +1");
    assert_eq!(one, 1.0);
    // mean = -0.0625, downside_dev = 0.125 -> ratio = -0.5 exactly.
    let neg_half = unwrap_available(sortino_ratio(&[0.0, 0.0, 0.0, -0.25], 0.0), "sortino -0.5");
    assert_eq!(neg_half, -0.5);
    let zero = unwrap_available(sortino_ratio(&[0.0, 0.0, -0.04, 0.04], 0.0), "sortino 0");
    assert_eq!(zero.to_bits(), 0.0_f64.to_bits());

    let mar_neg = unwrap_available(sortino_ratio(&[0.5, 1.0], 1.0), "sortino mar=1");
    let expected_mar = -0.25_f64 / (0.5 * (1.0_f64 / 2.0).sqrt());
    assert_rel_close(mar_neg, expected_mar, 1e-14, "sortino mar=1");
    assert_rel_close(
        mar_neg,
        -1.0 / 2.0_f64.sqrt(),
        1e-14,
        "sortino mar=1 analytic",
    );

    assert_eq!(sortino_ratio(&[], f64::NAN), Err(MathError::EmptyInput));
    assert_eq!(
        sortino_ratio(&[f64::NAN], f64::NAN),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        sortino_ratio(&[0.1, -0.1], f64::NAN),
        Err(MathError::InvalidParameter { name: "mar" })
    );
    assert_eq!(
        sortino_ratio(&[0.0, 0.0], 0.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "downside" })
    );
    // All returns above MAR leave min(0, r - mar) identically zero.
    assert_eq!(
        sortino_ratio(&[0.0, 0.0], -0.5).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "downside" })
    );

    let pf = unwrap_available(net_profit_factor(&[0.5, -0.25, 0.25, -0.25]), "pf 1.5");
    assert_eq!(pf, 1.5);
    assert_eq!(net_profit_factor(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        net_profit_factor(&[f64::INFINITY, 0.01]),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        net_profit_factor(&[f64::MAX, f64::MAX, -1.0]),
        Err(MathError::NumericalOverflow)
    );
    assert_eq!(
        net_profit_factor(&[0.0, -0.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "losses" })
    );

    let sample: [f64; 8] = [-0.25, -0.125, -0.0625, -0.03125, 0.0625, 0.125, 0.25, 0.5];
    // cutoffs: conf 0.75 -> floor(0.25*8)=2; 0.875 -> floor(0.125*8)=1;
    // 0.5 -> floor(0.5*8)=4 (sorted[4] > 0 clamps VaR to 0); 0.999 -> floor(0.008...)=0.
    let var75 = unwrap_available(historical_var(&sample, 0.75), "VaR 0.75");
    assert_eq!(var75, 0.0625);
    let es75 = unwrap_available(expected_shortfall(&sample, 0.75), "ES 0.75");
    assert_rel_close(es75, 0.4375 / 3.0, 1e-15, "ES 0.75");
    let var875 = unwrap_available(historical_var(&sample, 0.875), "VaR 0.875");
    assert_eq!(var875, 0.125);
    let es875 = unwrap_available(expected_shortfall(&sample, 0.875), "ES 0.875");
    assert_eq!(es875, 0.1875);
    let var50 = unwrap_available(historical_var(&sample, 0.5), "VaR 0.5");
    assert_eq!(var50.to_bits(), 0.0_f64.to_bits());
    let es50 = unwrap_available(expected_shortfall(&sample, 0.5), "ES 0.5");
    assert_rel_close(es50, 0.40625 / 5.0, 1e-15, "ES 0.5");
    let var999 = unwrap_available(historical_var(&sample, 0.999), "VaR 0.999");
    assert_eq!(var999, 0.25);
    let es999 = unwrap_available(expected_shortfall(&sample, 0.999), "ES 0.999");
    assert_eq!(es999, 0.25);

    // Empty input wins over an invalid confidence because slice validation runs first.
    assert_eq!(historical_var(&[], 0.0), Err(MathError::EmptyInput));
    assert_eq!(expected_shortfall(&[], 2.0), Err(MathError::EmptyInput));
    assert_eq!(
        historical_var(&[0.1, f64::NAN], 0.0),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    for bad in [0.0, 1.0, -0.5, f64::NAN, f64::INFINITY] {
        assert_eq!(
            historical_var(&sample, bad),
            Err(MathError::InvalidParameter { name: "confidence" })
        );
        assert_eq!(
            expected_shortfall(&sample, bad),
            Err(MathError::InvalidParameter { name: "confidence" })
        );
    }
}

#[test]
fn fdr_and_page_hinkley_pin_exact_boundaries_and_validation_order() {
    assert_eq!(
        benjamini_hochberg_fdr(&[], 0.05),
        Err(MathError::EmptyInput)
    );
    assert_eq!(
        benjamini_hochberg_fdr(&[f64::NAN], 0.0),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    for bad_alpha in [0.0, 1.0, -0.25, f64::NAN, f64::INFINITY] {
        assert_eq!(
            benjamini_hochberg_fdr(&[0.01], bad_alpha),
            Err(MathError::InvalidParameter { name: "alpha" })
        );
    }
    assert_eq!(
        benjamini_hochberg_fdr(&[-f64::MIN_POSITIVE], 0.05),
        Err(MathError::InvalidParameter { name: "p_values" })
    );
    assert_eq!(
        benjamini_hochberg_fdr(&[1.0 + f64::EPSILON], 0.05),
        Err(MathError::InvalidParameter { name: "p_values" })
    );
    // -0.0 passes the [0.0, 1.0] range check and sorts before +0.0.
    assert_eq!(
        benjamini_hochberg_fdr(&[-0.0, 0.0], 0.05).unwrap(),
        vec![true, true]
    );
    // rank 3 threshold is (3/3) * 0.03 == 0.03, so equality selects every rank <= 3.
    assert_eq!(
        benjamini_hochberg_fdr(&[0.03, 0.02, 0.03], 0.03).unwrap(),
        vec![true, true, true]
    );
    // Every p_i exceeds (rank_i / 6) * 0.05, so no hypothesis is rejected.
    assert_eq!(
        benjamini_hochberg_fdr(&[0.06, 0.05, 0.04, 0.03, 0.02, 0.01], 0.05).unwrap(),
        vec![false, false, false, false, false, false]
    );

    assert_eq!(
        page_hinkley_drift(&[], -1.0, 0.0),
        Err(MathError::EmptyInput)
    );
    assert_eq!(
        page_hinkley_drift(&[1.0, f64::NAN], -1.0, 0.0),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], f64::NAN, 1.0),
        Err(MathError::InvalidParameter { name: "delta" })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], f64::INFINITY, 1.0),
        Err(MathError::InvalidParameter { name: "delta" })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], -0.01, 1.0),
        Err(MathError::InvalidParameter { name: "delta" })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], 0.0, f64::NAN),
        Err(MathError::InvalidParameter { name: "threshold" })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], 0.0, -1.0),
        Err(MathError::InvalidParameter { name: "threshold" })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], 0.0, f64::INFINITY),
        Err(MathError::InvalidParameter { name: "threshold" })
    );
    // delta = -0.0 satisfies `delta < 0.0 == false` and is accepted.
    assert_eq!(page_hinkley_drift(&[1.0], -0.0, 1.0).unwrap(), None);

    // i=0: mean=0, cum=0. i=1: mean=1.0, cum=1.0, min_cum=0.0 -> 1.0 > 0.5 triggers at 1.
    assert_eq!(
        page_hinkley_drift(&[0.0, 2.0, 2.0], 0.0, 0.5).unwrap(),
        Some(1)
    );
    // i=1: cum_sum = 1 - 0.5 - 0 = 0.5; strict '>' at advanced.rs:210 keeps it untriggered.
    assert_eq!(page_hinkley_drift(&[0.0, 1.0], 0.0, 0.5).unwrap(), None);
    // delta = 1.0 cancels the positive increment, keeping cum_sum at its minimum.
    assert_eq!(
        page_hinkley_drift(&[0.0, 2.0, 2.0], 1.0, 0.5).unwrap(),
        None
    );
}
