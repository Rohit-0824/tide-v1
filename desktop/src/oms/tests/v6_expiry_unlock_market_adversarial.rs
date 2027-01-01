#![forbid(unsafe_code)]

//! QH-09A adversarial verification for previously untested OrderManager paths:
//! `expire_order`, `unlock_emergency_if`, direct `observe_normalized_market`,
//! multi-lot `extra_cost_qty` FIFO conservation, and checked-overflow boundaries.
//!
//! Every assertion below is derived from the production contracts in
//! `desktop/src/oms/src/lib.rs`, `ledger.rs`, and `market-data/src/contracts.rs`.

use core_types::fees::FeePolicyVersion;
use core_types::{Money, Price, Qty, Side};
use market_data::{
    InstrumentId, MarketDataConfig, MarketDataError, Normalizer, PriceLevelInput, RawSnapshot,
    SourceClass, SourceEvent, StreamId, DEFAULT_MAX_MARK_AGE_MS,
};
use oms::ledger::LedgerError;
use oms::{ObservationOutcome, OmsError, OrderManager, OrderState, UnlockAuthorization};
use risk_engine::{RiskConfig, SessionStatus};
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
        "tide-v6-qh09a-{tag}-{}-{nanos}-{seq}",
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
        max_mark_age_ms: 60_000,
        stale_data_threshold_ms: 60_000,
        max_order_rate_per_sec: 10_000,
        live_trading_enabled: false,
        session_id: 909,
    }
}

fn raw_snapshot(
    stream: &str,
    symbol: &str,
    bid: i64,
    ask: i64,
    source_time_ms: u64,
    source_class: SourceClass,
    sequence: Option<u64>,
) -> RawSnapshot {
    RawSnapshot {
        stream_id: StreamId::new(stream).unwrap(),
        instrument_id: InstrumentId::new(symbol).unwrap(),
        source_class,
        sequence,
        source_time_ms,
        bids: vec![PriceLevelInput {
            price_paise: bid,
            qty_shares: 100_000,
        }],
        asks: vec![PriceLevelInput {
            price_paise: ask,
            qty_shares: 100_000,
        }],
        last_trade: None,
    }
}

fn normalizer_for(
    stream: &str,
    symbol: &str,
    bid: i64,
    ask: i64,
    source_time_ms: u64,
    risk_now_ms: u64,
) -> (Normalizer, Vec<(String, String)>) {
    let mut n = Normalizer::new(MarketDataConfig::default());
    let ev = SourceEvent::Snapshot(raw_snapshot(
        stream,
        symbol,
        bid,
        ask,
        source_time_ms,
        SourceClass::Synthetic,
        Some(1),
    ));
    n.normalize(ev, risk_now_ms).unwrap();
    (n, vec![(stream.to_string(), symbol.to_string())])
}

fn fill_event(
    order_id: u64,
    symbol: &str,
    side: Side,
    price: Price,
    cumulative_qty: Qty,
    timestamp_ns: u64,
) -> ExecutionEvent {
    ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id,
        symbol: symbol.to_string(),
        side,
        price,
        qty: cumulative_qty,
        cumulative_qty,
        timestamp_ns,
    }
}

// ---------------------------------------------------------------------------
// 1. expire_order on a pending buy order
// ---------------------------------------------------------------------------

