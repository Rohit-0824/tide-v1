#![forbid(unsafe_code)]

//! QH-09B cross-crate integration bridge: real `simulator` broker/calibration
//! outputs wired into real `oms` production paths.
//!
//! Seam notes (documented, not patched here):
//! - `simulator::broker::BrokerPort` / `MockBrokerServer` are NOT live-wired
//!   into production `OrderManager` submission or polling yet. The broker ->
//!   OMS mapping helpers below are test-only adapters that translate committed
//!   `BrokerFill` records into real `simulator::ExecutionEvent::Fill` values,
//!   which are then fed through the real public
//!   `OrderManager::process_simulation_events` path.
//! - `CalibrationEngine::run` produces a deterministic standalone
//!   `CalibrationProfileResult` with its own internal cash/position ledger.
//!   It exposes fill-level `CalibrationFill` records (incremental `filled_qty`,
//!   residual `remaining_qty`, price, side, symbol, timestamp) but no
//!   `ExecutionEvent` and no OMS execution identity. Production contains no
//!   calibration -> OMS bridge; test 4 performs a clearly-labelled test-side
//!   conversion on a controlled at-limit/Legacy-fee vector and separately
//!   verifies calibration conservation without fabricating production behavior.

use core_types::fees::FeePolicyVersion;
use core_types::{Money, PaperOnlyProof, Price, Qty, Side, TradingMode};
use market_data::{
    InstrumentId, MarketDataConfig, Normalizer, PriceLevelInput, RawSnapshot, SourceClass,
    SourceEvent, StreamId,
};
use oms::{reconcile_intent_outcome, OmsError, OrderIntentOutcome, OrderManager, OrderState};
use risk_engine::{RiskConfig, SessionStatus};
use simulator::broker::{
    BrokerAuthContract, BrokerError, BrokerFill, BrokerOrderRequest, BrokerOrderState,
    BrokerOrderType, BrokerPort, MockBrokerServer, MockOrderBehavior,
};
use simulator::calibration::{
    CalibrationEngine, CalibrationEvent, CalibrationFill, CalibrationOrder, CalibrationOrderKind,
    CalibrationProfile, CalibrationProfileId, CalibrationScenario, CalibrationStatus, FidelityTier,
    QueueModel,
};
use simulator::{EventClassification, ExecutionEvent, FillFixture, Simulator};
use std::collections::{BTreeMap, HashMap};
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
        "tide-qh09b-{tag}-{}-{nanos}-{seq}",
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

fn valid_auth(expiry_ms: u64) -> BrokerAuthContract {
    BrokerAuthContract {
        provider_id: "mock-qh09b".to_owned(),
        session_expiry_ms: expiry_ms,
        static_ip_verified: true,
        two_factor_verified: true,
    }
}

fn broker_request(
    client_id: &str,
    symbol: &str,
    side: Side,
    limit_price: Price,
    qty: Qty,
) -> BrokerOrderRequest {
    BrokerOrderRequest {
        client_order_id: client_id.to_owned(),
        symbol: symbol.to_owned(),
        side,
        order_type: BrokerOrderType::Limit,
        limit_price: Some(limit_price),
        qty,
        mode: TradingMode::HistoricalReplay,
    }
}

/// Test-only binding between a mock broker client order id and the real OMS
/// order id allocated by `OrderManager::submit_order_validated`.
#[derive(Clone, Copy)]
struct BrokerBinding<'a> {
    client_order_id: &'a str,
    oms_order_id: u64,
    symbol: &'a str,
    side: Side,
}

/// Test-only adapter: translate committed `BrokerFill` records from
/// `MockBrokerServer::reconcile` into real `ExecutionEvent::Fill` values.
/// `BrokerPort` has no production wiring into `OrderManager`; this explicit
/// adapter is the seam under test. Cumulative qty is derived deterministically
/// from the per-order fill sequence, mirroring simulator contract output.
fn broker_fill_events(fills: &[BrokerFill], bindings: &[BrokerBinding<'_>]) -> Vec<ExecutionEvent> {
    let mut cumulative: HashMap<u64, i64> = HashMap::new();
    fills
        .iter()
        .map(|fill| {
            assert_eq!(
                fill.classification,
                EventClassification::SIMULATION_ONLY,
                "broker fills must remain SIMULATION_ONLY"
            );
            let binding = bindings
                .iter()
                .find(|b| b.client_order_id == fill.client_order_id.as_str())
                .expect("broker fill must bind to a known OMS order");
            let cumulative_qty = {
                let entry = cumulative.entry(binding.oms_order_id).or_insert(0);
                *entry += fill.qty.0;
                *entry
            };
            ExecutionEvent::Fill {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: binding.oms_order_id,
                symbol: binding.symbol.to_string(),
                side: binding.side,
                price: fill.price,
                qty: fill.qty,
                cumulative_qty: Qty(cumulative_qty),
                timestamp_ns: fill.timestamp_ms.saturating_mul(1_000_000),
            }
        })
        .collect()
}

/// Test-only adapter converting a calibration fill into an OMS-executable
/// `ExecutionEvent::Fill`. Calibration reports incremental `filled_qty` and
/// post-fill `remaining_qty`, so cumulative qty is `order_qty - remaining_qty`.
/// This is feasible for controlled scenarios, but is not a production bridge.
fn calibration_fill_event(
    fill: &CalibrationFill,
    oms_order_id: u64,
    order_qty: Qty,
) -> ExecutionEvent {
    assert_eq!(fill.classification, EventClassification::SIMULATION_ONLY);
    assert!(
        fill.remaining_qty.0 >= 0 && fill.remaining_qty.0 <= order_qty.0,
        "calibration fill remaining qty must stay within order qty"
    );
    ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: oms_order_id,
        symbol: fill.symbol.clone(),
        side: fill.side,
        price: fill.fill_price,
        qty: fill.filled_qty,
        cumulative_qty: Qty(order_qty.0 - fill.remaining_qty.0),
        timestamp_ns: fill.timestamp_ns,
    }
}

