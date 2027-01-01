#![forbid(unsafe_code)]

//! QH-08A: adversarial concurrency suite for the real `RiskEngine` admission
//! seam (`desktop/src/risk-engine/src/lib.rs`, base `62494a8`).
//!
//! Scope: bounded multi-threaded contention (<= 8 threads, a few hundred
//! iterations each, no sleeps) against the production API only. Every
//! assertion is bound to behaviour documented in the crate's doc comments:
//!
//! * `evaluate_order_with_pending_buys(.., pending: Some(..))` is the
//!   validated-OMS seam. It is side-effect free: it never caches a decision
//!   (approval or rejection), never reserves funds and never consumes a
//!   rate-window slot. Serialization therefore belongs to the owning OMS,
//!   which must reserve inflow and publish the approval through
//!   `record_validated_admission`.
//! * `record_validated_admission` is the commit point: it publishes the
//!   approval and consumes exactly one rate-window slot.
//! * `pending: None` retains the legacy idempotency cache: a hash-map entry
//!   is inserted once under the state write lock and every racing caller
//!   receives the identical cached clone, consuming one slot on approval.
//! * `evaluate_reduce_only_exit` stays available under the emergency lock
//!   and never clears it; MTM drawdown latches the same lock atomically.
//! * `reserve_funds` / `release_reservation` / `apply_ledger_fill` are
//!   checked and atomic under the state lock.
//!
//! The suite does not run local `cargo test` (8 GB RAM guard); cloud CI
//! compiles and executes it. Compile-safety was verified against the exact
//! `lib.rs` / `core-types` definitions at the base commit.

use core_types::fees::FeePolicyVersion;
use core_types::{Money, Price, Qty};
use risk_engine::{
    MarketDataSnapshot, MtmObservation, OrderIntent, OrderSide, PendingBuyExposure,
    RejectionReason, RiskConfig, RiskDecision, RiskEngine, RiskError, ValidatedMtmEvidence,
};
use std::collections::HashMap;
use std::sync::{Arc, Barrier};
use std::thread;

const INSTRUMENT: &str = "INFY";
const NOW_MS: u64 = 1_700_100_000_000;
const PRICE_1: i64 = 1_000_00;
const FEE: FeePolicyVersion = FeePolicyVersion::LegacyShare20V1;

fn risk_config(rate_per_sec: u32) -> RiskConfig {
    RiskConfig {
        max_capital: Money(10_000_000_00),
        max_order_size: Money(1_000_000_00),
        max_position_exposure: Money(5_000_000_00),
        max_daily_loss: Money(500_000_00),
        max_drawdown: Money(1_000_000_00),
        max_mtm_drawdown: Money(2_000_000_00),
        max_mark_age_ms: 10_000,
        stale_data_threshold_ms: 5_000,
        max_order_rate_per_sec: rate_per_sec,
        live_trading_enabled: false,
        session_id: 8080,
    }
}

fn intent(key: &str, side: OrderSide, qty: i64, price: i64) -> OrderIntent {
    OrderIntent {
        idempotency_key: key.to_owned(),
        instrument_id: INSTRUMENT.to_owned(),
        side,
        quantity: Qty(qty),
        price: Price(price),
        timestamp_ms: NOW_MS,
    }
}

fn fresh_md(ts_ms: u64) -> MarketDataSnapshot {
    MarketDataSnapshot {
        instrument_id: INSTRUMENT.to_owned(),
        bid: Price(PRICE_1),
        ask: Price(PRICE_1 + 1_00),
        timestamp_ms: ts_ms,
    }
}

fn complete(equity: Money) -> ValidatedMtmEvidence {
    ValidatedMtmEvidence::Complete { equity }
}

fn zero_pending() -> PendingBuyExposure {
    PendingBuyExposure {
        for_instrument: Money::ZERO,
        total: Money::ZERO,
    }
}

/// Fee-inclusive exposure a legacy-policy one-share buy reserves.
fn required_for_one_share() -> Money {
    FEE.buy_reservation(Price(PRICE_1), Qty(1))
        .expect("legacy fee policy must price a one-share buy reservation")
}

fn emergency_decision() -> RiskDecision {
    RiskDecision::Rejected {
        reason: RejectionReason::EmergencyLock,
    }
}

