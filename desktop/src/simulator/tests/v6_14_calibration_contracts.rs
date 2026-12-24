use core_types::fees::FeePolicyVersion;
use core_types::{Money, Price, Qty, Side, TradingMode};
use simulator::calibration::{
    square_root_impact_centi_bps, CalibrationEngine, CalibrationError, CalibrationEvent,
    CalibrationOrder, CalibrationOrderKind, CalibrationProfile, CalibrationProfileId,
    CalibrationScenario, CalibrationStatus, FidelityTier, ObservationKind, QueueModel,
};
use simulator::EventClassification;
use std::collections::BTreeMap;

fn base_l2_scenario() -> CalibrationScenario {
    let mut initial_positions = BTreeMap::new();
    initial_positions.insert("INFY".to_string(), Qty(0));
    CalibrationScenario {
        scenario_id: "dr97-l2-cancel-fill-vector".to_string(),
        available_fidelity: FidelityTier::L2,
        claimed_fidelity: FidelityTier::L2,
        fee_policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
        sigma_daily_bps: 150,
        adv_qty: Qty(1_000_000),
        initial_cash: Money(50_000_000),
        initial_positions,
        decision_cutoff_ts_ns: None,
        trading_mode: TradingMode::OfflineResearch,
        orders: vec![CalibrationOrder {
            order_id: 1,
            submit_ts_ns: 1_000,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            qty: Qty(100),
            kind: CalibrationOrderKind::PassiveLimit {
                limit_price: Price(100_000),
                initial_queue_ahead: Qty(500),
            },
        }],
        events: vec![
            CalibrationEvent::L2CancelAtLevel {
                timestamp_ns: 2_000,
                symbol: "INFY".to_string(),
                side: Side::Buy,
                price: Price(100_000),
                cancel_qty: Qty(200),
            },
            CalibrationEvent::L2AggressorTrade {
                timestamp_ns: 3_000,
                symbol: "INFY".to_string(),
                aggressor_side: Side::Sell,
                price: Price(100_000),
                qty: Qty(400),
            },
        ],
    }
}

#[test]
fn identical_profile_and_seed_reproduce_identical_digest_and_fills() {
    let scenario = base_l2_scenario();
    let profile = CalibrationProfile::baseline();
    let r1 = CalibrationEngine::run(&profile, &scenario, 42).expect("run 1");
    let r2 = CalibrationEngine::run(&profile, &scenario, 42).expect("run 2");
    assert_eq!(r1.digest_hex, r2.digest_hex);
    assert_eq!(r1.fills, r2.fills);
    assert_eq!(r1.ending_cash, r2.ending_cash);
    assert_eq!(r1.ending_positions, r2.ending_positions);
    assert_eq!(r1.proof().classification(), "SIMULATION_ONLY");
}

#[test]
fn fidelity_boundaries_reject_passive_queue_on_ohlcv_and_l1_and_l3_claim_on_l2() {
    let mut s_ohlcv = base_l2_scenario();
    s_ohlcv.available_fidelity = FidelityTier::Ohlcv;
    s_ohlcv.claimed_fidelity = FidelityTier::Ohlcv;
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_ohlcv, 1),
        Err(CalibrationError::PassiveQueueRequiresL2 {
            queue_model: QueueModel::ProbQueueLinear,
            available: FidelityTier::Ohlcv,
        })
    );

    let mut s_l1 = base_l2_scenario();
    s_l1.available_fidelity = FidelityTier::L1;
    s_l1.claimed_fidelity = FidelityTier::L1;
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::conservative(), &s_l1, 1),
        Err(CalibrationError::PassiveQueueRequiresL2 {
            queue_model: QueueModel::RiskAdverse,
            available: FidelityTier::L1,
        })
    );

    let mut s_l3_claim = base_l2_scenario();
    s_l3_claim.available_fidelity = FidelityTier::L2;
    s_l3_claim.claimed_fidelity = FidelityTier::L3;
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_l3_claim, 1),
        Err(CalibrationError::InsufficientFidelity {
            claimed: FidelityTier::L3,
            available: FidelityTier::L2,
        })
    );
}