#[test]
fn expire_order_on_pending_buy_releases_reservation_and_blocks_late_fill_and_cancel() {
    let start = Money(2_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start), None, 301, 7001, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = normalizer_for("md-qh09a-1", "RELIANCE", 9_999, 10_001, 1_000, 1_000);

    let oid = oms
        .submit_order_validated(
            "expire-pending-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(100),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_eq!(oid, 1);
    assert_eq!(oms.get_order(oid).unwrap().state, OrderState::Accepted);
    // 100 shares * (10_000 paise price + 20 paise/share legacy fee) = 1_002_000.
    assert_eq!(oms.total_reserved(), Money(1_002_000));
    assert_eq!(
        oms.risk_engine().get_session_state().reserved_capital,
        Money(1_002_000)
    );
    assert_eq!(oms.available_funds(), Some(Money(998_000)));
    let cash_before = oms.ledger().cash_balance;

    oms.expire_order(oid, 2).unwrap();
    let expired = oms.get_order(oid).unwrap();
    assert_eq!(expired.state, OrderState::Expired);
    assert_eq!(expired.reserved_capital, Money::ZERO);
    assert_eq!(expired.updated_at_ns, 2);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(
        oms.risk_engine().get_session_state().reserved_capital,
        Money::ZERO
    );
    assert_eq!(oms.available_funds(), Some(start));
    assert_eq!(oms.ledger().cash_balance, cash_before);
    assert_eq!(oms.ledger().realized_pnl, Money::ZERO);
    assert_eq!(oms.ledger().cumulative_fees, Money::ZERO);

    // A fill arriving after expiry is rejected as a terminal-order transition.
    let fill_err = oms
        .process_simulation_events(
            &[fill_event(
                oid,
                "RELIANCE",
                Side::Buy,
                Price(10_000),
                Qty(100),
                3,
            )],
            3,
        )
        .unwrap_err();
    assert!(
        matches!(fill_err, OmsError::TerminalOrder(id) if id == oid),
        "unexpected: {fill_err:?}"
    );
    assert_eq!(oms.ledger().cash_balance, cash_before);
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(oms.total_reserved(), Money::ZERO);

    // Later cancel and repeated expire are rejected without touching the reservation.
    let cancel_err = oms.cancel_order(oid, 4).unwrap_err();
    assert!(
        matches!(cancel_err, OmsError::TerminalOrder(id) if id == oid),
        "unexpected: {cancel_err:?}"
    );
    let expire_again = oms.expire_order(oid, 5).unwrap_err();
    assert!(
        matches!(expire_again, OmsError::TerminalOrder(id) if id == oid),
        "unexpected: {expire_again:?}"
    );
    let missing = oms.expire_order(9_999, 6).unwrap_err();
    assert!(
        matches!(missing, OmsError::OrderNotFound(9_999)),
        "unexpected: {missing:?}"
    );
    assert_eq!(oms.total_reserved(), Money::ZERO);
}

// ---------------------------------------------------------------------------
// 2. expire_order after recovery from the journal
// ---------------------------------------------------------------------------

#[test]
fn expire_order_after_recover_releases_reservation_and_persists_terminal_state() {
    let start = Money(2_000_000);
    let db = tmp_db("expire-recover");
    let cfg = risk_config(start);
    let oid;
    {
        let mut oms =
            OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 302, 7002, start, 1)
                .unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);
        let (n, b) = normalizer_for("md-qh09a-2", "RELIANCE", 9_999, 10_001, 1_000, 1_000);
        oid = oms
            .submit_order_validated(
                "recover-expire",
                "RELIANCE".into(),
                Side::Buy,
                Price(10_000),
                Qty(100),
                1,
                &n,
                &b,
                1_000,
            )
            .unwrap();
        assert_eq!(oms.total_reserved(), Money(1_002_000));
    }

    let mut recovered = OrderManager::recover(cfg.clone(), db.clone(), 302, 7002, 10).unwrap();
    assert_eq!(
        recovered.get_order(oid).unwrap().state,
        OrderState::Accepted
    );
    assert_eq!(recovered.total_reserved(), Money(1_002_000));
    assert_eq!(
        recovered.risk_engine().get_session_state().reserved_capital,
        Money(1_002_000)
    );

    recovered.expire_order(oid, 11).unwrap();
    assert_eq!(recovered.get_order(oid).unwrap().state, OrderState::Expired);
    assert_eq!(recovered.total_reserved(), Money::ZERO);
    assert_eq!(
        recovered.risk_engine().get_session_state().reserved_capital,
        Money::ZERO
    );
    assert_eq!(recovered.available_funds(), Some(start));
    assert_eq!(recovered.ledger().cash_balance, start);
    assert_eq!(recovered.ledger().realized_pnl, Money::ZERO);
    assert_eq!(recovered.ledger().cumulative_fees, Money::ZERO);
    assert_eq!(recovered.ledger().held_quantity("RELIANCE"), Qty::ZERO);

    // Fresh non-journal reference with the same identity and parameters.
    let mut reference =
        OrderManager::new_with_account(cfg.clone(), None, 302, 7002, start, 1).unwrap();
    reference.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    reference.set_session_status(SessionStatus::Open);
    let (rn, rb) = normalizer_for("md-qh09a-2", "RELIANCE", 9_999, 10_001, 1_000, 1_000);
    let ref_oid = reference
        .submit_order_validated(
            "recover-expire",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(100),
            1,
            &rn,
            &rb,
            1_000,
        )
        .unwrap();
    assert_eq!(ref_oid, oid);
    reference.expire_order(ref_oid, 11).unwrap();

    let rec_order = recovered.get_order(oid).unwrap();
    let ref_order = reference.get_order(ref_oid).unwrap();
    assert_eq!(rec_order.state, ref_order.state);
    assert_eq!(rec_order.filled_qty, ref_order.filled_qty);
    assert_eq!(rec_order.reserved_capital, ref_order.reserved_capital);
    assert_eq!(rec_order.qty, ref_order.qty);
    assert_eq!(rec_order.price, ref_order.price);
    assert_eq!(rec_order.side, ref_order.side);
    assert_eq!(
        recovered.ledger().cash_balance,
        reference.ledger().cash_balance
    );
    assert_eq!(
        recovered.ledger().realized_pnl,
        reference.ledger().realized_pnl
    );
    assert_eq!(
        recovered.ledger().cumulative_fees,
        reference.ledger().cumulative_fees
    );
    assert_eq!(
        recovered.ledger().lots_for("RELIANCE"),
        reference.ledger().lots_for("RELIANCE")
    );
    assert_eq!(recovered.total_reserved(), reference.total_reserved());

    // Durable journal agrees with the post-expiry in-memory state.
    let order_recs = recovered.journal().unwrap().load_orders().unwrap();
    let persisted = order_recs.iter().find(|o| o.id == oid).unwrap();
    assert_eq!(persisted.status, "Expired");
    assert_eq!(persisted.reserved_amount, 0);
    let acct = recovered
        .journal()
        .unwrap()
        .load_account()
        .unwrap()
        .unwrap();
    assert_eq!(acct.cash_balance, start.0);
    assert_eq!(acct.reserved_funds, 0);

    // A second restart sees the terminal state and refuses a repeated expire.
    drop(recovered);
    let mut reopened = OrderManager::recover(cfg, db.clone(), 302, 7002, 20).unwrap();
    assert_eq!(reopened.get_order(oid).unwrap().state, OrderState::Expired);
    assert_eq!(reopened.total_reserved(), Money::ZERO);
    assert!(!reopened.risk_engine().is_emergency_locked());
    let err = reopened.expire_order(oid, 21).unwrap_err();
    assert!(
        matches!(err, OmsError::TerminalOrder(id) if id == oid),
        "unexpected: {err:?}"
    );
    drop(reopened);
    cleanup_db(&db);
}

