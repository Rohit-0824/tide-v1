#![forbid(unsafe_code)]

//! Adversarial lifecycle and bounded-history contracts for the deterministic
//! title simulator. Every expectation below is derived by hand from
//! `desktop/src/simulator/src/lib.rs` (no production code is used as an oracle).

use core_types::{PaperOnlyProof, Price, Qty, Side};
use simulator::{
    EventClassification, ExecutionEvent, FillFixture, SimulationClock, Simulator,
    DEFAULT_MAX_EVENT_HISTORY,
};

fn fixture(order_id: u64, qty: i64) -> FillFixture {
    FillFixture {
        order_id,
        symbol: "ADVERSARIAL".to_string(),
        side: Side::Buy,
        price: Price(100_000),
        qty: Qty(qty),
        fill_ratio: 1.0,
        should_fill: true,
        should_reject: false,
    }
}

fn fill_order_ids(events: &[ExecutionEvent]) -> Vec<u64> {
    events
        .iter()
        .map(|event| match event {
            ExecutionEvent::Fill { order_id, .. } => *order_id,
            other => panic!("expected Fill, got {other:?}"),
        })
        .collect()
}

fn fill_summary(event: &ExecutionEvent) -> (u64, i64, i64, u64) {
    match event {
        ExecutionEvent::Fill {
            order_id,
            qty,
            cumulative_qty,
            timestamp_ns,
            ..
        } => (*order_id, qty.0, cumulative_qty.0, *timestamp_ns),
        other => panic!("expected Fill, got {other:?}"),
    }
}

#[test]
fn simulation_clock_saturates_and_default_capacity_is_16384() {
    let mut clock = SimulationClock::new(10);
    assert_eq!(clock.now_ns, 10);

    // `now_ns` is a public field.
    clock.now_ns = 11;
    assert_eq!(clock.now_ns, 11);
    clock.set(10);

    clock.tick(5);
    assert_eq!(clock.now_ns, 15);
    clock.tick(0);
    assert_eq!(clock.now_ns, 15);
    // `set` overwrites absolutely, even moving time backwards.
    clock.set(3);
    assert_eq!(clock.now_ns, 3);

    // SHARP EDGE desktop/src/simulator/src/lib.rs:28: tick uses saturating_add,
    // so huge deltas clamp at u64::MAX instead of panicking or wrapping.
    clock.tick(u64::MAX);
    assert_eq!(clock.now_ns, u64::MAX);
    clock.tick(1);
    assert_eq!(clock.now_ns, u64::MAX);

    let mut near_max = SimulationClock::new(u64::MAX - 4);
    near_max.tick(10);
    assert_eq!(near_max.now_ns, u64::MAX);
    assert_eq!(near_max, SimulationClock::new(u64::MAX));

    // Simulator.new uses DEFAULT_MAX_EVENT_HISTORY and delegates tick/set.
    let mut sim = Simulator::new(u64::MAX - 4);
    assert_eq!(sim.max_events(), 16_384);
    assert_eq!(DEFAULT_MAX_EVENT_HISTORY, 16_384);
    assert_eq!(sim.clock().now_ns, u64::MAX - 4);
    sim.tick(10);
    assert_eq!(sim.clock().now_ns, u64::MAX);
    sim.set_clock(42);
    assert_eq!(sim.clock().now_ns, 42);
    assert_eq!(sim.clock(), &SimulationClock::new(42));

    let zero_cap = Simulator::with_event_capacity(7, 0);
    assert_eq!(zero_cap.max_events(), 0);
    assert_eq!(zero_cap.clock().now_ns, 7);
    let five_cap = Simulator::with_event_capacity(99, 5);
    assert_eq!(five_cap.max_events(), 5);
    assert_eq!(five_cap.clock().now_ns, 99);
    assert!(five_cap.events().is_empty());
    assert_eq!(five_cap.evicted_events(), 0);
}

