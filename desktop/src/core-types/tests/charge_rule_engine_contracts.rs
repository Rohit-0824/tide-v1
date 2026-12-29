use core_types::fees::{
    round_rational_to_quantum, AssessmentUnit, ChargeBasis, ChargeEvaluationResult,
    ChargeExchange, ChargeQuery, ChargeRuleRegistry, ChargeSegment, ChargeSideScope,
    ChargeUnverifiedReason, ExactRate, ExactRationalPaise, FeePolicyVersion, FeeProgress,
    InstrumentClass, RoundingMethod, VersionedChargeRule, FEE_MODEL_UNVERIFIED,
};
use core_types::rules::EffectiveDate;
use core_types::{Money, Price, Qty, Side};

const SYNTHETIC_SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn d(year: u16, month: u8, day: u8) -> EffectiveDate {
    EffectiveDate::new(year, month, day).expect("valid date")
}

fn synthetic_rule(rule_id: &str) -> VersionedChargeRule {
    VersionedChargeRule {
        rule_id: rule_id.to_owned(),
        charge_type: "EXCHANGE_TXN".to_owned(),
        exchange: ChargeExchange::Nse,
        segment: ChargeSegment::EquityCash,
        instrument_class: InstrumentClass::EquityIntraday,
        side: ChargeSideScope::BothSides,
        effective_from: d(2026, 1, 1),
        effective_to: Some(d(2026, 12, 31)),
        basis: ChargeBasis::TurnoverPaise,
        exact_rate: ExactRate {
            numerator: 3,
            denominator: 100_000,
        },
        exclusions: vec!["EXEMPT_GROUP".to_owned()],
        assessment_unit: AssessmentUnit::ContractNote,
        rounding_quantum_paise: 1,
        rounding_method: RoundingMethod::HalfUp,
        source: "synthetic://test-fixture".to_owned(),
        source_sha256: SYNTHETIC_SHA.to_owned(),
        verified: true,
    }
}

fn base_query(date: EffectiveDate) -> ChargeQuery {
    ChargeQuery {
        exchange: ChargeExchange::Nse,
        segment: ChargeSegment::EquityCash,
        instrument_class: InstrumentClass::EquityIntraday,
        side: Side::Buy,
        charge_type: "EXCHANGE_TXN".to_owned(),
        trade_date: date,
        turnover: Some(Money(100_000)),
        quantity: Some(Qty(10)),
        option_premium: None,
        unit_count: Some(1),
        instrument_groups: Vec::new(),
    }
}

#[test]
fn empty_registry_fails_closed_with_fee_model_unverified() {
    let registry = ChargeRuleRegistry::new();
    let result = registry.evaluate_single(&base_query(d(2026, 6, 15)));
    assert_eq!(
        result,
        ChargeEvaluationResult::Unverified {
            code: FEE_MODEL_UNVERIFIED.to_owned(),
            reason: ChargeUnverifiedReason::MissingRule,
        }
    );
}

#[test]
fn unverified_rule_fails_closed_even_for_excluded_group_or_side() {
    let mut registry = ChargeRuleRegistry::new();
    let mut rule = synthetic_rule("SYNTH-UNVERIFIED");
    rule.side = ChargeSideScope::SellOnly;
    rule.verified = false;
    registry.register(rule);

    let mut q = base_query(d(2026, 6, 15));
    q.side = Side::Buy;
    q.instrument_groups = vec!["EXEMPT_GROUP".to_owned()];

    assert_eq!(
        registry.evaluate_single(&q),
        ChargeEvaluationResult::Unverified {
            code: FEE_MODEL_UNVERIFIED.to_owned(),
            reason: ChargeUnverifiedReason::RuleNotVerified,
        }
    );
}