// ---------------------------------------------------------------------------
// 3. unlock_emergency_if guards and admission restoration
// ---------------------------------------------------------------------------

#[test]
fn unlock_emergency_if_requires_ongoing_authorization_bounded_reason_and_restores_buy_admission() {
    let start = Money(2_000_000);
    let db = tmp_db("unlock-if");
    let mut oms =
        OrderManager::new_with_account(risk_config(start), Some(db.clone()), 303, 7003, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    oms.engage_emergency_lock().unwrap();
    assert!(oms.risk_engine().is_emergency_locked());
    assert!(oms.journal().unwrap().load_emergency_lock().unwrap());

    let auth = UnlockAuthorization {
        operator_authorized: true,
        financial_state_reconciled: true,
    };

    // Authorization revoked before commit: transaction rolls back and the latch stays on.
    let revoked = oms
        .unlock_emergency_if(&auth, "authorization revoked", || false)
        .unwrap_err();
    assert!(
        matches!(revoked, OmsError::JournalError(_)),
        "unexpected: {revoked:?}"
    );
    assert!(oms.risk_engine().is_emergency_locked());
    assert!(oms.journal().unwrap().load_emergency_lock().unwrap());

    // Reason length guard: 513 characters is rejected before the journal is touched.
    let too_long = "r".repeat(513);
    let rejected = oms
        .unlock_emergency_if(&auth, &too_long, || true)
        .unwrap_err();
    assert!(
        matches!(rejected, OmsError::RecoveryBlocked(_)),
        "unexpected: {rejected:?}"
    );
    assert!(oms.risk_engine().is_emergency_locked());
    assert!(oms.journal().unwrap().load_emergency_lock().unwrap());

    // Explicit authorization flags remain mandatory.
    let no_auth = oms
        .unlock_emergency_if(
            &UnlockAuthorization {
                operator_authorized: false,
                financial_state_reconciled: true,
            },
            "no operator authorization",
            || true,
        )
        .unwrap_err();
    assert!(
        matches!(no_auth, OmsError::RecoveryBlocked(_)),
        "unexpected: {no_auth:?}"
    );
    assert!(oms.risk_engine().is_emergency_locked());

    // Exactly 512 characters is the accepted boundary; both latches clear.
    let max_reason = "r".repeat(512);
    oms.unlock_emergency_if(&auth, &max_reason, || true)
        .unwrap();
    assert!(!oms.risk_engine().is_emergency_locked());
    assert!(!oms.journal().unwrap().load_emergency_lock().unwrap());

    // Buy admission is restored after a valid conditional unlock.
    let (n, b) = normalizer_for("md-qh09a-3", "INFY", 9_999, 10_001, 1_000, 1_000);
    let oid = oms
        .submit_order_validated(
            "post-unlock-buy",
            "INFY".into(),
            Side::Buy,
            Price(10_000),
            Qty(1),
            20,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.get_order(oid).unwrap().state, OrderState::Accepted);
    assert_eq!(oms.total_reserved(), Money(10_020));

    // Re-locking blocks new buy admission again with the emergency-lock reason.
    oms.engage_emergency_lock().unwrap();
    let locked_err = oms
        .submit_order_validated(
            "locked-buy",
            "INFY".into(),
            Side::Buy,
            Price(10_000),
            Qty(1),
            21,
            &n,
            &b,
            1_000,
        )
        .unwrap_err();
    assert!(
        matches!(locked_err, OmsError::RiskRejected(_, ref reason) if reason.contains("EmergencyLock")),
        "unexpected: {locked_err:?}"
    );
    assert!(oms.risk_engine().is_emergency_locked());
    drop(oms);
    cleanup_db(&db);
}

// ---------------------------------------------------------------------------
// 4. Direct observe_normalized_market behavior
// ---------------------------------------------------------------------------

#[test]
fn observe_normalized_market_direct_accepts_fresh_and_rejects_stale_future_and_unknown_source() {
    let start = Money(2_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start), None, 304, 7004, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let stream = "md-qh09a-obs";
    let (n, b) = normalizer_for(stream, "RELIANCE", 9_999, 10_001, 1_000, 1_000);
    let mark_price = n.usable_mark_at(stream, "RELIANCE", 1_000).unwrap().price();
    assert_eq!(mark_price, Price(10_000));

    let buy = oms
        .submit_order_validated(
            "obs-seed-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(10),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    oms.process_simulation_events(
        &[fill_event(
            buy,
            "RELIANCE",
            Side::Buy,
            Price(10_000),
            Qty(10),
            2,
        )],
        2,
    )
    .unwrap();
    assert_eq!(oms.ledger().cash_balance, Money(start.0 - 100_200));
    assert_eq!(oms.ledger().cumulative_fees, Money(200));

    // Fresh direct observation reports complete equity and strict drawdowns.
    let fresh = oms.observe_normalized_market(&n, &b, 1_000).unwrap();
    assert_eq!(
        fresh,
        ObservationOutcome::Complete {
            equity: Money(start.0 - 200),
            peak_before: start,
            peak_after: start,
            mtm_drawdown: Some(Money(200)),
            cost_drawdown: Some(Money(0)),
            breached: false,
            breaker_tripped: false,
        }
    );
    assert!(!oms.risk_engine().is_emergency_locked());

    // Old source time: age exceeds the normalizer's configured mark age.
    let stale_now = 1_000 + DEFAULT_MAX_MARK_AGE_MS + 1;
    let stale = oms.observe_normalized_market(&n, &b, stale_now).unwrap();
    assert_eq!(stale, ObservationOutcome::Unknown { has_stale: true });

    // Future source time relative to the risk clock.
    let future = oms.observe_normalized_market(&n, &b, 999).unwrap();
    assert_eq!(future, ObservationOutcome::Unknown { has_stale: true });

    assert_eq!(oms.risk_engine().get_session_state().max_peak_equity, start);
    assert!(!oms.risk_engine().is_emergency_locked());

    // Ingress rejects stale and future source times before any mark exists.
    let mut ingress = Normalizer::new(MarketDataConfig::default());
    let stale_err = ingress
        .normalize(
            SourceEvent::Snapshot(raw_snapshot(
                stream,
                "RELIANCE",
                9_999,
                10_001,
                1_000,
                SourceClass::Synthetic,
                Some(1),
            )),
            stale_now,
        )
        .unwrap_err();
    assert!(
        matches!(
            stale_err,
            MarketDataError::StaleSourceTime {
                age_ms,
                max_mark_age_ms
            } if age_ms == DEFAULT_MAX_MARK_AGE_MS + 1
                && max_mark_age_ms == DEFAULT_MAX_MARK_AGE_MS
        ),
        "unexpected: {stale_err:?}"
    );
    let future_err = ingress
        .normalize(
            SourceEvent::Snapshot(raw_snapshot(
                stream,
                "RELIANCE",
                9_999,
                10_001,
                1_000,
                SourceClass::Synthetic,
                Some(1),
            )),
            999,
        )
        .unwrap_err();
    assert_eq!(
        future_err,
        MarketDataError::FutureSourceTime {
            source_time_ms: 1_000,
            risk_now_ms: 999
        }
    );

    // UnknownSource never yields a mark and never mutates normalizer state.
    let mut unknown_norm = Normalizer::new(MarketDataConfig::default());
    let unknown_err = unknown_norm
        .normalize(
            SourceEvent::Snapshot(raw_snapshot(
                "md-qh09a-unknown",
                "RELIANCE",
                9_999,
                10_001,
                1_000,
                SourceClass::UnknownSource,
                Some(1),
            )),
            1_000,
        )
        .unwrap_err();
    assert_eq!(unknown_err, MarketDataError::UnknownSource);
    assert!(unknown_norm.mark("md-qh09a-unknown", "RELIANCE").is_none());
    let unknown_bindings = vec![("md-qh09a-unknown".to_string(), "RELIANCE".to_string())];
    let unknown_obs = oms
        .observe_normalized_market(&unknown_norm, &unknown_bindings, 1_000)
        .unwrap();
    assert_eq!(
        unknown_obs,
        ObservationOutcome::Unknown { has_stale: false }
    );

    // OMS submit path rejects stale, future, and unknown-source (missing mark) buys.
    let cash_before = oms.ledger().cash_balance;
    let reserved_before = oms.total_reserved();
    let stale_submit = oms
        .submit_order_validated(
            "obs-stale-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(1),
            10,
            &n,
            &b,
            stale_now,
        )
        .unwrap_err();
    assert!(
        matches!(stale_submit, OmsError::RiskRejected(_, ref reason) if reason.contains("InvalidMarketData")),
        "unexpected: {stale_submit:?}"
    );
    let future_submit = oms
        .submit_order_validated(
            "obs-future-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(1),
            11,
            &n,
            &b,
            999,
        )
        .unwrap_err();
    assert!(
        matches!(future_submit, OmsError::RiskRejected(_, ref reason) if reason.contains("InvalidMarketData")),
        "unexpected: {future_submit:?}"
    );
    let unknown_submit = oms
        .submit_order_validated(
            "obs-unknown-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(1),
            12,
            &unknown_norm,
            &unknown_bindings,
            1_000,
        )
        .unwrap_err();
    assert!(
        matches!(unknown_submit, OmsError::RiskRejected(_, ref reason) if reason.contains("InvalidMarketData")),
        "unexpected: {unknown_submit:?}"
    );
    assert_eq!(oms.ledger().cash_balance, cash_before);
    assert_eq!(oms.total_reserved(), reserved_before);
    assert_eq!(oms.risk_engine().get_session_state().max_peak_equity, start);
    assert!(!oms.risk_engine().is_emergency_locked());
}

// ---------------------------------------------------------------------------
// 5. Multi-lot extra_cost_qty partial-sell conservation (independent oracle)
// ---------------------------------------------------------------------------

const NSE_FEE_SCALE: i128 = 10_000_000;

fn round_half_up_paise(numerator: i128, denominator: i128) -> i64 {
    i64::try_from((numerator + denominator / 2) / denominator).unwrap()
}

/// Independent integer model of FeePolicyVersion::NseCashIntradayEstimate2026V1.
fn nse_intraday_estimate_fee(side: Side, turnover: i64) -> i64 {
    let turnover = i128::from(turnover);
    let brokerage = (turnover * 10_000).min(2_000 * NSE_FEE_SCALE);
    let exchange = turnover * 307;
    let sebi = turnover * 10;
    let stt = if side == Side::Sell {
        turnover * 2500
    } else {
        0
    };
    let stamp = if side == Side::Buy { turnover * 300 } else { 0 };
    let gst = (brokerage + exchange) * 18;
    round_half_up_paise(brokerage, NSE_FEE_SCALE)
        + round_half_up_paise(exchange, NSE_FEE_SCALE)
        + round_half_up_paise(sebi, NSE_FEE_SCALE)
        + round_half_up_paise(stt, NSE_FEE_SCALE)
        + round_half_up_paise(stamp, NSE_FEE_SCALE)
        + round_half_up_paise(gst, NSE_FEE_SCALE * 100)
}

#[derive(Clone, Copy)]
struct OracleLot {
    qty: i64,
    unit: i64,
    extra: i64,
}

struct LedgerOracle {
    cash: i64,
    realized: i64,
    fees: i64,
    lots: Vec<OracleLot>,
}

impl LedgerOracle {
    fn new(start: i64) -> Self {
        Self {
            cash: start,
            realized: 0,
            fees: 0,
            lots: Vec::new(),
        }
    }

    fn basis(&self) -> i64 {
        self.lots
            .iter()
            .map(|lot| lot.qty * lot.unit + lot.extra)
            .sum()
    }

    fn buy(&mut self, qty: i64, price: i64, fee: i64) {
        let total = price * qty + fee;
        self.cash -= total;
        self.fees += fee;
        self.lots.push(OracleLot {
            qty,
            unit: total / qty,
            extra: total % qty,
        });
    }

    fn sell(&mut self, qty: i64, price: i64, fee: i64) {
        let gross = price * qty;
        let mut remaining = qty;
        let mut removed = 0i64;
        while remaining > 0 {
            let pop = {
                let lot = self.lots.first_mut().unwrap();
                let take = remaining.min(lot.qty);
                let extra = take.min(lot.extra);
                removed += take * lot.unit + extra;
                lot.extra -= extra;
                lot.qty -= take;
                remaining -= take;
                lot.qty == 0
            };
            if pop {
                self.lots.remove(0);
            }
        }
        self.cash += gross - fee;
        self.fees += fee;
        self.realized += gross - fee - removed;
    }

    fn assert_matches(&self, oms: &OrderManager, symbol: &str) {
        let ledger = oms.ledger();
        assert_eq!(ledger.cash_balance, Money(self.cash));
        assert_eq!(ledger.realized_pnl, Money(self.realized));
        assert_eq!(ledger.cumulative_fees, Money(self.fees));
        let basis = ledger.cost_basis(symbol).unwrap_or(Money::ZERO);
        assert_eq!(basis, Money(self.basis()));
        let lots = ledger.lots_for(symbol);
        assert_eq!(lots.len(), self.lots.len());
        for (actual, expected) in lots.iter().zip(self.lots.iter()) {
            assert_eq!(actual.quantity, Qty(expected.qty));
            assert_eq!(actual.unit_cost, Price(expected.unit));
            assert_eq!(actual.extra_cost_qty, Qty(expected.extra));
        }
        // Risk mirror agrees with the authoritative ledger.
        let state = oms.risk_engine().get_session_state();
        assert_eq!(state.cash_balance, Money(self.cash));
        assert_eq!(state.realized_pnl, Money(self.realized));
        assert_eq!(state.cumulative_fees, Money(self.fees));
        assert_eq!(state.reserved_capital, oms.total_reserved());
        // Conservation identity: starting capital + realized = cash + remaining basis.
        assert_eq!(
            Money(ledger.starting_capital.0 + self.realized),
            Money(self.cash + self.basis())
        );
    }
}

#[test]
fn multi_lot_extra_cost_qty_partial_sells_conserve_cash_fees_and_basis() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start), None, 305, 7005, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::NseCashIntradayEstimate2026V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = normalizer_for("md-qh09a-5", "RELIANCE", 9_999, 10_001, 1_000, 1_000);

    let buy_fee_1 = nse_intraday_estimate_fee(Side::Buy, 3 * 10_000);
    assert_eq!(buy_fee_1, 38, "independent fee model sanity check");
    let buy_fee_2 = nse_intraday_estimate_fee(Side::Buy, 7 * 12_345);
    assert_eq!(buy_fee_2, 108, "independent fee model sanity check");
    let sell_fee_1 = nse_intraday_estimate_fee(Side::Sell, 2 * 15_000);
    assert_eq!(sell_fee_1, 45, "independent fee model sanity check");
    let sell_fee_2 = nse_intraday_estimate_fee(Side::Sell, 4 * 16_000);
    assert_eq!(sell_fee_2, 94, "independent fee model sanity check");

    let mut oracle = LedgerOracle::new(start.0);

    // Buy 3 @ 10_000: total cost 30_038 -> unit 10_012 with 2 extra paise units.
    let buy1 = oms
        .submit_order_validated(
            "lot-buy-1",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(3),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    oms.process_simulation_events(
        &[fill_event(
            buy1,
            "RELIANCE",
            Side::Buy,
            Price(10_000),
            Qty(3),
            2,
        )],
        2,
    )
    .unwrap();
    oracle.buy(3, 10_000, buy_fee_1);
    oracle.assert_matches(&oms, "RELIANCE");
    assert_eq!(oms.ledger().lots_for("RELIANCE")[0].extra_cost_qty, Qty(2));

    // Buy 7 @ 12_345: total cost 86_523 -> unit 12_360 with 3 extra paise units.
    let buy2 = oms
        .submit_order_validated(
            "lot-buy-2",
            "RELIANCE".into(),
            Side::Buy,
            Price(12_345),
            Qty(7),
            3,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    oms.process_simulation_events(
        &[fill_event(
            buy2,
            "RELIANCE",
            Side::Buy,
            Price(12_345),
            Qty(7),
            4,
        )],
        4,
    )
    .unwrap();
    oracle.buy(7, 12_345, buy_fee_2);
    oracle.assert_matches(&oms, "RELIANCE");
    assert_eq!(oms.ledger().cumulative_fees, Money(146));
    assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(116_561)));
    assert_eq!(oms.ledger().lots_for("RELIANCE")[1].extra_cost_qty, Qty(3));

    // Partial sell 2 @ 15_000 consumes 2 units of lot 1, including its 2 extra paise.
    let sell1 = oms
        .submit_order_validated(
            "lot-sell-1",
            "RELIANCE".into(),
            Side::Sell,
            Price(15_000),
            Qty(2),
            5,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    oms.process_simulation_events(
        &[fill_event(
            sell1,
            "RELIANCE",
            Side::Sell,
            Price(15_000),
            Qty(2),
            6,
        )],
        6,
    )
    .unwrap();
    oracle.sell(2, 15_000, sell_fee_1);
    oracle.assert_matches(&oms, "RELIANCE");
    assert_eq!(oms.ledger().realized_pnl, Money(9_929));
    assert_eq!(oms.ledger().cash_balance, Money(4_913_394));
    assert_eq!(oms.ledger().lots_for("RELIANCE").len(), 2);
    assert_eq!(oms.ledger().lots_for("RELIANCE")[0].quantity, Qty(1));
    assert_eq!(oms.ledger().lots_for("RELIANCE")[0].extra_cost_qty, Qty(0));

    // Partial sell 4 @ 16_000 finishes lot 1 (1 unit) and consumes 3 units + 3 extra of lot 2.
    let sell2 = oms
        .submit_order_validated(
            "lot-sell-2",
            "RELIANCE".into(),
            Side::Sell,
            Price(16_000),
            Qty(4),
            7,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    oms.process_simulation_events(
        &[fill_event(
            sell2,
            "RELIANCE",
            Side::Sell,
            Price(16_000),
            Qty(4),
            8,
        )],
        8,
    )
    .unwrap();
    oracle.sell(4, 16_000, sell_fee_2);
    oracle.assert_matches(&oms, "RELIANCE");
    assert_eq!(oms.ledger().realized_pnl, Money(26_740));
    assert_eq!(oms.ledger().cumulative_fees, Money(285));
    assert_eq!(oms.ledger().cash_balance, Money(4_977_300));
    assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(49_440)));
    let pos = oms.get_position("RELIANCE").unwrap();
    assert_eq!(pos.quantity, Qty(4));
    assert_eq!(pos.cost_basis, Money(49_440));
    assert_eq!(oms.total_reserved(), Money::ZERO);
}

