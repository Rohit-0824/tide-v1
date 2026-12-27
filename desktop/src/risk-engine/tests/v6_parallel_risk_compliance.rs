#![forbid(unsafe_code)]

//! Parallel verification suite: risk policy version enforcement, compliance gates
//! C1..C7 non-short-circuit evaluation, and reduce-only exposure guard bounds.
//!
//! Uses only `core_types`, `risk_engine`, and `std` (zero new dependencies).
//! NOT executed locally under workspace resource restrictions.

use core_types::Money;
use risk_engine::{
    evaluate_compliance_gates, ComplianceGate, ExposureReductionGuard, RiskConfig, RiskEngine,
    RiskError, RiskPolicyVersion, SessionStatus,
};

fn base_config() -> RiskConfig {
    RiskConfig {
        max_capital: Money(10_000_000_00),
        max_order_size: Money(1_000_000_00),
        max_position_exposure: Money(5_000_000_00),
        max_daily_loss: Money(500_000_00),
        max_drawdown: Money(1_000_000_00),
        max_mtm_drawdown: Money(2_000_000_00),
        max_mark_age_ms: 10_000,
        stale_data_threshold_ms: 5_000,
        max_order_rate_per_sec: 10,
        live_trading_enabled: false,
        session_id: 4242,
    }
}

#[test]
fn risk_policy_version_rejects_empty_id_and_live_mode() {
    let default_policy = RiskPolicyVersion::default_simulation();
    assert!(default_policy.simulation_only);
    assert!(default_policy.validate().is_ok());

    let empty_id = RiskPolicyVersion {
        policy_id: "   ".to_string(),
        ..default_policy.clone()
    };
    assert!(matches!(empty_id.validate(), Err(RiskError::ConfigError(_))));

    let live_policy = RiskPolicyVersion {
        simulation_only: false,
        ..default_policy
    };
    assert!(matches!(
        live_policy.validate(),
        Err(RiskError::LiveTradingDisabled)
    ));
}

#[test]
fn compliance_gates_evaluate_all_seven_without_short_circuiting() {
    let valid_policy = RiskPolicyVersion::default_simulation();
    let live_policy = RiskPolicyVersion {
        simulation_only: false,
        ..valid_policy.clone()
    };

    let expected_order = [
        ComplianceGate::C1SimulationOnly,
        ComplianceGate::C2EmergencyClear,
        ComplianceGate::C3ValidSession,
        ComplianceGate::C4FreshMarketData,
        ComplianceGate::C5ExposureWithinLimits,
        ComplianceGate::C6DailyLossAndDrawdown,
        ComplianceGate::C7RateAndIdempotency,
    ];

    // All pass.
    let all_ok = evaluate_compliance_gates(&valid_policy, false, true, true, true, true, true);
    assert!(all_ok.all_passed);
    assert!(all_ok.allows_reconciliation_only);
    assert_eq!(all_ok.gates.len(), 7);
    for (i, gate) in expected_order.iter().enumerate() {
        assert_eq!(all_ok.gates[i].gate, *gate);
        assert!(all_ok.gates[i].passed);
    }

    // Fail each gate independently and verify only that gate is false while all 7 are evaluated.
    let single_failures = [
        (0, evaluate_compliance_gates(&live_policy, false, true, true, true, true, true)),
        (1, evaluate_compliance_gates(&valid_policy, true, true, true, true, true, true)),
        (2, evaluate_compliance_gates(&valid_policy, false, false, true, true, true, true)),
        (3, evaluate_compliance_gates(&valid_policy, false, true, false, true, true, true)),
        (4, evaluate_compliance_gates(&valid_policy, false, true, true, false, true, true)),
        (5, evaluate_compliance_gates(&valid_policy, false, true, true, true, false, true)),
        (6, evaluate_compliance_gates(&valid_policy, false, true, true, true, true, false)),
    ];

    for (failed_idx, report) in single_failures {
        assert_eq!(report.gates.len(), 7);
        assert!(!report.all_passed);
        assert!(report.allows_reconciliation_only);
        for (i, res) in report.gates.iter().enumerate() {
            assert_eq!(res.gate, expected_order[i]);
            assert_eq!(res.passed, i != failed_idx, "unexpected state at gate {i}");
        }
    }
}

#[test]
fn engine_compliance_gate_report_reflects_session_gate_and_emergency_lock() {
    let engine = RiskEngine::new(base_config()).unwrap();
    engine.set_session_gate(true, SessionStatus::Closed);
    let closed_report = engine.compliance_gate_report(true, true, true, true);
    assert!(!closed_report.all_passed);
    assert!(closed_report.gates[1].passed); // C2 clear
    assert!(!closed_report.gates[2].passed); // C3 closed session

    engine.set_session_gate(true, SessionStatus::Open);
    let open_report = engine.compliance_gate_report(true, true, true, true);
    assert!(open_report.all_passed);

    engine.engage_emergency_lock();
    let locked_report = engine.compliance_gate_report(true, true, true, true);
    assert!(!locked_report.all_passed);
    assert!(!locked_report.gates[1].passed); // C2 locked
    assert!(locked_report.gates[2].passed); // C3 still open
    assert!(locked_report.allows_reconciliation_only);
}

#[test]
fn exposure_reduction_guard_covers_long_short_flat_zero_and_overflow() {
    // Long reductions.
    assert_eq!(ExposureReductionGuard::validate_reduce_only(10, -4), Ok(6));
    assert_eq!(ExposureReductionGuard::validate_reduce_only(10, -10), Ok(0));
    assert!(ExposureReductionGuard::validate_reduce_only(10, -11).is_err());
    assert!(ExposureReductionGuard::validate_reduce_only(10, 1).is_err());

    // Short reductions.
    assert_eq!(ExposureReductionGuard::validate_reduce_only(-10, 4), Ok(-6));
    assert_eq!(ExposureReductionGuard::validate_reduce_only(-10, 10), Ok(0));
    assert!(ExposureReductionGuard::validate_reduce_only(-10, 11).is_err());
    assert!(ExposureReductionGuard::validate_reduce_only(-10, -1).is_err());

    // Flat and zero-delta cases.
    assert!(ExposureReductionGuard::validate_reduce_only(0, -1).is_err());
    assert!(ExposureReductionGuard::validate_reduce_only(0, 1).is_err());
    assert!(ExposureReductionGuard::validate_reduce_only(10, 0).is_err());

    // Checked arithmetic overflow protection.
    assert!(ExposureReductionGuard::validate_reduce_only(i64::MAX, 1).is_err());
    assert!(ExposureReductionGuard::validate_reduce_only(i64::MIN, -1).is_err());
}