#[test]
fn l2_queue_cancellation_vector_risk_adverse_vs_prob_queue_linear() {
    let scenario = base_l2_scenario();

    let ra = CalibrationEngine::run(&CalibrationProfile::conservative(), &scenario, 7)
        .expect("risk adverse");
    assert_eq!(ra.queue_model, QueueModel::RiskAdverse);
    assert_eq!(ra.total_filled_qty, Qty(0));
    assert!(ra.fills.is_empty());
    assert_eq!(ra.remaining_by_order.get(&1), Some(&Qty(100)));

    let pq = CalibrationEngine::run(&CalibrationProfile::baseline(), &scenario, 7)
        .expect("prob queue linear");
    assert_eq!(pq.queue_model, QueueModel::ProbQueueLinear);
    assert_eq!(pq.total_filled_qty, Qty(66));
    assert_eq!(pq.fills.len(), 1);
    assert_eq!(pq.fills[0].fill_price, Price(100_000));
    assert_eq!(pq.fills[0].filled_qty, Qty(66));
    assert_eq!(pq.fills[0].remaining_qty, Qty(34));
    assert_eq!(pq.remaining_by_order.get(&1), Some(&Qty(34)));
}

#[test]
fn square_root_impact_profiles_match_controlled_monotonic_relationship_without_double_counting() {
    // DR97 large-cap vector: 0.1% ADV (1,000 / 1,000,000), sigma = 150 bps.
    let lc_base = square_root_impact_centi_bps(5, 150, Qty(1_000), Qty(1_000_000)).unwrap();
    let lc_cons = square_root_impact_centi_bps(8, 150, Qty(1_000), Qty(1_000_000)).unwrap();
    let lc_strs = square_root_impact_centi_bps(15, 150, Qty(1_000), Qty(1_000_000)).unwrap();
    assert_eq!(lc_base, 237); // ~2.37 bps
    assert_eq!(lc_cons, 379); // ~3.79 bps
    assert_eq!(lc_strs, 712); // ~7.12 bps
    assert!(lc_base < lc_cons && lc_cons < lc_strs);

    // DR97 mid-cap vector: 2.0% ADV (20,000 / 1,000,000), sigma = 250 bps.
    let mc_base = square_root_impact_centi_bps(5, 250, Qty(20_000), Qty(1_000_000)).unwrap();
    let mc_cons = square_root_impact_centi_bps(8, 250, Qty(20_000), Qty(1_000_000)).unwrap();
    let mc_strs = square_root_impact_centi_bps(15, 250, Qty(20_000), Qty(1_000_000)).unwrap();
    assert_eq!(mc_base, 1768); // ~17.68 bps
    assert_eq!(mc_cons, 2828); // ~28.28 bps
    assert_eq!(mc_strs, 5303); // ~53.03 bps
    assert!(mc_base < mc_cons && mc_cons < mc_strs);

    // Verify L1 aggressive fills do NOT double-count spread fallback on top of observed ask.
    let l1_scenario = CalibrationScenario {
        scenario_id: "l1-no-double-count".to_string(),
        available_fidelity: FidelityTier::L1,
        claimed_fidelity: FidelityTier::L1,
        fee_policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
        sigma_daily_bps: 150,
        adv_qty: Qty(1_000_000),
        initial_cash: Money(200_000_000),
        initial_positions: BTreeMap::new(),
        decision_cutoff_ts_ns: None,
        trading_mode: TradingMode::HistoricalReplay,
        orders: vec![CalibrationOrder {
            order_id: 10,
            submit_ts_ns: 0,
            symbol: "TCS".to_string(),
            side: Side::Buy,
            qty: Qty(1_000),
            kind: CalibrationOrderKind::AggressiveMarket,
        }],
        events: vec![CalibrationEvent::L1Quote {
            timestamp_ns: 1_000_000_000,
            symbol: "TCS".to_string(),
            bid_price: Price(100_000),
            bid_qty: Qty(5_000),
            ask_price: Price(100_050),
            ask_qty: Qty(5_000),
        }],
    };
    let mut agg_base = CalibrationProfile::baseline();
    agg_base.queue_model = QueueModel::NoneAggressiveOnly;
    let res = CalibrationEngine::run(&agg_base, &l1_scenario, 1).expect("l1 run");
    assert_eq!(res.spread_fallback_count, 0);
    assert!(!res.fills[0].spread_fallback_applied);
    assert_eq!(res.fills[0].impact_centi_bps, 237);
    // 100_050 * (1 + 237 / 1_000_000) = 100_073.71 -> 100_074 paise (no extra 5 bps fallback spread!).
    assert_eq!(res.fills[0].fill_price, Price(100_074));
}

