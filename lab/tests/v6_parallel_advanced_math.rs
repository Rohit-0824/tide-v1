#![forbid(unsafe_code)]

//! Parallel verification suite: V6-44 advanced numerical estimators in `tide-lab`.
//! Covers analytical accuracy, domain validation, scaling stability, coherence
//! (`ES >= VaR`), FDR index preservation, and Page-Hinkley drift detection.
//!
//! Pure `std`, zero new dependencies. NOT executed locally.

use tide_lab::math::{
    benjamini_hochberg_fdr, expected_shortfall, historical_var, net_profit_factor,
    page_hinkley_drift, sortino_ratio, MathError, MetricOutcome, UnavailableReason,
};

#[test]
fn sortino_ratio_matches_reference_and_guards_domain_and_scale() {
    let rs = [0.02, -0.01, 0.03, -0.04, 0.01, 0.05];
    let mar = 0.01;
    let mean = rs.iter().sum::<f64>() / rs.len() as f64;
    let dd = (rs
        .iter()
        .map(|&r| (r - mar).min(0.0).powi(2))
        .sum::<f64>()
        / rs.len() as f64)
        .sqrt();
    match sortino_ratio(&rs, mar).unwrap() {
        MetricOutcome::Available(v) => assert!((v - (mean - mar) / dd).abs() < 1e-12),
        other => panic!("expected Available, got {other:?}"),
    }

    assert_eq!(sortino_ratio(&[], 0.0), Err(MathError::EmptyInput));
    assert_eq!(
        sortino_ratio(&[0.01, f64::NAN], 0.0),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        sortino_ratio(&[0.01, -0.01], f64::INFINITY),
        Err(MathError::InvalidParameter { name: "mar" })
    );
    assert_eq!(
        sortino_ratio(&[0.01], 0.0).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::InsufficientObservations {
            required: 2,
            actual: 1
        })
    );
    assert_eq!(
        sortino_ratio(&[0.01, 0.02, 0.03], 0.01).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "downside" })
    );

    let scaled = [2.0e200, -1.0e200, 3.0e200, -2.0e200];
    match sortino_ratio(&scaled, 0.0).unwrap() {
        MetricOutcome::Available(v) => assert!(v.is_finite() && v > 0.0),
        other => panic!("expected finite Available for extreme scale, got {other:?}"),
    }
}

#[test]
fn net_profit_factor_handles_normal_all_losses_zero_losses_and_errors() {
    match net_profit_factor(&[0.06, 0.04, -0.02, -0.03]).unwrap() {
        MetricOutcome::Available(v) => assert!((v - 2.0).abs() < 1e-12),
        other => panic!("expected Available, got {other:?}"),
    }
    match net_profit_factor(&[-0.01, -0.02]).unwrap() {
        MetricOutcome::Available(v) => assert_eq!(v, 0.0),
        other => panic!("expected Available(0.0), got {other:?}"),
    }
    assert_eq!(
        net_profit_factor(&[0.01, 0.0, 0.02]).unwrap(),
        MetricOutcome::Unavailable(UnavailableReason::ZeroVariance { series: "losses" })
    );
    assert_eq!(net_profit_factor(&[]), Err(MathError::EmptyInput));
    assert_eq!(
        net_profit_factor(&[0.1, f64::NEG_INFINITY]),
        Err(MathError::NonFiniteInput { index: 1 })
    );
}

