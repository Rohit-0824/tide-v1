//! V6-13 end-to-end deterministic replay & financial acceptance suite.
//! Covers Scenario A/B inventory conservation & restart recovery, legacy &
//! NSE intraday fee-drag cash oracles, invalid order bounds (incl. PR #26
//! `Market` + `Some(price)` rejection), late fills, and cohort causality /
//! determinism / idempotency.

use core_types::fees::{
    AssessmentUnit, ChargeBasis, ChargeExchange, ChargeRuleRegistry, ChargeSegment, ChargeSideScope,
    ExactRate, FeeEvidenceLabel, FeePolicyVersion, FeeResolutionContext, InstrumentClass,
    RoundingMethod, VersionedChargeRule,
};
use core_types::market_rules::{
    admit_order_for_session, CasEligibility, ExchangeCalendar, IstTimeSeconds,
    OrderAdmissionDecision, OrderAdmissionRejection, RuleOrderType, TickRuleInput,
};
use core_types::rules::EffectiveDate;
use core_types::{Money, PaperOnlyProof, Price, Qty, Side, TradingMode};
use market_data::{
    DepthLevel, InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot,
    SourceClass, SourceEvent, StreamId,
};
use oms::{OmsError, OrderManager, OrderState, ReplayCohortInput};
use risk_engine::{
    MarketDataSnapshot, OrderIntent, OrderSide, PendingBuyExposure, RejectionReason, RiskConfig,
    RiskDecision, RiskEngine, SessionStatus, ValidatedMtmEvidence,
};
use simulator::broker::{
    BrokerAuthContract, BrokerError, BrokerOrderRequest, BrokerOrderType, BrokerPort,
    MockBrokerServer, MockOrderBehavior,
};
use simulator::{EventClassification, ExecutionEvent};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn tmp_db(tag: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-13-oms-{tag}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.sqlite")
}

fn cleanup_db(path: &PathBuf) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

fn risk_config(capital: Money, session_id: u64) -> RiskConfig {
    RiskConfig {
        max_capital: capital,
        max_order_size: capital,
        max_position_exposure: capital,
        max_daily_loss: capital,
        max_drawdown: capital,
        max_mtm_drawdown: capital,
        max_mark_age_ms: 10_000,
        stale_data_threshold_ms: 5_000,
        max_order_rate_per_sec: 1_000,
        live_trading_enabled: false,
        session_id: u128::from(session_id),
    }
}

fn norm(symbol: &str, bid: i64, ask: i64, ts_ms: u64) -> (Normalizer, Vec<(String, String)>) {
    let mut n = Normalizer::new(MarketDataConfig::default());
    let ev = SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new("s1").unwrap(),
        instrument_id: InstrumentId::new(symbol).unwrap(),
        source_class: SourceClass::Synthetic,
        sequence: Some(1),
        source_time_ms: ts_ms,
        bids: vec![PriceLevelInput {
            price_paise: bid,
            qty_shares: 10_000,
        }],
        asks: vec![PriceLevelInput {
            price_paise: ask,
            qty_shares: 10_000,
        }],
        last_trade: None,
    });
    n.normalize(ev, ts_ms).unwrap();
    (n, vec![("s1".to_string(), symbol.to_string())])
}

fn seed_long(
    oms: &mut OrderManager,
    key: &str,
    symbol: &str,
    price: Price,
    qty: Qty,
    n: &Normalizer,
    b: &[(String, String)],
    ts_ns: u64,
    ts_ms: u64,
) {
    let buy_id = oms
        .submit_order_validated(
            key,
            symbol.to_string(),
            Side::Buy,
            price,
            qty,
            ts_ns,
            n,
            b,
            ts_ms,
        )
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: buy_id,
            symbol: symbol.to_string(),
            side: Side::Buy,
            price,
            qty,
            cumulative_qty: qty,
            timestamp_ns: ts_ns + 1,
        }],
        ts_ns + 1,
    )
    .unwrap();
}

