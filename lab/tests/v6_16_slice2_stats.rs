//! Comprehensive V6-16 Slice 2 statistical dependency tests (pure `std`).

use tide_lab::math::{
    dsr, min_btl, min_trl, normal_cdf, normal_ppf, pbo, psr, raw_kurtosis, sharpe_ratio,
    skewness, MathError, MetricOutcome, UnavailableReason, VarianceKind,
};

fn assert_rel(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(actual.is_finite(), "{label}: non-finite {actual}");
    let denom = expected.abs().max(1e-308);
    let err = (actual - expected).abs() / denom;
    assert!(
        err <= tol,
        "{label}: actual={actual:.17e} expected={expected:.17e} rel_err={err:.3e} tol={tol:.3e}"
    );
}

#[test]
fn sharpe_ratio_excess_annualization_and_edge_cases() {
    let rs = [0.01, 0.02, -0.01, 0.03, 0.00];
    // Excess over rf=0.0: mean=0.01, sample var = 0.00025, sample sd = sqrt(0.00025)
    let expected_s = 0.01 / 0.00025_f64.sqrt();
    match sharpe_ratio(&rs, 0.0, VarianceKind::Sample, None).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, expected_s, 1e-13, "sharpe_sample"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Annualized by 252
    match sharpe_ratio(&rs, 0.0, VarianceKind::Sample, Some(252.0)).unwrap() {
        MetricOutcome::Available(v) => {
            assert_rel(v, expected_s * 252.0_f64.sqrt(), 1e-13, "sharpe_ann")
        }
        other => panic!("expected Available, got {other:?}"),
    }
    // Exact dyadic binary floats minus 0.5 -> exact mean=0 -> Sharpe=+0.0 canonical
    let dyadic = [0.0, 0.25, 0.5, 0.75, 1.0];
    match sharpe_ratio(&dyadic, 0.5, VarianceKind::Sample, None).unwrap() {
        MetricOutcome::Available(v) => assert_eq!(v.to_bits(), 0.0_f64.to_bits()),
        other => panic!("expected Available(0.0), got {other:?}"),
    }
    // Population kind n=1 returns InsufficientObservations uniformly
    assert_eq!(
        sharpe_ratio(&[0.02], 0.0, VarianceKind::Population, None).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1
        })
    );
    // Population Sharpe with n>=2
    match sharpe_ratio(&dyadic, 0.25, VarianceKind::Population, None).unwrap() {
        MetricOutcome::Available(v) => {
            // mean(excess)=0.25, pop var = 0.125
            assert_rel(v, 0.25 / 0.125_f64.sqrt(), 1e-13, "sharpe_pop");
        }
        other => panic!("expected Available, got {other:?}"),
    }
    // Excess subtraction overflow and non-finite ann_factor
    assert_eq!(
        sharpe_ratio(&[1e308, 1e308], -1e308, VarianceKind::Sample, None),
        Err(MathError::NumericalOverflow)
    );
    assert_eq!(
        sharpe_ratio(&rs, 0.0, VarianceKind::Sample, Some(f64::NAN)),
        Err(MathError::InvalidParameter {
            name: "annualization_factor"
        })
    );
    assert_eq!(
        sharpe_ratio(&rs, 0.0, VarianceKind::Sample, Some(f64::INFINITY)),
        Err(MathError::InvalidParameter {
            name: "annualization_factor"
        })
    );
    // Constant series -> ZeroVariance
    assert_eq!(
        sharpe_ratio(&[0.02, 0.02, 0.02], 0.0, VarianceKind::Sample, None).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "returns" })
    );
    // Insufficient observations
    assert_eq!(
        sharpe_ratio(&[0.02], 0.0, VarianceKind::Sample, None).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1
        })
    );
    // Invalid parameters
    assert_eq!(
        sharpe_ratio(&[], 0.0, VarianceKind::Sample, None),
        Err(MathError::EmptyInput)
    );
    assert_eq!(
        sharpe_ratio(&rs, f64::NAN, VarianceKind::Sample, None),
        Err(MathError::InvalidParameter {
            name: "risk_free_rate"
        })
    );
    assert_eq!(
        sharpe_ratio(&rs, 0.0, VarianceKind::Sample, Some(0.0)),
        Err(MathError::InvalidParameter {
            name: "annualization_factor"
        })
    );
    assert_eq!(
        sharpe_ratio(&rs, 0.0, VarianceKind::Sample, Some(-252.0)),
        Err(MathError::InvalidParameter {
            name: "annualization_factor"
        })
    );
    // Extreme scale invariance
    let big: Vec<f64> = rs.iter().map(|x| x * 1e150).collect();
    match sharpe_ratio(&big, 0.0, VarianceKind::Sample, None).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, expected_s, 1e-12, "sharpe_1e150"),
        other => panic!("expected Available, got {other:?}"),
    }
}

