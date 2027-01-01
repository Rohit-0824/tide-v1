#![forbid(unsafe_code)]

//! Parallel verification suite: OMS reservation accounting, paper execution capability,
//! and bounded intent audit retention.
//!
//! Prepared independently on `feat/v6-parallel-verification-prep`.
//! NOT executed locally under workspace resource restrictions.

use core_types::fees::FeePolicyVersion;
use core_types::{Money, Price, Qty, Side};
use market_data::{
    InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
    SourceEvent, StreamId,
};
use oms::{
    reconcile_intent_outcome, OrderIntentAudit, OrderIntentOutcome, OrderManager,
    PaperExecutionCapability, MAX_INTENT_AUDITS,
};
use risk_engine::{RiskConfig, SessionStatus};
use simulator::{EventClassification, ExecutionEvent};

fn risk_config(capital: Money) -> RiskConfig {
    RiskConfig {
        max_capital: capital,
        max_order_size: capital,
        max_position_exposure: capital,
        max_daily_loss: capital,
        max_drawdown: capital,
        max_mtm_drawdown: capital,
        max_mark_age_ms: 60_000,
        stale_data_threshold_ms: 60_000,
        max_order_rate_per_sec: 10_000,
        live_trading_enabled: false,
        session_id: 901,
    }
}

fn norm(symbol: &str, bid: i64, ask: i64, ts_ms: u64) -> (Normalizer, Vec<(String, String)>) {
    let mut n = Normalizer::new(MarketDataConfig::default());
    let ev = SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new("parallel-s1").unwrap(),
        instrument_id: InstrumentId::new(symbol).unwrap(),
        source_class: SourceClass::Synthetic,
        sequence: Some(1),
        source_time_ms: ts_ms,
        bids: vec![PriceLevelInput {
            price_paise: bid,
            qty_shares: 100_000,
        }],
        asks: vec![PriceLevelInput {
            price_paise: ask,
            qty_shares: 100_000,
        }],
        last_trade: None,
    });
    n.normalize(ev, ts_ms).unwrap();
    (n, vec![("parallel-s1".to_string(), symbol.to_string())])
}

#[test]
fn multi_sell_reservations_split_restore_on_cancel_and_reject_over_reserve() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start), None, 901, 9001, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 100_00, 100_05, 1_000);

    let buy_id = oms
        .submit_order_validated(
            "res-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(20),
            10,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    oms.process_simulation_events(
        &[ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: buy_id,
            symbol: "RELIANCE".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(20),
            cumulative_qty: Qty(20),
            timestamp_ns: 20,
        }],
        20,
    )
    .unwrap();

    let s1 = oms
        .submit_order_validated(
            "res-sell-1",
            "RELIANCE".into(),
            Side::Sell,
            Price(100_00),
            Qty(7),
            30,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    let _s2 = oms
        .submit_order_validated(
            "res-sell-2",
            "RELIANCE".into(),
            Side::Sell,
            Price(100_00),
            Qty(8),
            40,
            &n,
            &b,
            1_000,
        )
        .unwrap();

    let pos = oms.get_position("RELIANCE").unwrap();
    assert_eq!(pos.quantity, Qty(20));
    assert_eq!(pos.reserved_qty, Qty(15));
    assert_eq!(pos.available_qty, Qty(5));
    assert_eq!(pos.reserved_qty.0 + pos.available_qty.0, pos.quantity.0);

    // Attempting to reserve 6 shares when only 5 are available must fail closed.
    let over = oms.submit_order_validated(
        "res-sell-over",
        "RELIANCE".into(),
        Side::Sell,
        Price(100_00),
        Qty(6),
        50,
        &n,
        &b,
        1_000,
    );
    assert!(over.is_err());

    // Canceling the 7-share sell must restore exactly 7 available shares.
    oms.cancel_order(s1, 60).unwrap();
    let pos_after = oms.get_position("RELIANCE").unwrap();
    assert_eq!(pos_after.quantity, Qty(20));
    assert_eq!(pos_after.reserved_qty, Qty(8));
    assert_eq!(pos_after.available_qty, Qty(12));
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(12));

    // Also verify `positions()` exposes the identical split.
    let list_pos = oms
        .positions()
        .into_iter()
        .find(|p| p.instrument_id == "RELIANCE")
        .unwrap();
    assert_eq!(list_pos.reserved_qty, Qty(8));
    assert_eq!(list_pos.available_qty, Qty(12));
}