#[test]
fn invalid_provenance_and_invalid_rule_definition_fail_closed() {
    let mut bad_sha = synthetic_rule("SYNTH-BAD-SHA");
    bad_sha.source_sha256 = "not-a-sha".to_owned();
    let mut reg = ChargeRuleRegistry::new();
    reg.register(bad_sha);
    assert_eq!(
        reg.evaluate_single(&base_query(d(2026, 6, 15))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidProvenance)
    );

    let mut empty_source = synthetic_rule("SYNTH-EMPTY-SRC");
    empty_source.source = "   ".to_owned();
    let mut reg = ChargeRuleRegistry::new();
    reg.register(empty_source);
    assert_eq!(
        reg.evaluate_single(&base_query(d(2026, 6, 15))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidProvenance)
    );

    let mut zero_den = synthetic_rule("SYNTH-ZERO-DEN");
    zero_den.exact_rate.denominator = 0;
    let mut reg = ChargeRuleRegistry::new();
    reg.register(zero_den);
    assert_eq!(
        reg.evaluate_single(&base_query(d(2026, 6, 15))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidRuleDefinition)
    );

    let mut zero_quantum = synthetic_rule("SYNTH-ZERO-Q");
    zero_quantum.rounding_quantum_paise = 0;
    let mut reg = ChargeRuleRegistry::new();
    reg.register(zero_quantum);
    assert_eq!(
        reg.evaluate_single(&base_query(d(2026, 6, 15))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidRuleDefinition)
    );

    let mut inverted_dates = synthetic_rule("SYNTH-DATES");
    inverted_dates.effective_to = Some(d(2025, 12, 31));
    let mut reg = ChargeRuleRegistry::new();
    reg.register(inverted_dates);
    assert_eq!(
        reg.evaluate_single(&base_query(d(2026, 6, 15))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidRuleDefinition)
    );
}

#[test]
fn effective_date_boundaries_and_overlap_detection() {
    let mut reg = ChargeRuleRegistry::new();
    let mut v1 = synthetic_rule("SYNTH-V1");
    v1.effective_from = d(2026, 1, 1);
    v1.effective_to = Some(d(2026, 6, 30));
    let mut v2 = synthetic_rule("SYNTH-V2");
    v2.effective_from = d(2026, 7, 1);
    v2.effective_to = None;
    reg.register(v1);
    reg.register(v2);

    assert_eq!(
        reg.evaluate_single(&base_query(d(2025, 12, 31))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::MissingRule)
    );
    match reg.evaluate_single(&base_query(d(2026, 1, 1))) {
        ChargeEvaluationResult::Evaluated { rule_id, .. } => assert_eq!(rule_id, "SYNTH-V1"),
        other => panic!("expected SYNTH-V1, got {other:?}"),
    }
    match reg.evaluate_single(&base_query(d(2026, 6, 30))) {
        ChargeEvaluationResult::Evaluated { rule_id, .. } => assert_eq!(rule_id, "SYNTH-V1"),
        other => panic!("expected SYNTH-V1, got {other:?}"),
    }
    match reg.evaluate_single(&base_query(d(2026, 7, 1))) {
        ChargeEvaluationResult::Evaluated { rule_id, .. } => assert_eq!(rule_id, "SYNTH-V2"),
        other => panic!("expected SYNTH-V2, got {other:?}"),
    }

    let mut overlapping = synthetic_rule("SYNTH-OVERLAP");
    overlapping.effective_from = d(2026, 6, 15);
    overlapping.effective_to = Some(d(2026, 7, 15));
    reg.register(overlapping);
    assert_eq!(
        reg.evaluate_single(&base_query(d(2026, 7, 1))),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::AmbiguousOverlappingRules)
    );
}