/// Independent integer-paise oracle expectation for one symbol account.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LedgerExpectation {
    cash: Money,
    fees: Money,
    realized: Money,
    reserved: Money,
    held: Qty,
    cost_basis: Money,
}

/// Asserts the OMS ledger/risk mirror against an independent integer oracle
/// plus the same reservation/conservation identities used by existing OMS
/// reference-ledger tests.
fn assert_books(
    oms: &OrderManager,
    symbol: &str,
    starting_capital: Money,
    expected: &LedgerExpectation,
) {
    assert_eq!(oms.ledger().cash_balance, expected.cash, "cash mismatch");
    assert_eq!(oms.ledger().cumulative_fees, expected.fees, "fee mismatch");
    assert_eq!(
        oms.ledger().realized_pnl,
        expected.realized,
        "realized pnl mismatch"
    );
    assert_eq!(
        oms.total_reserved(),
        expected.reserved,
        "total reserved mismatch"
    );
    assert_eq!(
        oms.ledger().held_quantity(symbol),
        expected.held,
        "held qty mismatch"
    );
    assert_eq!(
        oms.ledger().cost_basis(symbol).unwrap_or(Money::ZERO),
        expected.cost_basis,
        "cost basis mismatch"
    );

    // Global cash conservation identity: cash + cost basis - realized = start.
    let total_basis: i128 = oms
        .ledger()
        .positions()
        .iter()
        .map(|p| i128::from(p.cost_basis.0))
        .sum();
    assert_eq!(
        i128::from(oms.ledger().cash_balance.0) + total_basis
            - i128::from(oms.ledger().realized_pnl.0),
        i128::from(starting_capital.0),
        "cash + cost basis - realized PnL must equal starting capital"
    );

    // No negative available funds; reservation bounded by authoritative cash.
    let expected_available = expected
        .cash
        .checked_sub(expected.reserved)
        .expect("oracle cash must cover reservation");
    let available = oms
        .available_funds()
        .expect("available funds representable");
    assert_eq!(available, expected_available, "available funds mismatch");
    assert!(available.0 >= 0, "available funds must never be negative");
    assert!(oms.total_reserved().0 >= 0);
    assert!(
        oms.total_reserved().0 <= oms.ledger().cash_balance.0,
        "reservations must never exceed cash"
    );

    // Buy reservation invariant: total_reserved equals active buy reservations.
    let expected_buy_reserve: i64 = oms
        .orders_sorted()
        .iter()
        .filter(|o| o.side == Side::Buy && o.state.is_active())
        .map(|o| o.reserved_capital.0)
        .sum();
    assert_eq!(
        oms.total_reserved().0,
        expected_buy_reserve,
        "buy reservation drift"
    );

    // Sell reservation invariant: held = sellable + active sell remaining.
    let active_sell_remaining: i64 = oms
        .orders_sorted()
        .iter()
        .filter(|o| o.symbol == symbol && o.side == Side::Sell && o.state.is_active())
        .map(|o| o.remaining_qty().0)
        .sum();
    assert_eq!(
        oms.sellable_quantity(symbol).0 + active_sell_remaining,
        oms.ledger().held_quantity(symbol).0,
        "sell reservation invariant violated"
    );

    // Risk mirror must reconcile with authoritative ledger/reservations.
    let risk = oms.risk_engine().get_session_state();
    assert_eq!(risk.cash_balance, expected.cash, "risk cash mirror drift");
    assert_eq!(
        risk.reserved_capital, expected.reserved,
        "risk reserved mirror drift"
    );
    assert_eq!(risk.cumulative_fees, expected.fees, "risk fee mirror drift");
    assert_eq!(
        risk.realized_pnl, expected.realized,
        "risk realized mirror drift"
    );
}

/// Coverage 1: MockBrokerServer scripted partial fill -> real OMS path.
/// BrokerPort is not live-wired in production; the reconcile fill is mapped via
/// the explicit test-side adapter and fed into `process_simulation_events`.
#[test]
fn mock_broker_partial_fill_feeds_oms_order_and_ledger_oracle() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1601), None, 1601, 8101, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let oid = oms
        .submit_order_validated(
            "bridge-partial",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(100),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    // 100 * 100.00 + 100 * 0.20 legacy fee = 1_002_000 reserved.
    assert_eq!(oms.total_reserved(), Money(1_002_000));

    let mut broker = MockBrokerServer::new(valid_auth(100_000), 20, 20);
    broker.connect(1_000).unwrap();
    broker.script_order(
        "bridge-partial",
        MockOrderBehavior::PartialFill {
            fill_price: Price(100_00),
            fill_qty: Qty(40),
        },
    );
    let snap = broker
        .submit_order(
            broker_request(
                "bridge-partial",
                "RELIANCE",
                Side::Buy,
                Price(100_00),
                Qty(100),
            ),
            PaperOnlyProof::simulation_only(),
            1_100,
        )
        .unwrap();
    assert_eq!(snap.state, BrokerOrderState::PartiallyFilled);
    assert_eq!(snap.filled_qty, Qty(40));
    assert_eq!(snap.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(broker.health().fill_count, 1);

    // Drive broker polling/reconciliation to obtain the committed fills.
    let report = broker.reconcile(1_200).unwrap();
    assert_eq!(report.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(report.fills.len(), 1);
    let fill = &report.fills[0];
    assert_eq!(fill.client_order_id, "bridge-partial");
    assert_eq!(fill.price, Price(100_00));
    assert_eq!(fill.qty, Qty(40));
    // Broker fills carry the execution timestamp of the submit that produced
    // them (1_100); reconcile(1_200) reports them without rewriting it.
    assert_eq!(fill.timestamp_ms, 1_100);
    assert_eq!(fill.classification, EventClassification::SIMULATION_ONLY);

    let events = broker_fill_events(
        &report.fills,
        &[BrokerBinding {
            client_order_id: "bridge-partial",
            oms_order_id: oid,
            symbol: "RELIANCE",
            side: Side::Buy,
        }],
    );
    assert_eq!(
        events,
        vec![ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: oid,
            symbol: "RELIANCE".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(40),
            cumulative_qty: Qty(40),
            timestamp_ns: 1_100_000_000,
        }]
    );

    oms.process_simulation_events(&events, 1_200_000_000)
        .unwrap();

    let order = oms.get_order(oid).unwrap();
    assert_eq!(order.state, OrderState::PartiallyFilled);
    assert_eq!(order.filled_qty, Qty(40));
    assert_eq!(order.remaining_qty(), Qty(60));
    assert_eq!(order.reserved_capital, Money(601_200));

    // Independent integer oracle:
    // fill 40 @ 100.00 = 400_000 gross + 800 fee; remaining reserve 60*10000+60*20.
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 400_800),
            fees: Money(800),
            realized: Money::ZERO,
            reserved: Money(601_200),
            held: Qty(40),
            cost_basis: Money(400_800),
        },
    );
    assert_eq!(
        oms.available_funds(),
        Some(Money(start.0 - 400_800 - 601_200))
    );
}