fn assert_inventory(oms: &OrderManager, symbol: &str, confirmed: i64, reserved: i64, available: i64) {
    let held = oms.ledger().held_quantity(symbol);
    let sellable = oms.sellable_quantity(symbol);
    assert_eq!(held, Qty(confirmed), "confirmed mismatch for {symbol}");
    assert_eq!(sellable, Qty(available), "available mismatch for {symbol}");
    assert_eq!(
        held.0 - sellable.0,
        reserved,
        "reserved mismatch for {symbol}"
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CanonicalDigest {
    cash: Money,
    realized_pnl: Money,
    total_reserved: Money,
    held_reliance: Qty,
    sellable_reliance: Qty,
    persisted_fill_count: usize,
    orders: Vec<(u64, OrderState, Qty, Money)>,
}

fn snapshot_digest(oms: &OrderManager, symbol: &str) -> CanonicalDigest {
    let persisted_fill_count = oms
        .journal()
        .map(|j| j.load_fills().unwrap().len())
        .unwrap_or(0);
    CanonicalDigest {
        cash: oms.ledger().cash_balance,
        realized_pnl: oms.ledger().realized_pnl,
        total_reserved: oms.total_reserved(),
        held_reliance: oms.ledger().held_quantity(symbol),
        sellable_reliance: oms.sellable_quantity(symbol),
        persisted_fill_count,
        orders: oms
            .orders_sorted()
            .into_iter()
            .map(|o| (o.order_id, o.state, o.filled_qty, o.reserved_capital))
            .collect(),
    }
}

/// Scenario A: 100/0/100 -> reserve 40 (100/40/60) -> reject competing 61
/// -> E1 fill 15 (85/25/60) -> ambiguous timeout (85/25/60)
/// -> restart/recovery (85/25/60, persisted execution IDs verified, dup E1 no-op)
/// -> E2 fill 25 (60/0/60, Filled) -> dup E2 ignored (60/0/60).
#[test]
fn scenario_a_sell_reservation_partial_fill_timeout_restart_completion_and_dup_e2() {
    let db = tmp_db("scenario-a");
    let start = Money(5_000_000);
    let cfg = risk_config(start, 1301);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let o1;
    let e1_fill_id;
    {
        let mut oms =
            OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 1301, 7001, start, 1)
                .unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);

        seed_long(&mut oms, "seed-a", "RELIANCE", Price(100_00), Qty(100), &n, &b, 1, 1_000);
        assert_inventory(&oms, "RELIANCE", 100, 0, 100);

        o1 = oms
            .submit_order_validated("o1-sell-40", "RELIANCE".into(), Side::Sell, Price(100_00), Qty(40), 10, &n, &b, 1_000)
            .unwrap();
        assert_inventory(&oms, "RELIANCE", 100, 40, 60);

        // Competing sell 61 exceeds available 60 -> rejected without mutating inventory.
        let err = oms
            .submit_order_validated("o2-sell-61", "RELIANCE".into(), Side::Sell, Price(100_00), Qty(61), 11, &n, &b, 1_000)
            .unwrap_err();
        assert!(matches!(err, OmsError::InsufficientHoldings(_, _, Qty(61), Qty(60))));
        assert_inventory(&oms, "RELIANCE", 100, 40, 60);

        // Partial fill E1 for 15 shares.
        oms.process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(100_00),
                qty: Qty(15),
                cumulative_qty: Qty(15),
                timestamp_ns: 12,
            }],
            12,
        )
        .unwrap();
        assert_inventory(&oms, "RELIANCE", 85, 25, 60);
        assert_eq!(oms.get_order(o1).unwrap().state, OrderState::PartiallyFilled);

        // Companion standalone BrokerPort timeout/reconciliation contract:
        // BrokerPort is not yet wired into OrderManager production paths; verify
        // timeout returns BrokerError::Timeout without fabricating fills while
        // the OMS order independently stays unresolved at 85/25/60.
        let auth = BrokerAuthContract {
            provider_id: "mock-v6-13".into(),
            session_expiry_ms: 100_000,
            static_ip_verified: true,
            two_factor_verified: true,
        };
        let mut broker = MockBrokerServer::new(auth, 10, 10);
        broker.connect(1_000).unwrap();
        broker.script_order("o1-timeout", MockOrderBehavior::TimeoutAfterAccept);
        let timeout_err = broker
            .submit_order(
                BrokerOrderRequest {
                    client_order_id: "o1-timeout".into(),
                    symbol: "RELIANCE".into(),
                    side: Side::Sell,
                    order_type: BrokerOrderType::Limit,
                    limit_price: Some(Price(100_00)),
                    qty: Qty(25),
                    mode: TradingMode::HistoricalReplay,
                },
                PaperOnlyProof::simulation_only(),
                1_100,
            )
            .unwrap_err();
        assert_eq!(timeout_err, BrokerError::Timeout("o1-timeout".into()));
        let broker_reconcile = broker.reconcile(1_200).unwrap();
        assert!(broker_reconcile.fills.is_empty());
        assert_inventory(&oms, "RELIANCE", 85, 25, 60);
        assert_eq!(oms.get_order(o1).unwrap().state, OrderState::PartiallyFilled);

        let fills = oms.journal().unwrap().load_fills().unwrap();
        let o1_fills: Vec<_> = fills.iter().filter(|f| f.order_id == o1).collect();
        assert_eq!(o1_fills.len(), 1);
        e1_fill_id = o1_fills[0].id;
    }

    // Actual restart/reopen recovery from temp SQLite DB.
    let mut recovered = OrderManager::recover(cfg, db.clone(), 1301, 7001, 20).unwrap();
    assert_inventory(&recovered, "RELIANCE", 85, 25, 60);
    assert_eq!(recovered.get_order(o1).unwrap().state, OrderState::PartiallyFilled);
    assert_eq!(recovered.get_order(o1).unwrap().filled_qty, Qty(15));
    let rec_fills = recovered.journal().unwrap().load_fills().unwrap();
    assert!(rec_fills.iter().any(|f| f.id == e1_fill_id && f.order_id == o1));

    // Re-applying E1 after restart is a strict no-op (zero cash, inventory, or fill-count drift).
    let cash_before_dup_e1 = recovered.ledger().cash_balance;
    let fill_count_before_dup_e1 = recovered.journal().unwrap().load_fills().unwrap().len();
    recovered
        .process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(100_00),
                qty: Qty(15),
                cumulative_qty: Qty(15),
                timestamp_ns: 21,
            }],
            21,
        )
        .unwrap();
    assert_inventory(&recovered, "RELIANCE", 85, 25, 60);
    assert_eq!(recovered.ledger().cash_balance, cash_before_dup_e1);
    assert_eq!(
        recovered.journal().unwrap().load_fills().unwrap().len(),
        fill_count_before_dup_e1
    );

    // Apply E2 for remaining 25 shares (cumulative 40) -> 60/0/60, Filled.
    recovered
        .process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(100_00),
                qty: Qty(25),
                cumulative_qty: Qty(40),
                timestamp_ns: 22,
            }],
            22,
        )
        .unwrap();
    assert_inventory(&recovered, "RELIANCE", 60, 0, 60);
    assert_eq!(recovered.get_order(o1).unwrap().state, OrderState::Filled);
    let cash_after_e2 = recovered.ledger().cash_balance;
    let fill_count_after_e2 = recovered.journal().unwrap().load_fills().unwrap().len();

    // Duplicate E2 ignored idempotently: zero cash, inventory, or journal mutation.
    recovered
        .process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(100_00),
                qty: Qty(25),
                cumulative_qty: Qty(40),
                timestamp_ns: 23,
            }],
            23,
        )
        .unwrap();
    assert_inventory(&recovered, "RELIANCE", 60, 0, 60);
    assert_eq!(recovered.ledger().cash_balance, cash_after_e2);
    assert_eq!(
        recovered.journal().unwrap().load_fills().unwrap().len(),
        fill_count_after_e2
    );

    drop(recovered);
    cleanup_db(&db);
}