// ---------------------------------------------------------------------------
// 1. Split admission seam: evaluation is pure, record_validated_admission is
//    the commit point that closes the seam.
// ---------------------------------------------------------------------------
#[test]
fn split_admission_evaluation_with_pending_is_pure_until_record_commits() {
    let start = Money(1_000_000_00);
    let evidence = complete(start);
    let md = fresh_md(NOW_MS);

    // (a) `pending: Some(..)` is the validated-OMS seam: side-effect free and
    // never cached, for approvals or rejections.
    let engine = RiskEngine::new_with_starting_capital(risk_config(1), start).unwrap();
    let first = engine.evaluate_order_with_pending_buys(
        &intent("seam-1", OrderSide::Buy, 1, PRICE_1),
        Some(&md),
        &evidence,
        NOW_MS,
        FEE,
        Some(zero_pending()),
    );
    assert_eq!(first, RiskDecision::Approved);

    let pure = engine.get_session_state();
    assert!(
        pure.processed_idempotency_keys.is_empty(),
        "pending: Some must not cache decisions"
    );
    assert!(
        pure.order_timestamps.is_empty(),
        "pending: Some must not consume the rate window"
    );
    assert_eq!(
        pure.reserved_capital,
        Money::ZERO,
        "evaluation must not reserve funds"
    );
    assert_eq!(pure.cash_balance, start);

    // The same key is re-validated, not served from a cache: an oversized
    // repeat is rejected and still leaves the state pure.
    let repeat = engine.evaluate_order_with_pending_buys(
        &intent("seam-1", OrderSide::Buy, 2_000, PRICE_1),
        Some(&md),
        &evidence,
        NOW_MS,
        FEE,
        Some(zero_pending()),
    );
    assert!(matches!(
        repeat.rejection_reason(),
        Some(RejectionReason::ExceedsMaxOrderSize { .. })
    ));
    let still_pure = engine.get_session_state();
    assert!(still_pure.processed_idempotency_keys.is_empty());
    assert!(still_pure.order_timestamps.is_empty());
    assert_eq!(still_pure.reserved_capital, Money::ZERO);

    // (b) `record_validated_admission` is the serial OMS commit point: it
    // publishes the approval under the key and consumes one rate-window slot.
    engine.record_validated_admission("seam-1", NOW_MS);
    let committed = engine.get_session_state();
    assert_eq!(
        committed.processed_idempotency_keys.get("seam-1"),
        Some(&RiskDecision::Approved)
    );
    assert_eq!(committed.order_timestamps, vec![NOW_MS]);
    assert_eq!(committed.reserved_capital, Money::ZERO);

    // (c) The committed record is visible to the next read-only rate check:
    // with max_order_rate_per_sec == 1 the following order is closed out.
    let second = engine.evaluate_order_with_pending_buys(
        &intent("seam-2", OrderSide::Buy, 1, PRICE_1),
        Some(&md),
        &evidence,
        NOW_MS,
        FEE,
        Some(zero_pending()),
    );
    assert_eq!(
        second.rejection_reason(),
        Some(RejectionReason::OrderRateLimitExceeded {
            current_ops: 1,
            max_ops: 1,
        })
    );
    let after_second = engine.get_session_state();
    assert_eq!(after_second.processed_idempotency_keys.len(), 1);
    assert_eq!(after_second.order_timestamps, vec![NOW_MS]);

    // (d) Reserving the committed order's fee-inclusive exposure shrinks the
    // available funds the next evaluation observes.
    let funded = RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap();
    let required = required_for_one_share();
    funded.record_validated_admission("funds-1", NOW_MS);
    let reserve_rest = Money(start.0 - required.0 + 1);
    funded.reserve_funds(reserve_rest).unwrap();
    assert_eq!(funded.available_funds(), Some(Money(required.0 - 1)));

    let underfunded = funded.evaluate_order_with_pending_buys(
        &intent("funds-2", OrderSide::Buy, 1, PRICE_1),
        Some(&md),
        &evidence,
        NOW_MS,
        FEE,
        Some(zero_pending()),
    );
    assert_eq!(
        underfunded.rejection_reason(),
        Some(RejectionReason::InsufficientFunds {
            required,
            available: Money(required.0 - 1),
        })
    );
    assert_eq!(
        funded.get_session_state().processed_idempotency_keys.len(),
        1
    );
}

// ---------------------------------------------------------------------------
// 2. The seam itself holds no mutual exclusion: concurrent evaluations all
//    pass, and only the serial OMS reservation closes the double-spend window.
// ---------------------------------------------------------------------------
#[test]
fn concurrent_split_admission_seam_needs_serial_oms_reservation() {
    let start = Money(150_000);
    let required = required_for_one_share();
    assert!(required.0 <= start.0, "one order must be affordable");
    assert!(
        required.0 * 2 > start.0,
        "two orders must exceed the starting capital"
    );

    let engine = Arc::new(RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap());
    const THREADS: usize = 4;
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for t in 0..THREADS {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let md = fresh_md(NOW_MS);
            let evidence = complete(start);
            barrier.wait();
            engine.evaluate_order_with_pending_buys(
                &intent(&format!("seam-race-{t}"), OrderSide::Buy, 1, PRICE_1),
                Some(&md),
                &evidence,
                NOW_MS,
                FEE,
                Some(zero_pending()),
            )
        }));
    }
    let decisions: Vec<RiskDecision> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();

    // Every concurrent evaluation sees the same pure state, so every order is
    // admitted: the evaluation seam provides no mutual exclusion.
    assert_eq!(decisions.len(), THREADS);
    assert!(
        decisions.iter().all(|d| *d == RiskDecision::Approved),
        "pending: Some evaluations must be pure and independent"
    );

    let pure = engine.get_session_state();
    assert!(pure.processed_idempotency_keys.is_empty());
    assert!(pure.order_timestamps.is_empty());
    assert_eq!(pure.reserved_capital, Money::ZERO);
    assert_eq!(pure.cash_balance, start);

    // The serial OMS closes the seam by reserving the fee-inclusive exposure
    // before the next admission: exactly one order fits.
    let mut accepted = 0usize;
    let mut refused = Vec::new();
    for _ in 0..THREADS {
        match engine.reserve_funds(required) {
            Ok(()) => accepted += 1,
            Err(err) => refused.push(err),
        }
    }
    assert_eq!(
        accepted, 1,
        "only one order may be reserved against the starting capital"
    );
    assert_eq!(refused.len(), THREADS - 1);
    assert!(refused
        .iter()
        .all(|e| matches!(e, RiskError::InsufficientFunds { .. })));

    let reserved = engine.get_session_state();
    assert_eq!(reserved.reserved_capital, required);
    assert_eq!(
        reserved.available_funds(),
        Some(Money(start.0 - required.0))
    );
    assert!(reserved.reserved_capital.0 <= reserved.cash_balance.0);
}

