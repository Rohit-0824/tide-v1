//! PT-21 / V6-43 End-to-end order-lifecycle acceptance test
//! (`SIMULATION_ONLY`).
//!
//! Complements the deterministic paper-session flow in
//! `v6_pt20_e2e_paper_session.rs` with the order-lifecycle scenarios that were
//! not yet exercised end-to-end through the owning serial actor
//! (`ControlService`) and its verified public interfaces:
//!
//!   * partial fills (cumulative-quantity semantics) and the proportional
//!     release of the resting capital reservation,
//!   * authoritative order cancellation: the remainder reservation is released
//!     exactly, the confirmed fill is preserved, and terminal/unknown orders
//!     are refused rather than reported as success,
//!   * durable restart recovery of a partially filled position,
//!   * capital reservation on a resting entry: `available + reserved == cash`
//!     is conserved while resting and the full reservation is released exactly
//!     on cancel without moving cash or creating a position,
//!   * bounded reduce-only exits: admitted while the session is running with a
//!     fresh authoritative mark, refused by the OMS holdings bound when they
//!     would exceed confirmed inventory, and -- once the emergency latch stops
//!     the feed and clears the authoritative mark -- correctly refused by the
//!     market-mark guard while the risk-increasing entry path stays blocked.
//!
//! Every path is driven only through `ControlService`; the test never reaches
//! into private OMS state and never fabricates prices, fills, or P&L.

use core_types::{Money, Price, Qty, Side};
use hft_app::{
    parse_virtual_capital, AppConfig, AppError, ControlCommand, ControlResponse, ControlService,
    FeedTransportEvent, SessionStatus, StrategyIdentity, StrategySignal, StrategySignalMetadata,
    TRADING_CLASSIFICATION_SIMULATION_ONLY,
};
use market_data::{
    FeedAction, FeedStatus, InstrumentId, PriceLevelInput, RawInstrumentMetadata, RawSnapshot,
    SourceClass, SourceEvent, StreamId,
};
use oms::{OmsError, OrderState};
use sha2::{Digest, Sha256};
use simulator::FillFixture;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FIXED_NOW_MS: u64 = 1_700_000_000_000;
const TEST_CANDIDATE_SHA: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn make_test_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-pt21-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_config(dir: &Path, capital: Money) -> AppConfig {
    let mut cfg = AppConfig {
        data_dir: dir.display().to_string(),
        journal_path: dir.join("journal.sqlite").display().to_string(),
        emergency_lock_path: dir.join("emergency.lock").display().to_string(),
        demo_capital: capital,
        ..AppConfig::default()
    };
    cfg.risk.session_id = (1u128..1000)
        .find(|&s| hft_app::derive_account_id_checked(s).is_ok())
        .expect("valid deterministic session_id");
    cfg.risk.max_capital = capital;
    cfg.risk.live_trading_enabled = false;
    cfg
}

fn write_qualified_projection(dir: &Path, strategy_id: &str, version: &str, sha: &str) {
    let projection = format!(
        r#"{{
            "schema_version": "v1",
            "simulation_only": true,
            "eligible_dataset_available": true,
            "independent_review_complete": true,
            "experiments": [
                {{"experiment_id":"exp-pt20","attempt_id":"att-20",
                  "strategy_identity":{{"strategy_id":"{strategy_id}","strategy_version":"{version}"}},
                  "candidate_sha256":"{sha}","stage":"validation","outcome":"QUALIFIED",
                  "failed_checks":[],"reason":"pt21 qualified simulation fixture",
                  "trial_count":1,"sample_info":{{"session_count":5}},
                  "identity_resolved":true,"simulation_only":true,
                  "authorizes_live_trading":false,"mutates_oms_or_risk":false}}
            ]
        }}"#
    );
    let digest = sha256_hex(projection.as_bytes());
    std::fs::write(dir.join("qualification_status.json"), &projection).unwrap();
    std::fs::write(
        dir.join("qualification_projection_publication.json"),
        format!(r#"{{"status":"OK","projection_sha256":"{digest}"}}"#),
    )
    .unwrap();
}