#[test]
fn rounding_methods_at_paisa_and_rupee_quanta() {
    let half = ExactRationalPaise::new(1, 2).unwrap();
    let one_half = ExactRationalPaise::new(3, 2).unwrap();
    let two_half = ExactRationalPaise::new(5, 2).unwrap();
    let odd_under = ExactRationalPaise::new(1, 3).unwrap();
    let odd_over = ExactRationalPaise::new(2, 3).unwrap();

    assert_eq!(round_rational_to_quantum(half, 1, RoundingMethod::HalfUp), Some(Money(1)));
    assert_eq!(round_rational_to_quantum(half, 1, RoundingMethod::HalfEven), Some(Money(0)));
    assert_eq!(round_rational_to_quantum(one_half, 1, RoundingMethod::HalfEven), Some(Money(2)));
    assert_eq!(round_rational_to_quantum(two_half, 1, RoundingMethod::HalfEven), Some(Money(2)));
    assert_eq!(round_rational_to_quantum(odd_under, 1, RoundingMethod::Floor), Some(Money(0)));
    assert_eq!(round_rational_to_quantum(odd_under, 1, RoundingMethod::Ceiling), Some(Money(1)));
    assert_eq!(round_rational_to_quantum(odd_over, 1, RoundingMethod::HalfUp), Some(Money(1)));
    assert_eq!(round_rational_to_quantum(odd_under, 1, RoundingMethod::HalfUp), Some(Money(0)));

    let fifty_paise = ExactRationalPaise::new(50, 1).unwrap();
    let hundred_fifty_paise = ExactRationalPaise::new(150, 1).unwrap();
    let two_fifty_paise = ExactRationalPaise::new(250, 1).unwrap();
    assert_eq!(
        round_rational_to_quantum(fifty_paise, 100, RoundingMethod::HalfUp),
        Some(Money(100))
    );
    assert_eq!(
        round_rational_to_quantum(fifty_paise, 100, RoundingMethod::HalfEven),
        Some(Money(0))
    );
    assert_eq!(
        round_rational_to_quantum(hundred_fifty_paise, 100, RoundingMethod::HalfEven),
        Some(Money(200))
    );
    assert_eq!(
        round_rational_to_quantum(two_fifty_paise, 100, RoundingMethod::HalfEven),
        Some(Money(200))
    );
    assert_eq!(
        round_rational_to_quantum(ExactRationalPaise::new(1, 1).unwrap(), 100, RoundingMethod::Ceiling),
        Some(Money(100))
    );
}

#[test]
fn multi_fill_accrual_preserves_exact_rationals_and_rounds_once() {
    let mut reg = ChargeRuleRegistry::new();
    let mut rule = synthetic_rule("SYNTH-ACCRUAL");
    rule.exact_rate = ExactRate {
        numerator: 1,
        denominator: 3,
    };
    rule.assessment_unit = AssessmentUnit::Order;
    rule.rounding_method = RoundingMethod::HalfUp;
    reg.register(rule);

    let mut q = base_query(d(2026, 6, 15));
    q.turnover = Some(Money(1));
    let batch = vec![q.clone(), q.clone(), q];
    // Each fill alone is 1/3 paisa (rounds to 0); accrued total is 3/3 = 1 paisa.
    assert_eq!(
        reg.evaluate_single(&batch[0]),
        ChargeEvaluationResult::Evaluated {
            rule_id: "SYNTH-ACCRUAL".to_owned(),
            charge_type: "EXCHANGE_TXN".to_owned(),
            assessment_unit: AssessmentUnit::Order,
            exact_unrounded: ExactRationalPaise {
                numerator: 1,
                denominator: 3,
            },
            rounded_paise: Money(0),
            rounding_quantum_paise: 1,
            rounding_method: RoundingMethod::HalfUp,
            source: "synthetic://test-fixture".to_owned(),
            source_sha256: SYNTHETIC_SHA.to_owned(),
        }
    );
    match reg.evaluate_accrual(&batch) {
        ChargeEvaluationResult::Evaluated {
            exact_unrounded,
            rounded_paise,
            ..
        } => {
            assert_eq!(
                exact_unrounded,
                ExactRationalPaise {
                    numerator: 1,
                    denominator: 1
                }
            );
            assert_eq!(rounded_paise, Money(1));
        }
        other => panic!("expected Evaluated, got {other:?}"),
    }

    // Mixing different rules in one accrual batch fails closed.
    let mut other_rule = synthetic_rule("SYNTH-OTHER");
    other_rule.effective_from = d(2027, 1, 1);
    other_rule.effective_to = None;
    reg.register(other_rule);
    let mixed = vec![base_query(d(2026, 6, 15)), base_query(d(2027, 2, 1))];
    assert_eq!(
        reg.evaluate_accrual(&mixed),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );
}