#[test]
fn history_capacity_one_and_two_evict_exact_oldest() {
    // cap == 1: every push when full drains (1 / 2).max(1) == 1 -> newest only.
    let mut sim1 = Simulator::with_event_capacity(0, 1);
    for order in 1..=5u64 {
        let batch = sim1.process_fixtures(&[fixture(order, 10)]);
        assert_eq!(batch.len(), 1);
        assert_eq!(fill_order_ids(&batch), vec![order]);
        assert_eq!(sim1.events().len(), 1);
        assert_eq!(fill_order_ids(sim1.events()), vec![order]);
        assert_eq!(sim1.evicted_events(), order - 1);
    }
    assert_eq!(sim1.events().len(), 1);
    assert_eq!(fill_order_ids(sim1.events()), vec![5]);
    assert_eq!(sim1.evicted_events(), 4);

    // A single multi-event batch still records sequentially through the same cap.
    let mut batch_sim = Simulator::with_event_capacity(0, 1);
    let batch = batch_sim.process_fixtures(&[fixture(1, 1), fixture(2, 1), fixture(3, 1)]);
    assert_eq!(batch.len(), 3);
    assert_eq!(fill_order_ids(&batch), vec![1, 2, 3]);
    assert_eq!(fill_order_ids(batch_sim.events()), vec![3]);
    assert_eq!(batch_sim.evicted_events(), 2);

    // cap == 2: drain (2 / 2).max(1) == 1 on EVERY push once full, so the
    // window keeps exactly the newest two events.
    let mut sim2 = Simulator::with_event_capacity(0, 2);
    for order in 1..=6u64 {
        let batch = sim2.process_fixtures(&[fixture(order, 10)]);
        assert_eq!(batch.len(), 1);
        assert!(sim2.events().len() <= 2, "history must never exceed cap 2");
        let expected: Vec<u64> = if order == 1 {
            vec![1]
        } else {
            vec![order - 1, order]
        };
        assert_eq!(fill_order_ids(sim2.events()), expected);
        let expected_evicted = if order <= 2 { 0 } else { order - 2 };
        assert_eq!(sim2.evicted_events(), expected_evicted);
    }
    assert_eq!(sim2.events().len(), 2);
    assert_eq!(fill_order_ids(sim2.events()), vec![5, 6]);
    assert_eq!(sim2.evicted_events(), 4);
}

#[test]
fn history_capacity_three_and_five_drain_floor_half() {
    // cap == 3: evict == (3 / 2).max(1) == 1 each time len hits 3, so the
    // retained window is always the exact suffix of the newest three events.
    let mut sim3 = Simulator::with_event_capacity(0, 3);
    for order in 1..=7u64 {
        let batch = sim3.process_fixtures(&[fixture(order, 1)]);
        assert_eq!(batch.len(), 1);
        assert!(sim3.events().len() <= 3, "history must never exceed cap 3");
        let start = if order <= 3 { 1 } else { order - 2 };
        let expected: Vec<u64> = (start..=order).collect();
        assert_eq!(fill_order_ids(sim3.events()), expected);
        assert_eq!(sim3.evicted_events(), order.saturating_sub(3));
    }
    assert_eq!(fill_order_ids(sim3.events()), vec![5, 6, 7]);
    assert_eq!(sim3.evicted_events(), 4);

    // SHARP EDGE desktop/src/simulator/src/lib.rs:174-177: eviction only fires
    // when `events.len() == max_events` and drains floor(max/2) events. For
    // cap == 5 that leaves len == 4 after each eviction, so the window
    // oscillates 4 <-> 5 and only the final push reaches len 5 again.
    let mut sim5 = Simulator::with_event_capacity(0, 5);
    for order in 1..=10u64 {
        let batch = sim5.process_fixtures(&[fixture(order, 1)]);
        assert_eq!(batch.len(), 1);
        assert!(sim5.events().len() <= 5, "history must never exceed cap 5");
        if order == 5 {
            assert_eq!(fill_order_ids(sim5.events()), vec![1, 2, 3, 4, 5]);
            assert_eq!(sim5.evicted_events(), 0);
        }
        if order == 6 {
            // Drain 2 (orders 1,2), then push order 6 -> len 4.
            assert_eq!(fill_order_ids(sim5.events()), vec![3, 4, 5, 6]);
            assert_eq!(sim5.events().len(), 4);
            assert_eq!(sim5.evicted_events(), 2);
        }
        if order == 8 {
            // Drain 2 more (orders 3,4), then push order 8 -> len 4.
            assert_eq!(fill_order_ids(sim5.events()), vec![5, 6, 7, 8]);
            assert_eq!(sim5.events().len(), 4);
            assert_eq!(sim5.evicted_events(), 4);
        }
    }
    // Order 9 fills len back to 5 without eviction; order 10 drains orders 5,6.
    assert_eq!(fill_order_ids(sim5.events()), vec![7, 8, 9, 10]);
    assert_eq!(sim5.events().len(), 4);
    assert_eq!(sim5.evicted_events(), 6);
}