#[test]
fn reconcile_intent_outcome_and_paper_capability_enforce_fail_closed_tags() {
    let cap = PaperExecutionCapability::simulation_only();
    let _proof: core_types::PaperOnlyProof = cap.proof();

    let missing_persist = reconcile_intent_outcome(false, None, Some(42), "k-1", "");
    assert!(matches!(
        missing_persist,
        OrderIntentOutcome::UnknownNeedsReconciliation { ref idempotency_key, ref reason }
            if idempotency_key == "k-1" && !reason.is_empty()
    ));

    let missing_persist_custom =
        reconcile_intent_outcome(false, Some(7), Some(7), "k-2", "wal not synced");
    assert!(matches!(
        missing_persist_custom,
        OrderIntentOutcome::UnknownNeedsReconciliation { ref idempotency_key, ref reason }
            if idempotency_key == "k-2" && reason == "wal not synced"
    ));

    let dup = reconcile_intent_outcome(true, Some(99), None, "k-3", "");
    assert_eq!(
        dup,
        OrderIntentOutcome::DuplicateIgnored {
            existing_order_id: 99
        }
    );

    let persisted = reconcile_intent_outcome(true, None, Some(101), "k-4", "");
    assert_eq!(persisted, OrderIntentOutcome::Persisted { order_id: 101 });

    let ambiguous = reconcile_intent_outcome(true, None, None, "k-5", "");
    assert!(matches!(
        ambiguous,
        OrderIntentOutcome::UnknownNeedsReconciliation { ref idempotency_key, ref reason }
            if idempotency_key == "k-5" && !reason.is_empty()
    ));

    let ambiguous_custom = reconcile_intent_outcome(true, None, None, "k-6", "timeout");
    assert!(matches!(
        ambiguous_custom,
        OrderIntentOutcome::UnknownNeedsReconciliation { ref idempotency_key, ref reason }
            if idempotency_key == "k-6" && reason == "timeout"
    ));

    let audit = OrderIntentAudit::new(
        cap,
        "k-audit".to_string(),
        "INFY".to_string(),
        Side::Buy,
        Qty(1),
        Price(100_00),
        1234,
        persisted,
    );
    assert_eq!(audit.classification, "SIMULATION_ONLY");
}

#[test]
fn intent_audits_are_bounded_fifo_at_max_intent_audits() {
    let start = Money(50_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start), None, 903, 9003, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("HDFCBANK", 100_00, 100_05, 3_000);

    let total_intents = MAX_INTENT_AUDITS + 25;
    for i in 0..total_intents {
        let key = format!("fifo-{i:04}");
        let oid = oms
            .submit_order_validated(
                &key,
                "HDFCBANK".into(),
                Side::Buy,
                Price(100_00),
                Qty(1),
                1_000 + i as u64,
                &n,
                &b,
                3_000,
            )
            .unwrap();
        // Cancel immediately to keep capital headroom constant across the entire sequence.
        oms.cancel_order(oid, 1_000 + i as u64).unwrap();
    }

    let audits = oms.intent_audits();
    assert_eq!(audits.len(), MAX_INTENT_AUDITS);
    let expected_first = format!("fifo-{:04}", total_intents - MAX_INTENT_AUDITS);
    let expected_last = format!("fifo-{:04}", total_intents - 1);
    assert_eq!(audits.front().unwrap().idempotency_key, expected_first);
    assert_eq!(audits.back().unwrap().idempotency_key, expected_last);
    assert!(audits
        .iter()
        .all(|a| a.classification == "SIMULATION_ONLY"));
}