#[test]
fn all_bases_exclusions_sides_and_fail_closed_inputs() {
    let mut reg = ChargeRuleRegistry::new();

    let mut opt = synthetic_rule("SYNTH-OPT");
    opt.instrument_class = InstrumentClass::Options;
    opt.segment = ChargeSegment::EquityDerivatives;
    opt.basis = ChargeBasis::OptionPremiumPaise;
    opt.exact_rate = ExactRate {
        numerator: 1,
        denominator: 10,
    };
    reg.register(opt);

    let mut qty_rule = synthetic_rule("SYNTH-QTY");
    qty_rule.charge_type = "QTY_FEE".to_owned();
    qty_rule.basis = ChargeBasis::QuantityShares;
    qty_rule.exact_rate = ExactRate {
        numerator: 20,
        denominator: 1,
    };
    qty_rule.side = ChargeSideScope::SellOnly;
    reg.register(qty_rule);

    let mut flat_rule = synthetic_rule("SYNTH-FLAT");
    flat_rule.charge_type = "FLAT_FEE".to_owned();
    flat_rule.basis = ChargeBasis::FlatPerUnitPaise;
    flat_rule.exact_rate = ExactRate {
        numerator: 150,
        denominator: 1,
    };
    reg.register(flat_rule);

    // Option premium basis
    let mut opt_q = base_query(d(2026, 6, 15));
    opt_q.segment = ChargeSegment::EquityDerivatives;
    opt_q.instrument_class = InstrumentClass::Options;
    opt_q.turnover = None;
    opt_q.option_premium = Some(Money(5_000));
    match reg.evaluate_single(&opt_q) {
        ChargeEvaluationResult::Evaluated { rounded_paise, .. } => {
            assert_eq!(rounded_paise, Money(500));
        }
        other => panic!("expected 500 paise, got {other:?}"),
    }

    // Missing option_premium fails closed
    opt_q.option_premium = None;
    assert_eq!(
        reg.evaluate_single(&opt_q),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );

    // Quantity basis with SellOnly exclusion on Buy
    let mut qty_q = base_query(d(2026, 6, 15));
    qty_q.charge_type = "QTY_FEE".to_owned();
    qty_q.side = Side::Buy;
    assert_eq!(
        reg.evaluate_single(&qty_q),
        ChargeEvaluationResult::Excluded {
            rule_id: "SYNTH-QTY".to_owned(),
            matched_exclusion: "side_excluded".to_owned(),
        }
    );
    qty_q.side = Side::Sell;
    match reg.evaluate_single(&qty_q) {
        ChargeEvaluationResult::Evaluated { rounded_paise, .. } => {
            assert_eq!(rounded_paise, Money(200));
        }
        other => panic!("expected 200 paise, got {other:?}"),
    }

    // Explicit instrument group exclusion
    let mut excl_q = base_query(d(2026, 6, 15));
    excl_q.charge_type = "FLAT_FEE".to_owned();
    excl_q.instrument_groups = vec!["EXEMPT_GROUP".to_owned()];
    assert_eq!(
        reg.evaluate_single(&excl_q),
        ChargeEvaluationResult::Excluded {
            rule_id: "SYNTH-FLAT".to_owned(),
            matched_exclusion: "EXEMPT_GROUP".to_owned(),
        }
    );

    // Flat per unit basis & negative input / overflow rejection
    excl_q.instrument_groups.clear();
    excl_q.unit_count = Some(3);
    match reg.evaluate_single(&excl_q) {
        ChargeEvaluationResult::Evaluated { rounded_paise, .. } => {
            assert_eq!(rounded_paise, Money(450));
        }
        other => panic!("expected 450 paise, got {other:?}"),
    }
    excl_q.unit_count = Some(-1);
    assert_eq!(
        reg.evaluate_single(&excl_q),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );
    excl_q.unit_count = Some(i64::MAX);
    let mut overflow_rule = synthetic_rule("SYNTH-OVF");
    overflow_rule.charge_type = "OVF_FEE".to_owned();
    overflow_rule.basis = ChargeBasis::FlatPerUnitPaise;
    overflow_rule.exact_rate = ExactRate {
        numerator: i128::MAX,
        denominator: 1,
    };
    reg.register(overflow_rule);
    excl_q.charge_type = "OVF_FEE".to_owned();
    assert_eq!(
        reg.evaluate_single(&excl_q),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::ArithmeticOverflow)
    );
}

