//! V6-07 Order lifecycle, reservation, race, recovery & reduce-only invariants.

use core_types::fees::FeePolicyVersion;
use core_types::{Money, Price, Qty, Side};
use market_data::{
    InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
    SourceEvent, StreamId,
};
use oms::{OmsError, OrderManager, OrderState, UnlockAuthorization};
use risk_engine::{MarketDataSnapshot, RiskConfig, SessionStatus};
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
        "tide-v6-07-{tag}-{}-{nanos}-{seq}",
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

fn risk_config(capital: Money) -> RiskConfig {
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
        session_id: 77,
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

#[test]
fn cancel_after_partial_fill_releases_remaining_reserve_and_rejects_late_fill() {
    let start = Money(2_000_000);
    let mut oms = OrderManager::new_with_account(risk_config(start), None, 201, 6001, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 100_00, 100_00, 1_000);
    let oid = oms
        .submit_order_validated("pf-cancel", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(100), 1, &n, &b, 1_000)
        .unwrap();
    // Buy 100 @ 100.00 + 0.20/share = 1_002_000 reserved.
    assert_eq!(oms.total_reserved(), Money(1_002_000));

    // Partial fill 40 shares -> 400_800 spent, 601_200 still reserved.
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: oid,
            symbol: "RELIANCE".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(40),
            cumulative_qty: Qty(40),
            timestamp_ns: 2,
        }],
        2,
    )
    .unwrap();
    assert_eq!(oms.get_order(oid).unwrap().state, OrderState::PartiallyFilled);
    assert_eq!(oms.total_reserved(), Money(601_200));

    // Cancel remaining 60 shares -> reservation drops to 0.
    oms.cancel_order(oid, 3).unwrap();
    assert_eq!(oms.get_order(oid).unwrap().state, OrderState::Canceled);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    let cash_after_cancel = oms.ledger().cash_balance;
    assert_eq!(cash_after_cancel, Money(start.0 - 400_800));

    // Late fill arriving after cancel must be rejected with zero ledger change.
    let err = oms
        .process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: oid,
                symbol: "RELIANCE".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(60),
                cumulative_qty: Qty(100),
                timestamp_ns: 4,
            }],
            4,
        )
        .unwrap_err();
    assert!(matches!(err, OmsError::TerminalOrder(id) if id == oid), "unexpected: {err:?}");
    assert_eq!(oms.ledger().cash_balance, cash_after_cancel);
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty(40));
    assert_eq!(oms.total_reserved(), Money::ZERO);
}

#[test]
fn cancel_after_full_fill_rejected_without_double_release() {
    let start = Money(2_000_000);
    let mut oms = OrderManager::new_with_account(risk_config(start), None, 202, 6002, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("TCS", 100_00, 100_00, 1_000);
    let oid = oms
        .submit_order_validated("ff-cancel", "TCS".into(), Side::Buy, Price(100_00), Qty(50), 1, &n, &b, 1_000)
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: oid,
            symbol: "TCS".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(50),
            cumulative_qty: Qty(50),
            timestamp_ns: 2,
        }],
        2,
    )
    .unwrap();
    let cash_before = oms.ledger().cash_balance;
    let err = oms.cancel_order(oid, 3).unwrap_err();
    assert!(matches!(err, OmsError::TerminalOrder(id) if id == oid), "unexpected: {err:?}");
    assert_eq!(oms.ledger().cash_balance, cash_before);
    assert_eq!(oms.total_reserved(), Money::ZERO);
}

#[test]
fn duplicate_idempotency_and_capital_and_inventory_contention() {
    let start = Money(1_200_000);
    let mut oms = OrderManager::new_with_account(risk_config(start), None, 203, 6003, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("INFY", 100_00, 100_00, 1_000);

    // First buy reserves 801_600. Duplicate idempotency key must return same id and NOT double-reserve.
    let first = oms
        .submit_order_validated("idem-buy", "INFY".into(), Side::Buy, Price(100_00), Qty(80), 1, &n, &b, 1_000)
        .unwrap();
    let dup = oms
        .submit_order_validated("idem-buy", "INFY".into(), Side::Buy, Price(100_00), Qty(80), 2, &n, &b, 1_000)
        .unwrap();
    assert_eq!(first, dup);
    assert_eq!(oms.total_reserved(), Money(801_600));

    // Second distinct buy competing for remaining 398_400 must fail without corrupting reserve.
    let err = oms
        .submit_order_validated("contend-buy", "INFY".into(), Side::Buy, Price(100_00), Qty(50), 3, &n, &b, 1_000)
        .unwrap_err();
    assert!(matches!(err, OmsError::InsufficientAvailableFunds(_, _, _)), "unexpected: {err:?}");
    assert_eq!(oms.total_reserved(), Money(801_600));

    // Fill 80 shares, then submit two competing sell orders (50 then 40).
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: first,
            symbol: "INFY".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(80),
            cumulative_qty: Qty(80),
            timestamp_ns: 4,
        }],
        4,
    )
    .unwrap();
    let sell1 = oms
        .submit_order_validated("sell-1", "INFY".into(), Side::Sell, Price(101_00), Qty(50), 5, &n, &b, 1_000)
        .unwrap();
    let sell1_dup = oms
        .submit_order_validated("sell-1", "INFY".into(), Side::Sell, Price(101_00), Qty(50), 6, &n, &b, 1_000)
        .unwrap();
    assert_eq!(sell1, sell1_dup);
    assert_eq!(oms.sellable_quantity("INFY"), Qty(30));

    let sell_err = oms
        .submit_order_validated("sell-2", "INFY".into(), Side::Sell, Price(101_00), Qty(40), 7, &n, &b, 1_000)
        .unwrap_err();
    assert!(matches!(sell_err, OmsError::InsufficientHoldings(_, _, _, _)), "unexpected: {sell_err:?}");
    assert_eq!(oms.sellable_quantity("INFY"), Qty(30));
}

