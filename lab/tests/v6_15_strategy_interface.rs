use std::collections::{BTreeMap, BTreeSet};
use tide_lab::strategy::{
    evaluate_strategy, AbstainReason, CertaintyAbstainStrategy, CrossParamRule, DataFidelity,
    DataQuality, EvalGuard, ParamKind, ParamSpec, ParamValue, SemVer, SessionState,
    SignalDirection, SignalIntent, StrategyCatalog, StrategyDecision, StrategyDescriptor,
    StrategyError, StrategyObservation, StrategyPort, ThreeBidBaselineStrategy, ValidatedParams,
    DESCRIPTOR_SCHEMA_VERSION, SIMULATION_ONLY_TAG,
};
use tide_lab::Quote;

fn valid_baseline_params() -> BTreeMap<String, ParamValue> {
    let mut m = BTreeMap::new();
    m.insert("tick_paise".to_string(), ParamValue::Int(5));
    m.insert("min_rising_steps".to_string(), ParamValue::Int(2));
    m.insert("fast_window".to_string(), ParamValue::Int(3));
    m.insert("slow_window".to_string(), ParamValue::Int(10));
    m.insert(
        "policy_mode".to_string(),
        ParamValue::Enum("paper".to_string()),
    );
    m.insert("confidence_weight".to_string(), ParamValue::Float(0.5));
    m
}

fn rising_quotes() -> Vec<Quote> {
    vec![
        Quote::new_validated(1_000, 950, 10_000, 10_010, 500, 200).unwrap(),
        Quote::new_validated(2_000, 1_950, 10_010, 10_020, 600, 200).unwrap(),
        Quote::new_validated(3_000, 2_950, 10_020, 10_030, 800, 200).unwrap(),
    ]
}

fn clean_features() -> BTreeSet<String> {
    let mut f = BTreeSet::new();
    f.insert("bid_ask_depth".to_string());
    f
}

fn clean_obs(history: Vec<Quote>, observed_at_ms: i64, source_event_ms: i64) -> StrategyObservation {
    StrategyObservation::try_new(
        "INFY",
        source_event_ms,
        observed_at_ms,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        history,
        clean_features(),
    )
    .expect("valid obs")
}

struct CustomDescriptorStrategy {
    descriptor: StrategyDescriptor,
}

impl StrategyPort for CustomDescriptorStrategy {
    fn descriptor(&self) -> &StrategyDescriptor {
        &self.descriptor
    }

    fn evaluate(
        &self,
        _guard: EvalGuard,
        _observation: &StrategyObservation,
        _params: &ValidatedParams,
    ) -> StrategyDecision {
        StrategyDecision::Abstain {
            classification: SIMULATION_ONLY_TAG,
            strategy_id: self.descriptor.id.clone(),
            strategy_version: self.descriptor.version,
            reason: AbstainReason::PolicyCertaintyAbstention,
        }
    }
}

// 1. Valid versioned descriptor
#[test]
fn valid_versioned_descriptors_register_and_lookup() {
    let catalog = StrategyCatalog::with_builtin_defaults().expect("builtin catalog");
    assert_eq!(catalog.list_descriptors().len(), 2);
    let base = catalog
        .get("tide.baseline.three-bid", SemVer::new(1, 0, 0))
        .expect("baseline present");
    assert_eq!(base.descriptor().schema_version, DESCRIPTOR_SCHEMA_VERSION);
    assert!(base.descriptor().simulation_only);
    assert!(!base.descriptor().uses_randomness);
    assert!(catalog.get_latest("tide.certainty.abstain").is_some());
}

// 2. Unsupported schema version rejection
#[test]
fn unsupported_schema_version_is_rejected() {
    let mut desc = CertaintyAbstainStrategy::new().descriptor().clone();
    desc.schema_version = 99;
    assert_eq!(
        desc.validate(),
        Err(StrategyError::UnsupportedSchemaVersion {
            found: 99,
            expected: DESCRIPTOR_SCHEMA_VERSION,
        })
    );
}