// ---------------------------------------------------------------------------
// 3. Contention stress: after every admission is recorded the engine state is
//    internally consistent.
// ---------------------------------------------------------------------------
#[test]
fn concurrent_recorded_admissions_preserve_consistent_engine_state() {
    let start = Money(1_000_000_00);
    let engine =
        Arc::new(RiskEngine::new_with_starting_capital(risk_config(10_000), start).unwrap());
    const THREADS: usize = 6;
    const ITERATIONS: usize = 40;
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for t in 0..THREADS {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let md = fresh_md(NOW_MS);
            let evidence = complete(start);
            barrier.wait();
            let mut approvals = 0usize;
            for i in 0..ITERATIONS {
                let key = format!("concurrent-{t}-{i}");
                let decision = engine.evaluate_order_with_pending_buys(
                    &intent(&key, OrderSide::Buy, 1, PRICE_1),
                    Some(&md),
                    &evidence,
                    NOW_MS,
                    FEE,
                    Some(zero_pending()),
                );
                if decision.is_approved() {
                    engine.record_validated_admission(&key, NOW_MS);
                    approvals += 1;
                }
            }
            (t, approvals)
        }));
    }
    let reports: Vec<(usize, usize)> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();
    let total_approvals: usize = reports.iter().map(|(_, approvals)| *approvals).sum();
    assert_eq!(
        total_approvals,
        THREADS * ITERATIONS,
        "generous limits must admit every distinct order"
    );

    let snap = engine.get_session_state();
    assert_eq!(snap.session_id, 8080);
    assert_eq!(snap.starting_capital, start);
    assert_eq!(
        snap.processed_idempotency_keys.len(),
        THREADS * ITERATIONS,
        "every recorded admission must publish exactly one key"
    );
    assert_eq!(
        snap.order_timestamps.len(),
        total_approvals,
        "rate-window slots must match committed approvals"
    );
    assert!(snap
        .processed_idempotency_keys
        .values()
        .all(|d| *d == RiskDecision::Approved));
    assert!(snap.order_timestamps.iter().all(|ts| *ts == NOW_MS));
    for t in 0..THREADS {
        for i in 0..ITERATIONS {
            assert!(snap
                .processed_idempotency_keys
                .contains_key(&format!("concurrent-{t}-{i}")));
        }
    }
    assert_eq!(snap.reserved_capital, Money::ZERO);
    assert_eq!(snap.cash_balance, start);
    assert_eq!(snap.available_funds(), Some(start));
    assert!(snap.reserved_capital.0 <= snap.cash_balance.0);
    assert_eq!(snap.current_capital, snap.cash_balance);
    assert!(!snap.emergency_locked);
    assert!(!engine.is_emergency_locked());
    assert_eq!(snap.realized_pnl, Money::ZERO);
    assert_eq!(snap.daily_pnl, Money::ZERO);

    // A post-storm read must still succeed: the state lock is not poisoned.
    let after = engine.get_session_state();
    assert_eq!(after.processed_idempotency_keys.len(), THREADS * ITERATIONS);
    assert_eq!(after.order_timestamps.len(), total_approvals);
}

// ---------------------------------------------------------------------------
// 4. Idempotency cache races: one key, many threads, one decision, one slot.
// ---------------------------------------------------------------------------
#[test]
fn idempotency_cache_race_returns_identical_decision_and_single_timestamp() {
    let start = Money(1_000_000_00);
    let md = fresh_md(NOW_MS);

    // (a) Concurrent legacy (`pending: None`) evaluations of one key collapse
    // onto a single cached approval and a single rate-window slot.
    let engine = Arc::new(RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap());
    const THREADS: usize = 8;
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let md = fresh_md(NOW_MS);
            barrier.wait();
            engine.evaluate_order_with_pending_buys(
                &intent("cache-approve", OrderSide::Buy, 1, PRICE_1),
                Some(&md),
                &complete(start),
                NOW_MS,
                FEE,
                None,
            )
        }));
    }
    let decisions: Vec<RiskDecision> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();
    assert_eq!(decisions.len(), THREADS);
    assert!(
        decisions.iter().all(|d| *d == RiskDecision::Approved),
        "a racing cache must never yield a torn decision"
    );
    let snap = engine.get_session_state();
    assert_eq!(snap.processed_idempotency_keys.len(), 1);
    assert_eq!(
        snap.processed_idempotency_keys.get("cache-approve"),
        Some(&RiskDecision::Approved)
    );
    assert_eq!(
        snap.order_timestamps,
        vec![NOW_MS],
        "one cached approval must consume one rate slot"
    );

    // Repeated evaluation of the committed key returns the cached clone.
    let repeat = engine.evaluate_order_with_pending_buys(
        &intent("cache-approve", OrderSide::Buy, 1, PRICE_1),
        Some(&md),
        &complete(start),
        NOW_MS,
        FEE,
        None,
    );
    assert_eq!(repeat, RiskDecision::Approved);
    assert_eq!(engine.get_session_state().order_timestamps.len(), 1);

    // (b) A cached rejection is likewise shared by every racing thread and
    // never consumes a rate-window slot.
    let rejecting =
        Arc::new(RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap());
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let rejecting = Arc::clone(&rejecting);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let md = fresh_md(NOW_MS);
            barrier.wait();
            rejecting.evaluate_order_with_pending_buys(
                &intent("cache-reject", OrderSide::Buy, 2_000, PRICE_1),
                Some(&md),
                &complete(start),
                NOW_MS,
                FEE,
                None,
            )
        }));
    }
    let rejections: Vec<RiskDecision> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();
    let expected_rejection = RiskDecision::Rejected {
        reason: RejectionReason::ExceedsMaxOrderSize {
            order: Money(2_000 * PRICE_1),
            max: Money(1_000_000_00),
        },
    };
    assert!(
        rejections.iter().all(|d| *d == expected_rejection),
        "every racing thread must observe the identical cached rejection"
    );
    let rejected_snap = rejecting.get_session_state();
    assert_eq!(rejected_snap.processed_idempotency_keys.len(), 1);
    assert!(rejected_snap.order_timestamps.is_empty());

    // (c) After the OMS commits an admission, the key resolves to Approved.
    let committed = RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap();
    committed.record_validated_admission("recorded-key", NOW_MS);
    let resolved = committed.evaluate_order_with_pending_buys(
        &intent("recorded-key", OrderSide::Buy, 2_000, PRICE_1),
        Some(&md),
        &complete(start),
        NOW_MS,
        FEE,
        None,
    );
    assert_eq!(
        resolved,
        RiskDecision::Approved,
        "a committed key must resolve to its recorded approval"
    );
    assert_eq!(committed.get_session_state().order_timestamps, vec![NOW_MS]);
}

