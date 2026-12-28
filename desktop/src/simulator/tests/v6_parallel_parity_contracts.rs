#![forbid(unsafe_code)]

//! Parallel verification suite: `EventSemanticsParityContract` causal ordering,
//! half-up integer-paise fee rounding, `ExecutionEvent` filtering, and every
//! `ParityError` rejection branch (`V6-43`).
//!
//! Uses only `core_types`, `simulator`, and `std` (zero new dependencies).
//! NOT executed locally under workspace resource restrictions.

use core_types::{Price, Qty, Side};
use simulator::{
    EventClassification, EventSemanticsParityContract, ExecutionEvent, ParityError, ParityEvent,
    ParityFill, StreamMode, PROVIDERS_OFF,
};

fn ev(
    sequence: u64,
    timestamp_ns: u64,
    symbol: &str,
    side: Side,
    price_paise: i64,
    qty: i64,
    fee_bps: u32,
) -> ParityEvent {
    ParityEvent {
        sequence,
        timestamp_ns,
        symbol: symbol.to_string(),
        side,
        price_paise,
        qty,
        fee_bps,
    }
}

#[test]
fn providers_off_and_half_up_fee_rounding_boundaries_hold() {
    assert!(PROVIDERS_OFF);

    // gross = 10_000 + 4_999 = 14_999, fee_bps = 1 => (14_999 + 5_000) / 10_000 = 1 (down).
    // gross = 10_000 + 5_000 = 15_000, fee_bps = 1 => (15_000 + 5_000) / 10_000 = 2 (half-up).
    let events = vec![
        ev(1, 100, "TCS", Side::Buy, 14_999, 1, 1),
        ev(2, 200, "INFY", Side::Sell, 15_000, 1, 1),
    ];

    let bt = EventSemanticsParityContract::evaluate_stream(StreamMode::HistoricalBacktest, &events)
        .unwrap();
    let paper = EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &events)
        .unwrap();

    assert!(EventSemanticsParityContract::verify_stream_parity(&bt, &paper).is_ok());
    assert_eq!(bt[0].gross_paise, 14_999);
    assert_eq!(bt[0].fee_paise, 1);
    assert_eq!(bt[0].net_paise, -15_000);
    assert_eq!(bt[0].classification, EventClassification::SIMULATION_ONLY);

    assert_eq!(bt[1].gross_paise, 15_000);
    assert_eq!(bt[1].fee_paise, 2);
    assert_eq!(bt[1].net_paise, 14_998);
    assert_eq!(bt[1].classification, EventClassification::SIMULATION_ONLY);
}

#[test]
fn execution_event_adapter_ignores_non_fill_variants_and_numbers_sequentially() {
    let raw = vec![
        ExecutionEvent::Rejection {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 1,
            symbol: "TCS".to_string(),
            reason: "risk".to_string(),
            timestamp_ns: 10,
        },
        ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 2,
            symbol: "TCS".to_string(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(5),
            cumulative_qty: Qty(5),
            timestamp_ns: 20,
        },
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 3,
            symbol: "TCS".to_string(),
            timestamp_ns: 30,
        },
        ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 4,
            symbol: "INFY".to_string(),
            side: Side::Sell,
            price: Price(150_00),
            qty: Qty(2),
            cumulative_qty: Qty(2),
            timestamp_ns: 40,
        },
    ];
    let adapted = EventSemanticsParityContract::events_from_execution_events(&raw, 5);
    assert_eq!(adapted.len(), 2);
    assert_eq!(adapted[0].sequence, 1);
    assert_eq!(adapted[0].symbol, "TCS");
    assert_eq!(adapted[1].sequence, 2);
    assert_eq!(adapted[1].symbol, "INFY");
}

#[test]
fn parity_contract_rejects_invalid_streams_and_reports_exact_diverging_field() {
    // Equal & decreasing sequence numbers.
    let eq_seq = [
        ev(5, 100, "TCS", Side::Buy, 100, 1, 0),
        ev(5, 200, "TCS", Side::Sell, 100, 1, 0),
    ];
    assert!(matches!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &eq_seq),
        Err(ParityError::NonIncreasingSequence {
            index: 1,
            previous: 5,
            current: 5
        })
    ));

    // Timestamp regression.
    let ts_back = [
        ev(1, 500, "TCS", Side::Buy, 100, 1, 0),
        ev(2, 499, "TCS", Side::Sell, 100, 1, 0),
    ];
    assert!(matches!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::HistoricalBacktest, &ts_back),
        Err(ParityError::TimestampRegression {
            index: 1,
            previous_ns: 500,
            current_ns: 499
        })
    ));

    // Invalid price, qty, and fee_bps.
    for bad in [
        ev(1, 100, "TCS", Side::Buy, 0, 1, 0),
        ev(1, 100, "TCS", Side::Buy, 100, 0, 0),
        ev(1, 100, "TCS", Side::Buy, 100, 1, 10_001),
    ] {
        assert!(matches!(
            EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &[bad]),
            Err(ParityError::InvalidPriceOrQty { sequence: 1 })
        ));
    }

    // Overflow on gross multiplication.
    let ovf = [ev(9, 100, "TCS", Side::Buy, i64::MAX, 2, 0)];
    assert!(matches!(
        EventSemanticsParityContract::evaluate_stream(StreamMode::PaperSimulation, &ovf),
        Err(ParityError::Overflow { sequence: 9 })
    ));

    let base = vec![ParityFill {
        sequence: 1,
        timestamp_ns: 100,
        symbol: "TCS".to_string(),
        gross_paise: 1_000,
        fee_paise: 5,
        net_paise: -1_005,
        classification: EventClassification::SIMULATION_ONLY,
    }];
    assert!(matches!(
        EventSemanticsParityContract::verify_stream_parity(&base, &[]),
        Err(ParityError::LengthMismatch {
            backtest: 1,
            paper: 0
        })
    ));

    let mut d_seq = base.clone();
    d_seq[0].sequence = 2;
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&base, &d_seq),
        Err(ParityError::Divergence {
            index: 0,
            field: "sequence"
        })
    );

    let mut d_ts = base.clone();
    d_ts[0].timestamp_ns = 101;
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&base, &d_ts),
        Err(ParityError::Divergence {
            index: 0,
            field: "timestamp_ns"
        })
    );

    let mut d_gross = base.clone();
    d_gross[0].gross_paise = 1_001;
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&base, &d_gross),
        Err(ParityError::Divergence {
            index: 0,
            field: "gross_paise"
        })
    );

    let mut d_fee = base.clone();
    d_fee[0].fee_paise = 6;
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&base, &d_fee),
        Err(ParityError::Divergence {
            index: 0,
            field: "fee_paise"
        })
    );

    let mut d_net = base.clone();
    d_net[0].net_paise = -1_006;
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&base, &d_net),
        Err(ParityError::Divergence {
            index: 0,
            field: "net_paise"
        })
    );

    let mut d_symbol = base.clone();
    d_symbol[0].symbol = "INFY".to_string();
    assert_eq!(
        EventSemanticsParityContract::verify_stream_parity(&base, &d_symbol),
        Err(ParityError::Divergence {
            index: 0,
            field: "symbol"
        })
    );
}