// 3. Duplicate or conflicting strategy identity rejection
#[test]
fn duplicate_and_conflicting_strategy_identity_rejected() {
    let mut catalog = StrategyCatalog::new();
    catalog
        .register(Box::new(CertaintyAbstainStrategy::new()))
        .unwrap();
    assert_eq!(
        catalog.register(Box::new(CertaintyAbstainStrategy::new())),
        Err(StrategyError::DuplicateStrategyIdentity {
            id: "tide.certainty.abstain".to_string(),
            version: SemVer::new(1, 0, 0),
        })
    );

    let mut conflict = CertaintyAbstainStrategy::new().descriptor().clone();
    conflict.version = SemVer::new(1, 1, 0);
    conflict.display_name = "Different Display Name".to_string();
    assert_eq!(
        catalog.register(Box::new(CustomDescriptorStrategy {
            descriptor: conflict
        })),
        Err(StrategyError::ConflictingStrategyIdentity {
            id: "tide.certainty.abstain".to_string(),
            existing_display_name: "Certainty Abstain Baseline".to_string(),
            new_display_name: "Different Display Name".to_string(),
        })
    );
}

// 4. Valid bounded parameters
#[test]
fn valid_bounded_parameters_accepted_and_emit_expected_intent() {
    let s = ThreeBidBaselineStrategy::new();
    let obs = clean_obs(rising_quotes(), 3_100, 3_000);
    let decision = evaluate_strategy(&s, &obs, &valid_baseline_params()).expect("valid eval");
    assert_eq!(decision.classification(), SIMULATION_ONLY_TAG);
    match decision {
        StrategyDecision::Intent(intent) => {
            assert_eq!(intent.direction(), SignalDirection::Long);
            assert_eq!(intent.instrument(), "INFY");
            assert_eq!(intent.as_of_ms(), 3_100);
        }
        other => panic!("expected Intent(Long), got {other:?}"),
    }
}

// 5. Invalid, out-of-range, unknown, missing, cross-param, lookback, and non-finite parameters
#[test]
fn invalid_and_non_finite_parameters_rejected_without_clamping() {
    let s = ThreeBidBaselineStrategy::new();
    let desc = s.descriptor();

    let mut p_nan = valid_baseline_params();
    p_nan.insert("confidence_weight".to_string(), ParamValue::Float(f64::NAN));
    assert_eq!(
        desc.validate_params(&p_nan),
        Err(StrategyError::NonFiniteParameter("confidence_weight".to_string()))
    );

    let mut p_inf = valid_baseline_params();
    p_inf.insert(
        "confidence_weight".to_string(),
        ParamValue::Float(f64::INFINITY),
    );
    assert_eq!(
        desc.validate_params(&p_inf),
        Err(StrategyError::NonFiniteParameter("confidence_weight".to_string()))
    );

    let mut p_oob = valid_baseline_params();
    p_oob.insert("tick_paise".to_string(), ParamValue::Int(50_000));
    assert_eq!(
        desc.validate_params(&p_oob),
        Err(StrategyError::ParameterOutOfRange {
            name: "tick_paise".to_string(),
        })
    );

    let mut p_unknown = valid_baseline_params();
    p_unknown.insert("secret_mode".to_string(), ParamValue::Int(1));
    assert_eq!(
        desc.validate_params(&p_unknown),
        Err(StrategyError::UnknownParameter("secret_mode".to_string()))
    );

    let mut p_missing = valid_baseline_params();
    p_missing.remove("tick_paise");
    assert_eq!(
        desc.validate_params(&p_missing),
        Err(StrategyError::MissingRequiredParameter("tick_paise".to_string()))
    );

    let mut p_type = valid_baseline_params();
    p_type.insert("tick_paise".to_string(), ParamValue::Float(5.0));
    assert_eq!(
        desc.validate_params(&p_type),
        Err(StrategyError::InvalidParameterType {
            name: "tick_paise".to_string(),
            expected: "Int",
        })
    );

    let mut p_enum = valid_baseline_params();
    p_enum.insert(
        "policy_mode".to_string(),
        ParamValue::Enum("live".to_string()),
    );
    assert_eq!(
        desc.validate_params(&p_enum),
        Err(StrategyError::InvalidEnumValue {
            name: "policy_mode".to_string(),
            value: "live".to_string(),
        })
    );

    let mut p_cross = valid_baseline_params();
    p_cross.insert("fast_window".to_string(), ParamValue::Int(12));
    p_cross.insert("slow_window".to_string(), ParamValue::Int(10));
    assert!(matches!(
        desc.validate_params(&p_cross),
        Err(StrategyError::CrossParameterViolation(_))
    ));
}