// ---------------------------------------------------------------------------
// 6. Checked-arithmetic overflow boundaries
// ---------------------------------------------------------------------------

#[test]
fn overflow_order_and_fill_inputs_rejected_without_mutating_ledger_or_journal() {
    let start = Money(2_000_000);
    let db = tmp_db("overflow");
    let mut oms =
        OrderManager::new_with_account(risk_config(start), Some(db.clone()), 306, 7006, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = normalizer_for("md-qh09a-6", "RELIANCE", 9_999, 10_001, 1_000, 1_000);

    let baseline_orders = oms.journal().unwrap().load_orders().unwrap().len();
    let baseline_account = oms.journal().unwrap().load_account().unwrap().unwrap();
    assert_eq!(baseline_orders, 0);
    assert_eq!(oms.order_count(), 0);

    // Price * quantity overflows the checked i64 paise domain before any order allocation.
    let max_err = oms
        .submit_order_validated(
            "ovf-max",
            "RELIANCE".into(),
            Side::Buy,
            Price(i64::MAX),
            Qty(i64::MAX),
            10,
            &n,
            &b,
            1_000,
        )
        .unwrap_err();
    assert_eq!(max_err, OmsError::Overflow);
    let near_err = oms
        .submit_order_validated(
            "ovf-near",
            "RELIANCE".into(),
            Side::Buy,
            Price(4_000_000_000),
            Qty(4_000_000_000),
            11,
            &n,
            &b,
            1_000,
        )
        .unwrap_err();
    assert_eq!(near_err, OmsError::Overflow);

    assert_eq!(oms.order_count(), 0);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.ledger().cash_balance, start);
    assert_eq!(oms.ledger().realized_pnl, Money::ZERO);
    assert_eq!(oms.ledger().cumulative_fees, Money::ZERO);
    let state = oms.risk_engine().get_session_state();
    assert_eq!(state.cash_balance, start);
    assert_eq!(state.reserved_capital, Money::ZERO);
    assert_eq!(
        oms.journal().unwrap().load_orders().unwrap().len(),
        baseline_orders
    );
    let after_account = oms.journal().unwrap().load_account().unwrap().unwrap();
    assert_eq!(after_account.cash_balance, baseline_account.cash_balance);
    assert_eq!(
        after_account.reserved_funds,
        baseline_account.reserved_funds
    );

    // Overflow rejections consumed no order id: the next valid order is id 1.
    let ok_id = oms
        .submit_order_validated(
            "ovf-valid",
            "RELIANCE".into(),
            Side::Buy,
            Price(10_000),
            Qty(1),
            12,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_eq!(ok_id, 1);
    assert_eq!(oms.total_reserved(), Money(10_020));

    // Fill cumulative quantity beyond order bounds is rejected before any write.
    let cash_before = oms.ledger().cash_balance;
    let qty_err = oms
        .process_simulation_events(
            &[fill_event(
                ok_id,
                "RELIANCE",
                Side::Buy,
                Price(10_000),
                Qty(i64::MAX),
                13,
            )],
            13,
        )
        .unwrap_err();
    assert!(
        matches!(
            qty_err,
            OmsError::IllegalStateTransition(1, OrderState::Accepted, _)
        ),
        "unexpected: {qty_err:?}"
    );

    // Fill price at i64::MAX overflows checked gross + fee arithmetic in the ledger preview.
    let price_err = oms
        .process_simulation_events(
            &[fill_event(
                ok_id,
                "RELIANCE",
                Side::Buy,
                Price(i64::MAX),
                Qty(1),
                14,
            )],
            14,
        )
        .unwrap_err();
    assert!(
        matches!(price_err, OmsError::Ledger(LedgerError::Overflow)),
        "unexpected: {price_err:?}"
    );

    assert_eq!(oms.ledger().cash_balance, cash_before);
    assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty::ZERO);
    assert_eq!(oms.total_reserved(), Money(10_020));
    assert_eq!(oms.get_order(ok_id).unwrap().state, OrderState::Accepted);
    assert_eq!(oms.get_order(ok_id).unwrap().filled_qty, Qty::ZERO);
    assert!(oms.journal().unwrap().load_fills().unwrap().is_empty());
    assert_eq!(oms.journal().unwrap().load_lots().unwrap().len(), 0);

    // The surviving order still cancels cleanly with full reservation release.
    oms.cancel_order(ok_id, 15).unwrap();
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(oms.ledger().cash_balance, start);
    drop(oms);
    cleanup_db(&db);
}