// ---------------------------------------------------------------------------
// 5. Emergency lock race: buys are closed out, reduce-only exits stay open.
// ---------------------------------------------------------------------------
#[test]
fn emergency_lock_latch_race_blocks_buys_and_preserves_reduce_only_exit() {
    let start = Money(1_000_000_00);
    let engine =
        Arc::new(RiskEngine::new_with_starting_capital(risk_config(10_000), start).unwrap());
    // Seed confirmed inventory so the reduce-only exit path has shares to sell.
    engine
        .apply_fill(INSTRUMENT, OrderSide::Buy, Qty(10), Price(PRICE_1))
        .unwrap();

    const THREADS: usize = 6;
    const PRE: usize = 48;
    const POST: usize = 16;
    const EXITS: usize = 8;
    let start_barrier = Arc::new(Barrier::new(THREADS + 1));
    let locked_barrier = Arc::new(Barrier::new(THREADS + 1));
    let mut handles = Vec::with_capacity(THREADS);
    for t in 0..THREADS {
        let engine = Arc::clone(&engine);
        let start_barrier = Arc::clone(&start_barrier);
        let locked_barrier = Arc::clone(&locked_barrier);
        handles.push(thread::spawn(move || {
            let md = fresh_md(NOW_MS);
            let evidence = complete(start);
            start_barrier.wait();
            let mut pre = Vec::with_capacity(PRE);
            for i in 0..PRE {
                pre.push(engine.evaluate_order_with_pending_buys(
                    &intent(&format!("lock-pre-{t}-{i}"), OrderSide::Buy, 1, PRICE_1),
                    Some(&md),
                    &evidence,
                    NOW_MS,
                    FEE,
                    Some(zero_pending()),
                ));
            }
            locked_barrier.wait();
            let mut post = Vec::with_capacity(POST);
            for i in 0..POST {
                post.push(engine.evaluate_order_with_pending_buys(
                    &intent(&format!("lock-post-{t}-{i}"), OrderSide::Buy, 1, PRICE_1),
                    Some(&md),
                    &evidence,
                    NOW_MS,
                    FEE,
                    Some(zero_pending()),
                ));
            }
            let mut exits = Vec::with_capacity(EXITS);
            for i in 0..EXITS {
                exits.push(engine.evaluate_reduce_only_exit(
                    &intent(&format!("exit-{t}-{i}"), OrderSide::Sell, 1, PRICE_1),
                    Some(&md),
                    NOW_MS,
                ));
            }
            (pre, post, exits)
        }));
    }
    start_barrier.wait();
    engine.engage_emergency_lock();
    locked_barrier.wait();
    let reports: Vec<(Vec<RiskDecision>, Vec<RiskDecision>, Vec<RiskDecision>)> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();

    let emergency = emergency_decision();
    assert!(engine.is_emergency_locked());
    let mut exit_approvals = 0usize;
    for (pre, post, exits) in reports {
        // The pre-lock phase raced with `engage_emergency_lock`: each worker
        // may only move from Approved to EmergencyLock, never back.
        let mut saw_lock = false;
        for (i, decision) in pre.iter().enumerate() {
            match decision.rejection_reason() {
                None => assert!(
                    !saw_lock,
                    "buy approved after the emergency lock was observed (index {i})"
                ),
                Some(RejectionReason::EmergencyLock) => saw_lock = true,
                Some(other) => panic!("unexpected pre-lock rejection: {other:?}"),
            }
        }
        // The post-lock phase strictly happens-after the lock was engaged.
        for (i, decision) in post.iter().enumerate() {
            assert_eq!(
                *decision, emergency,
                "buy {i} after the lock must be rejected with EmergencyLock"
            );
        }
        // Reduce-only exits remain available and never clear the lock.
        for (i, decision) in exits.iter().enumerate() {
            assert_eq!(
                *decision,
                RiskDecision::Approved,
                "reduce-only exit {i} must stay available under the emergency lock"
            );
            exit_approvals += 1;
        }
        assert!(engine.is_emergency_locked());
    }

    assert_eq!(exit_approvals, THREADS * EXITS);
    let snap = engine.get_session_state();
    assert!(snap.emergency_locked);
    assert_eq!(
        snap.order_timestamps.len(),
        exit_approvals,
        "only approved reduce-only exits may consume rate slots"
    );
    assert!(snap.order_timestamps.iter().all(|ts| *ts == NOW_MS));
    assert_eq!(
        snap.processed_idempotency_keys.len(),
        exit_approvals,
        "locked buy rejections must not be cached"
    );
    assert!(!snap
        .processed_idempotency_keys
        .contains_key("lock-post-0-0"));
    assert_eq!(
        snap.processed_idempotency_keys.get("exit-0-0"),
        Some(&RiskDecision::Approved)
    );
    assert_eq!(snap.reserved_capital, Money::ZERO);
    assert_eq!(snap.cash_balance, Money(start.0 - 10 * PRICE_1));
    assert!(snap.reserved_capital.0 <= snap.cash_balance.0);
    assert_eq!(
        snap.positions.get(INSTRUMENT).map(|p| p.quantity),
        Some(Qty(10))
    );
}

