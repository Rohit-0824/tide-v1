#![forbid(unsafe_code)]

//! CODEX-009 / EXP-007: Property-based invariant suite proving that
//! `RiskEngine::evaluate_order_with_pending_buys(..., Some(pending))` is
//! strictly pure (side-effect-free on `processed_idempotency_keys`,
//! `order_timestamps`, `cash_balance`, and `reserved_capital`) across every
//! rejection branch, while preserving legacy cache behavior when `pending` is
//! `None` and enforcing `SIMULATION_ONLY` and `i64::MAX` fail-closed bounds.

use core_types::fees::FeePolicyVersion;
use core_types::{Money, Price, Qty};
use risk_engine::{
    MarketDataSnapshot, OrderIntent, OrderSide, PendingBuyExposure, RejectionReason, RiskConfig,
    RiskEngine, ValidatedMtmEvidence,
};
use std::collections::HashMap;

fn base_config() -> RiskConfig {
    RiskConfig {
        max_capital: Money(10_000_000_00),
        max_order_size: Money(1_000_000_00),
        max_position_exposure: Money(2_000_000_00),
        max_daily_loss: Money(500_000_00),
        max_drawdown: Money(1_000_000_00),
        max_mtm_drawdown: Money(1_000_000_00),
        max_mark_age_ms: 10_000,
        stale_data_threshold_ms: 5_000,
        max_order_rate_per_sec: 2,
        live_trading_enabled: false,
        session_id: 9009,
    }
}

fn intent(key: &str, side: OrderSide, qty: i64, price: i64, ts_ms: u64) -> OrderIntent {
    OrderIntent {
        idempotency_key: key.to_owned(),
        instrument_id: "INFY".to_owned(),
        side,
        quantity: Qty(qty),
        price: Price(price),
        timestamp_ms: ts_ms,
    }
}

fn md(symbol: &str, bid: i64, ask: i64, ts_ms: u64) -> MarketDataSnapshot {
    MarketDataSnapshot {
        instrument_id: symbol.to_owned(),
        bid: Price(bid),
        ask: Price(ask),
        timestamp_ms: ts_ms,
    }
}

fn zero_pending() -> PendingBuyExposure {
    PendingBuyExposure {
        for_instrument: Money::ZERO,
        total: Money::ZERO,
    }
}

fn assert_state_unchanged(engine: &RiskEngine, before_keys: usize, before_ts: Vec<u64>, before_cash: Money, before_res: Money, label: &str) {
    let after = engine.get_session_state();
    assert_eq!(after.processed_idempotency_keys.len(), before_keys, "{label}: processed_idempotency_keys mutated");
    assert_eq!(after.order_timestamps, before_ts, "{label}: order_timestamps mutated");
    assert_eq!(after.cash_balance, before_cash, "{label}: cash_balance mutated");
    assert_eq!(after.reserved_capital, before_res, "{label}: reserved_capital mutated");
}