// ---------------------------------------------------------------------------
// 7. Cancel and expire refund after recovery restores admission
// ---------------------------------------------------------------------------

#[test]
fn cancel_and_expire_after_recover_release_reserve_and_restore_admission() {
    let start = Money(2_000_000);
    let db = tmp_db("cancel-recover");
    let cfg = risk_config(start);
    let (oid_cancel, oid_expire);
    {
        let mut oms =
            OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 307, 7007, start, 1)
                .unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);
        let (n, b) = normalizer_for("md-qh09a-7", "TCS", 9_999, 10_001, 1_000, 1_000);
        oid_cancel = oms
            .submit_order_validated(
                "rec-cancel",
                "TCS".into(),
                Side::Buy,
                Price(10_000),
                Qty(100),
                1,
                &n,
                &b,
                1_000,
            )
            .unwrap();
        oid_expire = oms
            .submit_order_validated(
                "rec-expire",
                "TCS".into(),
                Side::Buy,
                Price(10_000),
                Qty(50),
                2,
                &n,
                &b,
                1_000,
            )
            .unwrap();
        assert_eq!(oms.total_reserved(), Money(1_503_000));
        assert_eq!(oms.available_funds(), Some(Money(497_000)));
    }

    let mut recovered = OrderManager::recover(cfg.clone(), db.clone(), 307, 7007, 10).unwrap();
    recovered.set_session_status(SessionStatus::Open);
    assert_eq!(recovered.total_reserved(), Money(1_503_000));
    assert_eq!(
        recovered.risk_engine().get_session_state().reserved_capital,
        Money(1_503_000)
    );
    assert_eq!(recovered.available_funds(), Some(Money(497_000)));

    recovered.cancel_order(oid_cancel, 11).unwrap();
    assert_eq!(
        recovered.get_order(oid_cancel).unwrap().state,
        OrderState::Canceled
    );
    assert_eq!(recovered.total_reserved(), Money(501_000));
    assert_eq!(
        recovered.risk_engine().get_session_state().reserved_capital,
        Money(501_000)
    );
    assert_eq!(recovered.available_funds(), Some(Money(1_499_000)));

    recovered.expire_order(oid_expire, 12).unwrap();
    assert_eq!(
        recovered.get_order(oid_expire).unwrap().state,
        OrderState::Expired
    );
    assert_eq!(recovered.total_reserved(), Money::ZERO);
    assert_eq!(
        recovered.risk_engine().get_session_state().reserved_capital,
        Money::ZERO
    );
    assert_eq!(recovered.available_funds(), Some(start));
    assert_eq!(recovered.ledger().cash_balance, start);

    // Released reserve is genuinely reusable for a fresh buy after recovery.
    let (n, b) = normalizer_for("md-qh09a-7b", "TCS", 9_999, 10_001, 2_000, 2_000);
    let rebuy = recovered
        .submit_order_validated(
            "rec-rebuy",
            "TCS".into(),
            Side::Buy,
            Price(10_000),
            Qty(100),
            13,
            &n,
            &b,
            2_000,
        )
        .unwrap();
    assert_eq!(rebuy, 3);
    assert_ne!(rebuy, oid_cancel);
    assert_eq!(
        recovered.get_order(rebuy).unwrap().state,
        OrderState::Accepted
    );
    assert_eq!(recovered.total_reserved(), Money(1_002_000));
    assert_eq!(
        recovered.risk_engine().get_session_state().reserved_capital,
        Money(1_002_000)
    );
    assert_eq!(recovered.available_funds(), Some(Money(998_000)));
    drop(recovered);
    cleanup_db(&db);
}