/// Coverage 2: MockBrokerServer scripted full fill + replay idempotency and
/// fail-closed overfill guard.
#[test]
fn mock_broker_full_fill_replay_and_overfill_are_idempotent_and_fail_closed() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1602), None, 1602, 8102, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let oid_full = oms
        .submit_order_validated(
            "bridge-full",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(50),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    let oid_part = oms
        .submit_order_validated(
            "bridge-overfill",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(50),
            2,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    // Two 50-share buys reserve 2 * (50*10000 + 50*20) = 1_002_000.
    assert_eq!(oms.total_reserved(), Money(1_002_000));

    let mut broker = MockBrokerServer::new(valid_auth(100_000), 20, 20);
    broker.connect(1_000).unwrap();
    broker.script_order(
        "bridge-full",
        MockOrderBehavior::FullFill {
            fill_price: Price(100_00),
        },
    );
    broker.script_order(
        "bridge-overfill",
        MockOrderBehavior::PartialFill {
            fill_price: Price(100_00),
            fill_qty: Qty(20),
        },
    );
    let snap_full = broker
        .submit_order(
            broker_request("bridge-full", "RELIANCE", Side::Buy, Price(100_00), Qty(50)),
            PaperOnlyProof::simulation_only(),
            1_100,
        )
        .unwrap();
    assert_eq!(snap_full.state, BrokerOrderState::Filled);
    assert_eq!(snap_full.filled_qty, Qty(50));
    let snap_part = broker
        .submit_order(
            broker_request(
                "bridge-overfill",
                "RELIANCE",
                Side::Buy,
                Price(100_00),
                Qty(50),
            ),
            PaperOnlyProof::simulation_only(),
            1_200,
        )
        .unwrap();
    assert_eq!(snap_part.state, BrokerOrderState::PartiallyFilled);
    assert_eq!(snap_part.filled_qty, Qty(20));

    let report = broker.reconcile(1_300).unwrap();
    assert_eq!(report.fills.len(), 2);
    let batch = broker_fill_events(
        &report.fills,
        &[
            BrokerBinding {
                client_order_id: "bridge-full",
                oms_order_id: oid_full,
                symbol: "RELIANCE",
                side: Side::Buy,
            },
            BrokerBinding {
                client_order_id: "bridge-overfill",
                oms_order_id: oid_part,
                symbol: "RELIANCE",
                side: Side::Buy,
            },
        ],
    );
    assert_eq!(batch.len(), 2);

    oms.process_simulation_events(&batch, 1_300_000_000)
        .unwrap();
    assert_eq!(oms.get_order(oid_full).unwrap().state, OrderState::Filled);
    assert_eq!(oms.get_order(oid_full).unwrap().filled_qty, Qty(50));
    assert_eq!(
        oms.get_order(oid_part).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(oid_part).unwrap().filled_qty, Qty(20));
    let expected_after_first = LedgerExpectation {
        cash: Money(start.0 - 501_000 - 200_400),
        fees: Money(1_400),
        realized: Money::ZERO,
        reserved: Money(300_600),
        held: Qty(70),
        cost_basis: Money(701_400),
    };
    assert_books(&oms, "RELIANCE", start, &expected_after_first);
    assert_eq!(oms.ledger().applied_fill_ids().len(), 2);

    // Replay the identical event batch twice: strict no-op, no duplicate fills,
    // fees, cash, or reservations.
    for _ in 0..2 {
        oms.process_simulation_events(&batch, 1_400_000_000)
            .unwrap();
        assert_books(&oms, "RELIANCE", start, &expected_after_first);
        assert_eq!(oms.ledger().applied_fill_ids().len(), 2);
        assert_eq!(oms.get_order(oid_full).unwrap().state, OrderState::Filled);
        assert_eq!(
            oms.get_order(oid_part).unwrap().state,
            OrderState::PartiallyFilled
        );
    }

    // Forged overfill beyond order qty must fail closed without mutating state.
    let overfill = ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: oid_part,
        symbol: "RELIANCE".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(31),
        cumulative_qty: Qty(51),
        timestamp_ns: 1_500_000_000,
    };
    let err = oms
        .process_simulation_events(&[overfill], 1_500_000_000)
        .unwrap_err();
    match err {
        OmsError::IllegalStateTransition(id, OrderState::PartiallyFilled, msg) => {
            assert_eq!(id, oid_part);
            assert!(
                msg.contains("exceeds order qty 50"),
                "unexpected overfill diagnostic: {msg}"
            );
        }
        other => panic!("unexpected overfill error: {other:?}"),
    }
    assert_books(&oms, "RELIANCE", start, &expected_after_first);
    assert_eq!(oms.ledger().applied_fill_ids().len(), 2);

    // Overfill against an already-Filled order is rejected as terminal.
    let terminal_overfill = ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: oid_full,
        symbol: "RELIANCE".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(1),
        cumulative_qty: Qty(51),
        timestamp_ns: 1_600_000_000,
    };
    let err = oms
        .process_simulation_events(&[terminal_overfill], 1_600_000_000)
        .unwrap_err();
    assert!(
        matches!(err, OmsError::TerminalOrder(id) if id == oid_full),
        "unexpected terminal error: {err:?}"
    );
    assert_books(&oms, "RELIANCE", start, &expected_after_first);
}