#[test]
fn prop_validated_pending_rejections_leave_risk_state_pure() {
    let now_ms: u64 = 1_700_000_010_000;
    let complete_ok = ValidatedMtmEvidence::Complete {
        equity: Money(10_000_000_00),
    };
    let fresh = md("INFY", 1_000_00, 1_001_00, now_ms);
    let fee = FeePolicyVersion::LegacyShare20V1;

    // 1. ExceedsMaxOrderSize, StaleMarketData, InsufficientHoldings, InsufficientFunds, ExceedsMaxExposure, ExceedsMaxCapital
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    // Seed an expired timestamp to confirm readonly rate check does not even retain/prune order_timestamps.
    engine.record_validated_admission("seed-old", now_ms - 5_000);
    let b = engine.get_session_state();

    let r1 = engine.evaluate_order_with_pending_buys(
        &intent("k-size", OrderSide::Buy, 2_000, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r1.rejection_reason(), Some(RejectionReason::ExceedsMaxOrderSize { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "ExceedsMaxOrderSize");

    let stale = md("INFY", 1_000_00, 1_001_00, now_ms - 10_000);
    let r2 = engine.evaluate_order_with_pending_buys(
        &intent("k-stale", OrderSide::Buy, 10, 1_000_00, now_ms),
        Some(&stale),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r2.rejection_reason(), Some(RejectionReason::StaleMarketData { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "StaleMarketData");

    let r3 = engine.evaluate_order_with_pending_buys(
        &intent("k-hold", OrderSide::Sell, 5, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r3.rejection_reason(), Some(RejectionReason::InsufficientHoldings { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "InsufficientHoldings");

    // Reserve nearly all cash so InsufficientFunds triggers.
    engine.reserve_funds(Money(9_999_900_00)).unwrap();
    let b_funds = engine.get_session_state();
    let r4 = engine.evaluate_order_with_pending_buys(
        &intent("k-funds", OrderSide::Buy, 10, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r4.rejection_reason(), Some(RejectionReason::InsufficientFunds { .. })));
    assert_state_unchanged(&engine, b_funds.processed_idempotency_keys.len(), b_funds.order_timestamps.clone(), b_funds.cash_balance, b_funds.reserved_capital, "InsufficientFunds");
    engine.release_reservation(Money(9_999_900_00)).unwrap();

    // Retry same key after condition cleared MUST approve (no poisoned rejection cache).
    let retry_funds = engine.evaluate_order_with_pending_buys(
        &intent("k-funds", OrderSide::Buy, 10, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(retry_funds.is_approved(), "k-funds must approve after clearing funds shortfall");

    let r5 = engine.evaluate_order_with_pending_buys(
        &intent("k-exp", OrderSide::Buy, 100, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(PendingBuyExposure {
            for_instrument: Money(1_950_000_00),
            total: Money(1_950_000_00),
        }),
    );
    assert!(matches!(r5.rejection_reason(), Some(RejectionReason::ExceedsMaxExposure { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "ExceedsMaxExposure");

    let r6 = engine.evaluate_order_with_pending_buys(
        &intent("k-cap", OrderSide::Buy, 100, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(PendingBuyExposure {
            for_instrument: Money(0),
            total: Money(9_950_000_00),
        }),
    );
    assert!(matches!(r6.rejection_reason(), Some(RejectionReason::ExceedsMaxCapital { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "ExceedsMaxCapital");

    let r7 = engine.evaluate_order_with_pending_buys(
        &intent("k-mtm-unk", OrderSide::Buy, 10, 1_000_00, now_ms),
        Some(&fresh),
        &ValidatedMtmEvidence::Unknown { has_stale: true },
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r7.rejection_reason(), Some(RejectionReason::InvalidMarketData { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "UnknownMtm");

    let r8 = engine.evaluate_order_with_pending_buys(
        &intent("k-mtm-dd", OrderSide::Buy, 10, 1_000_00, now_ms),
        Some(&fresh),
        &ValidatedMtmEvidence::Complete {
            equity: Money(8_500_000_00),
        },
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r8.rejection_reason(), Some(RejectionReason::ExceedsMaxDrawdown { .. })));
    assert_state_unchanged(&engine, b.processed_idempotency_keys.len(), b.order_timestamps.clone(), b.cash_balance, b.reserved_capital, "MtmDrawdown");

    // Verify expired seed timestamp is still present because readonly rate check never called retain().
    assert!(engine.get_session_state().order_timestamps.contains(&(now_ms - 5_000)));

    // 2. OrderRateLimitExceeded with pending = Some(...) stays pure.
    engine.record_validated_admission("rl-1", now_ms);
    engine.record_validated_admission("rl-2", now_ms);
    let b_rl = engine.get_session_state();
    let r9 = engine.evaluate_order_with_pending_buys(
        &intent("k-rate", OrderSide::Buy, 1, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r9.rejection_reason(), Some(RejectionReason::OrderRateLimitExceeded { .. })));
    assert_state_unchanged(&engine, b_rl.processed_idempotency_keys.len(), b_rl.order_timestamps.clone(), b_rl.cash_balance, b_rl.reserved_capital, "OrderRateLimitExceeded");

    // 3. ExceedsDailyLossLimit & Cost-basis ExceedsMaxDrawdown stay pure.
    let loss_engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    loss_engine
        .restore_state(
            Money(10_000_000_00),
            Money::ZERO,
            Money(-600_000_00),
            Money(-600_000_00),
            Money::ZERO,
            HashMap::new(),
            false,
            Money(10_000_000_00),
            Money(10_000_000_00),
            HashMap::new(),
        )
        .unwrap();
    let b_loss = loss_engine.get_session_state();
    let r10 = loss_engine.evaluate_order_with_pending_buys(
        &intent("k-daily", OrderSide::Buy, 1, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r10.rejection_reason(), Some(RejectionReason::ExceedsDailyLossLimit { .. })));
    assert_state_unchanged(&loss_engine, 0, b_loss.order_timestamps, b_loss.cash_balance, b_loss.reserved_capital, "ExceedsDailyLossLimit");

    let dd_engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    dd_engine
        .restore_state(
            Money(8_500_000_00),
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
    let b_dd = dd_engine.get_session_state();
    let r11 = dd_engine.evaluate_order_with_pending_buys(
        &intent("k-cost-dd", OrderSide::Buy, 1, 1_000_00, now_ms),
        Some(&fresh),
        &ValidatedMtmEvidence::Complete {
            equity: Money(8_500_000_00),
        },
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(matches!(r11.rejection_reason(), Some(RejectionReason::ExceedsMaxDrawdown { .. })));
    assert_state_unchanged(&dd_engine, 0, b_dd.order_timestamps, b_dd.cash_balance, b_dd.reserved_capital, "CostDrawdown");
}

#[test]
fn prop_unmanaged_pending_none_retains_idempotency_cache() {
    let now_ms: u64 = 1_700_000_020_000;
    let engine = RiskEngine::new_with_starting_capital(base_config(), Money(10_000_000_00)).unwrap();
    let fresh = md("INFY", 1_000_00, 1_001_00, now_ms);
    let complete_ok = ValidatedMtmEvidence::Complete {
        equity: Money(10_000_000_00),
    };
    let fee = FeePolicyVersion::LegacyShare20V1;

    let first = engine.evaluate_order_with_pending_buys(
        &intent("unmanaged-rej", OrderSide::Buy, 2_000, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        None,
    );
    assert!(matches!(first.rejection_reason(), Some(RejectionReason::ExceedsMaxOrderSize { .. })));
    assert_eq!(engine.get_session_state().processed_idempotency_keys.len(), 1);

    // Same key remains cached as Rejected even if order parameters are shrunk.
    let second = engine.evaluate_order_with_pending_buys(
        &intent("unmanaged-rej", OrderSide::Buy, 1, 1_000_00, now_ms),
        Some(&fresh),
        &complete_ok,
        now_ms,
        fee,
        None,
    );
    assert_eq!(second, first);
}

#[test]
fn prop_exposure_live_disabled_and_overflow_invariants() {
    let now_ms: u64 = 1_700_000_030_000;
    let fresh = md("INFY", 1_000_00, 1_001_00, now_ms);
    let fee = FeePolicyVersion::LegacyShare20V1;

    // Permanent SIMULATION_ONLY gate.
    let mut live_cfg = base_config();
    live_cfg.live_trading_enabled = true;
    let live_engine = RiskEngine::new_with_starting_capital(live_cfg, Money(10_000_000_00)).unwrap();
    let live_dec = live_engine.evaluate_order_with_pending_buys(
        &intent("live-blocked", OrderSide::Buy, 1, 1_000_00, now_ms),
        Some(&fresh),
        &ValidatedMtmEvidence::Complete { equity: Money(10_000_000_00) },
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert_eq!(live_dec.rejection_reason(), Some(RejectionReason::LiveTradingDisabled));

    // Extreme i64::MAX boundary fails closed without panic or wrapping.
    let cfg = base_config();
    let engine = RiskEngine::new_with_starting_capital(cfg.clone(), Money(10_000_000_00)).unwrap();
    let extreme_dec = engine.evaluate_order_with_pending_buys(
        &intent("max-overflow", OrderSide::Buy, i64::MAX, i64::MAX, now_ms),
        Some(&fresh),
        &ValidatedMtmEvidence::Complete { equity: Money(10_000_000_00) },
        now_ms,
        fee,
        Some(zero_pending()),
    );
    assert!(!extreme_dec.is_approved());

    // Deterministic LCG sweep across 240 generated (price, qty, pending_sym, pending_total, cash_reserve) cases.
    let mut seed: u64 = 0x5EED_C0DE_0009_2026;
    let mut next_u64 = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };

    for i in 0..240usize {
        let price = ((next_u64() % 500_00) + 1_00) as i64;
        let qty = ((next_u64() % 4_000) + 1) as i64;
        let pending_sym = (next_u64() % 3_000_000_00) as i64;
        let extra_total = (next_u64() % 9_000_000_00) as i64;
        let pending_total = if i % 15 == 0 {
            pending_sym - 1 // intentionally invalid: total < for_instrument
        } else if i % 17 == 0 {
            -1 // intentionally invalid: negative
        } else {
            pending_sym + extra_total
        };
        let p_for_inst = if i % 17 == 0 { -1 } else { pending_sym };
        let pending = PendingBuyExposure {
            for_instrument: Money(p_for_inst),
            total: Money(pending_total),
        };
        let key = format!("prop-{i}");
        let decision = engine.evaluate_order_with_pending_buys(
            &intent(&key, OrderSide::Buy, qty, price, now_ms),
            Some(&fresh),
            &ValidatedMtmEvidence::Complete { equity: Money(10_000_000_00) },
            now_ms,
            fee,
            Some(pending),
        );
        let order_val = (price as i128) * (qty as i128);
        let required = fee
            .buy_reservation(Price(price), Qty(qty))
            .map(|m| m.0 as i128);

        if p_for_inst < 0 || pending_total < p_for_inst {
            assert!(!decision.is_approved(), "case {i}: invalid pending must fail closed");
        }
        if decision.is_approved() {
            let req = required.expect("approved buy must have valid fee reservation");
            assert!(order_val <= cfg.max_order_size.0 as i128, "case {i}: approved exceeds max_order_size");
            assert!(p_for_inst as i128 + req <= cfg.max_position_exposure.0 as i128, "case {i}: approved exceeds max_position_exposure");
            assert!(pending_total as i128 + req <= cfg.max_capital.0 as i128, "case {i}: approved exceeds max_capital");
        }
    }
    // Across all 240 validated calls, zero keys or timestamps were persisted.
    let st = engine.get_session_state();
    assert!(st.processed_idempotency_keys.is_empty());
    assert!(st.order_timestamps.is_empty());
}
