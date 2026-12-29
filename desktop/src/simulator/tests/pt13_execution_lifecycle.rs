use core_types::{Price, Qty, Side};
use simulator::{
    EventClassification, EventSemanticsParityContract, ExecutionEvent, FillFixture, ParityError,
    ParityEvent, Simulator, StreamMode, PROVIDERS_OFF,
};

fn fixture(order_id: u64, symbol: &str, side: Side, price: i64, qty: i64) -> FillFixture {
    FillFixture {
        order_id,
        symbol: symbol.to_owned(),
        side,
        price: Price(price),
        qty: Qty(qty),
        fill_ratio: 1.0,
        should_fill: true,
        should_reject: false,
    }
}

#[test]
fn partial_fill_full_fill_and_cancel_preserve_order_identity_and_provenance() {
    let mut sim = Simulator::new(1_000);
    let mut part1 = fixture(42, "INFY", Side::Buy, 150_000, 100);
    part1.fill_ratio = 0.25;
    let b1 = sim.process_fixtures(&[part1]);
    assert_eq!(b1.len(), 1);
    assert_eq!(
        b1[0],
        ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 42,
            symbol: "INFY".to_owned(),
            side: Side::Buy,
            price: Price(150_000),
            qty: Qty(25),
            cumulative_qty: Qty(25),
            timestamp_ns: 1_000,
        }
    );

    sim.tick(500);
    let mut part2 = fixture(42, "INFY", Side::Buy, 150_100, 100);
    part2.fill_ratio = 0.50;
    let b2 = sim.process_fixtures(&[part2]);
    assert_eq!(b2.len(), 1);
    match &b2[0] {
        ExecutionEvent::Fill {
            classification,
            order_id,
            qty,
            cumulative_qty,
            timestamp_ns,
            ..
        } => {
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
            assert_eq!(*order_id, 42);
            assert_eq!(*qty, Qty(50));
            assert_eq!(*cumulative_qty, Qty(75));
            assert_eq!(*timestamp_ns, 1_500);
        }
        other => panic!("expected Fill, got {other:?}"),
    }

    sim.tick(250);
    let cancel = sim.cancel_order(42, "INFY".to_owned());
    assert_eq!(
        cancel,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 42,
            symbol: "INFY".to_owned(),
            timestamp_ns: 1_750,
        }
    );

    // Separate order completes a full 100/100 fill in a single step.
    sim.tick(100);
    let full = sim.process_fixtures(&[fixture(43, "INFY", Side::Sell, 150_200, 100)]);
    assert_eq!(full.len(), 1);
    match &full[0] {
        ExecutionEvent::Fill {
            order_id,
            qty,
            cumulative_qty,
            classification,
            ..
        } => {
            assert_eq!(*order_id, 43);
            assert_eq!(*qty, Qty(100));
            assert_eq!(*cumulative_qty, Qty(100));
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
        }
        other => panic!("expected full Fill, got {other:?}"),
    }
    assert_eq!(sim.events().len(), 4);
    assert!(sim
        .events()
        .iter()
        .all(|ev| ev.classification() == EventClassification::SIMULATION_ONLY));
}

#[test]
fn rejection_precedence_ratio_bounds_and_non_finite_ratios_fail_closed() {
    let mut sim = Simulator::new(10);

    // should_reject wins even if should_fill is also true.
    let mut both = fixture(7, "TCS", Side::Sell, 350_000, 10);
    both.should_reject = true;
    let r = sim.process_fixtures(&[both]);
    assert_eq!(r.len(), 1);
    assert!(matches!(
        &r[0],
        ExecutionEvent::Rejection {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 7,
            symbol,
            ..
        } if symbol == "TCS"
    ));

    // Zero, negative, NaN, and infinite ratios emit no fills.
    for bad_ratio in [0.0, -0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut fx = fixture(8, "TCS", Side::Buy, 350_000, 10);
        fx.fill_ratio = bad_ratio;
        assert!(sim.process_fixtures(&[fx]).is_empty());
    }

    // Ratios above 1.0 clamp to 1.0 (never overfill a single fixture).
    let mut over = fixture(9, "TCS", Side::Buy, 350_000, 10);
    over.fill_ratio = 2.5;
    let out = sim.process_fixtures(&[over]);
    assert_eq!(out.len(), 1);
    match &out[0] {
        ExecutionEvent::Fill {
            qty,
            cumulative_qty,
            ..
        } => {
            assert_eq!(*qty, Qty(10));
            assert_eq!(*cumulative_qty, Qty(10));
        }
        other => panic!("expected Fill, got {other:?}"),
    }

    // Non-positive quantity and pending (neither fill nor reject) fixtures emit no event.
    let zero_qty = fixture(10, "TCS", Side::Buy, 350_000, 0);
    assert!(sim.process_fixtures(&[zero_qty]).is_empty());
    let neg_qty = fixture(11, "TCS", Side::Buy, 350_000, -5);
    assert!(sim.process_fixtures(&[neg_qty]).is_empty());
    let mut pending = fixture(12, "TCS", Side::Buy, 350_000, 10);
    pending.should_fill = false;
    assert!(sim.process_fixtures(&[pending]).is_empty());
}

