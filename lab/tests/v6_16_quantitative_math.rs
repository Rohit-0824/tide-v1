//! V6-16 Slice 1 contract tests (pure-`std`, zero external dependencies).
//!
//! Covers all 21+ mandatory adversarial categories and Section 11 numerical corrections.

use tide_lab::math::{
    arithmetic_returns, arithmetic_returns_paise, compounded_return, covariance,
    cumulative_log_return, drawdown_from_returns, drawdown_series_paise, drawdown_summary_f64,
    drawdown_summary_paise, log_returns, log_returns_paise, mean, pearson_correlation,
    rolling_correlation, rolling_covariance, rolling_std_dev, rolling_variance, std_dev, variance,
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

fn ulp_distance(a: f64, b: f64) -> u64 {
    assert!(a.is_finite() && b.is_finite());
    let ua = if a == 0.0 { 0.0_f64.to_bits() } else { a.to_bits() };
    let ub = if b == 0.0 { 0.0_f64.to_bits() } else { b.to_bits() };
    let sa = ua as i64;
    let sb = ub as i64;
    let oa = if sa < 0 { i64::MIN - sa } else { sa };
    let ob = if sb < 0 { i64::MIN - sb } else { sb };
    oa.abs_diff(ob)
}

fn unwrap_available<T>(res: Result<MetricOutcome<T>, MathError>, label: &str) -> T {
    match res {
        Ok(MetricOutcome::Available(v)) => v,
        other => panic!("{label}: expected Available, got unexpected result: {}", match other {
            Ok(MetricOutcome::Unavailable(r)) => format!("Unavailable({r:?})"),
            Err(e) => format!("Err({e:?})"),
            Ok(MetricOutcome::Available(_)) => unreachable!(),
        }),
    }
}

#[test]
fn returns_f1a_f1b_and_tiny_changes() {
    // F1a: INR paise prices
    let prices_p = [10_000_i64, 10_500, 9_975, 10_972];
    let arith = unwrap_available(arithmetic_returns_paise(&prices_p), "F1a arith");
    assert_eq!(arith.len(), 3);
    assert_rel_close(arith[0], 0.05, 1e-14, "F1a arith[0]");
    assert_rel_close(arith[1], -0.05, 1e-14, "F1a arith[1]");
    assert_rel_close(arith[2], 997.0 / 9975.0, 1e-14, "F1a arith[2]");

    let cum = compounded_return(&arith).expect("F1a compound");
    assert_rel_close(cum, 0.0972, 1e-13, "F1a cum");

    let logs = unwrap_available(log_returns_paise(&prices_p), "F1a log");
    assert_rel_close(logs[0], 0.048790164169432003, 1e-13, "F1a log[0]");
    assert_rel_close(logs[1], -0.051293294387550535, 1e-13, "F1a log[1]");
    assert_rel_close(logs[2], 0.09526461029943003, 1e-13, "F1a log[2]");
    let cum_log = cumulative_log_return(&logs).expect("F1a cum_log");
    assert_rel_close(cum_log, 0.09276148008131149, 1e-13, "F1a cum_log");
    assert_rel_close(cum_log.exp_m1(), cum, 1e-13, "F1a expm1 parity");

    // 1_PAISE: [10_000, 10_001]
    let ap = unwrap_available(arithmetic_returns_paise(&[10_000, 10_001]), "1_PAISE arith");
    let lp = unwrap_available(log_returns_paise(&[10_000, 10_001]), "1_PAISE log");
    assert_rel_close(ap[0], 1.0e-4, 1e-14, "1_PAISE arith");
    assert_rel_close(lp[0], 9.99950003333083395e-5, 1e-14, "1_PAISE log");

    // 1_TINY: [10000.0, 10000.0 + 1e-12]
    let p_tiny = [10_000.0_f64, 10_000.0 + 1e-12];
    let at = unwrap_available(arithmetic_returns(&p_tiny), "1_TINY arith");
    let lt = unwrap_available(log_returns(&p_tiny), "1_TINY log");
    assert_rel_close(at[0], 1.81898940354585656e-16, 1e-13, "1_TINY arith");
    assert_rel_close(lt[0], 1.81898940354585632e-16, 1e-13, "1_TINY log");

    // F1b: BUILD §15 oracle bridge equity curve
    let eq_p = [5_000_000_i64, 5_001_080, 4_997_467];
    let eq_r = unwrap_available(arithmetic_returns_paise(&eq_p), "F1b eq_r");
    assert_rel_close(eq_r[0], 0.000216, 1e-14, "F1b r[0]");
    assert_rel_close(eq_r[1], -3613.0 / 5_001_080.0, 1e-14, "F1b r[1]");
    assert_rel_close(compounded_return(&eq_r).unwrap(), -0.0005066, 1e-13, "F1b cum");
}

#[test]
fn returns_one_million_tiny_and_extreme_ratios_and_total_loss() {
    // 2_1M_1E16: naive (1.0 + 1e-16) underflows to 1.0 giving 0.0
    let many = vec![1e-16_f64; 1_000_000];
    let cum = compounded_return(&many).expect("1M 1e-16");
    assert_rel_close(cum, 1.00000000004999987e-10, 1e-12, "2_1M_1E16");

    // 3_NEAR_M1: r = -1.0 + 1e-15
    let near_m1 = [-1.0_f64 + 1e-15];
    let c_nm1 = compounded_return(&near_m1).expect("near -1");
    assert_rel_close(c_nm1, -1.0_f64 + 1e-15, 1e-14, "3_NEAR_M1");

    // 4_EXTREME: [1e-300, 1e300] and [1e300, 1e-300]
    let up = [1e-300_f64, 1e300];
    let dn = [1e300_f64, 1e-300];
    assert_eq!(arithmetic_returns(&up), Err(MathError::NumericalOverflow));
    let up_log = unwrap_available(log_returns(&up), "4_EXTREME up log");
    assert_rel_close(up_log[0], 1.38155105579642736e3, 1e-13, "4_EXTREME up ln");

    let dn_arith = unwrap_available(arithmetic_returns(&dn), "4_EXTREME dn arith");
    assert_eq!(dn_arith[0], -1.0);
    let dn_log = unwrap_available(log_returns(&dn), "4_EXTREME dn log");
    assert_rel_close(dn_log[0], -1.38155105579642736e3, 1e-13, "4_EXTREME dn ln");

    // Absorbing total loss: -1.0 valid, MUST keep validating later elements
    assert_eq!(compounded_return(&[0.10, -1.0, 0.50]).unwrap(), -1.0);
    assert_eq!(
        compounded_return(&[0.10, -1.0, -1.5]),
        Err(MathError::InvalidCompoundedReturn { index: 2 })
    );
    assert_eq!(
        compounded_return(&[0.10, -1.0, f64::NAN]),
        Err(MathError::NonFiniteInput { index: 2 })
    );
}

#[test]
fn drawdown_anchor_divergent_flat_recovery_and_total_loss() {
    // 5_DD_ANCHOR: returns [-0.10, +0.20, -0.25] anchored at W0 = 1.0 -> [1.0, 0.9, 1.08, 0.81]
    let dd_ret = drawdown_from_returns(&[-0.10, 0.20, -0.25]).expect("dd_ret");
    assert_rel_close(dd_ret.max_drawdown_ratio, 0.25, 1e-13, "anchor ratio");
    assert_rel_close(dd_ret.max_drawdown_abs, 0.27, 1e-13, "anchor abs");
    assert_eq!(dd_ret.ratio_episode.peak_index, 2);
    assert_eq!(dd_ret.ratio_episode.trough_index, 3);
    assert_eq!(dd_ret.ratio_episode.recovery_index, None);
    assert_eq!(dd_ret.ratio_episode.underwater_periods, 1);
    assert!(!dd_ret.recovered_at_end);

    // 5_DD_DIV: independent abs vs frac episodes
    let div_eq = [100_000_i64, 80_000, 500_000, 450_000];
    let dd_div = drawdown_summary_paise(&div_eq).expect("dd_div");
    assert_rel_close(dd_div.max_drawdown_ratio, 0.20, 1e-14, "div ratio");
    assert_eq!(
        dd_div.ratio_episode,
        DrawdownEpisode {
            peak_index: 0,
            trough_index: 1,
            recovery_index: Some(2),
            underwater_periods: 1,
        }
    );
    assert_eq!(dd_div.max_drawdown_abs, 50_000);
    assert_eq!(
        dd_div.abs_episode,
        DrawdownEpisode {
            peak_index: 2,
            trough_index: 3,
            recovery_index: None,
            underwater_periods: 1,
        }
    );
    assert!(!dd_div.recovered_at_end);

    // F2a: recovery followed by deeper trough
    let f2a = [5_000_000_i64, 5_200_000, 4_940_000, 5_200_000, 4_680_000, 4_914_000];
    let s2a = drawdown_summary_paise(&f2a).expect("F2a");
    assert_eq!(s2a.max_drawdown_abs, 520_000);
    assert_rel_close(s2a.max_drawdown_ratio, 0.10, 1e-14, "F2a ratio");
    assert_eq!(s2a.abs_episode.peak_index, 1);
    assert_eq!(s2a.abs_episode.trough_index, 4);
    assert_eq!(s2a.abs_episode.recovery_index, None);
    assert_eq!(s2a.abs_episode.underwater_periods, 2);
    assert_eq!(s2a.max_underwater_periods, 2);
    assert!(!s2a.recovered_at_end);

    // Equal-peak underwater spell alignment regressions (Goldfish MAJOR-1)
    let eq_dip_end = drawdown_summary_paise(&[100, 100, 100, 80]).expect("eq_dip_end");
    assert_eq!(eq_dip_end.abs_episode.underwater_periods, 1);
    assert_eq!(eq_dip_end.max_underwater_periods, 1);
    let eq_dip_rec = drawdown_summary_paise(&[100, 80, 100]).expect("eq_dip_rec");
    assert_eq!(eq_dip_rec.abs_episode.underwater_periods, 1);
    assert_eq!(eq_dip_rec.max_underwater_periods, 1);

    // Log-wealth drawdown regressions (Goldfish MAJOR-2)
    let tiny_dd = drawdown_from_returns(&vec![-1e-16_f64; 1_000_000]).expect("tiny_dd");
    assert_rel_close(tiny_dd.max_drawdown_ratio, 1.0e-10, 1e-9, "1M -1e-16 dd");
    assert!(!tiny_dd.recovered_at_end);
    let deep_dd = drawdown_from_returns(&[-0.9999_f64; 82]).expect("deep_dd");
    assert_rel_close(deep_dd.max_drawdown_ratio, 1.0, 1e-12, "deep -0.9999x82 dd");
    assert_eq!(
        drawdown_from_returns(&[1e200, 1e200, -1.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 3 })
    );

    let series = drawdown_series_paise(&f2a).expect("F2a series");
    assert_eq!(series.len(), 6);
    assert_eq!(series[3].0, 0);
    assert_eq!(series[4].0, 520_000);

    // Flat series & equal-peak strict '>' tie-breaking
    let flat = drawdown_summary_paise(&[100_000, 100_000, 100_000]).expect("flat");
    assert_eq!(flat.max_drawdown_abs, 0);
    assert_eq!(flat.max_drawdown_ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(
        flat.ratio_episode,
        DrawdownEpisode {
            peak_index: 0,
            trough_index: 0,
            recovery_index: Some(0),
            underwater_periods: 0,
        }
    );
    assert_eq!(flat.max_underwater_periods, 0);
    assert!(flat.recovered_at_end);

    // Total loss in drawdown_from_returns fails closed AND still validates later inputs
    assert_eq!(
        drawdown_from_returns(&[0.10, -1.0]),
        Err(MathError::NonPositivePriceOrEquity { index: 2 })
    );
    assert_eq!(
        drawdown_from_returns(&[0.10, -1.0, f64::NAN]),
        Err(MathError::NonFiniteInput { index: 2 })
    );
    assert_eq!(
        drawdown_from_returns(&[0.10, -1.0, -1.5]),
        Err(MathError::InvalidCompoundedReturn { index: 2 })
    );

    // NaN in equity must NEVER be swallowed by f64::max
    assert_eq!(
        drawdown_summary_f64(&[100.0, f64::NAN, 90.0]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        drawdown_summary_paise(&[0, 100]),
        Err(MathError::NonPositivePriceOrEquity { index: 0 })
    );
    assert_eq!(
        drawdown_summary_paise(&[100, -5]),
        Err(MathError::NonPositivePriceOrEquity { index: 1 })
    );
}

// NIST StRD NumAcc2–4 observed-data construction and certified estimates:
// https://www.itl.nist.gov/div898/strd/univ/certvalues/numacc2.html
// https://www.itl.nist.gov/div898/strd/univ/certvalues/numacc3.html
// https://www.itl.nist.gov/div898/strd/univ/certvalues/numacc4.html
#[test]
fn dispersion_matches_nist_numacc2_through_numacc4() {
    for (name, low, center, high) in [
        ("NumAcc2", 1.1, 1.2, 1.3),
        ("NumAcc3", 1_000_000.1, 1_000_000.2, 1_000_000.3),
        ("NumAcc4", 10_000_000.1, 10_000_000.2, 10_000_000.3),
    ] {
        let mut observations = Vec::with_capacity(1001);
        observations.push(center);
        for _ in 0..500 {
            observations.extend([low, high]);
        }

        let actual_mean = mean(&observations).expect("finite NIST mean");
        assert!(ulp_distance(actual_mean, center) <= 1, "{name}: mean {actual_mean:.17e}");

        let sample_std = unwrap_available(std_dev(&observations, VarianceKind::Sample), name);
        // Allow one input-scale ULP for decimal-to-binary conversion, plus result rounding.
        let input_ulp = f64::from_bits(high.to_bits() + 1) - high;
        let tolerance = input_ulp + f64::EPSILON;
        assert!(
            (sample_std - 0.1).abs() <= tolerance,
            "{name}: sample standard deviation {sample_std:.17e} exceeds tolerance {tolerance:.3e}"
        );
    }
}

#[test]
fn dispersion_cancellation_subnormal_ulp_and_extreme_scaling() {
    // F3a
    let f3a = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
    assert_rel_close(mean(&f3a).unwrap(), 5.0, 1e-14, "F3a mean");
    assert_rel_close(unwrap_available(variance(&f3a, VarianceKind::Population), "F3a vp"), 4.0, 1e-14, "F3a vp");
    assert_rel_close(unwrap_available(variance(&f3a, VarianceKind::Sample), "F3a vs"), 32.0 / 7.0, 1e-14, "F3a vs");
    assert_rel_close(unwrap_available(std_dev(&f3a, VarianceKind::Population), "F3a sp"), 2.0, 1e-14, "F3a sp");
    assert_rel_close(unwrap_available(std_dev(&f3a, VarianceKind::Sample), "F3a ss"), (32.0_f64 / 7.0).sqrt(), 1e-14, "F3a ss");

    // 6_CANCEL (catastrophic cancellation stress)
    let cancel = [1e9 + 4.0, 1e9 + 7.0, 1e9 + 13.0, 1e9 + 16.0];
    assert_rel_close(mean(&cancel).unwrap(), 1e9 + 10.0, 1e-14, "6_CANCEL mean");
    assert_rel_close(unwrap_available(variance(&cancel, VarianceKind::Sample), "6_CANCEL vs"), 30.0, 1e-13, "6_CANCEL vs");
    assert_rel_close(unwrap_available(variance(&cancel, VarianceKind::Population), "6_CANCEL vp"), 22.5, 1e-13, "6_CANCEL vp");
    assert_rel_close(unwrap_available(std_dev(&cancel, VarianceKind::Sample), "6_CANCEL ss"), 5.477225575051661, 1e-13, "6_CANCEL ss");

    // 6_NUMACC1
    let na1 = [10_000_001.0, 10_000_003.0, 10_000_002.0];
    assert_rel_close(mean(&na1).unwrap(), 10_000_002.0, 1e-14, "NUMACC1 mean");
    assert_rel_close(unwrap_available(variance(&na1, VarianceKind::Sample), "NUMACC1 vs"), 1.0, 1e-13, "NUMACC1 vs");
    assert_rel_close(unwrap_available(std_dev(&na1, VarianceKind::Population), "NUMACC1 sp"), 0.816496580927726, 1e-13, "NUMACC1 sp");

    // 7_SUBNORMAL: exact correctly-rounded binary64 reference, <= 4 ULP (NO relative 1e-12!)
    let sub = [1e-315_f64, 2e-315, 3e-315, 4e-315];
    let sub_sd_s = unwrap_available(std_dev(&sub, VarianceKind::Sample), "7_SUBNORMAL sd_s");
    let sub_sd_p = unwrap_available(std_dev(&sub, VarianceKind::Population), "7_SUBNORMAL sd_p");
    let expected_sub_sd_s = 1.29099444660462203e-315_f64;
    let expected_sub_sd_p = 1.11803399074029222e-315_f64;
    assert!(
        ulp_distance(sub_sd_s, expected_sub_sd_s) <= 4,
        "subnormal sd_s ULP={} > 4 (actual={sub_sd_s:.17e}, expected={expected_sub_sd_s:.17e})",
        ulp_distance(sub_sd_s, expected_sub_sd_s)
    );
    assert!(
        ulp_distance(sub_sd_p, expected_sub_sd_p) <= 4,
        "subnormal sd_p ULP={} > 4 (actual={sub_sd_p:.17e}, expected={expected_sub_sd_p:.17e})",
        ulp_distance(sub_sd_p, expected_sub_sd_p)
    );
    // Variance legitimately underflows to +0.0 on subnormals (distinct from ZeroVariance)
    let sub_var_s = unwrap_available(variance(&sub, VarianceKind::Sample), "7_SUBNORMAL var_s");
    assert_eq!(sub_var_s.to_bits(), 0.0_f64.to_bits());

    // B1_BIG_MEAN: [1e308; 4] must NOT overflow sum
    assert_eq!(mean(&[1e308, 1e308, 1e308, 1e308]).unwrap(), 1e308);

    // B2_CENTERED_OVF: [-1e308, +1e308] must NOT overflow x_i - shift
    let ovf_pair = [-1e308_f64, 1e308];
    assert_eq!(mean(&ovf_pair).unwrap().to_bits(), 0.0_f64.to_bits());
    assert_rel_close(unwrap_available(std_dev(&ovf_pair, VarianceKind::Sample), "B2 ss"), 1.41421356237309506e308, 1e-13, "B2 ss");
    assert_rel_close(unwrap_available(std_dev(&ovf_pair, VarianceKind::Population), "B2 sp"), 1.0e308, 1e-13, "B2 sp");

    // B3_VAR_REP: [1e154..4e154] variance IS representable even though scale^2 overflows!
    let vr = [1e154_f64, 2e154, 3e154, 4e154];
    assert_rel_close(unwrap_available(variance(&vr, VarianceKind::Population), "B3 vp"), 1.25000000000000021e308, 1e-13, "B3 vp");
    assert_rel_close(unwrap_available(variance(&vr, VarianceKind::Sample), "B3 vs"), 1.66666666666666675e308, 1e-13, "B3 vs");

    // True final variance overflow at 1e200 returns NumericalOverflow while stddev stays representable
    let big = [1e200_f64, 2e200, 3e200, 4e200];
    assert_eq!(variance(&big, VarianceKind::Sample), Err(MathError::NumericalOverflow));
    assert_rel_close(unwrap_available(std_dev(&big, VarianceKind::Sample), "1e200 ss"), 1.2909944487358056e200, 1e-13, "1e200 ss");
}

#[test]
fn covariance_correlation_mixed_scale_near_constant_and_boundaries() {
    // F4a
    let x = [1.0, 2.0, 3.0, 4.0, 5.0];
    let y = [2.0, 3.0, 5.0, 4.0, 6.0];
    assert_rel_close(unwrap_available(covariance(&x, &y, VarianceKind::Sample), "F4a cov_s"), 2.25, 1e-14, "F4a cov_s");
    assert_rel_close(unwrap_available(covariance(&x, &y, VarianceKind::Population), "F4a cov_p"), 1.80, 1e-14, "F4a cov_p");
    assert_rel_close(unwrap_available(pearson_correlation(&x, &y), "F4a r"), 0.90, 1e-14, "F4a r");

    // F4b affine negative & symmetry
    let y_neg = [8.0, 6.0, 4.0, 2.0, 0.0];
    assert_rel_close(unwrap_available(pearson_correlation(&x, &y_neg), "F4b"), -1.0, 1e-14, "F4b");
    assert_rel_close(unwrap_available(pearson_correlation(&y, &x), "sym"), 0.90, 1e-14, "sym");

    // F4d orthogonal valid 0.0 (DISTINCT from ZeroVariance!)
    let ox = [-2.0, -1.0, 0.0, 1.0, 2.0];
    let oy = [4.0, 1.0, 0.0, 1.0, 4.0];
    assert_eq!(unwrap_available(pearson_correlation(&ox, &oy), "F4d").to_bits(), 0.0_f64.to_bits());

    // Zero-variance unavailability
    assert_eq!(
        pearson_correlation(&[5.0; 4], &[1.0, 2.0, 3.0, 4.0]),
        Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "x" }))
    );
    assert_eq!(
        pearson_correlation(&[1.0, 2.0, 3.0, 4.0], &[5.0; 4]),
        Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "y" }))
    );
    assert_eq!(
        pearson_correlation(&[5.0; 4], &[7.0; 4]),
        Ok(MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "both" }))
    );

    // 8_SCALE_1E200 & 8_SCALE_1E_200
    let bx = [1e200, 2e200, 3e200, 4e200];
    let by = [2e200, 3e200, 5e200, 4e200];
    let sx = [1e-200, 2e-200, 3e-200, 4e-200];
    let sy = [2e-200, 3e-200, 5e-200, 4e-200];
    assert_rel_close(unwrap_available(pearson_correlation(&bx, &by), "1e200 r"), 0.8, 1e-13, "1e200 r");
    assert_rel_close(unwrap_available(pearson_correlation(&sx, &sy), "1e-200 r"), 0.8, 1e-13, "1e-200 r");

    // B4_MIXED_COV: x ~ 1e200, y ~ 1e-200 yields representable covariance
    assert_rel_close(unwrap_available(covariance(&bx, &sy, VarianceKind::Sample), "B4 cov_s"), 1.33333333333333326, 1e-13, "B4 cov_s");
    assert_rel_close(unwrap_available(covariance(&bx, &sy, VarianceKind::Population), "B4 cov_p"), 1.0, 1e-13, "B4 cov_p");

    // 9_NEAR_CONST: exact binary64 spread MUST return valid correlation (NOT ZeroVariance!)
    let eps = f64::EPSILON;
    let nx = [1.0, 1.0 + eps, 1.0 + 2.0 * eps];
    let ny = [1.0, 1.0 + eps, 1.0 + 3.0 * eps];
    assert_rel_close(unwrap_available(pearson_correlation(&nx, &ny), "9_NEAR_CONST"), 0.9819805060619657, 1e-12, "9_NEAR_CONST");

    // Mixed-scale small-q_xy & orthogonal extreme-scale covariance (Goldfish MINOR-1)
    let mut mx_big = vec![0.0_f64; 200];
    let mut my_sm = vec![0.0_f64; 200];
    mx_big[0] = -1e308;
    mx_big[199] = 1e308;
    my_sm[0] = -1e2;
    my_sm[199] = 1e2;
    assert_rel_close(
        unwrap_available(covariance(&mx_big, &my_sm, VarianceKind::Sample), "mixed small q"),
        (200.0_f64 / 199.0) * 1.0e308,
        1e-12,
        "mixed small q",
    );
    let mut my_orth = vec![0.0_f64; 200];
    my_orth[1] = -1e2;
    my_orth[198] = 1e2;
    assert_eq!(
        unwrap_available(covariance(&mx_big, &my_orth, VarianceKind::Sample), "orth extreme").to_bits(),
        0.0_f64.to_bits()
    );

    // Exact r == 0.5 log return avoids cancellation at boundary (Goldfish MINOR-2)
    let lr_half = unwrap_available(log_returns(&[1e300, 1.5e300]), "r==0.5 log");
    assert_rel_close(lr_half[0], 0.5_f64.ln_1p(), 1e-14, "r==0.5 log");

    // Genuinely representable correlation boundary check: result stays strictly inside [-1.0, 1.0]
    let big_aff_y: Vec<f64> = (1..=100).map(|k| (k as f64) * 3.0 + 1e7).collect();
    let big_aff_x: Vec<f64> = (1..=100).map(|k| k as f64).collect();
    let r_aff = unwrap_available(pearson_correlation(&big_aff_x, &big_aff_y), "aff");
    assert!((-1.0..=1.0).contains(&r_aff));
    assert_rel_close(r_aff, 1.0, 1e-13, "aff");
}