// ---------------------------------------------------------------------------
// 6. Validated MTM breaker: latched in one critical section, monotonic latch
//    for concurrent buys, peak never ratcheted down, lock never cleared.
// ---------------------------------------------------------------------------
#[test]
fn validated_mtm_breaker_latches_under_concurrent_buys() {
    let start = Money(1_000_000_00);
    let mut cfg = risk_config(10_000);
    cfg.max_mtm_drawdown = Money(1_000_00);
    let engine = Arc::new(RiskEngine::new_with_starting_capital(cfg, start).unwrap());

    // Deterministic contract: Unknown never ratchets the peak or latches.
    assert_eq!(
        engine.observe_validated_mtm(&ValidatedMtmEvidence::Unknown { has_stale: true }),
        MtmObservation::Unknown { has_stale: true }
    );
    assert!(!engine.is_emergency_locked());
    assert_eq!(engine.get_session_state().max_peak_equity, start);

    // An at-peak observation ratchets nothing and does not trip the breaker.
    assert_eq!(
        engine.observe_validated_mtm(&complete(start)),
        MtmObservation::Complete {
            equity: start,
            peak: start,
            drawdown: Some(Money::ZERO),
            breaker_tripped: false,
        }
    );
    assert!(!engine.is_emergency_locked());

    const THREADS: usize = 6;
    const RACE_ITERS: usize = 96;
    const POST_ITERS: usize = 12;
    let start_barrier = Arc::new(Barrier::new(THREADS + 1));
    let latched_barrier = Arc::new(Barrier::new(THREADS + 1));
    let mut handles = Vec::with_capacity(THREADS);
    for t in 0..THREADS {
        let engine = Arc::clone(&engine);
        let start_barrier = Arc::clone(&start_barrier);
        let latched_barrier = Arc::clone(&latched_barrier);
        handles.push(thread::spawn(move || {
            let md = fresh_md(NOW_MS);
            let evidence = complete(start);
            start_barrier.wait();
            let mut race = Vec::with_capacity(RACE_ITERS);
            for i in 0..RACE_ITERS {
                race.push(engine.evaluate_order_with_pending_buys(
                    &intent(&format!("mtm-{t}-{i}"), OrderSide::Buy, 1, PRICE_1),
                    Some(&md),
                    &evidence,
                    NOW_MS,
                    FEE,
                    Some(zero_pending()),
                ));
            }
            latched_barrier.wait();
            let mut post = Vec::with_capacity(POST_ITERS);
            for i in 0..POST_ITERS {
                post.push(engine.evaluate_order_with_pending_buys(
                    &intent(&format!("mtm-post-{t}-{i}"), OrderSide::Buy, 1, PRICE_1),
                    Some(&md),
                    &evidence,
                    NOW_MS,
                    FEE,
                    Some(zero_pending()),
                ));
            }
            (race, post)
        }));
    }
    start_barrier.wait();
    // A breaching validated equity latches the breaker inside the state lock.
    let breach_equity = Money(start.0 - 1_000_01);
    assert_eq!(
        engine.observe_validated_mtm(&complete(breach_equity)),
        MtmObservation::Complete {
            equity: breach_equity,
            peak: start,
            drawdown: Some(Money(1_000_01)),
            breaker_tripped: true,
        }
    );
    assert!(engine.is_emergency_locked());
    // Re-observing the same breach never reports a second trip.
    assert_eq!(
        engine.observe_validated_mtm(&complete(breach_equity)),
        MtmObservation::Complete {
            equity: breach_equity,
            peak: start,
            drawdown: Some(Money(1_000_01)),
            breaker_tripped: false,
        }
    );
    latched_barrier.wait();
    let reports: Vec<(Vec<RiskDecision>, Vec<RiskDecision>)> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();

    let emergency = emergency_decision();
    for (race, post) in reports {
        let mut saw_lock = false;
        for (i, decision) in race.iter().enumerate() {
            match decision.rejection_reason() {
                None => assert!(
                    !saw_lock,
                    "buy approved after the MTM breaker latched (index {i})"
                ),
                Some(RejectionReason::EmergencyLock) => saw_lock = true,
                Some(other) => panic!("unexpected MTM race rejection: {other:?}"),
            }
        }
        for (i, decision) in post.iter().enumerate() {
            assert_eq!(
                *decision, emergency,
                "buy {i} after the breaker latch must be rejected with EmergencyLock"
            );
        }
    }

    let snap = engine.get_session_state();
    assert!(snap.emergency_locked);
    assert_eq!(
        snap.max_peak_equity, start,
        "a sub-peak breach must not ratchet the peak"
    );
    assert!(snap.processed_idempotency_keys.is_empty());
    assert!(snap.order_timestamps.is_empty());
    assert_eq!(snap.reserved_capital, Money::ZERO);
    assert_eq!(snap.cash_balance, start);

    // Unknown evidence after the latch neither clears nor re-trips the lock.
    assert_eq!(
        engine.observe_validated_mtm(&ValidatedMtmEvidence::Unknown { has_stale: false }),
        MtmObservation::Unknown { has_stale: false }
    );
    assert!(engine.is_emergency_locked());

    // A restore can never clear the latched breaker.
    engine
        .restore_state(
            start,
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
            Money::ZERO,
            HashMap::new(),
            false,
            start,
            start,
            HashMap::new(),
        )
        .unwrap();
    assert!(engine.is_emergency_locked());
}

