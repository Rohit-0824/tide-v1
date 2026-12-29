#![forbid(unsafe_code)]

//! PT-12 / K-013: Real negative-path regression suite for independent
//! `RiskEngine` admission, emergency lock ratchet, exposure limits,
//! checked capital reservations, rate limits, session gate, and restore validation.

use core_types::{Money, Price, Qty};
use risk_engine::{
    MarketDataSnapshot, OrderIntent, OrderSide, Position, RejectionReason, RiskConfig, RiskEngine,
    RiskError, SessionStatus,
};
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis() as u64
}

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
        max_order_rate_per_sec: 3,
        live_trading_enabled: false,
        session_id: 4242,
    }
}

fn buy_intent(key: &str, qty: i64, price: i64) -> OrderIntent {
    OrderIntent {
        idempotency_key: key.to_owned(),
        instrument_id: "RELIANCE".to_owned(),
        side: OrderSide::Buy,
        quantity: Qty(qty),
        price: Price(price),
        timestamp_ms: now_ms(),
    }
}

fn fresh_md(ts: u64) -> MarketDataSnapshot {
    MarketDataSnapshot {
        instrument_id: "RELIANCE".to_owned(),
        bid: Price(2500_00),
        ask: Price(2501_00),
        timestamp_ms: ts,
    }
}

#[test]
fn emergency_lock_live_trading_and_session_gate_block_buy_intents() {
    let md = fresh_md(now_ms());
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();

    // Closed/Unknown required session gate blocks Buy without poisoning idempotency cache.
    engine.set_session_gate(true, SessionStatus::Closed);
    let gated = buy_intent("sess-1", 1, 2500_00);
    assert_eq!(
        engine.evaluate_order(&gated, Some(&md)).rejection_reason(),
        Some(RejectionReason::InvalidSession { session_id: 4242 })
    );
    engine.set_session_gate(true, SessionStatus::Open);
    assert!(engine.evaluate_order(&gated, Some(&md)).is_approved());

    // Live trading flag fails closed permanently.
    let mut live_cfg = base_config();
    live_cfg.live_trading_enabled = true;
    let live_engine = RiskEngine::new_with_starting_capital(live_cfg, Money(10_000_000_00)).unwrap();
    assert_eq!(
        live_engine
            .evaluate_order(&buy_intent("live-1", 1, 2500_00), Some(&md))
            .rejection_reason(),
        Some(RejectionReason::LiveTradingDisabled)
    );

    // Emergency lock blocks intents and cannot be cleared by restore_state(emergency_locked: false).
    engine.engage_emergency_lock();
    assert!(engine.is_emergency_locked());
    assert_eq!(
        engine
            .evaluate_order(&buy_intent("lock-1", 1, 2500_00), Some(&md))
            .rejection_reason(),
        Some(RejectionReason::EmergencyLock)
    );
    engine
        .restore_state(
            Money(10_000_000_00),
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
            HashMap::new(),
            false,
            Money(10_000_000_00),
            Money(10_000_000_00),
            HashMap::new(),
        )
        .unwrap();
    assert!(engine.is_emergency_locked());
}