#[test]
fn causal_rolling_alignment_warmup_flat_and_no_lookahead() {
    let x = [1.0, 2.0, 4.0, 7.0, 11.0];
    let y = [2.0, 3.0, 5.0, 4.0, 8.0];
    let rv = rolling_variance(&x, 3, VarianceKind::Sample).expect("roll var");
    let rc = rolling_covariance(&x, &y, 3, VarianceKind::Sample).expect("roll cov");
    let rr = rolling_correlation(&x, &y, 3).expect("roll corr");
    let rs = rolling_std_dev(&x, 3, VarianceKind::Sample).expect("roll std");
    assert_eq!(rv.len(), 5);
    assert_eq!(rv[0], MetricOutcome::Unavailable(UnavailableReason::Warmup { index: 0, window: 3 }));
    assert_eq!(rv[1], MetricOutcome::Unavailable(UnavailableReason::Warmup { index: 1, window: 3 }));
    assert_rel_close(unwrap_available(Ok(rv[2].clone()), "rv2"), 7.0 / 3.0, 1e-13, "rv2");
    assert_rel_close(unwrap_available(Ok(rv[3].clone()), "rv3"), 19.0 / 3.0, 1e-13, "rv3");
    assert_rel_close(unwrap_available(Ok(rv[4].clone()), "rv4"), 37.0 / 3.0, 1e-13, "rv4");
    assert_rel_close(unwrap_available(Ok(rs[2].clone()), "rs2"), (7.0_f64 / 3.0).sqrt(), 1e-13, "rs2");
    assert_rel_close(unwrap_available(Ok(rc[2].clone()), "rc2"), 7.0 / 3.0, 1e-13, "rc2");
    assert_rel_close(unwrap_available(Ok(rc[3].clone()), "rc3"), 1.0, 1e-13, "rc3");
    assert_rel_close(unwrap_available(Ok(rc[4].clone()), "rc4"), 17.0 / 3.0, 1e-13, "rc4");
    assert_rel_close(unwrap_available(Ok(rr[2].clone()), "rr2"), 1.0, 1e-13, "rr2");
    assert_rel_close(unwrap_available(Ok(rr[3].clone()), "rr3"), 0.39735970711951313, 1e-13, "rr3");
    assert_rel_close(unwrap_available(Ok(rr[4].clone()), "rr4"), 0.77513327939884047, 1e-13, "rr4");

    // Future-data mutation invariance (no look-ahead): mutating index 4 leaves 0..=3 bit-identical
    let mut x_mut = x;
    let mut y_mut = y;
    x_mut[4] = 999.0;
    y_mut[4] = -500.0;
    let rr_mut = rolling_correlation(&x_mut, &y_mut, 3).expect("roll corr mut");
    for idx in 0..=3 {
        assert_eq!(rr[idx], rr_mut[idx], "look-ahead leak at index {idx}");
    }

    // Per-window flat series yields ZeroVariance without failing other windows
    let fx = [1.0, 1.0, 1.0, 2.0, 4.0];
    let fy = [2.0, 3.0, 5.0, 6.0, 9.0];
    let rrf = rolling_correlation(&fx, &fy, 3).expect("roll corr flat win");
    assert_eq!(rrf[2], MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "x" }));
    assert!(matches!(rrf[3], MetricOutcome::Available(_)));
    assert!(matches!(rrf[4], MetricOutcome::Available(_)));
}