fn tcs_snapshot(ts_ms: u64, bid: i64, ask: i64) -> SourceEvent {
    SourceEvent::Snapshot(RawSnapshot {
        stream_id: StreamId::new("pt21-feed").unwrap(),
        instrument_id: InstrumentId::new("TCS").unwrap(),
        source_class: SourceClass::Synthetic,
        sequence: None,
        source_time_ms: ts_ms,
        bids: vec![PriceLevelInput {
            price_paise: bid,
            qty_shares: 100,
        }],
        asks: vec![PriceLevelInput {
            price_paise: ask,
            qty_shares: 100,
        }],
        last_trade: None,
    })
}

fn start_ready_feed(svc: &mut ControlService, now_ms: u64) -> u64 {
    let ControlResponse::MarketFeed {
        action: FeedAction::Authorize { generation },
        ..
    } = svc
        .handle_command(
            ControlCommand::StartMarketFeed {
                stream_id: "pt21-feed".into(),
                instrument_id: "TCS".into(),
            },
            now_ms,
        )
        .unwrap()
    else {
        panic!("expected FeedAction::Authorize");
    };
    svc.handle_command(
        ControlCommand::RegisterMarketInstrument {
            metadata: RawInstrumentMetadata {
                instrument_id: InstrumentId::new("TCS").unwrap(),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            },
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation,
            event: FeedTransportEvent::Connected,
            jitter_ms: 0,
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::MarketFeedTransportEvent {
            generation,
            event: FeedTransportEvent::MarketEligible(true),
            jitter_ms: 0,
        },
        now_ms,
    )
    .unwrap();
    svc.handle_command(
        ControlCommand::ApplyMarketFeedEvents {
            generation,
            events: vec![tcs_snapshot(now_ms, 100_00, 101_00)],
        },
        now_ms,
    )
    .unwrap();
    assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation });
    generation
}

fn qualified_signal(strategy_id: &str, version: &str, signal_id: &str, qty: i64) -> StrategySignal {
    StrategySignal {
        identity: StrategyIdentity {
            strategy_id: strategy_id.into(),
            strategy_version: version.into(),
            experiment_id: "exp-pt20".into(),
            attempt_id: "att-20".into(),
            candidate_sha256: TEST_CANDIDATE_SHA.into(),
        },
        metadata: StrategySignalMetadata {
            signal_id: signal_id.into(),
            classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.into(),
            generated_at_ms: FIXED_NOW_MS,
            reduce_only: false,
            rationale: Some("pt21 deterministic signal".into()),
            feed_generation: 0,
            market_generation: 0,
            tick_sequence: 0,
        },
        symbol: "TCS".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(qty),
    }
}

/// Submit one qualified BUY entry through the owning actor and return its
/// resting order id (state `Accepted`, capital reserved, not yet filled).
fn submit_resting_entry(svc: &mut ControlService, feed_gen: u64, tag: &str, qty: i64) -> u64 {
    // Admit one bounded scheduler tick so the signal's tick_sequence matches the
    // authoritative scheduler (`validate_strategy_signal` rejects tick_sequence == 0
    // and any value that differs from the live scheduler tick).
    svc.autonomous_paper_tick(FIXED_NOW_MS, 0, &|| true, "TCS", &mut [])
        .expect("scheduler warmup tick");
    let mut signal = qualified_signal("pt20.alpha", "1.0.0", tag, qty);
    signal.metadata.feed_generation = feed_gen;
    signal.metadata.market_generation = svc.market_generation();
    signal.metadata.tick_sequence = svc.scheduler_tick_sequence();
    let outcome = svc
        .submit_qualified_strategy_signals(FIXED_NOW_MS + 20, 0, &|| true, &[signal])
        .unwrap();
    assert_eq!(outcome.orders_submitted, 1, "qualified entry must be admitted");
    let orders = svc.order_manager().orders_sorted();
    assert_eq!(orders.len(), 1, "exactly one resting entry order expected");
    let order = &orders[0];
    assert_eq!(order.state, OrderState::Accepted);
    assert_eq!(order.qty, Qty(qty));
    order.order_id
}