#[test]
fn unresolved_order_recovery_preserves_reservations_and_blocks_unlock() {
    let start = Money(2_000_000);
    let db = tmp_db("recover-unlock");
    let cfg = risk_config(start);
    let oid;
    {
        let mut oms = OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 204, 6004, start, 1).unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);
        let (n, b) = norm("RELIANCE", 100_00, 100_00, 1_000);
        oid = oms
            .submit_order_validated("rec-b", "RELIANCE".into(), Side::Buy, Price(100_00), Qty(100), 1, &n, &b, 1_000)
            .unwrap();
        oms.process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: oid,
                symbol: "RELIANCE".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(30),
                cumulative_qty: Qty(30),
                timestamp_ns: 2,
            }],
            2,
        )
        .unwrap();
        oms.engage_emergency_lock().unwrap();
    }

    let mut recovered = OrderManager::recover(cfg, db.clone(), 204, 6004, 10).unwrap();
    assert_eq!(recovered.get_order(oid).unwrap().filled_qty, Qty(30));
    assert_eq!(recovered.get_order(oid).unwrap().remaining_qty(), Qty(70));
    assert_eq!(recovered.total_reserved(), Money(701_400));
    assert!(recovered.risk_engine().is_emergency_locked());

    let auth = UnlockAuthorization {
        operator_authorized: true,
        financial_state_reconciled: true,
    };
    // Active unresolved order must block unlock even with operator auth.
    assert!(matches!(
        recovered.unlock_emergency(&auth, "attempt unlock with active order"),
        Err(OmsError::RecoveryBlocked(_))
    ));

    // Emergency stop cancels active order, releases reserve, preserves 30-share position.
    let report = recovered.emergency_stop(11).unwrap();
    assert_eq!(report.canceled_order_ids, vec![oid]);
    assert!(report.emergency_locked);
    assert_eq!(recovered.total_reserved(), Money::ZERO);
    assert_eq!(recovered.ledger().held_quantity("RELIANCE"), Qty(30));

    // Now unlock succeeds with explicit authorization and bounded reason.
    recovered
        .unlock_emergency(&auth, "reconciled after emergency stop")
        .unwrap();
    assert!(!recovered.risk_engine().is_emergency_locked());
    drop(recovered);
    cleanup_db(&db);
}

#[test]
fn reduce_only_under_emergency_lock_enforces_sellable_bounds_and_keeps_lock() {
    let start = Money(2_000_000);
    let mut oms = OrderManager::new_with_account(risk_config(start), None, 205, 6005, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("TCS", 100_00, 100_00, 1_000);
    let buy = oms
        .submit_order_validated("ro-seed", "TCS".into(), Side::Buy, Price(100_00), Qty(50), 1, &n, &b, 1_000)
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: buy,
            symbol: "TCS".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(50),
            cumulative_qty: Qty(50),
            timestamp_ns: 2,
        }],
        2,
    )
    .unwrap();
    oms.engage_emergency_lock().unwrap();

    // Ordinary buy blocked while emergency lock is engaged.
    assert!(oms
        .submit_order_validated("blocked-buy", "TCS".into(), Side::Buy, Price(100_00), Qty(1), 3, &n, &b, 1_000)
        .is_err());

    let md = MarketDataSnapshot {
        instrument_id: "TCS".into(),
        bid: Price(100_00),
        ask: Price(100_00),
        timestamp_ms: 1_000,
    };
    // Oversized reduce-only exit (> 50 sellable) rejected.
    let over = oms
        .submit_reduce_only_exit("ro-over", "TCS".into(), Price(100_00), Qty(51), Some(&md), 4, 1_000)
        .unwrap_err();
    assert!(matches!(over, OmsError::InsufficientHoldings(_, _, _, _)), "unexpected: {over:?}");

    // Bounded reduce-only exit succeeds, fills, and emergency lock stays ON.
    let ro = oms
        .submit_reduce_only_exit("ro-ok", "TCS".into(), Price(100_00), Qty(20), Some(&md), 5, 1_000)
        .unwrap();
    assert_eq!(oms.sellable_quantity("TCS"), Qty(30));
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: ro,
            symbol: "TCS".into(),
            side: Side::Sell,
            price: Price(100_00),
            qty: Qty(20),
            cumulative_qty: Qty(20),
            timestamp_ns: 6,
        }],
        6,
    )
    .unwrap();
    assert_eq!(oms.ledger().held_quantity("TCS"), Qty(30));
    assert!(
        oms.risk_engine().is_emergency_locked(),
        "reduce-only exit must keep emergency lock engaged"
    );
}