#[test]
fn validation_signed_zero_and_repeat_run_determinism() {
    // Empty inputs
    assert_eq!(mean(&[]), Err(MathError::EmptyInput));
    assert_eq!(variance(&[], VarianceKind::Sample), Err(MathError::EmptyInput));
    assert_eq!(arithmetic_returns(&[]), Err(MathError::EmptyInput));
    assert_eq!(arithmetic_returns_paise(&[]), Err(MathError::EmptyInput));
    assert_eq!(compounded_return(&[]), Err(MathError::EmptyInput));
    assert_eq!(cumulative_log_return(&[]), Err(MathError::EmptyInput));
    assert_eq!(drawdown_summary_paise(&[]), Err(MathError::EmptyInput));
    assert_eq!(pearson_correlation(&[], &[]), Err(MathError::EmptyInput));

    // Insufficient observations (n == 1)
    assert_eq!(
        arithmetic_returns(&[100.0]),
        Ok(MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations { required: 2, actual: 1 }))
    );
    assert_eq!(
        variance(&[42.0], VarianceKind::Sample),
        Ok(MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations { required: 2, actual: 1 }))
    );
    assert_eq!(
        variance(&[42.0], VarianceKind::Population),
        Ok(MetricOutcome::Available(0.0))
    );
    assert_eq!(
        covariance(&[1.0], &[2.0], VarianceKind::Population),
        Ok(MetricOutcome::Available(0.0))
    );
    assert_eq!(
        pearson_correlation(&[1.0], &[2.0]),
        Ok(MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations { required: 2, actual: 1 }))
    );

    // Non-positive price/equity, non-finite inputs, length mismatch, invalid windows
    assert_eq!(arithmetic_returns(&[10.0, 0.0]), Err(MathError::NonPositivePriceOrEquity { index: 1 }));
    assert_eq!(log_returns(&[-0.0, 10.0]), Err(MathError::NonPositivePriceOrEquity { index: 0 }));
    assert_eq!(mean(&[1.0, f64::INFINITY]), Err(MathError::NonFiniteInput { index: 1 }));
    assert_eq!(covariance(&[1.0, 2.0], &[1.0], VarianceKind::Sample), Err(MathError::LengthMismatch { left: 2, right: 1 }));
    assert_eq!(rolling_variance(&[1.0, 2.0, 3.0], 0, VarianceKind::Sample), Err(MathError::InvalidWindow { window: 0, series_len: 3 }));
    assert_eq!(rolling_variance(&[1.0, 2.0, 3.0], 1, VarianceKind::Sample), Err(MathError::InvalidWindow { window: 1, series_len: 3 }));
    assert_eq!(rolling_variance(&[1.0, 2.0, 3.0], 4, VarianceKind::Sample), Err(MathError::InvalidWindow { window: 4, series_len: 3 }));
    assert_eq!(rolling_correlation(&[1.0, 2.0], &[1.0, 2.0], 1), Err(MathError::InvalidWindow { window: 1, series_len: 2 }));

    // Signed-zero canonicalization (+0.0 has bits 0x0000_0000_0000_0000)
    assert_eq!(mean(&[-0.0, -0.0]).unwrap().to_bits(), 0.0_f64.to_bits());
    assert_eq!(cumulative_log_return(&[-0.0]).unwrap().to_bits(), 0.0_f64.to_bits());
    assert_eq!(compounded_return(&[-0.0]).unwrap().to_bits(), 0.0_f64.to_bits());

    // Repeat-run bit-exact determinism
    let xs = [100.0, 101.5, 99.2, 103.8, 102.1];
    let ys = [50.0, 50.3, 49.9, 51.0, 50.4];
    let r1 = unwrap_available(pearson_correlation(&xs, &ys), "det1");
    let r2 = unwrap_available(pearson_correlation(&xs, &ys), "det2");
    assert_eq!(r1.to_bits(), r2.to_bits());
}