#[test]
fn zero_capacity_counts_events_including_cancel_and_returns_full_batch() {
    let mut sim = Simulator::with_event_capacity(77, 0);
    assert_eq!(sim.max_events(), 0);

    let mut reject_and_fill = fixture(2, 10);
    reject_and_fill.should_reject = true;
    reject_and_fill.should_fill = true;
    let mut pending = fixture(3, 10);
    pending.should_fill = false;
    let mut half = fixture(1, 10);
    half.fill_ratio = 0.5;

    // Produced: fill(order 1, 10), reject(order 2), fill(order 1, 5).
    // Not produced: pending(order 3).
    let batch_a = sim.process_fixtures(&[fixture(1, 10), reject_and_fill, pending, half]);
    assert_eq!(batch_a.len(), 3, "batch must stay complete when cap == 0");
    assert_eq!(fill_summary(&batch_a[0]), (1, 10, 10, 77));
    match &batch_a[1] {
        ExecutionEvent::Rejection {
            classification,
            order_id,
            reason,
            timestamp_ns,
            ..
        } => {
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
            assert_eq!(*order_id, 2);
            assert_eq!(reason, "simulated rejection");
            assert_eq!(*timestamp_ns, 77);
        }
        other => panic!("expected Rejection, got {other:?}"),
    }
    assert_eq!(fill_summary(&batch_a[2]), (1, 5, 15, 77));

    // SHARP EDGE desktop/src/simulator/src/lib.rs:170-172 and 199-205/232-234:
    // with max_events == 0 nothing is retained, every emitted event increments
    // evicted_events, yet the returned batch is not truncated.
    assert!(sim.events().is_empty());
    assert_eq!(sim.evicted_events(), 3);

    // cancel_order goes through record_event (lib.rs:256), which increments the
    // counter and returns the event without storing it.
    sim.tick(23);
    let ack = sim.cancel_order(9, "ZERO".to_string());
    assert_eq!(
        ack,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 9,
            symbol: "ZERO".to_string(),
            timestamp_ns: 100,
        }
    );
    assert!(sim.events().is_empty());
    assert_eq!(sim.evicted_events(), 4);

    // Cumulative fill tracking is independent of history capacity: the first
    // half fill advanced order 1 to 15, so this half fill reaches 20.
    let mut next_half = fixture(1, 10);
    next_half.fill_ratio = 0.5;
    let batch_b = sim.process_fixtures(&[next_half]);
    assert_eq!(batch_b.len(), 1);
    assert_eq!(fill_summary(&batch_b[0]), (1, 5, 20, 100));
    assert!(sim.events().is_empty());
    assert_eq!(sim.evicted_events(), 5);
}

#[test]
fn rejection_precedence_reason_and_clock_timestamps() {
    let mut sim = Simulator::new(1_234);

    // SHARP EDGE desktop/src/simulator/src/lib.rs:191-207: should_reject is
    // checked before the fill guard, so it wins even when should_fill is true
    // and even when qty is non-positive.
    let mut reject_and_fill = fixture(7, 10);
    reject_and_fill.symbol = "SBIN".to_string();
    reject_and_fill.side = Side::Sell;
    reject_and_fill.price = Price(80_050);
    reject_and_fill.fill_ratio = 1.0;
    reject_and_fill.should_reject = true;
    reject_and_fill.should_fill = true;

    let mut negative_reject = fixture(8, -5);
    assert_eq!(negative_reject.qty, Qty(-5));
    negative_reject.should_reject = true;
    negative_reject.should_fill = true;

    let batch = sim.process_fixtures(&[reject_and_fill, negative_reject]);
    assert_eq!(
        batch,
        vec![
            ExecutionEvent::Rejection {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: 7,
                symbol: "SBIN".to_string(),
                reason: "simulated rejection".to_string(),
                timestamp_ns: 1_234,
            },
            ExecutionEvent::Rejection {
                classification: EventClassification::SIMULATION_ONLY,
                order_id: 8,
                symbol: "ADVERSARIAL".to_string(),
                reason: "simulated rejection".to_string(),
                timestamp_ns: 1_234,
            },
        ]
    );

    // Rejections never touch cumulative fill state, so the first real fill for
    // order 7 starts its cumulative at its own quantity.
    sim.set_clock(2_000);
    let first_fill = sim.process_fixtures(&[fixture(7, 3)]);
    assert_eq!(first_fill.len(), 1);
    assert_eq!(fill_summary(&first_fill[0]), (7, 3, 3, 2_000));

    sim.tick(250);
    let second_fill = sim.process_fixtures(&[fixture(7, 2)]);
    assert_eq!(second_fill.len(), 1);
    assert_eq!(fill_summary(&second_fill[0]), (7, 2, 5, 2_250));

    // set_clock overwrites backwards and drives the rejection timestamp too.
    sim.set_clock(5);
    let mut late_reject = fixture(9, 10);
    late_reject.should_reject = true;
    let late = sim.process_fixtures(&[late_reject]);
    assert_eq!(late.len(), 1);
    match &late[0] {
        ExecutionEvent::Rejection {
            reason,
            timestamp_ns,
            classification,
            ..
        } => {
            assert_eq!(reason, "simulated rejection");
            assert_eq!(*timestamp_ns, 5);
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
        }
        other => panic!("expected Rejection, got {other:?}"),
    }
}