// 6. Insufficient warm-up abstention
#[test]
fn insufficient_warmup_produces_explicit_abstention() {
    let s = ThreeBidBaselineStrategy::new();
    let short = vec![
        Quote::new_validated(1_000, 950, 10_000, 10_010, 500, 200).unwrap(),
        Quote::new_validated(2_000, 1_950, 10_010, 10_020, 600, 200).unwrap(),
    ];
    let obs = clean_obs(short, 2_100, 2_000);
    let d = evaluate_strategy(&s, &obs, &valid_baseline_params()).unwrap();
    assert_eq!(d.abstain_reason(), Some(AbstainReason::InsufficientWarmup));
}

// 7. Stale observation abstention
#[test]
fn stale_observation_produces_explicit_abstention() {
    let s = ThreeBidBaselineStrategy::new();
    let obs = clean_obs(rising_quotes(), 4_000, 3_000); // 1000ms > 500ms max_staleness_ms
    let d = evaluate_strategy(&s, &obs, &valid_baseline_params()).unwrap();
    assert_eq!(d.abstain_reason(), Some(AbstainReason::StaleObservation));
}

// 8. Future observation rejection (anti-look-ahead)
#[test]
fn future_observation_and_history_leakage_rejected() {
    assert_eq!(
        StrategyObservation::try_new(
            "INFY",
            5_000,
            3_000,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            Vec::new(),
            clean_features(),
        )
        .unwrap_err(),
        StrategyError::FutureObservationLeakage {
            event_ms: 5_000,
            observed_at_ms: 3_000,
        }
    );

    let future_hist = vec![Quote::new_validated(3_500, 3_400, 10_000, 10_010, 100, 100).unwrap()];
    assert_eq!(
        StrategyObservation::try_new(
            "INFY",
            3_000,
            3_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            future_hist,
            clean_features(),
        )
        .unwrap_err(),
        StrategyError::FutureObservationLeakage {
            event_ms: 3_500,
            observed_at_ms: 3_100,
        }
    );
}

// 9. Missing required feature abstention
#[test]
fn missing_required_feature_abstains() {
    let s = ThreeBidBaselineStrategy::new();
    let obs = StrategyObservation::try_new(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_quotes(),
        BTreeSet::new(),
    )
    .unwrap();
    let d = evaluate_strategy(&s, &obs, &valid_baseline_params()).unwrap();
    assert_eq!(d.abstain_reason(), Some(AbstainReason::MissingRequiredFeature));
}

// 10. Unsupported fidelity abstention
#[test]
fn unsupported_fidelity_abstains() {
    let s = ThreeBidBaselineStrategy::new();
    let obs = StrategyObservation::try_new(
        "INFY",
        3_000,
        3_100,
        DataFidelity::Ohlcv,
        SessionState::Continuous,
        DataQuality::Clean,
        rising_quotes(),
        clean_features(),
    )
    .unwrap();
    let d = evaluate_strategy(&s, &obs, &valid_baseline_params()).unwrap();
    assert_eq!(d.abstain_reason(), Some(AbstainReason::UnsupportedFidelity));
}

// 11. Deterministic repeated evaluation
#[test]
fn deterministic_repeated_evaluation_produces_identical_decisions() {
    let s = ThreeBidBaselineStrategy::new();
    let obs = clean_obs(rising_quotes(), 3_100, 3_000);
    let params = valid_baseline_params();
    let d1 = evaluate_strategy(&s, &obs, &params).unwrap();
    let d2 = evaluate_strategy(&s, &obs, &params).unwrap();
    assert_eq!(d1, d2);
}