// ---------------------------------------------------------------------------
// 8. expire_order on a partially filled buy order
// ---------------------------------------------------------------------------

#[test]
fn expire_order_on_partially_filled_buy_releases_only_unfilled_reservation() {
    let start = Money(2_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start), None, 308, 7008, start, 1).unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = normalizer_for("md-qh09a-8", "TCS", 9_999, 10_001, 1_000, 1_000);
    let oid = oms
        .submit_order_validated(
            "expire-partial",
            "TCS".into(),
            Side::Buy,
            Price(10_000),
            Qty(100),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.total_reserved(), Money(1_002_000));

    oms.process_simulation_events(
        &[fill_event(oid, "TCS", Side::Buy, Price(10_000), Qty(40), 2)],
        2,
    )
    .unwrap();
    let partial = oms.get_order(oid).unwrap();
    assert_eq!(partial.state, OrderState::PartiallyFilled);
    assert_eq!(partial.filled_qty, Qty(40));
    assert_eq!(partial.remaining_qty(), Qty(60));
    assert_eq!(partial.reserved_capital, Money(601_200));
    assert_eq!(oms.total_reserved(), Money(601_200));
    assert_eq!(
        oms.risk_engine().get_session_state().reserved_capital,
        Money(601_200)
    );
    assert_eq!(oms.ledger().cash_balance, Money(1_599_200));
    assert_eq!(oms.ledger().cumulative_fees, Money(800));
    assert_eq!(oms.available_funds(), Some(Money(998_000)));

    oms.expire_order(oid, 3).unwrap();
    let expired = oms.get_order(oid).unwrap();
    assert_eq!(expired.state, OrderState::Expired);
    assert_eq!(expired.filled_qty, Qty(40));
    assert_eq!(expired.reserved_capital, Money::ZERO);
    assert_eq!(oms.total_reserved(), Money::ZERO);
    assert_eq!(
        oms.risk_engine().get_session_state().reserved_capital,
        Money::ZERO
    );
    assert_eq!(oms.available_funds(), Some(Money(1_599_200)));
    assert_eq!(oms.ledger().cash_balance, Money(1_599_200));
    assert_eq!(oms.ledger().cumulative_fees, Money(800));
    assert_eq!(oms.ledger().held_quantity("TCS"), Qty(40));
    assert_eq!(oms.get_position("TCS").unwrap().cost_basis, Money(400_800));

    let late_fill = oms
        .process_simulation_events(
            &[fill_event(
                oid,
                "TCS",
                Side::Buy,
                Price(10_000),
                Qty(100),
                4,
            )],
            4,
        )
        .unwrap_err();
    assert!(
        matches!(late_fill, OmsError::TerminalOrder(id) if id == oid),
        "unexpected: {late_fill:?}"
    );
    let cancel_err = oms.cancel_order(oid, 5).unwrap_err();
    assert!(
        matches!(cancel_err, OmsError::TerminalOrder(id) if id == oid),
        "unexpected: {cancel_err:?}"
    );
    assert_eq!(oms.ledger().cash_balance, Money(1_599_200));
    assert_eq!(oms.ledger().held_quantity("TCS"), Qty(40));
    assert_eq!(oms.total_reserved(), Money::ZERO);
}