#[test]
fn fill_ratio_rounding_boundaries_and_tiny_ratio_skip() {
    let mut sim = Simulator::new(9);

    // lib.rs:211-213: raw_fill = ((qty as f64) * min(ratio, 1.0)).round() as i64;
    // Rust f64::round() rounds halfway cases away from zero. 0.5, 0.25 and 0.125
    // are exact binary fractions, so each product below is exact.
    let cases: &[(i64, f64, Option<i64>)] = &[
        (1, 0.1, None),       // 0.1 rounds to 0 -> raw_fill <= 0 skips the fixture
        (1, 0.5, Some(1)),    // 0.5 -> 1 (away from zero)
        (3, 0.5, Some(2)),    // 1.5 -> 2
        (5, 0.5, Some(3)),    // 2.5 -> 3
        (7, 0.5, Some(4)),    // 3.5 -> 4
        (2, 0.25, Some(1)),   // 0.5 -> 1
        (6, 0.25, Some(2)),   // 1.5 -> 2
        (10, 0.25, Some(3)),  // 2.5 -> 3
        (9, 0.25, Some(2)),   // 2.25 -> 2
        (12, 0.125, Some(2)), // 1.5 -> 2
        (10, 0.125, Some(1)), // 1.25 -> 1
    ];

    for (index, &(qty, ratio, expected)) in cases.iter().enumerate() {
        let order_id = index as u64 + 1;
        let mut fx = fixture(order_id, qty);
        fx.fill_ratio = ratio;
        let batch = sim.process_fixtures(&[fx]);
        match expected {
            None => {
                assert!(
                    batch.is_empty(),
                    "qty={qty} ratio={ratio} must emit no fill"
                );
            }
            Some(expected_qty) => {
                assert_eq!(batch.len(), 1, "qty={qty} ratio={ratio}");
                match &batch[0] {
                    ExecutionEvent::Fill {
                        classification,
                        qty: got_qty,
                        cumulative_qty,
                        timestamp_ns,
                        ..
                    } => {
                        assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
                        assert_eq!(got_qty.0, expected_qty, "qty={qty} ratio={ratio}");
                        assert_eq!(cumulative_qty.0, expected_qty);
                        assert_eq!(*timestamp_ns, 9);
                    }
                    other => panic!("expected Fill for qty={qty} ratio={ratio}, got {other:?}"),
                }
            }
        }
    }

    // The skipped (1, 0.1) case was order 1 and must not have created cumulative
    // state; order 1 now starts at its own quantity of 4.
    let follow = sim.process_fixtures(&[fixture(1, 4)]);
    assert_eq!(follow.len(), 1);
    assert_eq!(fill_summary(&follow[0]), (1, 4, 4, 9));
}