/// Scenario B (separate clean DB fixture): recover 85/25/60 -> cancel remaining 25
/// -> 85/0/85 Canceled -> duplicate cancel rejected with TerminalOrder and zero drift.
#[test]
fn scenario_b_restart_recovery_authoritative_cancel_and_dup_cancel_idempotency() {
    let db = tmp_db("scenario-b");
    let start = Money(5_000_000);
    let cfg = risk_config(start, 1302);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let o1;
    {
        let mut oms =
            OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 1302, 7002, start, 1)
                .unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);

        seed_long(&mut oms, "seed-b", "RELIANCE", Price(100_00), Qty(100), &n, &b, 1, 1_000);
        o1 = oms
            .submit_order_validated("o1-cancel-40", "RELIANCE".into(), Side::Sell, Price(100_00), Qty(40), 10, &n, &b, 1_000)
            .unwrap();
        oms.process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(100_00),
                qty: Qty(15),
                cumulative_qty: Qty(15),
                timestamp_ns: 11,
            }],
            11,
        )
        .unwrap();
        assert_inventory(&oms, "RELIANCE", 85, 25, 60);
    }

    let mut recovered = OrderManager::recover(cfg, db.clone(), 1302, 7002, 20).unwrap();
    assert_inventory(&recovered, "RELIANCE", 85, 25, 60);

    // Authoritative cancel releases the 25-share reservation.
    recovered.cancel_order(o1, 21).unwrap();
    assert_inventory(&recovered, "RELIANCE", 85, 0, 85);
    assert_eq!(recovered.get_order(o1).unwrap().state, OrderState::Canceled);
    let cash_after_cancel = recovered.ledger().cash_balance;

    // Duplicate cancel confirmation (both CancelAck event and cancel_order) fails closed.
    let dup_ack = recovered
        .process_simulation_events(
            &[ExecutionEvent::CancelAck {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                timestamp_ns: 22,
            }],
            22,
        )
        .unwrap_err();
    assert!(matches!(dup_ack, OmsError::TerminalOrder(id) if id == o1));
    let dup_cancel = recovered.cancel_order(o1, 23).unwrap_err();
    assert!(matches!(dup_cancel, OmsError::TerminalOrder(id) if id == o1));

    assert_inventory(&recovered, "RELIANCE", 85, 0, 85);
    assert_eq!(recovered.ledger().cash_balance, cash_after_cancel);

    drop(recovered);
    cleanup_db(&db);
}