// 12. Immutable observation behavior
#[test]
fn observation_exposes_only_immutable_views_and_preserves_state() {
    let obs = clean_obs(rising_quotes(), 3_100, 3_000);
    let before_len = obs.history().len();
    let before_bid = obs.history()[0].bid_paise();
    let s = ThreeBidBaselineStrategy::new();
    let _ = evaluate_strategy(&s, &obs, &valid_baseline_params()).unwrap();
    assert_eq!(obs.history().len(), before_len);
    assert_eq!(obs.history()[0].bid_paise(), before_bid);
    assert_eq!(obs.staleness_ms(), 100);
}

// 13. No direct financial mutation capability / simulation_only enforcement
#[test]
fn non_simulation_only_descriptor_rejected() {
    let mut desc = CertaintyAbstainStrategy::new().descriptor().clone();
    desc.simulation_only = false;
    assert_eq!(desc.validate(), Err(StrategyError::SimulationOnlyRequired));

    let s = ThreeBidBaselineStrategy::new();
    let mut params = valid_baseline_params();
    params.insert(
        "policy_mode".to_string(),
        ParamValue::Enum("certainty".to_string()),
    );
    let obs = clean_obs(rising_quotes(), 3_100, 3_000);
    let d = evaluate_strategy(&s, &obs, &params).unwrap();
    assert_eq!(
        d.abstain_reason(),
        Some(AbstainReason::PolicyCertaintyAbstention)
    );
}

// 14. Providers-off operation (pure std offline execution)
#[test]
fn providers_off_offline_evaluation_succeeds() {
    let catalog = StrategyCatalog::with_builtin_defaults().unwrap();
    let strat = catalog.get_latest("tide.certainty.abstain").unwrap();
    let obs = clean_obs(rising_quotes(), 3_100, 3_000);
    let d = evaluate_strategy(strat, &obs, &BTreeMap::new()).unwrap();
    assert!(d.is_abstain());
    assert_eq!(d.classification(), SIMULATION_ONLY_TAG);
}

// 15. Malformed/gap/duplicate/halted input abstention and clean recovery
#[test]
fn malformed_inputs_abstain_and_clean_observation_recovers() {
    let s = ThreeBidBaselineStrategy::new();
    let params = valid_baseline_params();

    // Clean history rejects duplicate timestamps fail-closed.
    let dup = vec![
        Quote::new_validated(1_000, 950, 10_000, 10_010, 500, 200).unwrap(),
        Quote::new_validated(1_000, 950, 10_000, 10_010, 500, 200).unwrap(),
    ];
    assert!(matches!(
        StrategyObservation::try_new(
            "INFY",
            1_000,
            1_050,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            dup,
            clean_features(),
        ),
        Err(StrategyError::InvalidObservation(_))
    ));

    // Explicit GapDetected / Halted produce typed abstention.
    let obs_gap = StrategyObservation::try_new(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Continuous,
        DataQuality::GapDetected,
        rising_quotes(),
        clean_features(),
    )
    .unwrap();
    assert_eq!(
        evaluate_strategy(&s, &obs_gap, &params).unwrap().abstain_reason(),
        Some(AbstainReason::UnavailableObservation)
    );

    let obs_halted = StrategyObservation::try_new(
        "INFY",
        3_000,
        3_100,
        DataFidelity::L1,
        SessionState::Halted,
        DataQuality::Clean,
        rising_quotes(),
        clean_features(),
    )
    .unwrap();
    assert_eq!(
        evaluate_strategy(&s, &obs_halted, &params).unwrap().abstain_reason(),
        Some(AbstainReason::SessionClosed)
    );

    // Subsequent clean observation recovers immediately.
    let recovered = evaluate_strategy(&s, &clean_obs(rising_quotes(), 3_100, 3_000), &params)
        .unwrap();
    assert!(!recovered.is_abstain());
}