#[test]
fn fill_guard_matrix_and_ratio_clamp_above_one() {
    let mut sim = Simulator::with_event_capacity(50, 8);

    let mut pending = fixture(101, 10);
    pending.should_fill = false;
    let mut negative_qty = fixture(103, -5);
    negative_qty.should_fill = true;
    assert_eq!(negative_qty.qty, Qty(-5), "Qty tuple field is public");
    let min_qty = fixture(104, i64::MIN);

    let mut guards = vec![pending, fixture(102, 0), negative_qty, min_qty];
    for (index, bad_ratio) in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.0, -0.5]
        .into_iter()
        .enumerate()
    {
        let mut guard = fixture(200 + index as u64, 10);
        guard.fill_ratio = bad_ratio;
        guards.push(guard);
    }

    // lib.rs:209: fill requires should_fill && qty > 0 && ratio.is_finite() &&
    // ratio > 0.0. NaN fails is_finite; +/-inf fail is_finite; 0.0 and -0.0
    // fail `> 0.0`; negative ratios and non-positive quantities are skipped.
    let batch = sim.process_fixtures(&guards);
    assert!(batch.is_empty());
    assert!(sim.events().is_empty());
    assert_eq!(sim.evicted_events(), 0);

    // lib.rs:210: ratios above 1.0 clamp via `.min(1.0)`.
    let ratios = [1.0_f64, 1.000_000_1, 2.5, 1e9, f64::MAX];
    let clamped_count = ratios.len();
    for (index, ratio) in ratios.into_iter().enumerate() {
        let order_id = 300 + index as u64;
        let mut fx = fixture(order_id, 25);
        fx.fill_ratio = ratio;
        let out = sim.process_fixtures(&[fx]);
        assert_eq!(out.len(), 1, "ratio={ratio}");
        assert_eq!(
            fill_summary(&out[0]),
            (order_id, 25, 25, 50),
            "ratio={ratio}"
        );
    }
    assert_eq!(sim.events().len(), clamped_count);
    assert_eq!(sim.evicted_events(), 0);
}

#[test]
fn large_qty_beyond_two_pow_53_pins_f64_precision() {
    let mut sim = Simulator::new(0);

    // SHARP EDGE desktop/src/simulator/src/lib.rs:211: `qty as f64` cannot
    // represent 2^53 + 1 exactly; it rounds to 2^53 before the multiply, so the
    // emitted fill quantity is one share LESS than the fixture quantity.
    let huge_qty: i64 = 9_007_199_254_740_993; // 2^53 + 1
    let expected_big = ((huge_qty as f64) * 1.0_f64.min(1.0)).round() as i64;
    assert_eq!(expected_big, 9_007_199_254_740_992);
    let big_batch = sim.process_fixtures(&[fixture(42, huge_qty)]);
    assert_eq!(big_batch.len(), 1);
    assert_eq!(
        fill_summary(&big_batch[0]),
        (42, expected_big, expected_big, 0)
    );

    // SHARP EDGE desktop/src/simulator/src/lib.rs:211: `i64::MAX as f64` rounds
    // UP to 2^63; `.round()` keeps 2^63; the `as i64` cast then SATURATES to
    // i64::MAX, so the event carries i64::MAX.
    let expected_max = ((i64::MAX as f64) * 1.0_f64.min(1.0)).round() as i64;
    assert_eq!(expected_max, i64::MAX);
    let max_batch = sim.process_fixtures(&[fixture(43, i64::MAX)]);
    assert_eq!(max_batch.len(), 1);
    assert_eq!(fill_summary(&max_batch[0]), (43, i64::MAX, i64::MAX, 0));

    // i64::MAX as f64 == 2^63 exactly, so half of it is exactly 2^62.
    let expected_half = ((i64::MAX as f64) * 0.5_f64.min(1.0)).round() as i64;
    assert_eq!(expected_half, 4_611_686_018_427_387_904);
    let mut half_max = fixture(44, i64::MAX);
    half_max.fill_ratio = 0.5;
    let half_batch = sim.process_fixtures(&[half_max]);
    assert_eq!(half_batch.len(), 1);
    assert_eq!(
        fill_summary(&half_batch[0]),
        (44, expected_half, expected_half, 0)
    );
}