#[test]
fn bound_paper_fee_admission_reserves_and_recovers_immutable_model() {
    let db = tmp_db("bound-fee-admission");
    let start = Money(5_000_000);
    let config = risk_config(start, 1310);
    let mut oms = OrderManager::new_with_account(config.clone(), Some(db.clone()), 1310, 7010, start, 1).unwrap();
    let trade_date = EffectiveDate::new(2026, 1, 1).unwrap();
    let mut registry = ChargeRuleRegistry::new();
    registry.register(VersionedChargeRule {
        rule_id: "fixture-turnover-fee".into(), charge_type: "BROKERAGE".into(),
        exchange: ChargeExchange::Nse, segment: ChargeSegment::EquityCash,
        instrument_class: InstrumentClass::EquityIntraday, side: ChargeSideScope::BothSides,
        effective_from: trade_date, effective_to: None, basis: ChargeBasis::TurnoverPaise,
        exact_rate: ExactRate { numerator: 1, denominator: 1_000 }, exclusions: Vec::new(),
        assessment_unit: AssessmentUnit::Order, rounding_quantum_paise: 1,
        rounding_method: RoundingMethod::HalfUp, source: "synthetic-fee-admission-test".into(),
        source_sha256: "a".repeat(64), verified: true,
    });
    let context = FeeResolutionContext {
        exchange: ChargeExchange::Nse, segment: ChargeSegment::EquityCash,
        instrument_class: InstrumentClass::EquityIntraday, side: Side::Buy, trade_date,
        instrument_groups: Vec::new(), required_charge_types: vec!["BROKERAGE".into()],
        source_sha256: "b".repeat(64), evidence_label: FeeEvidenceLabel::SyntheticTestOnly,
    };
    let expected_model = registry.resolve_bound_fee_model(&context).unwrap();
    assert!(!expected_model.is_statutory_ready());
    assert_eq!(expected_model.buy_reservation(Price(10_000), Qty(10)), Some(Money(100_100)));
    oms.set_validated_fee_policy(FeePolicyVersion::BoundRulesV1);
    oms.set_session_status(SessionStatus::Open);
    let (normalizer, bindings) = norm("TCS", 9_999, 10_001, 1_000);

    assert!(matches!(oms.submit_order_validated(
        "bound-buy", "TCS".into(), Side::Buy, Price(10_000), Qty(10),
        1_000_000_000, &normalizer, &bindings, 1_000,
    ), Err(OmsError::FeeModelUnverified)));
    assert_eq!(oms.order_count(), 0);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.ledger().cash_balance, start);

    oms.set_charge_rule_registry(registry.clone());
    oms.set_fee_resolution_context(context.clone());
    let order_id = oms.submit_order_validated(
        "bound-buy", "TCS".into(), Side::Buy, Price(10_000), Qty(10),
        1_000_000_000, &normalizer, &bindings, 1_000,
    ).expect("validated admission must resolve and bind the supplied charge model");
    assert_eq!(oms.total_reserved(), Money(100_100));
    assert_eq!(oms.get_order(order_id).unwrap().bound_fee_model.as_ref(), Some(&expected_model));

    // A registry change applies to future admission, including after restart.
    oms.set_charge_rule_registry(ChargeRuleRegistry::new());
    let duplicate = oms.submit_order_validated(
        "bound-buy", "TCS".into(), Side::Buy, Price(10_000), Qty(10),
        1_000_000_000, &normalizer, &bindings, 1_000,
    ).unwrap();
    assert_eq!(duplicate, order_id);
    assert!(matches!(oms.submit_order_validated(
        "new-buy", "TCS".into(), Side::Buy, Price(10_000), Qty(1),
        1_000_000_000, &normalizer, &bindings, 1_000,
    ), Err(OmsError::FeeModelUnverified)));
    assert_eq!(oms.order_count(), 1);

    let fill = |price, quantity, cumulative, timestamp_ns| ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id, symbol: "TCS".into(), side: Side::Buy, price: Price(price),
        qty: Qty(quantity), cumulative_qty: Qty(cumulative), timestamp_ns,
    };
    assert!(matches!(
        oms.process_simulation_events(&[fill(10_001, 4, 4, 1_001_000_000)], 1_001_000_000),
        Err(OmsError::IllegalStateTransition(id, _, detail)) if id == order_id && detail == "fill outside order limit"
    ));
    assert_eq!(oms.ledger().cash_balance, start);
    assert_eq!(oms.total_reserved(), Money(100_100));
    oms.process_simulation_events(&[fill(10_000, 4, 4, 1_001_000_000)], 1_001_000_000).unwrap();
    assert_eq!(oms.ledger().cash_balance, Money(4_959_960));
    assert_eq!(oms.total_reserved(), Money(60_060));
    drop(oms);

    let mut recovered = OrderManager::recover(config, db.clone(), 1310, 7010, 1_002_000_000).unwrap();
    assert!(!recovered.is_recovery_blocked());
    assert_eq!(recovered.total_reserved(), Money(60_060));
    assert_eq!(recovered.get_order(order_id).unwrap().bound_fee_model.as_ref(), Some(&expected_model));
    recovered.process_simulation_events(&[fill(10_000, 6, 10, 1_003_000_000)], 1_003_000_000).unwrap();
    assert_eq!(recovered.ledger().cash_balance, Money(4_899_900));
    assert_eq!(recovered.ledger().held_quantity("TCS"), Qty(10));
    assert_eq!(recovered.total_reserved(), Money::ZERO);

    recovered.set_validated_fee_policy(FeePolicyVersion::BoundRulesV1);
    recovered.set_charge_rule_registry(registry);
    recovered.set_fee_resolution_context(context);
    recovered.set_session_status(SessionStatus::Open);
    let sale = recovered.submit_order_validated(
        "bound-sell", "TCS".into(), Side::Sell, Price(10_000), Qty(2),
        1_004_000_000, &normalizer, &bindings, 1_000,
    ).unwrap();
    let bound_sale = recovered.get_order(sale).unwrap();
    assert_eq!(bound_sale.bound_fee_model.as_ref().unwrap().side, Side::Sell);
    assert_eq!(bound_sale.reserved_capital, Money::ZERO);
    recovered.process_simulation_events(&[ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: sale, symbol: "TCS".into(), side: Side::Sell, price: Price(10_000),
        qty: Qty(2), cumulative_qty: Qty(2), timestamp_ns: 1_005_000_000,
    }], 1_005_000_000).unwrap();
    assert_eq!(recovered.ledger().held_quantity("TCS"), Qty(8));
    assert_eq!(recovered.ledger().cash_balance, Money(4_919_880));

    recovered.engage_emergency_lock().unwrap();
    let mark = MarketDataSnapshot {
        instrument_id: "TCS".into(), bid: Price(9_999), ask: Price(10_001), timestamp_ms: 1_000,
    };
    assert!(matches!(recovered.submit_reduce_only_exit(
        "stale-bound-exit", "TCS".into(), Price(10_000), Qty(2), Some(&mark), 7_000_000_000, 7_000,
    ), Err(OmsError::RiskRejected(_, _))));
    assert!(matches!(recovered.risk_engine().get_session_state()
        .processed_idempotency_keys.get("stale-bound-exit"), Some(RiskDecision::Rejected {
            reason: RejectionReason::StaleMarketData { .. },
        })));
    let fresh_mark = MarketDataSnapshot { timestamp_ms: 7_001, ..mark };
    let exit = recovered.submit_reduce_only_exit(
        "bound-exit", "TCS".into(), Price(10_000), Qty(2), Some(&fresh_mark), 7_001_000_000, 7_001,
    ).unwrap();
    let order = recovered.get_order(exit).unwrap();
    assert!(order.reduce_only);
    assert_eq!(order.bound_fee_model.as_ref().unwrap().side, Side::Sell);
    recovered.process_simulation_events(&[ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: exit, symbol: "TCS".into(), side: Side::Sell, price: Price(10_000),
        qty: Qty(2), cumulative_qty: Qty(2), timestamp_ns: 7_002_000_000,
    }], 7_002_000_000).unwrap();
    assert_eq!(recovered.ledger().held_quantity("TCS"), Qty(6));
    assert_eq!(recovered.ledger().cash_balance, Money(4_939_860));
    drop(recovered);
    cleanup_db(&db);
}