#[test]
fn overnight_gap_stop_loss_fills_at_post_gap_price_never_trigger_price() {
    let mut initial_positions = BTreeMap::new();
    initial_positions.insert("RELIANCE".to_string(), Qty(100));
    let scenario = CalibrationScenario {
        scenario_id: "dr97-overnight-gap-stop".to_string(),
        available_fidelity: FidelityTier::L2,
        claimed_fidelity: FidelityTier::L2,
        fee_policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
        sigma_daily_bps: 180,
        adv_qty: Qty(1_000_000),
        initial_cash: Money(0),
        initial_positions,
        decision_cutoff_ts_ns: None,
        trading_mode: TradingMode::HistoricalReplay,
        orders: vec![CalibrationOrder {
            order_id: 99,
            submit_ts_ns: 1_000,
            symbol: "RELIANCE".to_string(),
            side: Side::Sell,
            qty: Qty(100),
            kind: CalibrationOrderKind::StopLoss {
                trigger_price: Price(95_000),
            },
        }],
        events: vec![CalibrationEvent::OvernightGap {
            timestamp_ns: 5_000,
            symbol: "RELIANCE".to_string(),
            post_gap_price: Price(90_000),
            available_qty: Qty(500),
        }],
    };

    let base = CalibrationEngine::run(&CalibrationProfile::baseline(), &scenario, 1).unwrap();
    assert_eq!(base.fills[0].fill_price, Price(90_000));
    assert!(base.fills[0].fill_price.0 < 95_000);

    let cons = CalibrationEngine::run(&CalibrationProfile::conservative(), &scenario, 1).unwrap();
    assert!(cons.fills[0].fill_price.0 < 90_000);

    let strs = CalibrationEngine::run(&CalibrationProfile::stressed(), &scenario, 1).unwrap();
    assert!(strs.fills[0].fill_price.0 < cons.fills[0].fill_price.0);
}

#[test]
fn insufficient_depth_prevents_phantom_liquidity_and_enforces_non_negative_inventory_and_cash() {
    // 1. Insufficient depth caps fill strictly at available_qty.
    let s_depth = CalibrationScenario {
        scenario_id: "depth-cap".to_string(),
        available_fidelity: FidelityTier::Ohlcv,
        claimed_fidelity: FidelityTier::Ohlcv,
        fee_policy: FeePolicyVersion::LegacyShare20V1,
        sigma_daily_bps: 100,
        adv_qty: Qty(1_000_000),
        initial_cash: Money(50_000_000),
        initial_positions: BTreeMap::new(),
        decision_cutoff_ts_ns: None,
        trading_mode: TradingMode::OfflineResearch,
        orders: vec![CalibrationOrder {
            order_id: 1,
            submit_ts_ns: 0,
            symbol: "HDFC".to_string(),
            side: Side::Buy,
            qty: Qty(100),
            kind: CalibrationOrderKind::AggressiveMarket,
        }],
        events: vec![CalibrationEvent::OhlcvBar {
            timestamp_ns: 1_000_000_000,
            symbol: "HDFC".to_string(),
            close_price: Price(10_000),
            available_qty: Qty(40),
        }],
    };
    let mut agg_only = CalibrationProfile::baseline();
    agg_only.queue_model = QueueModel::NoneAggressiveOnly;
    let r = CalibrationEngine::run(&agg_only, &s_depth, 1).unwrap();
    assert_eq!(r.total_filled_qty, Qty(40));
    assert_eq!(r.remaining_by_order.get(&1), Some(&Qty(60)));
    assert_eq!(r.ending_positions.get("HDFC"), Some(&Qty(40)));

    // 2. Insufficient cash rejects fail-closed.
    let mut s_low_cash = s_depth.clone();
    s_low_cash.initial_cash = Money(100);
    assert!(matches!(
        CalibrationEngine::run(&agg_only, &s_low_cash, 1),
        Err(CalibrationError::InsufficientCash { .. })
    ));

    // 3. Selling more than owned inventory rejects fail-closed.
    let mut s_short = s_depth;
    s_short.orders[0].side = Side::Sell;
    assert!(matches!(
        CalibrationEngine::run(&agg_only, &s_short, 1),
        Err(CalibrationError::NegativeInventory { .. })
    ));
}