#[test]
fn cumulative_fill_per_order_within_and_across_batches() {
    let mut sim = Simulator::new(10);

    let mut half_order1 = fixture(1, 4);
    half_order1.fill_ratio = 0.5; // 4 * 0.5 = 2
    let batch1 =
        sim.process_fixtures(&[fixture(1, 10), fixture(1, 20), fixture(2, 5), half_order1]);
    assert_eq!(batch1.len(), 4);
    let summaries1: Vec<(u64, i64, i64, u64)> = batch1.iter().map(fill_summary).collect();
    assert_eq!(
        summaries1,
        vec![
            (1, 10, 10, 10),
            (1, 20, 30, 10),
            (2, 5, 5, 10),
            (1, 2, 32, 10)
        ]
    );

    sim.tick(5);
    let mut quarter = fixture(1, 10);
    quarter.fill_ratio = 0.25; // 2.5 -> 3
    let mut tiny = fixture(1, 1);
    tiny.fill_ratio = 0.1; // 0.1 -> 0, skipped without touching cumulative

    let batch2 = sim.process_fixtures(&[
        fixture(2, 5),  // order 2 cumulative 5 + 5 = 10
        quarter,        // order 1 cumulative 32 + 3 = 35
        tiny,           // skipped
        fixture(1, 1),  // order 1 cumulative 35 + 1 = 36
        fixture(3, -5), // negative qty skipped by qty.0 > 0
        fixture(3, 2),  // order 3 starts at 2, unaffected by the negative fixture
    ]);
    assert_eq!(batch2.len(), 4);
    let summaries2: Vec<(u64, i64, i64, u64)> = batch2.iter().map(fill_summary).collect();
    assert_eq!(
        summaries2,
        vec![
            (2, 5, 10, 15),
            (1, 3, 35, 15),
            (1, 1, 36, 15),
            (3, 2, 2, 15)
        ]
    );

    // Field pass-through: symbol, side and price reach the Fill event verbatim.
    let mut exact = fixture(5, 5);
    exact.symbol = "INFY".to_string();
    exact.side = Side::Sell;
    exact.price = Price(123_456);
    let out = sim.process_fixtures(&[exact]);
    assert_eq!(
        out,
        vec![ExecutionEvent::Fill {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 5,
            symbol: "INFY".to_string(),
            side: Side::Sell,
            price: Price(123_456),
            qty: Qty(5),
            cumulative_qty: Qty(5),
            timestamp_ns: 15,
        }]
    );
}

#[test]
fn seed_cumulative_fill_continues_overwrites_and_overflow_guard() {
    let mut sim = Simulator::with_event_capacity(1_000, 16);

    // Seed 40 then fill 60 -> cumulative 100.
    sim.seed_cumulative_fill(1, Qty(40));
    let first = sim.process_fixtures(&[fixture(1, 60)]);
    assert_eq!(first.len(), 1);
    assert_eq!(fill_summary(&first[0]), (1, 60, 100, 1_000));

    // Re-seeding overwrites, it does not add: seed 7 then fill 4 -> 11.
    sim.seed_cumulative_fill(1, Qty(7));
    let mut half = fixture(1, 8);
    half.fill_ratio = 0.5;
    let second = sim.process_fixtures(&[half]);
    assert_eq!(second.len(), 1);
    assert_eq!(fill_summary(&second[0]), (1, 4, 11, 1_000));

    // SHARP EDGE desktop/src/simulator/src/lib.rs:217-219: checked_add failure
    // `continue`s before recording an event or inserting cumulative state, so
    // the fixture is silently skipped and no event is counted or evicted.
    sim.seed_cumulative_fill(2, Qty(i64::MAX));
    let events_before = sim.events().len();
    assert_eq!(events_before, 2);
    let evicted_before = sim.evicted_events();
    assert_eq!(evicted_before, 0);

    let overflow = sim.process_fixtures(&[fixture(2, 1)]);
    assert!(overflow.is_empty());
    assert_eq!(sim.events().len(), events_before);
    assert_eq!(sim.evicted_events(), evicted_before);

    // Stored cumulative is still i64::MAX: any further positive fill overflows too.
    let second_overflow = sim.process_fixtures(&[fixture(2, 5)]);
    assert!(second_overflow.is_empty());
    assert_eq!(sim.events().len(), events_before);

    // An unrelated rejection for the same order still emits normally, proving
    // the overflow path did not poison the simulator or panic.
    let mut reject = fixture(2, 1);
    reject.should_reject = true;
    reject.should_fill = true;
    let rejected = sim.process_fixtures(&[reject]);
    assert_eq!(rejected.len(), 1);
    assert!(matches!(
        &rejected[0],
        ExecutionEvent::Rejection { order_id: 2, reason, .. } if reason == "simulated rejection"
    ));

    // Exact boundary: i64::MAX - 1 + 1 == i64::MAX is accepted once, then the
    // next fill overflows.
    sim.seed_cumulative_fill(3, Qty(i64::MAX - 1));
    let exact = sim.process_fixtures(&[fixture(3, 1)]);
    assert_eq!(exact.len(), 1);
    assert_eq!(fill_summary(&exact[0]), (3, 1, i64::MAX, 1_000));
    let after_exact = sim.process_fixtures(&[fixture(3, 1)]);
    assert!(after_exact.is_empty());

    // Events recorded: fill 100, fill 11, rejection, exact-boundary fill.
    assert_eq!(sim.events().len(), 4);
    assert_eq!(sim.evicted_events(), 0);
}