fn partial_fill(svc: &mut ControlService, order_id: u64, qty: i64, ratio: f64, now_ms: u64) {
    let ControlResponse::SimulatorTicked { .. } = svc
        .handle_command(
            ControlCommand::TickSimulation {
                delta_ns: 100_000_000,
                fixtures: vec![FillFixture {
                    order_id,
                    symbol: "TCS".into(),
                    side: Side::Buy,
                    price: Price(100_00),
                    qty: Qty(qty),
                    fill_ratio: ratio,
                    should_fill: true,
                    should_reject: false,
                }],
            },
            now_ms,
        )
        .unwrap()
    else {
        panic!("expected SimulatorTicked");
    };
}

#[test]
fn pt21_e2e_partial_fill_then_cancel_releases_remainder_preserves_fill_and_recovers() {
    let dir = make_test_dir("partial-cancel");
    let capital = parse_virtual_capital("1000000.00").unwrap();
    let config = make_config(&dir, capital);
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);

    let mut svc = ControlService::open(config.clone()).unwrap();
    let feed_gen = start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();

    // A qualified BUY entry reserves capital and rests unfilled.
    let order_id = submit_resting_entry(&mut svc, feed_gen, "pt21-partial-1", 10);
    let before = svc.account_snapshot(FIXED_NOW_MS + 20);
    let reserved_before = before.reserved_funds.expect("reservation required");
    let cash_before = before.cash_balance.expect("cash required");
    assert!(reserved_before.0 > 0, "resting entry must reserve capital");
    assert_eq!(svc.order_manager().get_position("TCS"), None);

    // Partial fill of half the order: cumulative quantity 5.
    partial_fill(&mut svc, order_id, 10, 0.5, FIXED_NOW_MS + 30);
    let ControlResponse::Snapshot(partial) = svc
        .handle_command(ControlCommand::ReadAccountSnapshot, FIXED_NOW_MS + 30)
        .unwrap()
    else {
        panic!("expected Snapshot");
    };

    // The order is PartiallyFilled with exactly the filled quantity, and the
    // confirmed position reflects the executed 5 shares (position update).
    let order = svc.order_manager().get_order(order_id).unwrap();
    assert_eq!(order.state, OrderState::PartiallyFilled);
    assert_eq!(order.filled_qty, Qty(5));
    assert_eq!(order.remaining_qty(), Qty(5));
    let position = svc.order_manager().get_position("TCS").expect("position");
    assert_eq!(position.quantity, Qty(5));

    // Fees are charged on the executed portion (never silently zero), and the
    // authoritative gross = net + fees identity holds on a fresh mark.
    let fees = partial.fees.expect("fresh fees required");
    assert!(fees.0 > 0, "partial fill must charge simulated fees");
    assert!(partial.cash_balance.expect("cash").0 < cash_before.0);
    assert_eq!(
        partial.gross_pnl,
        partial
            .net_pnl
            .and_then(|net| net.checked_add(fees)),
        "gross must equal net + fees"
    );

    // The remainder stays reserved, but strictly less than the original
    // reservation (the filled portion is released proportionally).
    let reserved_partial = partial.reserved_funds.expect("reservation");
    assert!(reserved_partial.0 > 0, "remainder must stay reserved");
    assert!(
        reserved_partial.0 < reserved_before.0,
        "proportional release expected on partial fill"
    );

    // Cancel the remainder: the reservation is released exactly and the
    // confirmed fill is preserved (position stays at 5).
    let ControlResponse::OrderCanceled {
        order_id: canceled,
        snapshot: canceled_snap,
    } = svc
        .handle_command(ControlCommand::CancelOrder { order_id }, FIXED_NOW_MS + 40)
        .unwrap()
    else {
        panic!("expected OrderCanceled");
    };
    assert_eq!(canceled, order_id);
    assert_eq!(canceled_snap.reserved_funds, Some(Money::ZERO));
    assert_eq!(
        canceled_snap.available_funds,
        partial
            .available_funds
            .and_then(|avail| reserved_partial.checked_add(avail)),
        "released remainder must return to available funds"
    );
    let after_cancel_order = svc.order_manager().get_order(order_id).unwrap();
    assert_eq!(after_cancel_order.state, OrderState::Canceled);
    assert_eq!(after_cancel_order.filled_qty, Qty(5), "fill preserved");
    assert_eq!(
        svc.order_manager().get_position("TCS").unwrap().quantity,
        Qty(5),
        "cancelling the remainder must not reduce the confirmed position"
    );

    // Repeat cancellation is refused as terminal, never reported as success,
    // and an unknown identity is refused by the OMS.
    assert!(matches!(
        svc.handle_command(ControlCommand::CancelOrder { order_id }, FIXED_NOW_MS + 50),
        Err(AppError::Oms(OmsError::TerminalOrder(id))) if id == order_id
    ));
    assert!(matches!(
        svc.handle_command(
            ControlCommand::CancelOrder {
                order_id: 999_999,
            },
            FIXED_NOW_MS + 50,
        ),
        Err(AppError::Oms(OmsError::OrderNotFound(999_999)))
    ));

    let cash_after_cancel = canceled_snap.cash_balance.expect("cash");

    drop(svc);

    // Durable restart recovery preserves the partially filled position, the
    // canceled order, cash, and a fully released reservation.
    let recovered = ControlService::open(config).unwrap();
    let rec = recovered.account_snapshot(FIXED_NOW_MS + 60);
    assert_eq!(rec.cash_balance, Some(cash_after_cancel));
    assert_eq!(rec.reserved_funds, Some(Money::ZERO));
    assert_eq!(
        recovered.order_manager().get_position("TCS").unwrap().quantity,
        Qty(5),
        "partial position must survive restart"
    );
    assert_eq!(
        recovered.order_manager().get_order(order_id).unwrap().state,
        OrderState::Canceled
    );

    drop(recovered);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pt21_e2e_reduce_only_exit_bounded_and_refused_without_fresh_mark() {
    let dir = make_test_dir("reduce-only");
    let capital = parse_virtual_capital("1000000.00").unwrap();
    let config = make_config(&dir, capital);
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);

    let mut svc = ControlService::open(config).unwrap();
    let feed_gen = start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();

    // Establish a confirmed long position: qualified BUY 5, fully filled.
    let order_id = submit_resting_entry(&mut svc, feed_gen, "pt21-reduce-1", 5);
    partial_fill(&mut svc, order_id, 5, 1.0, FIXED_NOW_MS + 30);
    assert_eq!(
        svc.order_manager().get_order(order_id).unwrap().state,
        OrderState::Filled
    );
    assert_eq!(
        svc.order_manager().get_position("TCS").unwrap().quantity,
        Qty(5)
    );

    // A reduce-only exit larger than confirmed inventory is refused outright
    // by the OMS holdings bound, never converted into a short.
    assert!(matches!(
        svc.handle_command(
            ControlCommand::SubmitReduceOnlyExit {
                idempotency_key: "pt21-oversell".into(),
                symbol: "TCS".into(),
                price: Price(100_00),
                qty: Qty(10),
            },
            FIXED_NOW_MS + 50,
        ),
        Err(AppError::Oms(OmsError::InsufficientHoldings(..)))
    ));
    assert_eq!(
        svc.order_manager().get_position("TCS").unwrap().quantity,
        Qty(5),
        "refused oversell must not change inventory"
    );

    // While the session is running with a fresh authoritative mark, a bounded
    // reduce-only exit is admitted exactly (Sell, Accepted, inventory reserved)
    // and never alters the confirmed position.
    let ControlResponse::ReduceOnlyExitSubmitted {
        order_id: exit_id,
        snapshot: exit_snapshot,
    } = svc
        .handle_command(
            ControlCommand::SubmitReduceOnlyExit {
                idempotency_key: "pt21-exit".into(),
                symbol: "TCS".into(),
                price: Price(100_00),
                qty: Qty(5),
            },
            FIXED_NOW_MS + 50,
        )
        .unwrap()
    else {
        panic!("expected ReduceOnlyExitSubmitted");
    };
    assert!(!exit_snapshot.emergency_lock, "no latch engaged yet");
    let exit_order = svc.order_manager().get_order(exit_id).unwrap();
    assert_eq!(exit_order.side, Side::Sell);
    assert_eq!(exit_order.qty, Qty(5));
    assert_eq!(exit_order.state, OrderState::Accepted);
    assert_eq!(
        svc.order_manager().get_position("TCS").unwrap().quantity,
        Qty(5),
        "submitting a reduce-only exit must not change the confirmed position"
    );

    // Release the reserved inventory for the emergency-latch phase.
    let ControlResponse::OrderCanceled { .. } = svc
        .handle_command(
            ControlCommand::CancelOrder { order_id: exit_id },
            FIXED_NOW_MS + 55,
        )
        .unwrap()
    else {
        panic!("expected OrderCanceled");
    };

    // Engage the emergency latch: the session pauses, the authoritative feed
    // stops, and the owned normalizer clears the bound mark.
    svc.handle_command(ControlCommand::EngageEmergencyLock, FIXED_NOW_MS + 60)
        .unwrap();
    assert!(svc.account_snapshot(FIXED_NOW_MS + 60).emergency_lock);

    // The risk-increasing entry path stays blocked by the latch.
    let mut entry = qualified_signal("pt20.alpha", "1.0.0", "pt21-blocked-entry", 1);
    entry.metadata.feed_generation = feed_gen;
    let blocked = svc
        .submit_qualified_strategy_signals(FIXED_NOW_MS + 60, 0, &|| true, &[entry])
        .unwrap();
    assert_eq!(blocked.orders_submitted, 0);
    assert_eq!(blocked.session_status, SessionStatus::Paused);

    // With the latch engaged the emergency feed stop has cleared the
    // authoritative mark, so a further reduce-only exit is refused by the
    // market-mark guard rather than fabricated; inventory is unchanged.
    assert!(matches!(
        svc.handle_command(
            ControlCommand::SubmitReduceOnlyExit {
                idempotency_key: "pt21-exit-under-lock".into(),
                symbol: "TCS".into(),
                price: Price(100_00),
                qty: Qty(5),
            },
            FIXED_NOW_MS + 70,
        ),
        Err(AppError::Oms(OmsError::RiskRejected(_, reason)))
            if reason.contains("missing market data")
    ));
    assert_eq!(
        svc.order_manager().get_position("TCS").unwrap().quantity,
        Qty(5),
        "refused exit under the latch must not change inventory"
    );

    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pt21_e2e_resting_entry_reserves_capital_and_releases_it_exactly_on_cancel() {
    let dir = make_test_dir("reserve");
    let capital = parse_virtual_capital("1000000.00").unwrap();
    let config = make_config(&dir, capital);
    write_qualified_projection(&dir, "pt20.alpha", "1.0.0", TEST_CANDIDATE_SHA);

    let mut svc = ControlService::open(config).unwrap();
    let feed_gen = start_ready_feed(&mut svc, FIXED_NOW_MS);
    svc.supervisor_start(FIXED_NOW_MS, &|| true, true).unwrap();

    // A qualified BUY entry rests unfilled and reserves capital.
    let order_id = submit_resting_entry(&mut svc, feed_gen, "pt21-reserve-1", 7);
    let resting = svc.account_snapshot(FIXED_NOW_MS + 20);
    let cash = resting.cash_balance.expect("cash required");
    let reserved = resting.reserved_funds.expect("reservation required");
    let available = resting.available_funds.expect("available funds required");

    // Checked-paise conservation: available + reserved == cash, and the
    // reservation genuinely reduces available funds (never a phantom hold).
    assert!(reserved.0 > 0, "resting entry must reserve capital");
    assert!(
        available.0 < cash.0,
        "reservation must reduce available funds"
    );
    assert_eq!(
        available.checked_add(reserved),
        Some(cash),
        "available + reserved must equal cash"
    );

    // Cancelling the unfilled order releases the full reservation exactly,
    // moves no cash, and creates no position.
    let ControlResponse::OrderCanceled {
        order_id: canceled,
        snapshot: after,
    } = svc
        .handle_command(
            ControlCommand::CancelOrder { order_id },
            FIXED_NOW_MS + 30,
        )
        .unwrap()
    else {
        panic!("expected OrderCanceled");
    };
    assert_eq!(canceled, order_id);
    assert_eq!(
        after.reserved_funds,
        Some(Money::ZERO),
        "cancel must release the whole reservation"
    );
    assert_eq!(
        after.available_funds,
        Some(cash),
        "released reservation must return to available funds"
    );
    assert_eq!(
        after.cash_balance,
        Some(cash),
        "cancelling an unfilled order must not move cash"
    );
    assert_eq!(
        svc.order_manager().get_position("TCS"),
        None,
        "an unfilled cancelled order must not create a position"
    );

    drop(svc);
    let _ = std::fs::remove_dir_all(&dir);
}