// ---------------------------------------------------------------------------
// 7. Concurrent reservations, ledger fills and state snapshots.
// ---------------------------------------------------------------------------
#[test]
fn concurrent_reserve_release_ledger_fill_snapshots_hold_accounting_invariants() {
    let start = Money(1_000_000_00);
    let engine = Arc::new(RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap());
    const RESERVERS: usize = 3;
    const RESERVE_ITERS: usize = 128;
    const FILLERS: usize = 2;
    const FILL_ITERS: usize = 64;
    const READERS: usize = 2;
    const READ_ITERS: usize = 256;
    const GREEDY_ITERS: usize = 64;
    let fill_delta = Money(2_500);
    let fill_fee = Money(1);
    let barrier = Arc::new(Barrier::new(RESERVERS + FILLERS + READERS + 1));

    let mut reserver_handles = Vec::with_capacity(RESERVERS);
    for t in 0..RESERVERS {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        reserver_handles.push(thread::spawn(move || {
            barrier.wait();
            let mut reserved = 0usize;
            let mut released = 0usize;
            for i in 0..RESERVE_ITERS {
                let amount = Money(1_000 + (t as i64) * 37 + i as i64);
                match engine.reserve_funds(amount) {
                    Ok(()) => {
                        reserved += 1;
                        assert!(
                            engine.release_reservation(amount).is_ok(),
                            "a thread's own reservation must always be releasable"
                        );
                        released += 1;
                    }
                    Err(RiskError::InsufficientFunds { .. }) => {}
                    Err(other) => panic!("unexpected reservation error: {other:?}"),
                }
                let available = engine
                    .available_funds()
                    .expect("available funds must stay representable");
                assert!(available.0 >= 0, "available funds must never go negative");
            }
            (reserved, released)
        }));
    }

    let mut filler_handles = Vec::with_capacity(FILLERS);
    for _ in 0..FILLERS {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        filler_handles.push(thread::spawn(move || {
            barrier.wait();
            for _ in 0..FILL_ITERS {
                engine
                    .apply_ledger_fill(INSTRUMENT, fill_fee, fill_delta, Money::ZERO, None)
                    .expect("paper ledger fill posting must succeed");
            }
        }));
    }

    let mut reader_handles = Vec::with_capacity(READERS);
    for _ in 0..READERS {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        reader_handles.push(thread::spawn(move || {
            barrier.wait();
            let mut observed = 0usize;
            for _ in 0..READ_ITERS {
                let snap = engine.get_session_state();
                assert!(
                    snap.reserved_capital.0 >= 0,
                    "reserved capital must never be negative"
                );
                assert!(
                    snap.reserved_capital.0 <= snap.cash_balance.0,
                    "reserved capital must never exceed cash"
                );
                assert!(
                    snap.cash_balance.0 >= snap.starting_capital.0,
                    "cash-only postings only add cash"
                );
                assert_eq!(
                    snap.available_funds(),
                    Some(Money(snap.cash_balance.0 - snap.reserved_capital.0))
                );
                assert_eq!(
                    snap.current_capital, snap.cash_balance,
                    "mirrored capital must track the cash balance"
                );
                assert_eq!(
                    snap.max_peak_capital, snap.max_cost_basis_equity,
                    "mirrored peaks must stay in sync"
                );
                assert!(
                    snap.max_cost_basis_equity.0 >= snap.cash_balance.0,
                    "the cost-basis peak must dominate current equity"
                );
                assert!(snap.cumulative_fees.0 >= 0);
                assert_eq!(snap.realized_pnl, Money::ZERO);
                assert_eq!(snap.daily_pnl, Money::ZERO);
                assert!(
                    snap.positions.is_empty(),
                    "a cash-only fill must not materialise a position"
                );
                assert!(!snap.emergency_locked);
                let live_available = engine
                    .available_funds()
                    .expect("available funds must stay representable");
                assert!(live_available.0 >= 0);
                observed += 1;
            }
            observed
        }));
    }

    let greedy = {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            let mut rejected = 0usize;
            for _ in 0..GREEDY_ITERS {
                match engine.reserve_funds(Money(200_000_000)) {
                    Err(RiskError::InsufficientFunds { .. }) => rejected += 1,
                    other => panic!("an unaffordable reservation must be rejected, got {other:?}"),
                }
            }
            rejected
        })
    };

    let mut total_reserved = 0usize;
    let mut total_released = 0usize;
    for handle in reserver_handles {
        let (reserved, released) = handle.join().expect("reserver panicked");
        total_reserved += reserved;
        total_released += released;
    }
    for handle in filler_handles {
        handle.join().expect("filler panicked");
    }
    let mut snapshots = 0usize;
    for handle in reader_handles {
        snapshots += handle.join().expect("reader panicked");
    }
    assert_eq!(greedy.join().expect("greedy panicked"), GREEDY_ITERS);

    assert_eq!(
        total_reserved,
        RESERVERS * RESERVE_ITERS,
        "ample cash must admit every reservation"
    );
    assert_eq!(
        total_released, total_reserved,
        "every reservation must be fully released"
    );
    assert_eq!(snapshots, READERS * READ_ITERS);

    let snap = engine.get_session_state();
    let fills = (FILLERS * FILL_ITERS) as i64;
    let expected_cash = Money(start.0 + fills * fill_delta.0);
    assert_eq!(snap.cash_balance, expected_cash);
    assert_eq!(snap.reserved_capital, Money::ZERO);
    assert_eq!(snap.available_funds(), Some(expected_cash));
    assert_eq!(snap.cumulative_fees, Money(fills * fill_fee.0));
    assert_eq!(snap.realized_pnl, Money::ZERO);
    assert_eq!(snap.daily_pnl, Money::ZERO);
    assert_eq!(
        snap.max_cost_basis_equity, expected_cash,
        "monotonic cash-only fills must ratchet the cost-basis peak to the final cash"
    );
    assert_eq!(snap.max_peak_capital, expected_cash);
    assert_eq!(snap.current_capital, expected_cash);
    assert!(snap.positions.is_empty());
    assert!(snap.processed_idempotency_keys.is_empty());
    assert!(snap.order_timestamps.is_empty());
    assert!(!snap.emergency_locked);
}