#[test]
fn var_and_expected_shortfall_satisfy_tail_coherence_and_domain_checks() {
    let rs = [-0.08, -0.05, -0.02, -0.01, 0.0, 0.01, 0.02, 0.03, 0.04, 0.05];
    for conf in [0.80, 0.90, 0.95] {
        let var = match historical_var(&rs, conf).unwrap() {
            MetricOutcome::Available(v) => v,
            other => panic!("expected Available VaR, got {other:?}"),
        };
        let es = match expected_shortfall(&rs, conf).unwrap() {
            MetricOutcome::Available(v) => v,
            other => panic!("expected Available ES, got {other:?}"),
        };
        assert!(var >= 0.0 && es >= 0.0);
        assert!(es + 1e-15 >= var, "ES ({es}) must be >= VaR ({var})");
    }

    // All-positive returns clamp both loss magnitudes to 0.0.
    assert_eq!(
        historical_var(&[0.01, 0.02, 0.03], 0.95).unwrap(),
        MetricOutcome::Available(0.0)
    );
    assert_eq!(
        expected_shortfall(&[0.01, 0.02, 0.03], 0.95).unwrap(),
        MetricOutcome::Available(0.0)
    );

    for bad_conf in [0.0, 1.0, -0.1, 1.1, f64::NAN] {
        assert_eq!(
            historical_var(&rs, bad_conf),
            Err(MathError::InvalidParameter { name: "confidence" })
        );
        assert_eq!(
            expected_shortfall(&rs, bad_conf),
            Err(MathError::InvalidParameter { name: "confidence" })
        );
    }
}

#[test]
fn benjamini_hochberg_fdr_preserves_original_order_and_step_up_rule() {
    // Unsorted inputs: p[2]=0.001 (rank 1 <= 0.0125), p[0]=0.024 (rank 2 <= 0.025),
    // p[3]=0.04 (rank 3 > 0.0375), p[1]=0.50 (rank 4 > 0.05).
    let mask = benjamini_hochberg_fdr(&[0.024, 0.50, 0.001, 0.04], 0.05).unwrap();
    assert_eq!(mask, vec![true, false, true, false]);

    // Step-up inclusion: rank 1 (0.020) exceeds 0.01667, yet rank 2 (0.030) <= 0.03333 -> both pass.
    let step_up = benjamini_hochberg_fdr(&[0.020, 0.030, 0.90], 0.05).unwrap();
    assert_eq!(step_up, vec![true, true, false]);

    // Exact [0, 1] boundaries accepted.
    assert_eq!(
        benjamini_hochberg_fdr(&[0.0, 1.0], 0.05).unwrap(),
        vec![true, false]
    );

    for bad_alpha in [0.0, 1.0, -0.05, f64::NAN] {
        assert_eq!(
            benjamini_hochberg_fdr(&[0.01], bad_alpha),
            Err(MathError::InvalidParameter { name: "alpha" })
        );
    }
    assert_eq!(
        benjamini_hochberg_fdr(&[-0.01, 0.1], 0.05),
        Err(MathError::InvalidParameter { name: "p_values" })
    );
    assert_eq!(
        benjamini_hochberg_fdr(&[0.1, 1.01], 0.05),
        Err(MathError::InvalidParameter { name: "p_values" })
    );
}

#[test]
fn page_hinkley_drift_ignores_stationary_and_downward_and_validates_params() {
    assert_eq!(page_hinkley_drift(&[2.0; 12], 0.01, 1.0).unwrap(), None);
    let downward = [5.0, 5.0, 5.0, 5.0, 0.0, 0.0, 0.0, 0.0];
    assert_eq!(page_hinkley_drift(&downward, 0.05, 1.0).unwrap(), None);

    let upward = [0.0, 0.0, 0.0, 0.0, 5.0, 5.0, 5.0, 5.0];
    let idx = page_hinkley_drift(&upward, 0.05, 2.0)
        .unwrap()
        .expect("upward shift must trigger drift");
    assert!(idx >= 4);

    assert_eq!(
        page_hinkley_drift(&[], 0.01, 1.0),
        Err(MathError::EmptyInput)
    );
    assert_eq!(
        page_hinkley_drift(&[1.0, f64::NAN], 0.01, 1.0),
        Err(MathError::NonFiniteInput { index: 1 })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], -0.01, 1.0),
        Err(MathError::InvalidParameter { name: "delta" })
    );
    assert_eq!(
        page_hinkley_drift(&[1.0], 0.01, 0.0),
        Err(MathError::InvalidParameter { name: "threshold" })
    );
}