#[test]
fn skewness_and_raw_kurtosis_scale_invariance_and_bounds() {
    // Symmetric {-1, 1}: skew = 0, raw kurtosis = 1.0 (NOT excess -2.0)
    let sym = [-1.0, 1.0, -1.0, 1.0];
    match skewness(&sym).unwrap() {
        MetricOutcome::Available(v) => assert_eq!(v.to_bits(), 0.0_f64.to_bits()),
        other => panic!("expected Available, got {other:?}"),
    }
    match raw_kurtosis(&sym).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, 1.0, 1e-14, "raw_kurt_two_point"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Right-skewed [1, 2, 2, 10]: exact population m2, m3, m4
    // mean=3.75, dev=[-2.75,-1.75,-1.75,6.25]
    // m2 = (7.5625 + 3.0625 + 3.0625 + 39.0625)/4 = 13.1875
    // m3 = (-20.796875 - 5.359375 - 5.359375 + 244.140625)/4 = 53.15625
    // m4 = (57.19140625 + 9.37890625 + 9.37890625 + 1525.87890625)/4 = 400.45703125
    let right = [1.0, 2.0, 2.0, 10.0];
    let exp_skew = 53.15625 / 13.1875_f64.powf(1.5);
    let exp_kurt = 400.45703125 / (13.1875_f64 * 13.1875_f64);
    match skewness(&right).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, exp_skew, 1e-13, "skew_right"),
        other => panic!("expected Available, got {other:?}"),
    }
    match raw_kurtosis(&right).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, exp_kurt, 1e-13, "kurt_right"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Scale invariance at 1e150 and 1e-150
    let hi: Vec<f64> = right.iter().map(|x| x * 1e150).collect();
    let lo: Vec<f64> = right.iter().map(|x| x * 1e-150).collect();
    match (skewness(&hi).unwrap(), raw_kurtosis(&hi).unwrap()) {
        (MetricOutcome::Available(s), MetricOutcome::Available(k)) => {
            assert_rel(s, exp_skew, 1e-12, "skew_1e150");
            assert_rel(k, exp_kurt, 1e-12, "kurt_1e150");
        }
        other => panic!("unexpected {other:?}"),
    }
    match (skewness(&lo).unwrap(), raw_kurtosis(&lo).unwrap()) {
        (MetricOutcome::Available(s), MetricOutcome::Available(k)) => {
            assert_rel(s, exp_skew, 1e-12, "skew_1e-150");
            assert_rel(k, exp_kurt, 1e-12, "kurt_1e-150");
        }
        other => panic!("unexpected {other:?}"),
    }
    // Insufficient observations & constant input
    assert_eq!(
        skewness(&[1.0, 2.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 3,
            actual: 2
        })
    );
    assert_eq!(
        raw_kurtosis(&[1.0, 2.0, 3.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 4,
            actual: 3
        })
    );
    assert_eq!(
        skewness(&[5.0, 5.0, 5.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "values" })
    );
    assert_eq!(
        raw_kurtosis(&[5.0, 5.0, 5.0, 5.0]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "values" })
    );
}