/// Coverage 3: Timeout/ambiguous/not-found broker outcomes reconciled through
/// the real fail-closed `reconcile_intent_outcome` contract.
#[test]
fn broker_timeout_ambiguous_and_not_found_outcomes_map_to_intent_reconciliation() {
    let mut broker = MockBrokerServer::new(valid_auth(100_000), 20, 20);
    broker.connect(1_000).unwrap();
    let proof = PaperOnlyProof::simulation_only();

    // Accepted snapshot -> dispatch confirmed -> Persisted.
    broker.script_order("intent-ack", MockOrderBehavior::AckOnly);
    let ack = broker
        .submit_order(
            broker_request("intent-ack", "INFY", Side::Buy, Price(150_000), Qty(10)),
            proof,
            1_100,
        )
        .unwrap();
    assert_eq!(ack.state, BrokerOrderState::Accepted);
    assert_eq!(
        reconcile_intent_outcome(true, None, Some(ack.order_id.as_u64()), "intent-ack", ""),
        OrderIntentOutcome::Persisted {
            order_id: ack.order_id.as_u64()
        }
    );

    // Filled snapshot -> dispatch confirmed -> Persisted; idempotent retry key
    // with existing order id -> DuplicateIgnored.
    broker.script_order(
        "intent-full",
        MockOrderBehavior::FullFill {
            fill_price: Price(150_000),
        },
    );
    let full = broker
        .submit_order(
            broker_request("intent-full", "INFY", Side::Buy, Price(150_000), Qty(10)),
            proof,
            1_200,
        )
        .unwrap();
    assert_eq!(full.state, BrokerOrderState::Filled);
    assert_eq!(full.filled_qty, Qty(10));
    assert_eq!(
        reconcile_intent_outcome(true, None, Some(full.order_id.as_u64()), "intent-full", ""),
        OrderIntentOutcome::Persisted {
            order_id: full.order_id.as_u64()
        }
    );
    assert_eq!(
        reconcile_intent_outcome(true, Some(77), None, "intent-full", "timeout"),
        OrderIntentOutcome::DuplicateIgnored {
            existing_order_id: 77
        }
    );

    // Timeout error string -> ambiguous dispatch -> UnknownNeedsReconciliation.
    broker.script_order("intent-timeout", MockOrderBehavior::TimeoutAfterAccept);
    let timeout_err = broker
        .submit_order(
            broker_request("intent-timeout", "INFY", Side::Buy, Price(150_000), Qty(5)),
            proof,
            1_300,
        )
        .unwrap_err();
    assert_eq!(
        timeout_err,
        BrokerError::Timeout("intent-timeout".to_owned())
    );
    let timeout_text = timeout_err.to_string();
    assert_eq!(
        reconcile_intent_outcome(true, None, None, "intent-timeout", &timeout_text),
        OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: "intent-timeout".to_owned(),
            reason: timeout_text.clone(),
        }
    );
    // Missing pre-dispatch persistence always fails closed even if an order id
    // is later supplied for both existing/dispatch slots.
    assert_eq!(
        reconcile_intent_outcome(false, Some(9), Some(9), "intent-timeout", &timeout_text),
        OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: "intent-timeout".to_owned(),
            reason: timeout_text.clone(),
        }
    );

    // Ambiguous response after partial fill: broker commits fill BEFORE fault.
    broker.script_order(
        "intent-amb",
        MockOrderBehavior::AmbiguousAfterPartialFill {
            fill_price: Price(150_000),
            fill_qty: Qty(4),
        },
    );
    let amb_err = broker
        .submit_order(
            broker_request("intent-amb", "INFY", Side::Buy, Price(150_000), Qty(10)),
            proof,
            1_400,
        )
        .unwrap_err();
    assert_eq!(
        amb_err,
        BrokerError::AmbiguousResponse("intent-amb".to_owned())
    );
    let amb_text = amb_err.to_string();
    assert_eq!(
        reconcile_intent_outcome(true, None, None, "intent-amb", &amb_text),
        OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: "intent-amb".to_owned(),
            reason: amb_text.clone(),
        }
    );

    let report = broker.reconcile(1_500).unwrap();
    let amb_order = report
        .orders
        .iter()
        .find(|o| o.client_order_id == "intent-amb")
        .expect("ambiguous order must be committed before fault");
    assert_eq!(amb_order.state, BrokerOrderState::PartiallyFilled);
    assert_eq!(amb_order.filled_qty, Qty(4));
    assert_eq!(
        report
            .fills
            .iter()
            .filter(|f| f.client_order_id == "intent-amb")
            .count(),
        1
    );
    // Reconcile-confirmed order id turns the same ambiguous intent into Persisted.
    assert_eq!(
        reconcile_intent_outcome(
            true,
            None,
            Some(amb_order.order_id.as_u64()),
            "intent-amb",
            &amb_text
        ),
        OrderIntentOutcome::Persisted {
            order_id: amb_order.order_id.as_u64()
        }
    );

    // Not-found error string -> UnknownNeedsReconciliation; existing order id
    // still maps deterministically to DuplicateIgnored.
    let not_found = broker.query_order("missing-order", 1_600).unwrap_err();
    assert_eq!(
        not_found,
        BrokerError::OrderNotFound("missing-order".to_owned())
    );
    let not_found_text = not_found.to_string();
    assert_eq!(
        reconcile_intent_outcome(true, None, None, "missing-order", &not_found_text),
        OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: "missing-order".to_owned(),
            reason: not_found_text.clone(),
        }
    );
    assert_eq!(
        reconcile_intent_outcome(true, Some(88), None, "missing-order", &not_found_text),
        OrderIntentOutcome::DuplicateIgnored {
            existing_order_id: 88
        }
    );

    // Empty reason uses the documented ambiguous-dispatch default.
    assert_eq!(
        reconcile_intent_outcome(true, None, None, "intent-empty", ""),
        OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: "intent-empty".to_owned(),
            reason: "ambiguous dispatch outcome; reconciliation required".to_owned(),
        }
    );
}