#[test]
fn legacy_5000600_oracle_remains_untouched() {
    let policy = FeePolicyVersion::LegacyShare20V1;
    let (buy_progress, buy_fee) = policy
        .preview_fill(Side::Buy, FeeProgress::default(), Price(10_000), Qty(10))
        .unwrap();
    let (sell_progress, sell_fee) = policy
        .preview_fill(Side::Sell, FeeProgress::default(), Price(10_100), Qty(10))
        .unwrap();
    let closing = Money(5_000_000)
        .checked_sub(buy_progress.turnover)
        .unwrap()
        .checked_sub(buy_fee.total().unwrap())
        .unwrap()
        .checked_add(sell_progress.turnover)
        .unwrap()
        .checked_sub(sell_fee.total().unwrap())
        .unwrap();
    assert_eq!(closing, Money(5_000_600));
}

#[test]
fn accrual_guards_mixed_exclusions_and_trade_unit_limit() {
    let mut reg = ChargeRuleRegistry::new();
    let mut sell_rule = synthetic_rule("SYNTH-DUP-ID");
    sell_rule.effective_from = d(2026, 1, 1);
    sell_rule.effective_to = Some(d(2026, 6, 30));
    sell_rule.side = ChargeSideScope::SellOnly;
    sell_rule.assessment_unit = AssessmentUnit::Order;
    sell_rule.exact_rate = ExactRate {
        numerator: 1,
        denominator: 10,
    };
    reg.register(sell_rule);

    // Same rule_id registered for a later non-overlapping period must NOT blend.
    let mut later_same_id = synthetic_rule("SYNTH-DUP-ID");
    later_same_id.effective_from = d(2026, 7, 1);
    later_same_id.effective_to = None;
    later_same_id.assessment_unit = AssessmentUnit::Order;
    reg.register(later_same_id);

    // Empty batch rejected.
    assert_eq!(
        reg.evaluate_accrual(&[]),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );

    // Mixed excluded + included queries under same rule instance accrue only included.
    let mut buy_q = base_query(d(2026, 6, 15));
    buy_q.side = Side::Buy;
    buy_q.turnover = Some(Money(50));
    let mut sell_q = base_query(d(2026, 6, 15));
    sell_q.side = Side::Sell;
    sell_q.turnover = Some(Money(50));
    match reg.evaluate_accrual(&[buy_q.clone(), sell_q.clone()]) {
        ChargeEvaluationResult::Evaluated {
            exact_unrounded,
            rounded_paise,
            ..
        } => {
            assert_eq!(
                exact_unrounded,
                ExactRationalPaise {
                    numerator: 5,
                    denominator: 1
                }
            );
            assert_eq!(rounded_paise, Money(5));
        }
        other => panic!("expected Evaluated(5), got {other:?}"),
    }

    // All-excluded multi-query batch returns Excluded.
    assert_eq!(
        reg.evaluate_accrual(&[buy_q.clone(), buy_q.clone()]),
        ChargeEvaluationResult::Excluded {
            rule_id: "SYNTH-DUP-ID".to_owned(),
            matched_exclusion: "side_excluded".to_owned(),
        }
    );

    // Negative field on an excluded query fails closed before short-circuiting to Excluded.
    let mut bad_excl = buy_q;
    bad_excl.turnover = Some(Money(-1));
    assert_eq!(
        reg.evaluate_single(&bad_excl),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );

    // Different trade dates or distinct rule instances sharing rule_id fail closed.
    let mut later_q = base_query(d(2026, 7, 1));
    later_q.side = Side::Sell;
    assert_eq!(
        reg.evaluate_accrual(&[sell_q.clone(), later_q]),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );

    // AssessmentUnit::Trade rejects multi-query accrual batches.
    let mut trade_reg = ChargeRuleRegistry::new();
    let mut trade_rule = synthetic_rule("SYNTH-TRADE-UNIT");
    trade_rule.assessment_unit = AssessmentUnit::Trade;
    trade_reg.register(trade_rule);
    assert_eq!(
        trade_reg.evaluate_accrual(&[base_query(d(2026, 6, 15)), base_query(d(2026, 6, 15))]),
        ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidInput)
    );
}