#[test]
fn normal_cdf_symmetry_monotonicity_and_tails() {
    assert_eq!(normal_cdf(0.0).unwrap(), 0.5);
    assert_rel(normal_cdf(1.0).unwrap(), 0.841_344_746_068_542_9, 1e-13, "cdf_1");
    assert_rel(
        normal_cdf(-1.0).unwrap(),
        0.158_655_253_931_457_07,
        1e-13,
        "cdf_m1",
    );
    assert_rel(
        normal_cdf(1.959_963_984_540_054).unwrap(),
        0.975,
        1e-13,
        "cdf_975",
    );
    // Tail accuracy without cancellation
    assert_rel(
        normal_cdf(-6.0).unwrap(),
        9.865_876_450_376_946e-10,
        1e-12,
        "cdf_m6",
    );
    assert_rel(
        normal_cdf(-8.0).unwrap(),
        6.220_960_574_271_74e-16,
        1e-12,
        "cdf_m8",
    );
    // Non-decreasing monotonicity across grid (strictly increasing in central region)
    let xs = [-10.0, -5.0, -2.5, -1.0, -0.1, 0.0, 0.1, 1.0, 2.5, 5.0, 10.0];
    for w in xs.windows(2) {
        assert!(normal_cdf(w[0]).unwrap() <= normal_cdf(w[1]).unwrap());
    }
    let c_m38 = normal_cdf(-38.0).unwrap();
    assert!(c_m38 > 0.0 && c_m38 < 1e-315, "expected subnormal tail at -38: {c_m38:e}");
    assert_eq!(normal_cdf(-39.0).unwrap(), 0.0);
    assert_eq!(normal_cdf(38.0).unwrap(), 1.0);
    assert_eq!(normal_cdf(-100.0).unwrap(), 0.0);
    assert_eq!(normal_cdf(100.0).unwrap(), 1.0);
    assert_eq!(
        normal_cdf(f64::NAN),
        Err(MathError::NonFiniteInput { index: 0 })
    );
    assert_eq!(
        normal_cdf(f64::INFINITY),
        Err(MathError::NonFiniteInput { index: 0 })
    );
}

#[test]
fn normal_ppf_roundtrip_symmetry_and_boundaries() {
    assert_eq!(normal_ppf(0.5).unwrap().to_bits(), 0.0_f64.to_bits());
    assert_rel(
        normal_ppf(0.975).unwrap(),
        1.959_963_984_540_054,
        1e-12,
        "ppf_975",
    );
    assert_rel(
        normal_ppf(0.025).unwrap(),
        -1.959_963_984_540_054,
        1e-12,
        "ppf_025",
    );
    // Round-trip across tails including 1e-15 (note: 1.0 - p loses bits in f64 for tiny p)
    for &p in &[1e-15, 1e-12, 1e-9, 1e-6, 0.001, 0.05, 0.25, 0.75, 0.95, 0.999, 1.0 - 1e-9] {
        let z = normal_ppf(p).unwrap();
        assert_rel(normal_cdf(z).unwrap(), p, 1e-11, "roundtrip_cdf_ppf");
    }
    // Exact symmetry where `1.0 - p` preserves binary64 bits
    for &p in &[0.001, 0.05, 0.25, 0.375] {
        let z1 = normal_ppf(p).unwrap();
        let z2 = normal_ppf(1.0 - p).unwrap();
        assert!((z1 + z2).abs() <= 1e-12 * z1.abs().max(1.0), "symmetry mismatch for p={p}: {z1} vs {z2}");
    }
    for &bad in &[0.0, -0.0, -0.1, 1.0, 1.1, f64::NAN, f64::INFINITY] {
        assert!(normal_ppf(bad).is_err(), "expected error for p={bad}");
    }
}