/// Coverage 4: CalibrationEngine paper-only scenario producing fills.
/// Seam limitation: CalibrationProfileResult is a standalone deterministic
/// ledger result with no production OMS/ExecutionEvent conversion. Here we
/// (a) assert deterministic result fields + integer conservation directly and
/// (b) on this controlled at-limit Legacy-fee L2 vector only, demonstrate a
/// test-side conversion of the real CalibrationFill into an OMS event.
#[test]
fn calibration_fills_conservation_and_controlled_oms_bridge_match_oracle() {
    let initial_cash = Money(50_000_000);
    let scenario = CalibrationScenario {
        scenario_id: "qh09b-calibration-bridge".to_string(),
        available_fidelity: FidelityTier::L2,
        claimed_fidelity: FidelityTier::L2,
        fee_policy: FeePolicyVersion::LegacyShare20V1,
        sigma_daily_bps: 150,
        adv_qty: Qty(1_000_000),
        initial_cash,
        initial_positions: BTreeMap::new(),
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
    };

    let result = CalibrationEngine::run(&CalibrationProfile::baseline(), &scenario, 42).unwrap();
    // Determinism: identical profile/scenario/seed reproduce identical output.
    let repeat = CalibrationEngine::run(&CalibrationProfile::baseline(), &scenario, 42).unwrap();
    assert_eq!(result.digest_hex, repeat.digest_hex);
    assert_eq!(result.fills, repeat.fills);
    assert_eq!(result.ending_cash, repeat.ending_cash);
    assert_eq!(result.ending_positions, repeat.ending_positions);

    assert_eq!(result.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(result.profile_id, CalibrationProfileId::Baseline);
    assert_eq!(result.queue_model, QueueModel::ProbQueueLinear);
    assert_eq!(result.calibration_status, CalibrationStatus::Uncalibrated);
    assert_eq!(result.seed, 42);

    // Independent integer oracle: 200-share cancel ahead apportionment leaves
    // 333_333_334 scaled ahead; 400 aggressor surplus fills 66 whole shares.
    assert_eq!(result.fills.len(), 1);
    let fill = &result.fills[0];
    assert_eq!(fill.classification, EventClassification::SIMULATION_ONLY);
    assert_eq!(fill.order_id, 1);
    assert_eq!(fill.symbol, "INFY");
    assert_eq!(fill.side, Side::Buy);
    assert_eq!(fill.fill_price, Price(100_000));
    assert_eq!(fill.filled_qty, Qty(66));
    assert_eq!(fill.remaining_qty, Qty(34));
    assert_eq!(fill.fee, Money(66 * 20));
    assert_eq!(fill.impact_centi_bps, 0);
    assert!(!fill.spread_fallback_applied);
    assert_eq!(fill.timestamp_ns, 3_000);
    assert_eq!(result.remaining_by_order.get(&1), Some(&Qty(34)));
    assert_eq!(result.total_filled_qty, Qty(66));
    assert_eq!(result.total_fees, Money(1_320));
    assert_eq!(result.spread_fallback_count, 0);
    assert_eq!(
        result.ending_cash,
        Money(initial_cash.0 - 6_600_000 - 1_320)
    );
    assert_eq!(
        result
            .ending_positions
            .get("INFY")
            .copied()
            .unwrap_or(Qty::ZERO),
        Qty(66)
    );

    // Conservation: cash delta = -sum buy(price*qty+fee) + sum sell(price*qty-fee).
    let mut expected_cash_delta: i128 = 0;
    let mut summed_fee: i128 = 0;
    let mut summed_qty: i128 = 0;
    for f in &result.fills {
        let notional = i128::from(f.fill_price.0) * i128::from(f.filled_qty.0);
        match f.side {
            Side::Buy => expected_cash_delta -= notional + i128::from(f.fee.0),
            Side::Sell => expected_cash_delta += notional - i128::from(f.fee.0),
        }
        summed_fee += i128::from(f.fee.0);
        summed_qty += i128::from(f.filled_qty.0);
    }
    assert_eq!(expected_cash_delta, -6_601_320);
    assert_eq!(
        i128::from(result.ending_cash.0) - i128::from(initial_cash.0),
        expected_cash_delta,
        "calibration cash delta must satisfy conservation"
    );
    assert_eq!(i128::from(result.total_fees.0), summed_fee);
    assert_eq!(i128::from(result.total_filled_qty.0), summed_qty);

    // Controlled test-side conversion of the real calibration fill into OMS.
    // This works only because the fill is at the limit and LegacyShare20V1
    // fees are identical on both sides; it is not a production bridge.
    let mut oms = OrderManager::new_with_account(
        risk_config(initial_cash, 1604),
        None,
        1604,
        8104,
        initial_cash,
        1,
    )
    .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("INFY", 99_999, 100_001, 1_000);
    let oms_oid = oms
        .submit_order_validated(
            "calib-passive-1",
            "INFY".into(),
            Side::Buy,
            Price(100_000),
            Qty(100),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.total_reserved(), Money(10_002_000));

    let event = calibration_fill_event(fill, oms_oid, Qty(100));
    oms.process_simulation_events(&[event], fill.timestamp_ns)
        .unwrap();
    assert_eq!(
        oms.get_order(oms_oid).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(oms_oid).unwrap().filled_qty, Qty(66));
    assert_eq!(
        oms.ledger().cash_balance,
        result.ending_cash,
        "OMS cash must equal calibration ending_cash on controlled vector"
    );
    assert_eq!(
        oms.ledger().cumulative_fees,
        result.total_fees,
        "OMS fees must equal calibration total_fees on controlled vector"
    );
    assert_eq!(
        oms.ledger().held_quantity("INFY"),
        result
            .ending_positions
            .get("INFY")
            .copied()
            .unwrap_or(Qty::ZERO),
        "OMS position must equal calibration ending position"
    );
    assert_books(
        &oms,
        "INFY",
        initial_cash,
        &LedgerExpectation {
            cash: Money(initial_cash.0 - 6_601_320),
            fees: Money(1_320),
            realized: Money::ZERO,
            reserved: Money(34 * 100_000 + 34 * 20),
            held: Qty(66),
            cost_basis: Money(6_601_320),
        },
    );
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplayDigest {
    cash: Money,
    fees: Money,
    realized: Money,
    reserved: Money,
    held: Qty,
    sellable: Qty,
    order_state: Option<OrderState>,
    filled_qty: Option<Qty>,
    order_reserved: Option<Money>,
    journal_fill_count: usize,
    risk_cash: Money,
    risk_reserved: Money,
    risk_fees: Money,
    risk_realized: Money,
}

fn replay_digest(oms: &OrderManager, order_id: u64, symbol: &str) -> ReplayDigest {
    let order = oms.get_order(order_id);
    let risk = oms.risk_engine().get_session_state();
    ReplayDigest {
        cash: oms.ledger().cash_balance,
        fees: oms.ledger().cumulative_fees,
        realized: oms.ledger().realized_pnl,
        reserved: oms.total_reserved(),
        held: oms.ledger().held_quantity(symbol),
        sellable: oms.sellable_quantity(symbol),
        order_state: order.map(|o| o.state),
        filled_qty: order.map(|o| o.filled_qty),
        order_reserved: order.map(|o| o.reserved_capital),
        journal_fill_count: oms
            .journal()
            .map(|j| j.load_fills().unwrap().len())
            .unwrap_or(0),
        risk_cash: risk.cash_balance,
        risk_reserved: risk.reserved_capital,
        risk_fees: risk.cumulative_fees,
        risk_realized: risk.realized_pnl,
    }
}

/// Coverage 5: replay determinism across restart with real Simulator output.
#[test]
fn replay_determinism_across_journal_restart_and_duplicate_batch_is_identical() {
    let start = Money(5_000_000);
    let db = tmp_db("restart-replay");
    let cfg = risk_config(start, 1605);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let oid;
    let batch: Vec<ExecutionEvent>;
    let before_restart: ReplayDigest;
    {
        let mut oms =
            OrderManager::new_with_account(cfg.clone(), Some(db.clone()), 1605, 8105, start, 1)
                .unwrap();
        oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
        oms.set_session_status(SessionStatus::Open);
        oid = oms
            .submit_order_validated(
                "restart-buy",
                "RELIANCE".into(),
                Side::Buy,
                Price(100_00),
                Qty(100),
                1,
                &n,
                &b,
                1_000,
            )
            .unwrap();
        assert_eq!(oms.total_reserved(), Money(1_002_000));

        let mut sim = Simulator::new(1_000_000_000);
        let fixture = |ratio: f64| FillFixture {
            order_id: oid,
            symbol: "RELIANCE".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(100),
            fill_ratio: ratio,
            should_fill: true,
            should_reject: false,
        };
        let first = sim.process_fixtures(&[fixture(0.3)]);
        assert_eq!(first.len(), 1);
        oms.process_simulation_events(&first, sim.clock().now_ns)
            .unwrap();
        assert_eq!(
            oms.get_order(oid).unwrap().state,
            OrderState::PartiallyFilled
        );
        assert_eq!(oms.get_order(oid).unwrap().filled_qty, Qty(30));
        assert_books(
            &oms,
            "RELIANCE",
            start,
            &LedgerExpectation {
                cash: Money(start.0 - 300_600),
                fees: Money(600),
                realized: Money::ZERO,
                reserved: Money(701_400),
                held: Qty(30),
                cost_basis: Money(300_600),
            },
        );

        sim.tick(1_000_000_000);
        let second = sim.process_fixtures(&[fixture(0.4)]);
        assert_eq!(second.len(), 1);
        oms.process_simulation_events(&second, sim.clock().now_ns)
            .unwrap();
        assert_eq!(oms.get_order(oid).unwrap().filled_qty, Qty(70));
        assert_books(
            &oms,
            "RELIANCE",
            start,
            &LedgerExpectation {
                cash: Money(start.0 - 701_400),
                fees: Money(1_400),
                realized: Money::ZERO,
                reserved: Money(300_600),
                held: Qty(70),
                cost_basis: Money(701_400),
            },
        );

        batch = first.into_iter().chain(second).collect();
        assert_eq!(batch.len(), 2);
        before_restart = replay_digest(&oms, oid, "RELIANCE");
        assert_eq!(before_restart.journal_fill_count, 2);
    }

    let mut recovered =
        OrderManager::recover(cfg.clone(), db.clone(), 1605, 8105, 3_000_000_000).unwrap();
    assert_eq!(
        replay_digest(&recovered, oid, "RELIANCE"),
        before_restart,
        "recovered OMS state must match pre-restart digest"
    );
    assert_books(
        &recovered,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 701_400),
            fees: Money(1_400),
            realized: Money::ZERO,
            reserved: Money(300_600),
            held: Qty(70),
            cost_basis: Money(701_400),
        },
    );

    // Replaying the full duplicate batch after restart must be a strict no-op.
    for _ in 0..2 {
        recovered
            .process_simulation_events(&batch, 4_000_000_000)
            .unwrap();
        assert_eq!(
            replay_digest(&recovered, oid, "RELIANCE"),
            before_restart,
            "duplicate replay must not change recovered state"
        );
    }

    // Continue from persisted cumulative qty using the documented simulator
    // recovery seeding contract, then complete the order.
    let mut resumed_sim = Simulator::new(5_000_000_000);
    resumed_sim.seed_cumulative_fill(oid, Qty(70));
    let final_events = resumed_sim.process_fixtures(&[FillFixture {
        order_id: oid,
        symbol: "RELIANCE".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(100),
        fill_ratio: 0.3,
        should_fill: true,
        should_reject: false,
    }]);
    assert_eq!(final_events.len(), 1);
    match &final_events[0] {
        ExecutionEvent::Fill {
            qty,
            cumulative_qty,
            ..
        } => {
            assert_eq!(*qty, Qty(30));
            assert_eq!(*cumulative_qty, Qty(100));
        }
        other => panic!("expected Fill, got {other:?}"),
    }
    recovered
        .process_simulation_events(&final_events, resumed_sim.clock().now_ns)
        .unwrap();
    assert_eq!(recovered.get_order(oid).unwrap().state, OrderState::Filled);
    assert_books(
        &recovered,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 1_002_000),
            fees: Money(2_000),
            realized: Money::ZERO,
            reserved: Money::ZERO,
            held: Qty(100),
            cost_basis: Money(1_002_000),
        },
    );
    assert_eq!(
        recovered.journal().unwrap().load_fills().unwrap().len(),
        3,
        "one journaled fill per applied simulated delta"
    );

    drop(recovered);
    cleanup_db(&db);
}