// ---------------------------------------------------------------------------
// 8. Reservation bounds: unavailable, negative, over-release, and racing
//    reservations at exactly the available amount.
// ---------------------------------------------------------------------------
#[test]
fn reservation_bounds_reject_unavailable_negative_and_over_release() {
    let engine = RiskEngine::new_with_starting_capital(risk_config(64), Money(50_000_000)).unwrap();
    assert_eq!(engine.available_funds(), Some(Money(50_000_000)));

    assert_eq!(
        engine.reserve_funds(Money(60_000_000)),
        Err(RiskError::InsufficientFunds {
            required: Money(60_000_000),
            available: Money(50_000_000),
        })
    );
    assert_eq!(
        engine.reserve_funds(Money(-1)),
        Err(RiskError::InsufficientFunds {
            required: Money(-1),
            available: Money::ZERO,
        })
    );
    let untouched = engine.get_session_state();
    assert_eq!(untouched.reserved_capital, Money::ZERO);
    assert_eq!(untouched.available_funds(), Some(Money(50_000_000)));

    engine.reserve_funds(Money(1_000_00)).unwrap();
    engine.reserve_funds(Money::ZERO).unwrap();
    assert_eq!(engine.get_session_state().reserved_capital, Money(1_000_00));
    assert_eq!(engine.available_funds(), Some(Money(50_000_000 - 1_000_00)));
    // Over-release fails closed and leaves the reservation intact.
    assert_eq!(
        engine.release_reservation(Money(1_000_01)),
        Err(RiskError::Overflow)
    );
    assert_eq!(engine.get_session_state().reserved_capital, Money(1_000_00));
    engine.release_reservation(Money(1_000_00)).unwrap();
    assert_eq!(engine.get_session_state().reserved_capital, Money::ZERO);
    assert_eq!(engine.available_funds(), Some(Money(50_000_000)));

    // Racing releases of one reservation: exactly one may consume it.
    const THREADS: usize = 4;
    let shared = Arc::new(
        RiskEngine::new_with_starting_capital(risk_config(64), Money(50_000_000)).unwrap(),
    );
    shared.reserve_funds(Money(7_000_00)).unwrap();
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let shared = Arc::clone(&shared);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            shared.release_reservation(Money(7_000_00))
        }));
    }
    let outcomes: Vec<Result<(), RiskError>> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();
    let mut released_ok = 0usize;
    let mut over_released = 0usize;
    for outcome in outcomes {
        match outcome {
            Ok(()) => released_ok += 1,
            Err(RiskError::Overflow) => over_released += 1,
            other => panic!("unexpected release outcome: {other:?}"),
        }
    }
    assert_eq!(
        released_ok, 1,
        "exactly one racing release may consume the reservation"
    );
    assert_eq!(
        over_released,
        THREADS - 1,
        "every other release must fail closed without mutating state"
    );
    let after = shared.get_session_state();
    assert_eq!(
        after.reserved_capital,
        Money::ZERO,
        "reserved capital must never wrap below zero"
    );
    assert_eq!(after.available_funds(), Some(Money(50_000_000)));

    // Racing reservations of exactly the available amount: at most one wins.
    let tight = Arc::new(
        RiskEngine::new_with_starting_capital(risk_config(64), Money(100_000_00)).unwrap(),
    );
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let tight = Arc::clone(&tight);
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            tight.reserve_funds(Money(100_000_00))
        }));
    }
    let outcomes: Vec<Result<(), RiskError>> = handles
        .into_iter()
        .map(|h| h.join().expect("worker panicked"))
        .collect();
    let mut accepted = 0usize;
    let mut refused = 0usize;
    for outcome in outcomes {
        match outcome {
            Ok(()) => accepted += 1,
            Err(RiskError::InsufficientFunds { .. }) => refused += 1,
            other => panic!("unexpected reservation outcome: {other:?}"),
        }
    }
    assert_eq!(
        accepted, 1,
        "a full-capital reservation may succeed at most once"
    );
    assert_eq!(refused, THREADS - 1);
    let tight_snap = tight.get_session_state();
    assert_eq!(tight_snap.reserved_capital, Money(100_000_00));
    assert_eq!(tight_snap.available_funds(), Some(Money::ZERO));
    assert_eq!(
        tight_snap.reserved_capital.0, tight_snap.cash_balance.0,
        "a winning reservation may sit exactly at the cash balance"
    );
}