#[test]
fn bound_risk_admission_counts_the_full_debit_with_pending_buys() {
    let capital = Money(5_000_000);
    let mut config = risk_config(capital, 1311);
    config.max_position_exposure = Money(100_199);
    let risk = RiskEngine::new(config).unwrap();
    risk.set_session_gate(true, SessionStatus::Open);
    let intent = OrderIntent {
        idempotency_key: "bound-risk-buy".into(), instrument_id: "TCS".into(),
        side: OrderSide::Buy, quantity: Qty(10), price: Price(10_000), timestamp_ms: 1_000,
    };
    let mark = MarketDataSnapshot {
        instrument_id: "TCS".into(), bid: Price(9_999), ask: Price(10_001), timestamp_ms: 1_000,
    };
    let evidence = ValidatedMtmEvidence::Complete { equity: capital };
    let pending = PendingBuyExposure { for_instrument: Money(100), total: Money(100) };
    let evaluate = |debit, pending| risk.evaluate_order_with_pending_buys_and_debit(
        &intent, Some(&mark), &evidence, 1_000, FeePolicyVersion::BoundRulesV1,
        Some(pending), debit,
    );
    for debit in [None, Some(Money(99_999))] {
        assert!(matches!(evaluate(debit, pending), RiskDecision::Rejected {
            reason: RejectionReason::FeeModelUnverified,
        }));
    }
    let decision = evaluate(Some(Money(100_100)), pending);
    assert!(matches!(decision, RiskDecision::Rejected {
        reason: RejectionReason::ExceedsMaxExposure {
            current: Money(100), order: Money(100_100), max: Money(100_199),
        },
    }));
    let pending = PendingBuyExposure { for_instrument: Money(99), total: Money(99) };
    assert!(matches!(evaluate(Some(Money(100_100)), pending), RiskDecision::Approved));
}

#[test]
fn uncommitted_reduce_only_approval_does_not_mask_stale_quotes() {
    let risk = RiskEngine::new(risk_config(Money(5_000_000), 1312)).unwrap();
    risk.set_session_gate(true, SessionStatus::Open);
    risk.apply_fill("TCS", OrderSide::Buy, Qty(10), Price(10_000)).unwrap();
    risk.engage_emergency_lock();
    let intent = OrderIntent {
        idempotency_key: "uncommitted-exit".into(), instrument_id: "TCS".into(),
        side: OrderSide::Sell, quantity: Qty(2), price: Price(10_000), timestamp_ms: 1_000,
    };
    let mark = MarketDataSnapshot {
        instrument_id: "TCS".into(), bid: Price(9_999), ask: Price(10_001), timestamp_ms: 1_000,
    };
    assert!(risk.evaluate_reduce_only_exit_for_admission(&intent, Some(&mark), 1_000).is_approved());
    assert!(matches!(risk.evaluate_reduce_only_exit_for_admission(&intent, Some(&mark), 7_000),
        RiskDecision::Rejected { reason: RejectionReason::StaleMarketData { .. } }));
    assert!(risk.get_session_state().order_timestamps.is_empty());
    risk.record_validated_admission("first-exit", 1_000);
    risk.record_validated_admission("later-exit", 7_000);
    assert_eq!(risk.get_session_state().order_timestamps, vec![7_000]);
}

#[test]
fn cash_conservation_legacy_fee_oracle_5_000_600() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1303), None, 1303, 7003, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("TCS", 99_99, 101_01, 1_000);

    seed_long(&mut oms, "cash-buy", "TCS", Price(100_00), Qty(10), &n, &b, 1, 1_000);
    let sell = oms
        .submit_order_validated("cash-sell", "TCS".into(), Side::Sell, Price(101_00), Qty(10), 10, &n, &b, 1_000)
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: sell,
            symbol: "TCS".into(),
            side: Side::Sell,
            price: Price(101_00),
            qty: Qty(10),
            cumulative_qty: Qty(10),
            timestamp_ns: 11,
        }],
        11,
    )
    .unwrap();

    // 5_000_000 + (10 * 100 paise gross) - (20 * 20 paise fees) = 5_000_600.
    assert_eq!(oms.ledger().cash_balance, Money(5_000_600));
    assert_eq!(oms.ledger().held_quantity("TCS"), Qty::ZERO);
    assert_eq!(oms.total_reserved(), Money::ZERO);
}

#[test]
fn research_fee_drag_loss_oracle_nse_intraday() {
    // Static arithmetic cross-check for Tide-V6-GitHub-Kit data/scenarios.json lab-example:
    let scenario_gross = Money(1_080);
    let scenario_fees = Money(3_613);
    assert_eq!(scenario_gross.checked_sub(scenario_fees), Some(Money(-2_533)));

    // Live OMS verification under NseCashIntradayEstimate2026V1:
    // Buy 10 @ Rs 1,000.00 (turnover 1_000_000 paise -> fee 1_248 paise).
    // Sell 10 @ Rs 1,000.50 (turnover 1_000_500 paise -> fee 1_469 paise).
    // Gross = +500 paise, total fees = 2_717 paise, net = -2_217 paise.
    let start = Money(2_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1304), None, 1304, 7004, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::NseCashIntradayEstimate2026V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("INFY", 999_95, 1_000_55, 1_000);

    seed_long(&mut oms, "fee-buy", "INFY", Price(100_000), Qty(10), &n, &b, 1, 1_000);
    let sell = oms
        .submit_order_validated("fee-sell", "INFY".into(), Side::Sell, Price(100_050), Qty(10), 10, &n, &b, 1_000)
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: sell,
            symbol: "INFY".into(),
            side: Side::Sell,
            price: Price(100_050),
            qty: Qty(10),
            cumulative_qty: Qty(10),
            timestamp_ns: 11,
        }],
        11,
    )
    .unwrap();

    assert_eq!(oms.ledger().held_quantity("INFY"), Qty::ZERO);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.ledger().cash_balance, Money(start.0 + 500 - 2_717));
    assert_eq!(oms.ledger().cash_balance, Money(1_997_783));
}