/// Coverage 6: reservation, cash, position and realized-PnL conservation on a
/// sequence of simulated partial fills (buy then sell).
#[test]
fn partial_fill_sequence_preserves_reservation_and_cash_conservation_identities() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1606), None, 1606, 8106, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let buy_id = oms
        .submit_order_validated(
            "cons-buy",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(100),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: start,
            fees: Money::ZERO,
            realized: Money::ZERO,
            reserved: Money(1_002_000),
            held: Qty::ZERO,
            cost_basis: Money::ZERO,
        },
    );

    let mut sim = Simulator::new(1_000_000_000);
    let buy_fixture = |ratio: f64| FillFixture {
        order_id: buy_id,
        symbol: "RELIANCE".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(100),
        fill_ratio: ratio,
        should_fill: true,
        should_reject: false,
    };

    // Buy partial 30/100.
    let fill_30 = sim.process_fixtures(&[buy_fixture(0.3)]);
    oms.process_simulation_events(&fill_30, sim.clock().now_ns)
        .unwrap();
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 300_600),
            fees: Money(600),
            realized: Money::ZERO,
            reserved: Money(701_400),
            held: Qty(30),
            cost_basis: Money(300_600),
        },
    );

    // Buy partial +40 -> cumulative 70.
    sim.tick(100_000_000);
    let fill_40 = sim.process_fixtures(&[buy_fixture(0.4)]);
    oms.process_simulation_events(&fill_40, sim.clock().now_ns)
        .unwrap();
    assert_eq!(
        oms.get_order(buy_id).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 701_400),
            fees: Money(1_400),
            realized: Money::ZERO,
            reserved: Money(300_600),
            held: Qty(70),
            cost_basis: Money(701_400),
        },
    );

    // Buy final +30 -> cumulative 100, reservation fully released.
    sim.tick(100_000_000);
    let fill_30b = sim.process_fixtures(&[buy_fixture(0.3)]);
    oms.process_simulation_events(&fill_30b, sim.clock().now_ns)
        .unwrap();
    assert_eq!(oms.get_order(buy_id).unwrap().state, OrderState::Filled);
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 1_002_000),
            fees: Money(2_000),
            realized: Money::ZERO,
            reserved: Money::ZERO,
            held: Qty(100),
            cost_basis: Money(1_002_000),
        },
    );

    // Sell 60 @ 110.00 in two 30-share simulated partials.
    let sell_id = oms
        .submit_order_validated(
            "cons-sell",
            "RELIANCE".into(),
            Side::Sell,
            Price(110_00),
            Qty(60),
            2,
            &n,
            &b,
            1_000,
        )
        .unwrap();
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 1_002_000),
            fees: Money(2_000),
            realized: Money::ZERO,
            reserved: Money::ZERO,
            held: Qty(100),
            cost_basis: Money(1_002_000),
        },
    );

    let sell_fixture = FillFixture {
        order_id: sell_id,
        symbol: "RELIANCE".into(),
        side: Side::Sell,
        price: Price(110_00),
        qty: Qty(60),
        fill_ratio: 0.5,
        should_fill: true,
        should_reject: false,
    };
    sim.tick(100_000_000);
    let sell_30 = sim.process_fixtures(&[sell_fixture.clone()]);
    oms.process_simulation_events(&sell_30, sim.clock().now_ns)
        .unwrap();
    assert_eq!(
        oms.get_order(sell_id).unwrap().state,
        OrderState::PartiallyFilled
    );
    // Sell 30 @ 110.00: gross 330_000, fee 600, net 329_400; basis removed
    // 30 * 10_020 = 300_600 -> realized +28_800.
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 1_002_000 + 329_400),
            fees: Money(2_600),
            realized: Money(28_800),
            reserved: Money::ZERO,
            held: Qty(70),
            cost_basis: Money(701_400),
        },
    );
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));

    sim.tick(100_000_000);
    let sell_30b = sim.process_fixtures(&[sell_fixture]);
    oms.process_simulation_events(&sell_30b, sim.clock().now_ns)
        .unwrap();
    assert_eq!(oms.get_order(sell_id).unwrap().state, OrderState::Filled);
    assert_books(
        &oms,
        "RELIANCE",
        start,
        &LedgerExpectation {
            cash: Money(start.0 - 343_200),
            fees: Money(3_200),
            realized: Money(57_600),
            reserved: Money::ZERO,
            held: Qty(40),
            cost_basis: Money(400_800),
        },
    );
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));
}