#[test]
fn seed_cumulative_fill_overflow_guard_and_reset_lifecycle() {
    let mut sim = Simulator::new(500);
    sim.seed_cumulative_fill(99, Qty(15));
    let mut rest = fixture(99, "RELIANCE", Side::Buy, 250_000, 25);
    rest.fill_ratio = 1.0;
    let out = sim.process_fixtures(&[rest]);
    assert_eq!(out.len(), 1);
    match &out[0] {
        ExecutionEvent::Fill {
            qty,
            cumulative_qty,
            ..
        } => {
            assert_eq!(*qty, Qty(25));
            assert_eq!(*cumulative_qty, Qty(40));
        }
        other => panic!("expected Fill, got {other:?}"),
    }

    // Cumulative fill overflow is rejected without corrupting prior state.
    sim.seed_cumulative_fill(100, Qty(i64::MAX - 1));
    let events_before = sim.events().len();
    let ovf = fixture(100, "RELIANCE", Side::Buy, 100, 10);
    assert!(sim.process_fixtures(&[ovf]).is_empty());
    assert_eq!(sim.events().len(), events_before);
    let exact_max = fixture(100, "RELIANCE", Side::Buy, 100, 1);
    let ok_max = sim.process_fixtures(&[exact_max]);
    assert_eq!(ok_max.len(), 1);
    match &ok_max[0] {
        ExecutionEvent::Fill { cumulative_qty, .. } => assert_eq!(*cumulative_qty, Qty(i64::MAX)),
        other => panic!("expected Fill reaching i64::MAX, got {other:?}"),
    }

    // Reset clears both emitted events and cumulative fill tracking.
    sim.reset();
    assert!(sim.events().is_empty());
    let after_reset = fixture(99, "RELIANCE", Side::Buy, 250_000, 5);
    let out2 = sim.process_fixtures(&[after_reset]);
    match &out2[0] {
        ExecutionEvent::Fill { cumulative_qty, .. } => assert_eq!(*cumulative_qty, Qty(5)),
        other => panic!("expected Fill, got {other:?}"),
    }
}

#[test]
fn parity_contract_enforces_providers_off_idempotency_and_exact_paise_math() {
    assert!(PROVIDERS_OFF);

    let events = vec![
        ParityEvent {
            sequence: 1,
            timestamp_ns: 1_000,
            symbol: "RELIANCE".to_owned(),
            side: Side::Buy,
            price_paise: 10_000,
            qty: 10,
            fee_bps: 10,
        },
        ParityEvent {
            sequence: 2,
            timestamp_ns: 2_000,
            symbol: "RELIANCE".to_owned(),
            side: Side::Sell,
            price_paise: 10_100,
            qty: 10,
            fee_bps: 10,
        },
    ];

    let bt = EventSemanticsParityContract::evaluate_stream(StreamMode::HistoricalBacktest, &events)
        .expect("backtest stream valid");
    let paper = EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &events)
        .expect("paper stream valid");
    EventSemanticsParityContract::verify_stream_parity(&bt, &paper).expect("streams match");
    assert_eq!(paper[0].gross_paise, 100_000);
    assert_eq!(paper[0].fee_paise, 100);
    assert_eq!(paper[0].net_paise, -100_100);
    assert_eq!(paper[1].net_paise, 100_899);
    assert!(paper
        .iter()
        .all(|f| f.classification == EventClassification::SIMULATION_ONLY));

    // Duplicate sequence is rejected (fail-closed idempotency guard).
    let mut dup = events.clone();
    dup[1].sequence = 1;
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &dup),
        Err(ParityError::NonIncreasingSequence {
            index: 1,
            previous: 1,
            current: 1,
        })
    );

    // Timestamp regression is rejected.
    let mut ts_back = events.clone();
    ts_back[1].timestamp_ns = 999;
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &ts_back),
        Err(ParityError::TimestampRegression {
            index: 1,
            previous_ns: 1_000,
            current_ns: 999,
        })
    );

    // Invalid fee_bps / price / qty, empty/decreasing streams, divergence, and overflow fail closed.
    let bad_fee = vec![ParityEvent {
        fee_bps: 10_001,
        ..events[0].clone()
    }];
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &bad_fee),
        Err(ParityError::InvalidPriceOrQty { sequence: 1 })
    );
    let bad_price = vec![ParityEvent {
        price_paise: 0,
        ..events[0].clone()
    }];
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &bad_price),
        Err(ParityError::InvalidPriceOrQty { sequence: 1 })
    );
    let bad_qty = vec![ParityEvent {
        qty: -1,
        ..events[0].clone()
    }];
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &bad_qty),
        Err(ParityError::InvalidPriceOrQty { sequence: 1 })
    );
    let mut dec_seq = events.clone();
    dec_seq[1].sequence = 0;
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &dec_seq),
        Err(ParityError::NonIncreasingSequence {
            index: 1,
            previous: 1,
            current: 0,
        })
    );
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &[]),
        Ok(Vec::new())
    );
    let mut tampered = paper.clone();
    tampered[0].net_paise += 1;
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&bt, &tampered),
        Err(ParityError::Divergence {
            index: 0,
            field: "net_paise",
        })
    );
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&bt, &paper[..1]),
        Err(ParityError::LengthMismatch {
            backtest: 2,
            paper: 1,
        })
    );

    let ovf = vec![ParityEvent {
        price_paise: i64::MAX,
        qty: 2,
        ..events[0].clone()
    }];
    assert_eq!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &ovf),
        Err(ParityError::Overflow { sequence: 1 })
    );
}