// ---------------------------------------------------------------------------
// 9. An underwater reservation (reserved > cash) must fail closed.
// ---------------------------------------------------------------------------
#[test]
fn reserved_capital_above_cash_fails_closed() {
    let start = Money(1_000_000_00);
    let required = required_for_one_share();
    let engine = RiskEngine::new_with_starting_capital(risk_config(64), start).unwrap();
    engine.reserve_funds(Money(500_000_00)).unwrap();
    // A posted debit can legitimately push cash below the outstanding reserve.
    engine
        .apply_ledger_fill(
            INSTRUMENT,
            Money::ZERO,
            Money(-600_000_00),
            Money::ZERO,
            None,
        )
        .unwrap();

    let snap = engine.get_session_state();
    assert_eq!(snap.cash_balance, Money(400_000_00));
    assert_eq!(snap.reserved_capital, Money(500_000_00));
    assert!(snap.reserved_capital.0 > snap.cash_balance.0);
    // `available_funds()` is a signed `checked_sub`: an underwater reserve yields
    // a negative figure (not `None`), and every admission path must still reject.
    let underwater = Money(-100_000_00);
    assert_eq!(snap.available_funds(), Some(underwater));
    assert_eq!(engine.available_funds(), Some(underwater));

    // Every risk-increasing evaluation fails closed against the negative figure.
    let decision = engine.evaluate_order_with_pending_buys(
        &intent("underwater-buy", OrderSide::Buy, 1, PRICE_1),
        Some(&fresh_md(NOW_MS)),
        &complete(start),
        NOW_MS,
        FEE,
        Some(zero_pending()),
    );
    assert_eq!(
        decision.rejection_reason(),
        Some(RejectionReason::InsufficientFunds {
            required,
            available: underwater,
        })
    );
    assert!(matches!(
        engine.reserve_funds(Money(1)),
        Err(RiskError::InsufficientFunds { .. })
    ));
    assert_eq!(engine.available_funds(), Some(underwater));

    let after = engine.get_session_state();
    assert!(after.processed_idempotency_keys.is_empty());
    assert!(after.order_timestamps.is_empty());
    assert_eq!(after.reserved_capital, Money(500_000_00));
}

// ---------------------------------------------------------------------------
// 10. CHARACTERISATION: `record_validated_admission` trusts its caller and is
//     not de-duplicated. Both sharp edges are recorded here (not blessed as
//     invariants) because the doc comment makes the serial OMS the owner of
//     commit-once semantics.
// ---------------------------------------------------------------------------
#[test]
fn record_validated_admission_commit_sharp_edges_are_caller_owned() {
    let start = Money(1_000_000_00);

    // (a) The approved key is inserted once, but a rate-window slot is
    // consumed on EVERY commit call, so a retried commit double-counts.
    let engine = RiskEngine::new_with_starting_capital(risk_config(2), start).unwrap();
    engine.record_validated_admission("dup-commit", NOW_MS);
    engine.record_validated_admission("dup-commit", NOW_MS);
    let doubled = engine.get_session_state();
    assert_eq!(doubled.processed_idempotency_keys.len(), 1);
    assert_eq!(doubled.order_timestamps, vec![NOW_MS, NOW_MS]);
    let blocked = engine.evaluate_order_with_pending_buys(
        &intent("after-dup", OrderSide::Buy, 1, PRICE_1),
        Some(&fresh_md(NOW_MS)),
        &complete(start),
        NOW_MS,
        FEE,
        Some(zero_pending()),
    );
    assert_eq!(
        blocked.rejection_reason(),
        Some(RejectionReason::OrderRateLimitExceeded {
            current_ops: 2,
            max_ops: 2,
        })
    );

    // (b) The commit overwrites whatever decision is already cached for the
    // key, including a cached rejection.
    let poor = RiskEngine::new_with_starting_capital(risk_config(64), Money(1_000_00)).unwrap();
    let md = fresh_md(NOW_MS);
    let proof = complete(Money(1_000_000_00));
    let required = FEE
        .buy_reservation(Price(PRICE_1), Qty(10))
        .expect("legacy fee policy must price ten shares");
    let first = poor.evaluate_order_with_pending_buys(
        &intent("flip-me", OrderSide::Buy, 10, PRICE_1),
        Some(&md),
        &proof,
        NOW_MS,
        FEE,
        None,
    );
    assert_eq!(
        first.rejection_reason(),
        Some(RejectionReason::InsufficientFunds {
            required,
            available: Money(1_000_00),
        })
    );
    assert_eq!(
        poor.get_session_state()
            .processed_idempotency_keys
            .get("flip-me"),
        Some(&first)
    );

    poor.record_validated_admission("flip-me", NOW_MS);
    assert_eq!(
        poor.get_session_state()
            .processed_idempotency_keys
            .get("flip-me"),
        Some(&RiskDecision::Approved),
        "the caller-owned commit unconditionally publishes Approved"
    );
    let after_flip = poor.evaluate_order_with_pending_buys(
        &intent("flip-me", OrderSide::Buy, 10, PRICE_1),
        Some(&md),
        &proof,
        NOW_MS,
        FEE,
        None,
    );
    assert_eq!(
        after_flip,
        RiskDecision::Approved,
        "the overwritten cache entry now authorizes the order"
    );
    let final_snap = poor.get_session_state();
    assert_eq!(final_snap.order_timestamps, vec![NOW_MS]);
    assert_eq!(final_snap.reserved_capital, Money::ZERO);
    assert_eq!(final_snap.cash_balance, Money(1_000_00));
}