#[test]
fn psr_and_dsr_match_blp_raw_kurtosis_formulas() {
    // Gaussian moments: skew=0, raw_kurt=3.0 -> denom = sqrt(1 + 0.5*SR^2)
    // sr_hat=0.5, sr_star=0.0, n=101 -> z = 0.5*10 / sqrt(1.125) = 4.714045207910317
    match psr(0.5, 0.0, 101, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, 0.999_998_785_766_263_6, 1e-12, "psr_gauss"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Non-positive variance term (extreme positive skew with raw_kurt=1.0)
    assert_eq!(
        psr(1.0, 0.0, 50, 2.0, 1.0),
        Err(MathError::InvalidParameter {
            name: "variance_term"
        })
    );
    // Equal benchmark -> z=0 -> PSR=0.5
    match psr(0.5, 0.5, 50, -0.3, 4.5).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, 0.5, 1e-13, "psr_equal"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Insufficient observations
    assert_eq!(
        psr(0.5, 0.0, 1, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1
        })
    );
    // Reject invalid raw_kurt < 1.0 (catches excess-kurtosis bug!)
    assert_eq!(
        psr(0.5, 0.0, 100, 0.0, 0.0),
        Err(MathError::InvalidParameter {
            name: "raw_kurtosis"
        })
    );

    // DSR: N=1 equals PSR(0.0)
    let p1 = match dsr(0.3, None, 1, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    let psr0 = match psr(0.3, 0.0, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    assert_rel(p1, psr0, 1e-14, "dsr_n1_eq_psr0");

    // DSR: N>=2 without trial variance -> MissingTrialDistribution (fail-closed)
    assert_eq!(
        dsr(0.3, None, 10, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::MissingTrialDistribution)
    );
    assert_eq!(
        dsr(0.3, Some(0.0), 10, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::MissingTrialDistribution)
    );
    // DSR strictly decreases as independent trial count N grows
    let d10 = match dsr(0.5, Some(0.05), 10, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    let d100 = match dsr(0.5, Some(0.05), 100, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    let d1000 = match dsr(0.5, Some(0.05), 1000, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    assert!(d10 > d100 && d100 > d1000, "DSR must deflate with N: {d10}, {d100}, {d1000}");
    assert_eq!(
        dsr(0.5, Some(-0.01), 10, 100, 0.0, 3.0),
        Err(MathError::InvalidParameter {
            name: "trials_sr_variance"
        })
    );
    // Validation runs even for N=1; N=0 and n_obs<2 return InsufficientObservations
    assert_eq!(
        dsr(0.5, Some(-0.01), 1, 100, 0.0, 3.0),
        Err(MathError::InvalidParameter {
            name: "trials_sr_variance"
        })
    );
    assert_eq!(
        dsr(0.5, None, 0, 100, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 1,
            actual: 0
        })
    );
    assert_eq!(
        dsr(0.5, Some(0.05), 10, 1, 0.0, 3.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1
        })
    );
    // Very large N preserves lower-tail precision without rounding 1.0 - 1/N to 1.0
    let d_1e12 = match dsr(0.5, Some(0.05), 1_000_000_000_000, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    let d_1e16 = match dsr(0.5, Some(0.05), 10_000_000_000_000_000, 100, 0.0, 3.0).unwrap() {
        MetricOutcome::Available(v) => v,
        other => panic!("expected Available, got {other:?}"),
    };
    assert!(d_1e12 >= d_1e16 && d_1e16.is_finite());
}

#[test]
fn min_trl_and_min_btl_are_distinct_and_exact() {
    // MinTRL(sr=0.5, sr*=0.0, skew=0, raw_kurt=3, conf=0.95)
    // = 1 + (1 + 0.5*0.25) * (z_0.95 / 0.5)^2
    let z95 = 1.644_853_626_951_472_2;
    let exp_trl = 1.0 + 1.125 * (z95 / 0.5_f64).powi(2);
    match min_trl(0.5, 0.0, 0.0, 3.0, 0.95).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, exp_trl, 1e-11, "min_trl"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Non-positive edge -> Unavailable
    assert_eq!(
        min_trl(0.0, 0.0, 0.0, 3.0, 0.95).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::NonPositiveEdge)
    );
    assert_eq!(
        min_trl(0.2, 0.5, 0.0, 3.0, 0.95).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::NonPositiveEdge)
    );
    // Invalid confidence level
    assert_eq!(
        min_trl(0.5, 0.0, 0.0, 3.0, 0.5),
        Err(MathError::InvalidParameter {
            name: "confidence_level"
        })
    );

    // MinBTL(N=100, target_sr=1.0) = 2 * ln(100) / 1.0^2 = 9.210340371976184
    match min_btl(100, 1.0).unwrap() {
        MetricOutcome::Available(v) => assert_rel(v, 2.0 * 100.0_f64.ln(), 1e-13, "min_btl_100"),
        other => panic!("expected Available, got {other:?}"),
    }
    // Regression: N=2, target=1e155 must not overflow intermediate (target*target).
    match min_btl(2, 1e155).unwrap() {
        MetricOutcome::Available(v) => {
            assert!(v > 0.0);
            assert_rel(v * 1e300, 1.3862943611198906e-10, 1e-13, "min_btl_overflow_regression");
        }
        other => panic!("expected Available, got {other:?}"),
    }
    assert_eq!(
        min_btl(1, 1.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1
        })
    );
    assert_eq!(
        min_btl(10, 0.0),
        Err(MathError::InvalidParameter {
            name: "target_annualized_sr"
        })
    );
}

#[test]
fn pbo_cscv_matrix_ties_and_partitions() {
    // 8 rows x 3 strategies, S=4 partitions (each block = 2 rows, C(4,2) = 6 splits).
    // Strategy 0 dominates in blocks 0 & 1, collapses in blocks 2 & 3 -> high overfitting.
    let matrix = vec![
        vec![0.05, 0.01, -0.01],
        vec![0.04, 0.015, 0.00],
        vec![0.06, 0.012, -0.005],
        vec![0.03, 0.011, 0.002],
        vec![-0.05, 0.010, 0.004],
        vec![-0.06, 0.014, 0.003],
        vec![-0.04, 0.013, 0.005],
        vec![-0.05, 0.011, 0.002],
    ];
    let s1 = match pbo(&matrix, 4).unwrap() {
        MetricOutcome::Available(s) => s,
        other => panic!("expected Available, got {other:?}"),
    };
    let s2 = match pbo(&matrix, 4).unwrap() {
        MetricOutcome::Available(s) => s,
        other => panic!("expected Available, got {other:?}"),
    };
    // Deterministic repeat execution
    assert_eq!(s1, s2);
    assert_eq!(s1.num_splits, 6);
    assert!((0.0..=1.0).contains(&s1.pbo));
    assert!((0.0..=1.0).contains(&s1.prob_oos_loss));
    assert!(s1.logit_mean.is_finite());

    // Invalid matrix / partition checks
    assert!(pbo(&[], 4).is_err());
    assert!(pbo(&[vec![0.01], vec![0.02], vec![0.01], vec![0.02]], 4).is_err()); // M < 2
    assert!(pbo(&matrix, 3).is_err()); // odd S
    assert!(pbo(&matrix, 2).is_err()); // S < 4
    assert!(pbo(&matrix, 18).is_err()); // S > 16 bound
    let ragged = vec![vec![0.1, 0.2], vec![0.1], vec![0.2, 0.3], vec![0.1, 0.2]];
    assert!(pbo(&ragged, 4).is_err());
    assert!(pbo(&matrix[..6], 4).is_err()); // T % S != 0
    assert!(pbo(&matrix[..2], 4).is_err()); // T < S
    let nan_mat = vec![vec![f64::NAN, 0.0]; 8];
    assert_eq!(pbo(&nan_mat, 4), Err(MathError::NonFiniteInput { index: 0 }));
    // Non-zero constant matrix (+inf vs 0.0 ties) -> deterministic finite output
    let pos_const = vec![vec![0.01, 0.02]; 8];
    match pbo(&pos_const, 4).unwrap() {
        MetricOutcome::Available(sp) => {
            assert_eq!(sp.num_splits, 6);
            assert!(sp.logit_mean.is_finite());
        }
        other => panic!("expected Available, got {other:?}"),
    }
    // Constant-all-zero matrix -> all zero-var tied mid-ranks, deterministic finite output
    let zeros = vec![vec![0.0, 0.0]; 8];
    match pbo(&zeros, 4).unwrap() {
        MetricOutcome::Available(sz) => {
            assert_eq!(sz.num_splits, 6);
            assert_rel(sz.logit_mean, 0.0, 1e-13, "zeros_logit_mean");
            assert_rel(sz.pbo, 1.0, 1e-13, "zeros_tied_pbo");
        }
        other => panic!("expected Available, got {other:?}"),
    }
}