#[test]
fn invalid_orders_reduce_only_bounds_and_market_price_rejection() {
    let date = EffectiveDate::new(2026, 12, 22).unwrap();
    let cal = ExchangeCalendar::new("nse-2026", date, date).unwrap();
    let continuous = IstTimeSeconds::from_hms(10, 0, 0).unwrap();

    // Zero/negative qty rejected.
    assert_eq!(
        admit_order_for_session(
            date,
            continuous,
            &cal,
            CasEligibility::NonFnoCash,
            RuleOrderType::Limit,
            Some(Price(100_00)),
            Qty(0),
            TickRuleInput::ReferencePrice(Price(100_00)),
            false,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidQuantity)
    );
    // Non-positive price rejected.
    assert_eq!(
        admit_order_for_session(
            date,
            continuous,
            &cal,
            CasEligibility::NonFnoCash,
            RuleOrderType::Limit,
            Some(Price(0)),
            Qty(10),
            TickRuleInput::ReferencePrice(Price(100_00)),
            false,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidPrice)
    );
    // Tick misalignment rejected (ref Rs 1,000.01 -> 10-paise tick).
    assert_eq!(
        admit_order_for_session(
            date,
            continuous,
            &cal,
            CasEligibility::NonFnoCash,
            RuleOrderType::Limit,
            Some(Price(100_005)),
            Qty(10),
            TickRuleInput::ReferencePrice(Price(100_001)),
            false,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::TickMisaligned)
    );
    // PR #26 NIT preservation: RuleOrderType::Market + Some(order_price) rejected fail-closed.
    assert_eq!(
        admit_order_for_session(
            date,
            continuous,
            &cal,
            CasEligibility::NonFnoCash,
            RuleOrderType::Market,
            Some(Price(100_00)),
            Qty(10),
            TickRuleInput::ReferencePrice(Price(100_00)),
            false,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidPrice)
    );

    // OMS reduce-only bound enforcement: cannot sell more than sellable_quantity.
    let start = Money(2_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1305), None, 1305, 7005, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    seed_long(&mut oms, "ro-seed", "RELIANCE", Price(100_00), Qty(20), &n, &b, 1, 1_000);
    oms.engage_emergency_lock().unwrap();
    let md = MarketDataSnapshot {
        instrument_id: "RELIANCE".into(),
        bid: Price(99_99),
        ask: Price(100_01),
        timestamp_ms: 1_000,
    };
    let err = oms
        .submit_reduce_only_exit("ro-too-big", "RELIANCE".into(), Price(100_00), Qty(21), Some(&md), 10, 1_000)
        .unwrap_err();
    assert!(matches!(err, OmsError::InsufficientHoldings(_, _, Qty(21), Qty(20))));
    assert_inventory(&oms, "RELIANCE", 20, 0, 20);
}

#[test]
fn late_fill_after_cancel_rejected_without_ledger_drift() {
    let start = Money(2_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1306), None, 1306, 7006, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let oid = oms
        .submit_order_validated("late-buy", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(50), 1, &n, &b, 1_000)
        .unwrap();
    oms.cancel_order(oid, 2).unwrap();
    let cash_before = oms.ledger().cash_balance;
    let err = oms
        .process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: oid,
                symbol: "RELIANCE".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(50),
                cumulative_qty: Qty(50),
                timestamp_ns: 3,
            }],
            3,
        )
        .unwrap_err();
    assert!(matches!(err, OmsError::TerminalOrder(id) if id == oid));
    assert_eq!(oms.ledger().cash_balance, cash_before);
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(oms.total_reserved(), Money::ZERO);
}