// 16. Remediation tests covering Agent E & H findings:
// LookbackExceedsMaximum, DecimalScaledRange, -Inf, identity errors,
// MaxLookback/StrictlyLess kind checks, spoofed output rejection,
// source_ms regression, DuplicateDetected/Malformed/Stale, and out-of-order catalog version.
#[test]
fn review_remediation_contracts_enforce_sealed_and_cross_param_safety() {
    // (a) Invalid strategy ID & empty display name
    let mut bad_id = CertaintyAbstainStrategy::new().descriptor().clone();
    bad_id.id = "BAD ID!".to_string();
    assert!(matches!(bad_id.validate(), Err(StrategyError::InvalidStrategyId(_))));
    let mut bad_name = CertaintyAbstainStrategy::new().descriptor().clone();
    bad_name.display_name = "   ".to_string();
    assert_eq!(bad_name.validate(), Err(StrategyError::EmptyDisplayName));

    // (b) Negative infinity rejected
    let s = ThreeBidBaselineStrategy::new();
    let mut p_neg_inf = valid_baseline_params();
    p_neg_inf.insert(
        "confidence_weight".to_string(),
        ParamValue::Float(f64::NEG_INFINITY),
    );
    assert_eq!(
        s.descriptor().validate_params(&p_neg_inf),
        Err(StrategyError::NonFiniteParameter("confidence_weight".to_string()))
    );

    // (c) MaxLookback requires non-negative IntRange and triggers LookbackExceedsMaximum
    let mut lb_desc = CertaintyAbstainStrategy::new().descriptor().clone();
    lb_desc.id = "tide.test.lookback".to_string();
    lb_desc.max_lookback = 60;
    lb_desc.parameters = vec![ParamSpec {
        name: "window".to_string(),
        required: true,
        kind: ParamKind::IntRange { min: 1, max: 120 },
        description: "Test lookback window".to_string(),
    }];
    lb_desc.cross_param_rules = vec![CrossParamRule::MaxLookback {
        param: "window".to_string(),
        max_allowed: 60,
    }];
    let mut p_lb = BTreeMap::new();
    p_lb.insert("window".to_string(), ParamValue::Int(80));
    assert_eq!(
        lb_desc.validate_params(&p_lb),
        Err(StrategyError::LookbackExceedsMaximum {
            name: "window".to_string(),
            value: 80,
            max_allowed: 60,
        })
    );

    // Non-Int MaxLookback must fail descriptor validation
    lb_desc.parameters = vec![ParamSpec {
        name: "window".to_string(),
        required: true,
        kind: ParamKind::FloatRange { min: 0.0, max: 10.0 },
        description: "Wrong type for lookback".to_string(),
    }];
    assert!(matches!(lb_desc.validate(), Err(StrategyError::InvalidDescriptor(_))));

    // (d) StrictlyLess rejects mismatched kinds
    let mut sl_desc = CertaintyAbstainStrategy::new().descriptor().clone();
    sl_desc.id = "tide.test.strict".to_string();
    sl_desc.parameters = vec![
        ParamSpec {
            name: "a".to_string(),
            required: false,
            kind: ParamKind::IntRange { min: 1, max: 10 },
            description: "a".to_string(),
        },
        ParamSpec {
            name: "b".to_string(),
            required: false,
            kind: ParamKind::FloatRange { min: 1.0, max: 10.0 },
            description: "b".to_string(),
        },
    ];
    sl_desc.cross_param_rules = vec![CrossParamRule::StrictlyLess {
        lhs: "a".to_string(),
        rhs: "b".to_string(),
    }];
    assert!(matches!(sl_desc.validate(), Err(StrategyError::InvalidDescriptor(_))));

    // (e) DecimalScaledRange validation (valid, scale mismatch, out of range)
    let mut dec_desc = CertaintyAbstainStrategy::new().descriptor().clone();
    dec_desc.id = "tide.test.decimal".to_string();
    dec_desc.parameters = vec![ParamSpec {
        name: "threshold".to_string(),
        required: true,
        kind: ParamKind::DecimalScaledRange {
            scale: 2,
            min_scaled: 10,
            max_scaled: 500,
        },
        description: "threshold".to_string(),
    }];
    let mut dp = BTreeMap::new();
    dp.insert(
        "threshold".to_string(),
        ParamValue::DecimalScaled {
            scaled: 250,
            scale: 2,
        },
    );
    assert!(dec_desc.validate_params(&dp).is_ok());
    dp.insert(
        "threshold".to_string(),
        ParamValue::DecimalScaled {
            scaled: 250,
            scale: 3,
        },
    );
    assert!(matches!(
        dec_desc.validate_params(&dp),
        Err(StrategyError::InvalidParameterType { .. })
    ));
    dp.insert(
        "threshold".to_string(),
        ParamValue::DecimalScaled {
            scaled: 600,
            scale: 2,
        },
    );
    assert!(matches!(
        dec_desc.validate_params(&dp),
        Err(StrategyError::ParameterOutOfRange { .. })
    ));

    // (f) DataQuality::Stale, DuplicateDetected, Malformed through evaluate_strategy
    for (quality, expected) in [
        (DataQuality::Stale, AbstainReason::StaleObservation),
        (
            DataQuality::DuplicateDetected,
            AbstainReason::UnavailableObservation,
        ),
        (DataQuality::Malformed, AbstainReason::UnavailableObservation),
    ] {
        let obs = StrategyObservation::try_new(
            "INFY",
            3_000,
            3_100,
            DataFidelity::L1,
            SessionState::Continuous,
            quality,
            rising_quotes(),
            clean_features(),
        )
        .unwrap();
        assert_eq!(
            evaluate_strategy(&s, &obs, &valid_baseline_params())
                .unwrap()
                .abstain_reason(),
            Some(expected)
        );
    }

    // (g) Clean history source_ms regression rejected
    let src_reg = vec![
        Quote::new_validated(1_000, 950, 10_000, 10_010, 500, 200).unwrap(),
        Quote::new_validated(2_000, 900, 10_010, 10_020, 600, 200).unwrap(),
    ];
    assert!(matches!(
        StrategyObservation::try_new(
            "INFY",
            2_000,
            2_100,
            DataFidelity::L1,
            SessionState::Continuous,
            DataQuality::Clean,
            src_reg,
            clean_features(),
        ),
        Err(StrategyError::InvalidObservation(_))
    ));

    // (h) Out-of-order catalog registration rejected
    let mut catalog = StrategyCatalog::new();
    let mut v2 = CertaintyAbstainStrategy::new().descriptor().clone();
    v2.version = SemVer::new(2, 0, 0);
    catalog
        .register(Box::new(CustomDescriptorStrategy { descriptor: v2 }))
        .unwrap();
    assert_eq!(
        catalog.register(Box::new(CertaintyAbstainStrategy::new())),
        Err(StrategyError::OutOfOrderVersion {
            id: "tide.certainty.abstain".to_string(),
            existing_version: SemVer::new(2, 0, 0),
            new_version: SemVer::new(1, 0, 0),
        })
    );

    // (i) Spoofed strategy output identity rejected by evaluate_strategy
    struct SpoofingStrategy(StrategyDescriptor);
    impl StrategyPort for SpoofingStrategy {
        fn descriptor(&self) -> &StrategyDescriptor {
            &self.0
        }
        fn evaluate(
            &self,
            _guard: EvalGuard,
            obs: &StrategyObservation,
            _params: &ValidatedParams,
        ) -> StrategyDecision {
            StrategyDecision::Intent(SignalIntent::new_simulation_intent(
                "other.strategy",
                SemVer::new(9, 9, 9),
                obs.instrument(),
                SignalDirection::Long,
                obs.observed_at_ms(),
                "spoof",
            ))
        }
    }
    let spoofer = SpoofingStrategy(CertaintyAbstainStrategy::new().descriptor().clone());
    assert!(matches!(
        evaluate_strategy(&spoofer, &clean_obs(rising_quotes(), 3_100, 3_000), &BTreeMap::new()),
        Err(StrategyError::InvalidDecision(_))
    ));
}