#[test]
fn reset_clears_history_cumulative_and_evicted_keeps_clock_capacity() {
    let mut sim = Simulator::with_event_capacity(999, 3);
    sim.seed_cumulative_fill(1, Qty(100));
    for index in 1..=5i64 {
        let batch = sim.process_fixtures(&[fixture(1, 1)]);
        assert_eq!(batch.len(), 1);
        assert_eq!(fill_summary(&batch[0]), (1, 1, 100 + index, 999));
    }

    // cap 3 drains 1 per push once full: pushes 4 and 5 evict events 1 and 2.
    let retained: Vec<(u64, i64, i64, u64)> = sim.events().iter().map(fill_summary).collect();
    assert_eq!(
        retained,
        vec![(1, 1, 103, 999), (1, 1, 104, 999), (1, 1, 105, 999)]
    );
    assert_eq!(sim.evicted_events(), 2);

    sim.tick(111);
    assert_eq!(sim.clock().now_ns, 1_110);

    // SHARP EDGE desktop/src/simulator/src/lib.rs:267-272: reset clears only
    // events, cumulative_fills and evicted_events; clock and max_events survive.
    sim.reset();
    assert!(sim.events().is_empty());
    assert_eq!(sim.evicted_events(), 0);
    assert_eq!(sim.max_events(), 3);
    assert_eq!(sim.clock().now_ns, 1_110);
    assert_eq!(sim.clock(), &SimulationClock::new(1_110));

    // Cumulative state was cleared: order 1 restarts at its own quantity.
    let after_reset = sim.process_fixtures(&[fixture(1, 4)]);
    assert_eq!(after_reset.len(), 1);
    assert_eq!(fill_summary(&after_reset[0]), (1, 4, 4, 1_110));
    assert_eq!(sim.events().len(), 1);
    assert_eq!(sim.evicted_events(), 0);
    assert_eq!(sim.max_events(), 3);

    // New events record normally after reset, including cancel acknowledgments.
    let ack = sim.cancel_order(1, "Z".to_string());
    assert_eq!(
        ack,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 1,
            symbol: "Z".to_string(),
            timestamp_ns: 1_110,
        }
    );
    assert_eq!(sim.events().len(), 2);
    assert_eq!(sim.evicted_events(), 0);
}

#[test]
fn cancel_order_records_history_and_all_variants_are_simulation_only() {
    // CancelAck uses the current clock and participates in eviction accounting.
    let mut sim = Simulator::with_event_capacity(500, 2);
    let ack1 = sim.cancel_order(10, "TCS".to_string());
    assert_eq!(
        ack1,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 10,
            symbol: "TCS".to_string(),
            timestamp_ns: 500,
        }
    );
    assert_eq!(sim.events(), &[ack1.clone()][..]);
    assert_eq!(sim.evicted_events(), 0);

    sim.tick(50);
    let ack2 = sim.cancel_order(11, "INFY".to_string());
    assert_eq!(
        ack2,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 11,
            symbol: "INFY".to_string(),
            timestamp_ns: 550,
        }
    );
    assert_eq!(sim.events(), &[ack1.clone(), ack2.clone()][..]);
    assert_eq!(sim.evicted_events(), 0);

    // cap 2: the third event drains (2 / 2).max(1) == 1 oldest event.
    sim.set_clock(600);
    let ack3 = sim.cancel_order(12, "HCL".to_string());
    assert_eq!(
        ack3,
        ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id: 12,
            symbol: "HCL".to_string(),
            timestamp_ns: 600,
        }
    );
    assert_eq!(sim.events(), &[ack2.clone(), ack3.clone()][..]);
    assert_eq!(sim.evicted_events(), 1);

    // Mixed variant history at cap 1: Fill then CancelAck then CancelAck leaves
    // only the newest event, with the Fill and first CancelAck evicted.
    let mut mixed = Simulator::with_event_capacity(0, 1);
    let fill_batch = mixed.process_fixtures(&[fixture(1, 10)]);
    assert_eq!(fill_batch.len(), 1);
    assert_eq!(mixed.events(), fill_batch.as_slice());
    assert_eq!(mixed.evicted_events(), 0);
    let cancel1 = mixed.cancel_order(2, "M".to_string());
    assert_eq!(fill_order_ids(&fill_batch), vec![1]);
    assert_eq!(mixed.events(), &[cancel1.clone()][..]);
    assert_eq!(mixed.evicted_events(), 1);
    let cancel2 = mixed.cancel_order(3, "M".to_string());
    assert_eq!(mixed.events(), &[cancel2.clone()][..]);
    assert_eq!(mixed.evicted_events(), 2);

    // Every variant reports SIMULATION_ONLY and carries the paper-only proof.
    let mut sim_all = Simulator::new(9);
    let fill_batch = sim_all.process_fixtures(&[fixture(1, 2)]);
    let fill_event = fill_batch[0].clone();
    let mut reject_fx = fixture(2, 2);
    reject_fx.should_reject = true;
    let reject_batch = sim_all.process_fixtures(&[reject_fx]);
    let reject_event = reject_batch[0].clone();
    let cancel_event = sim_all.cancel_order(3, "X".to_string());

    for event in [&fill_event, &reject_event, &cancel_event] {
        assert_eq!(event.classification(), EventClassification::SIMULATION_ONLY);
        assert_eq!(
            event.classification().proof(),
            PaperOnlyProof::simulation_only()
        );
        assert_eq!(
            event.classification().proof().classification(),
            "SIMULATION_ONLY"
        );
    }

    match &fill_event {
        ExecutionEvent::Fill { classification, .. } => {
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY)
        }
        other => panic!("expected Fill, got {other:?}"),
    }
    match &reject_event {
        ExecutionEvent::Rejection { classification, .. } => {
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY)
        }
        other => panic!("expected Rejection, got {other:?}"),
    }
    match &cancel_event {
        ExecutionEvent::CancelAck { classification, .. } => {
            assert_eq!(*classification, EventClassification::SIMULATION_ONLY)
        }
        other => panic!("expected CancelAck, got {other:?}"),
    }
}