#[test]
fn fee_integration_uses_core_types_nse_intraday_and_legacy_policies_exactly() {
    let mut s_nse = base_l2_scenario();
    s_nse.fee_policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
    let r_nse = CalibrationEngine::run(&CalibrationProfile::baseline(), &s_nse, 7).unwrap();
    // 66 shares @ 100_000 paise = 6_600_000 paise turnover (Buy).
    // brokerage = 2000 (capped), exchange = 203, sebi = 7, stt = 0, stamp = 198, gst = 396 -> 2804; verified via core-types directly.
    let expected_nse = FeePolicyVersion::NseCashIntradayEstimate2026V1
        .preview_fill(
            Side::Buy,
            core_types::fees::FeeProgress::default(),
            Price(100_000),
            Qty(66),
        )
        .unwrap()
        .1
        .total()
        .unwrap();
    assert_eq!(r_nse.total_fees, expected_nse);

    let mut s_legacy = base_l2_scenario();
    s_legacy.fee_policy = FeePolicyVersion::LegacyShare20V1;
    let r_legacy = CalibrationEngine::run(&CalibrationProfile::baseline(), &s_legacy, 7).unwrap();
    assert_eq!(r_legacy.total_fees, Money(66 * 20));
}

#[test]
fn future_timestamp_leakage_and_crossed_quotes_rejected_fail_closed() {
    // 1. Future event beyond decision cutoff.
    let mut s_future = base_l2_scenario();
    s_future.decision_cutoff_ts_ns = Some(2_500);
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_future, 1),
        Err(CalibrationError::LookAheadViolation {
            event_ts_ns: 3_000,
            cutoff_ts_ns: 2_500,
        })
    );

    // 2. Non-monotonic timestamp regression.
    let mut s_reg = base_l2_scenario();
    s_reg.events.swap(0, 1);
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_reg, 1),
        Err(CalibrationError::TimestampRegression {
            previous_ns: 3_000,
            current_ns: 2_000,
        })
    );

    // 3. Crossed L1 quote.
    let mut s_crossed = base_l2_scenario();
    s_crossed.events = vec![CalibrationEvent::L1Quote {
        timestamp_ns: 2_000,
        symbol: "INFY".to_string(),
        bid_price: Price(100_100),
        bid_qty: Qty(100),
        ask_price: Price(100_000),
        ask_qty: Qty(100),
    }];
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_crossed, 1),
        Err(CalibrationError::CrossedQuote {
            symbol: "INFY".to_string(),
            bid_paise: 100_100,
            ask_paise: 100_000,
            timestamp_ns: 2_000,
        })
    );
}