/// Coverage 7: cancellation after a simulated partial fill via the public OMS
/// cancel path; filled portion is retained, remaining reservation released,
/// and ledger matches the integer oracle.
#[test]
fn cancel_after_broker_partial_fill_releases_reserve_and_retains_filled_portion() {
    let start = Money(5_000_000);
    let mut oms =
        OrderManager::new_with_account(risk_config(start, 1607), None, 1607, 8107, start, 1)
            .unwrap();
    oms.set_validated_fee_policy(FeePolicyVersion::LegacyShare20V1);
    oms.set_session_status(SessionStatus::Open);
    let (n, b) = norm("RELIANCE", 99_99, 100_01, 1_000);
    let oid = oms
        .submit_order_validated(
            "bridge-cancel",
            "RELIANCE".into(),
            Side::Buy,
            Price(100_00),
            Qty(100),
            1,
            &n,
            &b,
            1_000,
        )
        .unwrap();

    let mut broker = MockBrokerServer::new(valid_auth(100_000), 20, 20);
    broker.connect(1_000).unwrap();
    broker.script_order(
        "bridge-cancel",
        MockOrderBehavior::PartialFill {
            fill_price: Price(100_00),
            fill_qty: Qty(40),
        },
    );
    let snap = broker
        .submit_order(
            broker_request(
                "bridge-cancel",
                "RELIANCE",
                Side::Buy,
                Price(100_00),
                Qty(100),
            ),
            PaperOnlyProof::simulation_only(),
            1_100,
        )
        .unwrap();
    assert_eq!(snap.state, BrokerOrderState::PartiallyFilled);
    let report = broker.reconcile(1_200).unwrap();
    let events = broker_fill_events(
        &report.fills,
        &[BrokerBinding {
            client_order_id: "bridge-cancel",
            oms_order_id: oid,
            symbol: "RELIANCE",
            side: Side::Buy,
        }],
    );
    oms.process_simulation_events(&events, 1_200_000_000)
        .unwrap();
    assert_eq!(
        oms.get_order(oid).unwrap().state,
        OrderState::PartiallyFilled
    );
    assert_eq!(oms.get_order(oid).unwrap().filled_qty, Qty(40));
    assert_eq!(oms.total_reserved(), Money(601_200));

    // Public OMS cancel path emits CancelAck and releases the remaining reserve.
    oms.cancel_order(oid, 1_300_000_000).unwrap();
    let order = oms.get_order(oid).unwrap();
    assert_eq!(order.state, OrderState::Canceled);
    assert_eq!(order.filled_qty, Qty(40));
    assert_eq!(order.remaining_qty(), Qty(60));
    assert_eq!(order.reserved_capital, Money::ZERO);
    let expected = LedgerExpectation {
        cash: Money(start.0 - 400_800),
        fees: Money(800),
        realized: Money::ZERO,
        reserved: Money::ZERO,
        held: Qty(40),
        cost_basis: Money(400_800),
    };
    assert_books(&oms, "RELIANCE", start, &expected);
    assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));

    // Broker-side cancel of the same (not production-wired) mock order keeps
    // the partial fill and moves only the order state.
    let broker_canceled = broker.cancel_order("bridge-cancel", 1_400).unwrap();
    assert_eq!(broker_canceled.state, BrokerOrderState::Canceled);
    assert_eq!(broker_canceled.filled_qty, Qty(40));
    assert_eq!(
        broker.cancel_order("bridge-cancel", 1_500).unwrap_err(),
        BrokerError::AlreadyCanceled("bridge-cancel".to_owned())
    );

    // Late fill after cancel must fail closed with zero ledger mutation.
    let late_fill = ExecutionEvent::Fill {
        classification: EventClassification::SIMULATION_ONLY,
        order_id: oid,
        symbol: "RELIANCE".into(),
        side: Side::Buy,
        price: Price(100_00),
        qty: Qty(60),
        cumulative_qty: Qty(100),
        timestamp_ns: 1_600_000_000,
    };
    let err = oms
        .process_simulation_events(&[late_fill], 1_600_000_000)
        .unwrap_err();
    assert!(
        matches!(err, OmsError::TerminalOrder(id) if id == oid),
        "unexpected late fill error: {err:?}"
    );
    assert_books(&oms, "RELIANCE", start, &expected);
    assert_eq!(oms.ledger().applied_fill_ids().len(), 1);
}