#[test]
fn deterministic_replay_with_seed_and_eviction_matches_exactly() {
    let run = || {
        let mut sim = Simulator::with_event_capacity(1_000, 5);
        sim.seed_cumulative_fill(7, Qty(15));

        let mut a = fixture(7, 10);
        a.fill_ratio = 0.5; // 5 -> cumulative 20
        let mut b = fixture(8, 4);
        b.should_reject = true;
        b.should_fill = true; // rejection wins
        let mut c = fixture(9, 6);
        c.fill_ratio = 0.25; // 1.5 rounds to 2 -> cumulative 2
        let mut pending = fixture(10, 100);
        pending.should_fill = false; // produces nothing
        let mut emitted = sim.process_fixtures(&[a, b, c, pending]);

        sim.tick(250);
        let mut d = fixture(7, 10);
        d.fill_ratio = 0.5; // 5 -> cumulative 25
        emitted.extend(sim.process_fixtures(&[d]));
        emitted.push(sim.cancel_order(8, "ADV".to_string()));

        sim.set_clock(5_000);
        let mut e = fixture(7, 10);
        e.fill_ratio = 0.5; // 5 -> cumulative 30
        emitted.extend(sim.process_fixtures(&[e]));
        let mut tiny = fixture(7, 1);
        tiny.fill_ratio = 0.1; // rounds to 0, skipped
        emitted.extend(sim.process_fixtures(&[tiny]));
        let g = fixture(7, 3); // 3 -> cumulative 33
        emitted.extend(sim.process_fixtures(&[g]));
        emitted.push(sim.cancel_order(11, "ADV".to_string()));

        (
            emitted,
            sim.events().to_vec(),
            sim.evicted_events(),
            sim.clock().now_ns,
        )
    };

    let first = run();
    let second = run();
    assert_eq!(first, second, "identical scripted runs must match exactly");

    let (emitted, history, evicted, now_ns) = first;
    assert_eq!(now_ns, 5_000);
    // Emitted: fill a, reject b, fill c, fill d, cancel 8, fill e, fill g, cancel 11.
    assert_eq!(emitted.len(), 8);
    assert_eq!(fill_summary(&emitted[0]), (7, 5, 20, 1_000));

    // cap 5 eviction: event 6 drains emitted events 1-2 (evicted 2), event 8
    // drains emitted events 3-4 (evicted 4), retaining events 5-8.
    assert_eq!(history.len(), 4);
    assert_eq!(evicted, 4);
    assert_eq!(history[0], emitted[4]);
    assert_eq!(fill_summary(&history[1]), (7, 5, 30, 5_000));
    assert_eq!(fill_summary(&history[2]), (7, 3, 33, 5_000));
    assert_eq!(history[3], emitted[7]);
    for event in &emitted {
        assert_eq!(event.classification(), EventClassification::SIMULATION_ONLY);
    }
}