#[test]
fn three_profile_comparison_report_labels_uncalibrated_and_is_simulation_only() {
    let scenario = base_l2_scenario();
    let report = CalibrationEngine::compare_profiles(&scenario, 20261223).expect("compare report");
    assert_eq!(report.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(report.calibration_status, CalibrationStatus::Uncalibrated);
    assert_eq!(report.observation_kind, ObservationKind::Estimated);
    assert_eq!(report.proof().classification(), "SIMULATION_ONLY");
    assert!(!report.trading_mode.allows_live_order_submission());
    assert_eq!(report.results.len(), 3);
    assert_eq!(report.results[0].profile_id, CalibrationProfileId::Baseline);
    assert_eq!(
        report.results[1].profile_id,
        CalibrationProfileId::Conservative
    );
    assert_eq!(report.results[2].profile_id, CalibrationProfileId::Stressed);
    assert_eq!(report.results[0].total_filled_qty, Qty(66));
    assert_eq!(report.results[1].total_filled_qty, Qty(0));
    assert_eq!(report.results[2].total_filled_qty, Qty(0));

    let json = report.to_json_string();
    assert!(json.contains("\"classification\":\"SIMULATION_ONLY\""));
    assert!(json.contains("\"calibration_status\":\"UNCALIBRATED\""));
    assert!(json.contains("\"profile_id\":\"BASELINE\""));
    assert!(json.contains("\"profile_id\":\"CONSERVATIVE\""));
    assert!(json.contains("\"profile_id\":\"STRESSED\""));
    assert!(json.contains("\"ending_positions\":{"));
    assert!(json.contains("\"remaining_by_order\":{"));
    println!("V6_14_CALIBRATION_REPORT_JSON={json}");
}

#[test]
fn event_fidelity_negative_positions_and_multi_order_queue_exhaustion_enforced() {
    // (a) L2 event inside an OHLCV scenario must fail closed even with NoneAggressiveOnly.
    let mut s_mismatch = base_l2_scenario();
    s_mismatch.available_fidelity = FidelityTier::Ohlcv;
    s_mismatch.claimed_fidelity = FidelityTier::Ohlcv;
    let mut agg_only = CalibrationProfile::baseline();
    agg_only.queue_model = QueueModel::NoneAggressiveOnly;
    assert_eq!(
        CalibrationEngine::run(&agg_only, &s_mismatch, 1),
        Err(CalibrationError::InsufficientFidelity {
            claimed: FidelityTier::L2,
            available: FidelityTier::Ohlcv,
        })
    );

    // (b) Negative initial_positions must fail closed.
    let mut s_neg_pos = base_l2_scenario();
    s_neg_pos.initial_positions.insert("INFY".to_string(), Qty(-5));
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_neg_pos, 1),
        Err(CalibrationError::InvalidQty(-5))
    );

    // (c) Halted and LiveExecutionLocked modes must fail closed.
    let mut s_halted = base_l2_scenario();
    s_halted.trading_mode = TradingMode::Halted;
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_halted, 1),
        Err(CalibrationError::SimulationForbidden(TradingMode::Halted))
    );
    let mut s_locked = base_l2_scenario();
    s_locked.trading_mode = TradingMode::LiveExecutionLocked;
    assert_eq!(
        CalibrationEngine::run(&CalibrationProfile::baseline(), &s_locked, 1),
        Err(CalibrationError::SimulationForbidden(
            TradingMode::LiveExecutionLocked
        ))
    );

    // (d) Over-cancellation in ProbQueueLinear must clamp queue_ahead at 0 (no phantom liquidity).
    let mut s_overcancel = base_l2_scenario();
    s_overcancel.events = vec![
        CalibrationEvent::L2CancelAtLevel {
            timestamp_ns: 2_000,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            price: Price(100_000),
            cancel_qty: Qty(999_999),
        },
        CalibrationEvent::L2AggressorTrade {
            timestamp_ns: 3_000,
            symbol: "INFY".to_string(),
            aggressor_side: Side::Sell,
            price: Price(100_000),
            qty: Qty(10),
        },
    ];
    let r_oc = CalibrationEngine::run(&CalibrationProfile::baseline(), &s_overcancel, 1)
        .expect("overcancel run");
    assert_eq!(r_oc.total_filled_qty, Qty(10));
    assert_eq!(r_oc.remaining_by_order.get(&1), Some(&Qty(90)));

    // (e) Multi-order L2 aggressor sorted by (submit_ts_ns, initial_queue_ahead, order_id)
    // must consume queue_ahead of front order before reaching rear order.
    let mut s_multi = base_l2_scenario();
    s_multi.orders = vec![
        CalibrationOrder {
            order_id: 1,
            submit_ts_ns: 1_000,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            qty: Qty(50),
            kind: CalibrationOrderKind::PassiveLimit {
                limit_price: Price(100_000),
                initial_queue_ahead: Qty(300),
            },
        },
        CalibrationOrder {
            order_id: 2,
            submit_ts_ns: 1_000,
            symbol: "INFY".to_string(),
            side: Side::Buy,
            qty: Qty(50),
            kind: CalibrationOrderKind::PassiveLimit {
                limit_price: Price(100_000),
                initial_queue_ahead: Qty(100),
            },
        },
    ];
    s_multi.events = vec![CalibrationEvent::L2AggressorTrade {
        timestamp_ns: 2_000,
        symbol: "INFY".to_string(),
        aggressor_side: Side::Sell,
        price: Price(100_000),
        qty: Qty(120),
    }];
    let res = CalibrationEngine::run(&CalibrationProfile::conservative(), &s_multi, 1)
        .expect("multi-order run");
    // Sorted front order is order 2 (queue_ahead=100): consumes 100 ahead + 20 fill (remaining 30).
    // Remaining aggressor is 0, so order 1 (queue_ahead=300) gets 0 fills.
    assert_eq!(res.fills.len(), 1);
    assert_eq!(res.fills[0].order_id, 2);
    assert_eq!(res.fills[0].filled_qty, Qty(20));
    assert_eq!(res.remaining_by_order.get(&2), Some(&Qty(30)));
    assert_eq!(res.remaining_by_order.get(&1), Some(&Qty(50)));
}