#[test]
fn replay_cohort_determinism_restart_parity_causality_and_idempotency() {
    let digest_hex = "a".repeat(64);
    let start = Money(5_000_000);

    let run_clean = |tag: &str, ask_seq2: i64, qty_seq2: i64| -> (CanonicalDigest, CanonicalDigest, PathBuf) {
        let db = tmp_db(tag);
        let cfg = risk_config(start, 1307);
        let mut oms =
            OrderManager::new_with_account(cfg, Some(db.clone()), 1307, 7007, start, 1).unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);
        let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
        oms.submit_order_validated("c-b1", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(10), 1, &n, &b, 1_000)
            .unwrap();
        oms.submit_order_validated("c-b2", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(10), 2, &n, &b, 1_000)
            .unwrap();

        let out1 = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 1,
                dataset_sha256: &digest_hex,
                receive_ms: 1_000,
                now_ns: 1_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(DepthLevel { price: Price(100_00), qty: Qty(6) }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert_eq!(out1.fills_committed, 1);
        assert!(!out1.already_committed);
        let after_seq1_before_dup = snapshot_digest(&oms, "RELIANCE");
        // Duplicate (run_id, cohort_seq) is a strict no-op with identical canonical digest.
        let dup = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 1,
                dataset_sha256: &digest_hex,
                receive_ms: 1_000,
                now_ns: 1_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(DepthLevel { price: Price(100_00), qty: Qty(6) }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert!(dup.already_committed);
        assert_eq!(dup.fills_committed, 0);

        let after_seq1 = snapshot_digest(&oms, "RELIANCE");
        assert_eq!(after_seq1, after_seq1_before_dup);

        // Gapped/invalid cohort (market_invalid: true) must fail closed with zero fills
        // and leave resting orders and canonical digest untouched.
        let gapped = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 2,
                dataset_sha256: &digest_hex,
                receive_ms: 1_500,
                now_ns: 1_500_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(DepthLevel { price: Price(99_00), qty: Qty(50) }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: true,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert!(!gapped.already_committed);
        assert_eq!(gapped.fills_committed, 0);
        assert_eq!(snapshot_digest(&oms, "RELIANCE"), after_seq1);

        let out2 = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 2,
                dataset_sha256: &digest_hex,
                receive_ms: 2_000,
                now_ns: 2_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(DepthLevel { price: Price(ask_seq2), qty: Qty(qty_seq2) }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert!(!out2.already_committed && out2.fills_committed > 0);
        let after_seq2 = snapshot_digest(&oms, "RELIANCE");
        (after_seq1, after_seq2, db)
    };

    let (c1_s1, c1_s2, db1) = run_clean("det-1", 100_00, 10);
    let (c2_s1, c2_s2, db2) = run_clean("det-2", 100_00, 10);
    assert_eq!(c1_s1, c2_s1);
    assert_eq!(c1_s2, c2_s2);

    // Causality: mutating future cohort (seq 2) leaves seq 1 identical.
    let (mut_s1, mut_s2, db_mut) = run_clean("causal-mut", 99_50, 20);
    assert_eq!(c1_s1, mut_s1);
    assert_ne!(c1_s2, mut_s2);

    // Restart run matches clean runs by canonical digest.
    let db_r = tmp_db("det-restart");
    let cfg = risk_config(start, 1307);
    {
        let mut oms =
            OrderManager::new_with_account(cfg.clone(), Some(db_r.clone()), 1307, 7007, start, 1)
                .unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);
        let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
        oms.submit_order_validated("c-b1", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(10), 1, &n, &b, 1_000)
            .unwrap();
        oms.submit_order_validated("c-b2", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(10), 2, &n, &b, 1_000)
            .unwrap();
        oms.match_replay_cohort(&ReplayCohortInput {
            run_id: 1,
            cohort_seq: 1,
            dataset_sha256: &digest_hex,
            receive_ms: 1_000,
            now_ns: 1_000_000,
            symbol: "RELIANCE",
            best_bid: None,
            best_ask: Some(DepthLevel { price: Price(100_00), qty: Qty(6) }),
            allow_entries: true,
            allow_exits: true,
            market_invalid: false,
            max_eligible_order_id: None,
        })
        .unwrap();
    }
    let mut rec = OrderManager::recover(cfg, db_r.clone(), 1307, 7007, 10).unwrap();
    assert_eq!(snapshot_digest(&rec, "RELIANCE"), c1_s1);
    rec.match_replay_cohort(&ReplayCohortInput {
        run_id: 1,
        cohort_seq: 2,
        dataset_sha256: &digest_hex,
        receive_ms: 2_000,
        now_ns: 2_000_000,
        symbol: "RELIANCE",
        best_bid: None,
        best_ask: Some(DepthLevel { price: Price(100_00), qty: Qty(10) }),
        allow_entries: true,
        allow_exits: true,
        market_invalid: false,
        max_eligible_order_id: None,
    })
    .unwrap();
    assert_eq!(snapshot_digest(&rec, "RELIANCE"), c1_s2);

    drop(rec);
    cleanup_db(&db1);
    cleanup_db(&db2);
    cleanup_db(&db_mut);
    cleanup_db(&db_r);
}

#[test]
fn true_process_restart_child_stage1_persist_e1() {
    let Some(db_str) = std::env::var_os("TIDE_V6_13_STAGE1_DB") else {
        return;
    };
    let ready_path = PathBuf::from(
        std::env::var_os("TIDE_V6_13_STAGE1_READY").expect("stage1 ready path required"),
    );
    let db = PathBuf::from(db_str);
    let start = Money(5_000_000);
    let cfg = risk_config(start, 1310);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let mut oms =
        OrderManager::new_with_account(cfg, Some(db), 1310, 7010, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);

    seed_long(&mut oms, "proc-seed", "RELIANCE", Price(100_00), Qty(100), &n, &b, 1, 1_000);
    assert_inventory(&oms, "RELIANCE", 100, 0, 100);
    let o1 = oms
        .submit_order_validated(
            "proc-o1-sell-40",
            "RELIANCE".into(),
            Side::Sell,
            Price(100_00),
            Qty(40),
            10,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_inventory(&oms, "RELIANCE", 100, 40, 60);
    let reject_err = oms
        .submit_order_validated(
            "proc-o2-sell-61",
            "RELIANCE".into(),
            Side::Sell,
            Price(100_00),
            Qty(61),
            11,
            &n,
            &b,
            1_000,
        )
        .unwrap_err();
    assert!(matches!(
        reject_err,
        OmsError::InsufficientHoldings(_, _, Qty(61), Qty(60))
    ));
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: o1,
            symbol: "RELIANCE".into(),
            side: Side::Sell,
            price: Price(100_00),
            qty: Qty(15),
            cumulative_qty: Qty(15),
            timestamp_ns: 12,
        }],
        12,
    )
    .unwrap();
    assert_inventory(&oms, "RELIANCE", 85, 25, 60);

    let fills = oms.journal().unwrap().load_fills().unwrap();
    let e1_fill_id = fills
        .iter()
        .find(|f| f.order_id == o1 && f.cumulative_qty == Some(15))
        .expect("persisted E1 fill required")
        .id
        .0;
    let ready_tmp = ready_path.with_extension("tmp");
    std::fs::write(&ready_tmp, format!("{o1} {e1_fill_id}")).unwrap();
    std::fs::rename(&ready_tmp, &ready_path).unwrap();

    // Hold open without running destructors until the parent terminates this OS process.
    loop {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn true_process_restart_child_stage2_recover() {
    let Some(db_str) = std::env::var_os("TIDE_V6_13_STAGE2_DB") else {
        return;
    };
    let meta = std::env::var("TIDE_V6_13_STAGE2_META").expect("stage2 meta required");
    let mode = std::env::var("TIDE_V6_13_STAGE2_MODE").expect("stage2 mode required");
    let mut parts = meta.split_whitespace();
    let o1: u64 = parts.next().unwrap().parse().unwrap();
    let e1_fill_id: u64 = parts.next().unwrap().parse().unwrap();
    let db = PathBuf::from(db_str);
    let start = Money(5_000_000);
    let cfg = risk_config(start, 1310);

    let mut recovered = OrderManager::recover(cfg, db, 1310, 7010, 20).unwrap();
    assert_inventory(&recovered, "RELIANCE", 85, 25, 60);
    assert_eq!(recovered.get_order(o1).unwrap().filled_qty, Qty(15));
    assert_eq!(
        recovered.get_order(o1).unwrap().state,
        OrderState::PartiallyFilled
    );
    let fills_before = recovered.journal().unwrap().load_fills().unwrap();
    let ledger_before = recovered.journal().unwrap().load_ledger().unwrap().len();
    assert!(fills_before.iter().any(|f| f.id.0 == e1_fill_id && f.order_id == o1));
    let fills_len_before = fills_before.len();
    let cash_before_dup_e1 = recovered.ledger().cash_balance;

    // Duplicate E1 in the restarted OS process must be a strict no-op.
    recovered
        .process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: o1,
                symbol: "RELIANCE".into(),
                side: Side::Sell,
                price: Price(100_00),
                qty: Qty(15),
                cumulative_qty: Qty(15),
                timestamp_ns: 21,
            }],
            21,
        )
        .unwrap();
    assert_inventory(&recovered, "RELIANCE", 85, 25, 60);
    assert_eq!(recovered.ledger().cash_balance, cash_before_dup_e1);
    assert_eq!(
        recovered.journal().unwrap().load_fills().unwrap().len(),
        fills_len_before
    );
    assert_eq!(
        recovered.journal().unwrap().load_ledger().unwrap().len(),
        ledger_before
    );

    match mode.as_str() {
        "PATH_A" => {
            recovered
                .process_simulation_events(
                    &[ExecutionEvent::Fill {
                        classification: EventClassification::SIMULATION_ONLY,
                        order_id: o1,
                        symbol: "RELIANCE".into(),
                        side: Side::Sell,
                        price: Price(100_00),
                        qty: Qty(25),
                        cumulative_qty: Qty(40),
                        timestamp_ns: 22,
                    }],
                    22,
                )
                .unwrap();
            assert_inventory(&recovered, "RELIANCE", 60, 0, 60);
            assert_eq!(recovered.get_order(o1).unwrap().state, OrderState::Filled);
            let cash_after_e2 = recovered.ledger().cash_balance;
            let fills_after_e2 = recovered.journal().unwrap().load_fills().unwrap().len();
            let ledger_after_e2 = recovered.journal().unwrap().load_ledger().unwrap().len();

            // Duplicate E2 ignored idempotently.
            recovered
                .process_simulation_events(
                    &[ExecutionEvent::Fill {
                        classification: EventClassification::SIMULATION_ONLY,
                        order_id: o1,
                        symbol: "RELIANCE".into(),
                        side: Side::Sell,
                        price: Price(100_00),
                        qty: Qty(25),
                        cumulative_qty: Qty(40),
                        timestamp_ns: 23,
                    }],
                    23,
                )
                .unwrap();
            assert_inventory(&recovered, "RELIANCE", 60, 0, 60);
            assert_eq!(recovered.ledger().cash_balance, cash_after_e2);
            assert_eq!(
                recovered.journal().unwrap().load_fills().unwrap().len(),
                fills_after_e2
            );
            assert_eq!(
                recovered.journal().unwrap().load_ledger().unwrap().len(),
                ledger_after_e2
            );
        }
        "PATH_B" => {
            recovered.cancel_order(o1, 22).unwrap();
            assert_inventory(&recovered, "RELIANCE", 85, 0, 85);
            assert_eq!(recovered.get_order(o1).unwrap().state, OrderState::Canceled);
            let cash_after_cancel = recovered.ledger().cash_balance;
            let ledger_after_cancel = recovered.journal().unwrap().load_ledger().unwrap().len();

            let dup_ack = recovered
                .process_simulation_events(
                    &[ExecutionEvent::CancelAck {
                        classification: EventClassification::SIMULATION_ONLY,
                        order_id: o1,
                        symbol: "RELIANCE".into(),
                        timestamp_ns: 23,
                    }],
                    23,
                )
                .unwrap_err();
            assert!(matches!(dup_ack, OmsError::TerminalOrder(id) if id == o1));
            let dup_cancel = recovered.cancel_order(o1, 24).unwrap_err();
            assert!(matches!(dup_cancel, OmsError::TerminalOrder(id) if id == o1));
            assert_inventory(&recovered, "RELIANCE", 85, 0, 85);
            assert_eq!(recovered.ledger().cash_balance, cash_after_cancel);
            assert_eq!(
                recovered.journal().unwrap().load_ledger().unwrap().len(),
                ledger_after_cancel
            );
        }
        other => panic!("unexpected mode: {other}"),
    }
}

