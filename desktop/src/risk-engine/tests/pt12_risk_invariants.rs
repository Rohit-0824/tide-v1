#![forbid(unsafe_code)]

//! PT-12 / K-013: standalone negative-path regression suite for independent
//! RiskEngine admission, emergency lock, exposure limits, and checked capital
//! reservation. Simulation only.

use core_types::{Money, Price, Qty};
use risk_engine::{MarketDataSnapshot, OrderIntent, OrderSide, RejectionReason, RiskConfig, RiskEngine};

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

fn buy_intent(key: &str, qty: i64, price: i64) -> OrderIntent {
    OrderIntent {
        idempotency_key: key.to_string(),
        instrument_id: "RELIANCE".to_string(),
        side: OrderSide::Buy,
        quantity: Qty(qty),
        price: Price(price),
        timestamp_ms: 0,
    }
}

fn market_data() -> MarketDataSnapshot {
    MarketDataSnapshot {
        instrument_id: "RELIANCE".to_string(),
        bid: Price(2500_00),
        ask: Price(2501_00),
        timestamp_ms: 0,
    }
}

#[test]
fn risk_increasing_intent_blocked_under_emergency_lock() {
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    engine.engage_emergency_lock();
    let intent = buy_intent("k1", 10, 2500_00);
    let md = market_data();
    let decision = engine.evaluate_order(&intent, Some(&md));
    assert!(!decision.is_approved());
    assert!(matches!(decision.rejection_reason(), Some(RejectionReason::EmergencyLock)));
}

#[test]
fn over_exposure_or_insufficient_capital_rejected() {
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(1_000_00)).unwrap();
    let intent = buy_intent("k2", 1000, 2500_00);
    let md = market_data();
    let decision = engine.evaluate_order(&intent, Some(&md));
    assert!(!decision.is_approved());

    let engine2 = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    let intent2 = buy_intent("k3", 2000, 2500_00);
    let d2 = engine2.evaluate_order(&intent2, Some(&md));
    assert!(d2.is_approved());
    let intent3 = buy_intent("k4", 1, 2500_00);
    let d3 = engine2.evaluate_order(&intent3, Some(&md));
    assert!(!d3.is_approved());
}

#[test]
fn admitted_intent_reserves_exact_checked_capital() {
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    let before = engine.available_funds().unwrap();
    let amount = Money(123_456_00);
    engine.reserve_funds(amount).unwrap();
    let after = engine.available_funds().unwrap();
    assert_eq!(before.0 - after.0, amount.0);
    assert_eq!(engine.get_session_state().reserved_capital, amount);
}
EOF