#[test]
fn stale_data_max_order_size_exposure_insufficient_funds_and_rate_limit() {
    let ts = now_ms();
    let fresh = fresh_md(ts);
    let stale = fresh_md(ts.saturating_sub(60_000));

    // Stale market data rejected.
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    assert!(matches!(
        engine
            .evaluate_order(&buy_intent("stale-1", 1, 2500_00), Some(&stale))
            .rejection_reason(),
        Some(RejectionReason::StaleMarketData { .. })
    ));

    // Missing market data rejected.
    assert!(matches!(
        engine
            .evaluate_order(&buy_intent("missing-md", 1, 2500_00), None)
            .rejection_reason(),
        Some(RejectionReason::InvalidMarketData { .. })
    ));

    // Exceeds max_order_size (1_000_000_00 paise) rejected.
    assert!(matches!(
        engine
            .evaluate_order(&buy_intent("big-1", 500, 2500_00), Some(&fresh))
            .rejection_reason(),
        Some(RejectionReason::ExceedsMaxOrderSize { .. })
    ));

    // Insufficient funds rejected (starting capital 1_000_00 < order 25_000_00).
    let poor = RiskEngine::new_with_starting_capital(base_config(), Money(1_000_00)).unwrap();
    assert!(matches!(
        poor.evaluate_order(&buy_intent("funds-1", 10, 2500_00), Some(&fresh))
            .rejection_reason(),
        Some(RejectionReason::InsufficientFunds { .. })
    ));

    // Position exposure accumulated via apply_ledger_fill causes subsequent Buy to fail ExceedsMaxExposure.
    let exp_engine =
        RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    exp_engine
        .apply_ledger_fill(
            "RELIANCE",
            Money::ZERO,
            Money(-5_000_000_00),
            Money::ZERO,
            Some(Position {
                instrument_id: "RELIANCE".to_owned(),
                quantity: Qty(2000),
                avg_price: Price(2500_00),
                cost_basis: Money(5_000_000_00),
            }),
        )
        .unwrap();
    assert!(matches!(
        exp_engine
            .evaluate_order(&buy_intent("exp-1", 1, 2500_00), Some(&fresh))
            .rejection_reason(),
        Some(RejectionReason::ExceedsMaxExposure { .. })
    ));

    // Order rate limit (max_order_rate_per_sec = 3) rejects 4th distinct order in the same second.
    let rl_engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    for i in 0..3 {
        assert!(rl_engine
            .evaluate_order(&buy_intent(&format!("rl-{i}"), 1, 2500_00), Some(&fresh))
            .is_approved());
    }
    assert!(matches!(
        rl_engine
            .evaluate_order(&buy_intent("rl-3", 1, 2500_00), Some(&fresh))
            .rejection_reason(),
        Some(RejectionReason::OrderRateLimitExceeded {
            current_ops: 3,
            max_ops: 3,
        })
    ));
}

#[test]
fn checked_capital_reservation_release_and_invalid_restore_leave_state_intact() {
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(500_000_00)).unwrap();
    assert_eq!(engine.available_funds(), Some(Money(500_000_00)));

    engine.reserve_funds(Money(123_456_00)).unwrap();
    assert_eq!(engine.available_funds(), Some(Money(376_544_00)));
    assert_eq!(engine.get_session_state().reserved_capital, Money(123_456_00));

    // Over-reservation and negative reservation fail closed without mutation.
    assert!(matches!(
        engine.reserve_funds(Money(400_000_00)),
        Err(RiskError::InsufficientFunds { .. })
    ));
    assert!(matches!(
        engine.reserve_funds(Money(-1)),
        Err(RiskError::InsufficientFunds { .. })
    ));
    assert_eq!(engine.get_session_state().reserved_capital, Money(123_456_00));

    // Over-release fails closed without mutating reserved_capital.
    assert_eq!(
        engine.release_reservation(Money(200_000_00)),
        Err(RiskError::Overflow)
    );
    assert_eq!(engine.get_session_state().reserved_capital, Money(123_456_00));
    engine.release_reservation(Money(23_456_00)).unwrap();
    assert_eq!(engine.get_session_state().reserved_capital, Money(100_000_00));

    // Invalid restore (reserved > cash) rejects without overwriting existing state.
    assert!(matches!(
        engine.restore_state(
            Money(50_000_00),
            Money(100_000_00),
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
            HashMap::new(),
            false,
            Money(50_000_00),
            Money(50_000_00),
            HashMap::new(),
        ),
        Err(RiskError::ConfigError(_))
    ));
    assert_eq!(engine.cash_balance(), Money(500_000_00));
    assert_eq!(engine.get_session_state().reserved_capital, Money(100_000_00));
}