#[test]
fn true_process_restart_recovers_85_25_60_and_completes_paths_a_and_b() {
    struct ChildGuard(Option<std::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    struct TempDbGuard(PathBuf);
    impl Drop for TempDbGuard {
        fn drop(&mut self) {
            cleanup_db(&self.0);
        }
    }

    let exe = std::env::current_exe().unwrap();
    for mode in ["PATH_A", "PATH_B"] {
        let db = tmp_db(&format!("os-restart-{mode}"));
        let _db_guard = TempDbGuard(db.clone());
        let ready = db.parent().unwrap().join("stage1.ready");

        let mut child1_guard = ChildGuard(Some(
            std::process::Command::new(&exe)
                .arg("true_process_restart_child_stage1_persist_e1")
                .arg("--exact")
                .arg("--nocapture")
                .env("TIDE_V6_13_STAGE1_DB", &db)
                .env("TIDE_V6_13_STAGE1_READY", &ready)
                .spawn()
                .unwrap(),
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ready.exists() {
            if let Some(status) = child1_guard.0.as_mut().unwrap().try_wait().unwrap() {
                panic!("stage1 child exited before ready ({mode}): {status}");
            }
            if std::time::Instant::now() >= deadline {
                panic!("stage1 child timed out waiting for ready ({mode})");
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let meta = std::fs::read_to_string(&ready).unwrap();

        // Abrupt OS termination (no destructors run).
        if let Some(mut child1) = child1_guard.0.take() {
            child1.kill().unwrap();
            let _ = child1.wait().unwrap();
        }

        let status2 = std::process::Command::new(&exe)
            .arg("true_process_restart_child_stage2_recover")
            .arg("--exact")
            .arg("--nocapture")
            .env("TIDE_V6_13_STAGE2_DB", &db)
            .env("TIDE_V6_13_STAGE2_META", meta.trim())
            .env("TIDE_V6_13_STAGE2_MODE", mode)
            .status()
            .unwrap();
        assert!(
            status2.success(),
            "stage2 OS-restart child failed for {mode}: {status2}"
        );
    }
}