#[test]
fn validation_edge_cases_rational_safety_and_serde_roundtrip() {
    // Uppercase, 63-char, and 65-char SHA-256 digests fail closed (canonical lowercase required).
    for bad_sha in [
        SYNTHETIC_SHA.to_ascii_uppercase(),
        SYNTHETIC_SHA[..63].to_owned(),
        format!("{SYNTHETIC_SHA}0"),
    ] {
        let mut reg = ChargeRuleRegistry::new();
        let mut r = synthetic_rule("SYNTH-SHA-CASE");
        r.source_sha256 = bad_sha;
        reg.register(r);
        assert_eq!(
            reg.evaluate_single(&base_query(d(2026, 6, 15))),
            ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidProvenance)
        );
    }

    // Empty rule_id, charge_type, and negative exact_rate fail closed.
    for mutate in [
        (|r: &mut VersionedChargeRule| r.rule_id = "  ".to_owned()) as fn(&mut VersionedChargeRule),
        |r| r.exact_rate.numerator = -1,
    ] {
        let mut reg = ChargeRuleRegistry::new();
        let mut r = synthetic_rule("SYNTH-DEF");
        mutate(&mut r);
        reg.register(r);
        assert_eq!(
            reg.evaluate_single(&base_query(d(2026, 6, 15))),
            ChargeEvaluationResult::unverified(ChargeUnverifiedReason::InvalidRuleDefinition)
        );
    }

    // ExactRationalPaise and rounding safety edge cases.
    assert!(ExactRationalPaise::new(1, 0).is_none());
    assert!(ExactRationalPaise::new(1, -2).is_none());
    assert_eq!(
        ExactRationalPaise::new(i128::MIN, 2),
        Some(ExactRationalPaise {
            numerator: i128::MIN / 2,
            denominator: 1
        })
    );
    assert!(ExactRationalPaise {
        numerator: i128::MAX,
        denominator: 1
    }
    .checked_add(ExactRationalPaise {
        numerator: 1,
        denominator: 1
    })
    .is_none());
    assert!(round_rational_to_quantum(
        ExactRationalPaise {
            numerator: i128::from(i64::MAX) + 1,
            denominator: 1
        },
        1,
        RoundingMethod::Floor
    )
    .is_none());
    assert!(round_rational_to_quantum(
        ExactRationalPaise {
            numerator: -1,
            denominator: 1
        },
        1,
        RoundingMethod::Ceiling
    )
    .is_none());

    // Serde round-trip for ChargeEvaluationResult, VersionedChargeRule, and ChargeQuery.
    let rule = synthetic_rule("SYNTH-SERDE");
    let query = base_query(d(2026, 6, 15));
    let mut reg = ChargeRuleRegistry::new();
    reg.register(rule.clone());
    let eval = reg.evaluate_single(&query);

    let rule_rt: VersionedChargeRule =
        serde_json::from_str(&serde_json::to_string(&rule).unwrap()).unwrap();
    let query_rt: ChargeQuery =
        serde_json::from_str(&serde_json::to_string(&query).unwrap()).unwrap();
    let eval_rt: ChargeEvaluationResult =
        serde_json::from_str(&serde_json::to_string(&eval).unwrap()).unwrap();
    assert_eq!(rule_rt, rule);
    assert_eq!(query_rt, query);
    assert_eq!(eval_rt, eval);
}
