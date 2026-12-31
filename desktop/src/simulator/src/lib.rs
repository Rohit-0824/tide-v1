#![forbid(unsafe_code)]

pub mod broker;
pub mod calibration;
pub mod parity;

pub use parity::{
    EventSemanticsParityContract, ParityError, ParityEvent, ParityFill, StreamMode, PROVIDERS_OFF,
};

use core_types::{Price, Qty, Side};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Explicit simulation clock. Time advances only when the caller ticks it,
/// making all simulation output fully deterministic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimulationClock {
    pub now_ns: u64,
}

impl SimulationClock {
    pub fn new(start_ns: u64) -> Self {
        Self { now_ns: start_ns }
    }

    pub fn tick(&mut self, delta_ns: u64) {
        self.now_ns = self.now_ns.saturating_add(delta_ns);
    }

    pub fn set(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
    }
}

/// Classification tag on every simulator-generated event. Guarantees that
/// no simulator output is ever confused with a live execution event.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventClassification {
    SIMULATION_ONLY,
}

impl EventClassification {
    /// Returns the structural paper-only capability marker certifying this
    /// event originated strictly inside deterministic simulation.
    pub const fn proof(self) -> core_types::PaperOnlyProof {
        core_types::PaperOnlyProof::simulation_only()
    }
}

/// A supplied test fixture describing the intended synthetic outcome for one
/// order. The simulator uses these to produce deterministic execution events.
#[derive(Clone, Debug, PartialEq)]
pub struct FillFixture {
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    /// Fraction of qty to fill (0.0 = none, 1.0 = full). Ignored when
    /// `should_fill` is false.
    pub fill_ratio: f64,
    pub should_fill: bool,
    pub should_reject: bool,
}

/// A synthetic execution event produced by the simulator. Every variant is
/// classified SIMULATION_ONLY and must never route to a real broker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionEvent {
    Fill {
        classification: EventClassification,
        order_id: u64,
        symbol: String,
        side: Side,
        price: Price,
        qty: Qty,
        cumulative_qty: Qty,
        timestamp_ns: u64,
    },
    Rejection {
        classification: EventClassification,
        order_id: u64,
        symbol: String,
        reason: String,
        timestamp_ns: u64,
    },
    CancelAck {
        classification: EventClassification,
        order_id: u64,
        symbol: String,
        timestamp_ns: u64,
    },
}

impl ExecutionEvent {
    pub fn classification(&self) -> EventClassification {
        match self {
            ExecutionEvent::Fill { classification, .. }
            | ExecutionEvent::Rejection { classification, .. }
            | ExecutionEvent::CancelAck { classification, .. } => *classification,
        }
    }
}

/// Default cap on retained simulator events. Provisional value pending
/// caller audit; no caller assumes unbounded history or an exact window.
pub const DEFAULT_MAX_EVENT_HISTORY: usize = 16_384;

/// Deterministic synthetic execution generator. Produces ExecutionEvent
/// values from supplied fixtures and an explicit clock. Never connects to a
/// real broker, never reads credentials, never submits real orders.
pub struct Simulator {
    clock: SimulationClock,
    events: Vec<ExecutionEvent>,
    cumulative_fills: HashMap<u64, Qty>,
    max_events: usize,
    evicted_events: u64,
}

impl Simulator {
    pub fn new(start_ns: u64) -> Self {
        Self::with_event_capacity(start_ns, DEFAULT_MAX_EVENT_HISTORY)
    }

    pub fn clock(&self) -> &SimulationClock {
        &self.clock
    }

    pub fn events(&self) -> &[ExecutionEvent] {
        &self.events
    }

    /// Advance the simulation clock by the given delta.
    pub fn tick(&mut self, delta_ns: u64) {
        self.clock.tick(delta_ns);
    }

    /// Set the simulation clock to an absolute time.
    pub fn set_clock(&mut self, now_ns: u64) {
        self.clock.set(now_ns);
    }

    /// Create a simulator with an explicit event history cap. `max_events == 0`
    /// disables retention: every produced event is counted as evicted and none
    /// are stored, while `process_fixtures` still returns the full batch.
    pub fn with_event_capacity(start_ns: u64, max_events: usize) -> Self {
        Self {
            clock: SimulationClock::new(start_ns),
            events: Vec::new(),
            cumulative_fills: HashMap::new(),
            max_events,
            evicted_events: 0,
        }
    }

    /// Maximum number of events retained in history.
    pub fn max_events(&self) -> usize {
        self.max_events
    }

    /// Count of events evicted from history (saturating). Cleared by `reset`.
    pub fn evicted_events(&self) -> u64 {
        self.evicted_events
    }

    /// Store one event, draining the oldest half of the window when full so
    /// retention stays at or below `max_events` with amortized O(1) push.
    fn record_event(&mut self, event: ExecutionEvent) {
        if self.max_events == 0 {
            self.evicted_events = self.evicted_events.saturating_add(1);
            return;
        }
        if self.events.len() == self.max_events {
            let evict = (self.max_events / 2).max(1);
            self.events.drain(..evict);
            self.evicted_events = self.evicted_events.saturating_add(evict as u64);
        }
        self.events.push(event);
    }

    /// Process a batch of fixtures and emit deterministic ExecutionEvent values.
    /// Each fixture produces at most one event. Fill events track cumulative
    /// quantity per order_id across calls.
    pub fn process_fixtures(&mut self, fixtures: &[FillFixture]) -> Vec<ExecutionEvent> {
        let mut batch = Vec::new();

        for fx in fixtures {
            let ts = self.clock.now_ns;

            if fx.should_reject {
                let event = ExecutionEvent::Rejection {
                    classification: EventClassification::SIMULATION_ONLY,
                    order_id: fx.order_id,
                    symbol: fx.symbol.clone(),
                    reason: "simulated rejection".to_string(),
                    timestamp_ns: ts,
                };
                if self.max_events == 0 {
                    self.evicted_events = self.evicted_events.saturating_add(1);
                    batch.push(event);
                } else {
                    batch.push(event.clone());
                    self.record_event(event);
                }
                continue;
            }

            if fx.should_fill && fx.qty.0 > 0 && fx.fill_ratio.is_finite() && fx.fill_ratio > 0.0 {
                let ratio = fx.fill_ratio.min(1.0);
                let raw_fill = ((fx.qty.0 as f64) * ratio).round() as i64;
                if raw_fill <= 0 {
                    continue;
                }
                let fill_qty = Qty(raw_fill);
                let prev = self.cumulative_fills.get(&fx.order_id).copied().unwrap_or(Qty::ZERO);
                let Some(cumulative) = prev.checked_add(fill_qty) else {
                    continue;
                };
                self.cumulative_fills.insert(fx.order_id, cumulative);

                let event = ExecutionEvent::Fill {
                    classification: EventClassification::SIMULATION_ONLY,
                    order_id: fx.order_id,
                    symbol: fx.symbol.clone(),
                    side: fx.side,
                    price: fx.price,
                    qty: fill_qty,
                    cumulative_qty: cumulative,
                    timestamp_ns: ts,
                };
                if self.max_events == 0 {
                    self.evicted_events = self.evicted_events.saturating_add(1);
                    batch.push(event);
                } else {
                    batch.push(event.clone());
                    self.record_event(event);
                }
            }

            // If neither reject nor fill, no event is emitted (order remains pending).
        }

        batch
    }

    /// Generate a cancel acknowledgment event for the given order.
    pub fn cancel_order(&mut self, order_id: u64, symbol: String) -> ExecutionEvent {
        let ts = self.clock.now_ns;
        let event = ExecutionEvent::CancelAck {
            classification: EventClassification::SIMULATION_ONLY,
            order_id,
            symbol,
            timestamp_ns: ts,
        };
        self.record_event(event.clone());
        event
    }

    /// Seed cumulative fill state for an order (used by OMS recovery after restart
    /// so subsequent partial-fill fixtures continue from the persisted cumulative
    /// quantity instead of restarting from zero).
    pub fn seed_cumulative_fill(&mut self, order_id: u64, cumulative_qty: Qty) {
        self.cumulative_fills.insert(order_id, cumulative_qty);
    }

    /// Clear all emitted events and cumulative fill state.
    pub fn reset(&mut self) {
        self.events.clear();
        self.cumulative_fills.clear();
        self.evicted_events = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx_full() -> FillFixture {
        FillFixture {
            order_id: 1,
            symbol: "RELIANCE".to_string(),
            side: Side::Buy,
            price: Price(2500_00),
            qty: Qty(100),
            fill_ratio: 1.0,
            should_fill: true,
            should_reject: false,
        }
    }

    #[test]
    fn fill_event_is_simulation_only() {
        let mut sim = Simulator::new(1_000_000_000);
        let events = sim.process_fixtures(&[fx_full()]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].classification(), EventClassification::SIMULATION_ONLY);
        match &events[0] {
            ExecutionEvent::Fill { classification, .. } => {
                assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
            }
            other => panic!("expected Fill, got {:?}", other),
        }
    }

    #[test]
    fn rejection_event_is_simulation_only() {
        let mut sim = Simulator::new(1_000_000_000);
        let mut fx = fx_full();
        fx.should_reject = true;
        fx.should_fill = false;
        let events = sim.process_fixtures(&[fx]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].classification(), EventClassification::SIMULATION_ONLY);
        match &events[0] {
            ExecutionEvent::Rejection { classification, .. } => {
                assert_eq!(*classification, EventClassification::SIMULATION_ONLY);
            }
            other => panic!("expected Rejection, got {:?}", other),
        }
    }

    #[test]
    fn partial_fill_tracks_cumulative_qty() {
        let mut sim = Simulator::new(1_000_000_000);

        let mut fx = fx_full();
        fx.fill_ratio = 0.4;
        let e1 = sim.process_fixtures(&[fx])[0].clone();
        sim.tick(100_000_000);

        let mut fx2 = fx_full();
        fx2.fill_ratio = 0.3;
        let e2 = sim.process_fixtures(&[fx2])[0].clone();

        match &e1 {
            ExecutionEvent::Fill { qty, cumulative_qty, .. } => {
                assert_eq!(*qty, Qty(40));
                assert_eq!(*cumulative_qty, Qty(40));
            }
            _ => panic!("expected fill"),
        }
        match &e2 {
            ExecutionEvent::Fill { qty, cumulative_qty, .. } => {
                assert_eq!(*qty, Qty(30));
                assert_eq!(*cumulative_qty, Qty(70));
            }
            _ => panic!("expected fill"),
        }
    }

    #[test]
    fn clock_drives_timestamps() {
        let mut sim = Simulator::new(5_000_000_000);
        let events = sim.process_fixtures(&[fx_full()]);
        match &events[0] {
            ExecutionEvent::Fill { timestamp_ns, .. } => {
                assert_eq!(*timestamp_ns, 5_000_000_000);
            }
            _ => panic!("expected fill"),
        }

        sim.tick(1_000_000_000);
        let events2 = sim.process_fixtures(&[FillFixture {
            order_id: 2,
            ..fx_full()
        }]);
        match &events2[0] {
            ExecutionEvent::Fill { timestamp_ns, .. } => {
                assert_eq!(*timestamp_ns, 6_000_000_000);
            }
            _ => panic!("expected fill"),
        }
    }

    #[test]
    fn cancel_ack_is_simulation_only() {
        let mut sim = Simulator::new(1_000_000_000);
        let ev = sim.cancel_order(1, "RELIANCE".to_string());
        assert_eq!(ev.classification(), EventClassification::SIMULATION_ONLY);
        match ev {
            ExecutionEvent::CancelAck { classification, .. } => {
                assert_eq!(classification, EventClassification::SIMULATION_ONLY);
            }
            _ => panic!("expected CancelAck"),
        }
    }

    #[test]
    fn no_fill_when_ratio_zero() {
        let mut sim = Simulator::new(1_000_000_000);
        let mut fx = fx_full();
        fx.fill_ratio = 0.0;
        let events = sim.process_fixtures(&[fx]);
        assert!(events.is_empty());
    }

    // M04D: no existing test establishes repeatability of a combined
    // reject/fill/cancel-clock sequence. Two identical runs must match exactly.
    #[test]
    fn identical_fixture_sequences_produce_identical_events() {
        let run = || {
            let mut sim = Simulator::new(1_000_000_000);
            let mut a = fx_full();
            a.order_id = 7;
            a.fill_ratio = 0.5;
            let mut b = fx_full();
            b.order_id = 7;
            b.fill_ratio = 0.25;
            let mut c = fx_full();
            c.order_id = 8;
            c.should_fill = false;
            c.should_reject = true;
            let mut out = sim.process_fixtures(&[a.clone(), b.clone(), c.clone()]);
            sim.tick(250_000_000);
            out.extend(sim.process_fixtures(&[a, b, c]));
            out
        };
        assert_eq!(run(), run());
    }

    // M04D: seed_cumulative_fill is the documented OMS-recovery contract but
    // had no coverage. A recovered simulator must continue, not restart, the
    // cumulative quantity.
    #[test]
    fn seeded_cumulative_fill_continues_after_recovery() {
        let mut sim = Simulator::new(0);
        sim.seed_cumulative_fill(1, Qty(60));
        let mut fx = fx_full();
        fx.fill_ratio = 0.15;
        match &sim.process_fixtures(&[fx])[0] {
            ExecutionEvent::Fill { qty, cumulative_qty, .. } => {
                assert_eq!(*qty, Qty(15));
                assert_eq!(*cumulative_qty, Qty(75));
            }
            other => panic!("expected Fill, got {other:?}"),
        }
    }

    #[test]
    fn non_finite_negative_tiny_and_excess_fill_ratios_are_safe() {
        let mut sim = Simulator::new(0);
        assert_eq!(EventClassification::SIMULATION_ONLY.proof().classification(), "SIMULATION_ONLY");
        for bad_ratio in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.5, 0.0] {
            let mut fx = fx_full();
            fx.fill_ratio = bad_ratio;
            assert!(sim.process_fixtures(&[fx]).is_empty(), "ratio={bad_ratio}");
        }
        // Tiny ratio rounding to 0 shares emits no bogus zero-qty fill.
        let mut tiny = fx_full();
        tiny.qty = Qty(1);
        tiny.fill_ratio = 0.1;
        assert!(sim.process_fixtures(&[tiny]).is_empty());

        // Ratios > 1.0 are clamped to 1.0 so one fixture never over-fills order qty.
        let mut over = fx_full();
        over.order_id = 9;
        over.qty = Qty(25);
        over.fill_ratio = 2.5;
        match &sim.process_fixtures(&[over])[0] {
            ExecutionEvent::Fill { qty, cumulative_qty, classification, .. } => {
                assert_eq!(*qty, Qty(25));
                assert_eq!(*cumulative_qty, Qty(25));
                assert_eq!(classification.proof().classification(), "SIMULATION_ONLY");
            }
            other => panic!("expected Fill, got {other:?}"),
        }
    }

    #[test]
    fn cumulative_fill_overflow_is_guarded_without_panic() {
        let mut sim = Simulator::new(0);
        sim.seed_cumulative_fill(55, Qty(i64::MAX));
        let mut fx = fx_full();
        fx.order_id = 55;
        fx.qty = Qty(10);
        fx.fill_ratio = 1.0;
        assert!(sim.process_fixtures(&[fx]).is_empty());
    }

    #[test]
    fn bounded_event_history_evicts_oldest_deterministically() {
        let mut sim = Simulator::with_event_capacity(0, 4);
        let mut emitted = 0u64;
        for i in 1..=7u64 {
            let mut fx = fx_full();
            fx.order_id = i;
            let batch = sim.process_fixtures(&[fx]);
            assert_eq!(batch.len(), 1);
            emitted += 1;
        }
        let retained: Vec<u64> = sim
            .events()
            .iter()
            .map(|ev| match ev {
                ExecutionEvent::Fill { order_id, .. } => *order_id,
                other => panic!("expected Fill, got {other:?}"),
            })
            .collect();
        assert!(sim.events().len() <= 4, "history must stay within cap");
        assert_eq!(retained, vec![5, 6, 7], "exact oldest-half tail order");
        assert_eq!(sim.evicted_events(), 4, "deterministic eviction counter");
        assert_eq!(emitted, 7, "returned batch retains every produced event");
    }

    #[test]
    fn zero_and_one_capacity_edge_cases() {
        // max_events == 0: nothing stored, counter increments, batch still returned whole.
        let mut sim0 = Simulator::with_event_capacity(0, 0);
        assert_eq!(sim0.max_events(), 0);
        for i in 1..=3u64 {
            let mut fx = fx_full();
            fx.order_id = i;
            let batch = sim0.process_fixtures(&[fx]);
            assert_eq!(batch.len(), 1, "batch must not be truncated when max_events == 0");
        }
        assert!(sim0.events().is_empty());
        assert_eq!(sim0.evicted_events(), 3);

        // max_events == 1: only the newest event is retained, exact eviction count.
        let mut sim1 = Simulator::with_event_capacity(0, 1);
        for i in 1..=4u64 {
            let mut fx = fx_full();
            fx.order_id = i;
            let batch = sim1.process_fixtures(&[fx]);
            assert_eq!(batch.len(), 1);
        }
        assert_eq!(sim1.events().len(), 1);
        let retained: Vec<u64> = sim1
            .events()
            .iter()
            .map(|ev| match ev {
                ExecutionEvent::Fill { order_id, .. } => *order_id,
                other => panic!("expected Fill, got {other:?}"),
            })
            .collect();
        assert_eq!(retained, vec![4]);
        assert_eq!(sim1.evicted_events(), 3);
    }

    #[test]
    fn eviction_preserves_cumulative_fill_and_simulation_only() {
        let mut sim = Simulator::with_event_capacity(0, 4);
        for _ in 0..6u64 {
            let mut fx = fx_full();
            fx.order_id = 1;
            fx.fill_ratio = 0.25;
            let batch = sim.process_fixtures(&[fx]);
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].classification(), EventClassification::SIMULATION_ONLY);
        }
        assert!(sim.events().len() <= 4);
        let last = sim.events().last().expect("at least one event retained");
        assert_eq!(last.classification(), EventClassification::SIMULATION_ONLY);
        match last {
            ExecutionEvent::Fill { cumulative_qty, .. } => {
                assert_eq!(*cumulative_qty, Qty(150), "cumulative must not reset after eviction");
            }
            other => panic!("expected Fill, got {other:?}"),
        }
        // cumulative_fills survives eviction for OMS recovery.
        let mut fx = fx_full();
        fx.order_id = 1;
        fx.fill_ratio = 0.5;
        let batch = sim.process_fixtures(&[fx]);
        assert_eq!(batch.len(), 1);
        match &batch[0] {
            ExecutionEvent::Fill { cumulative_qty, .. } => {
                assert_eq!(*cumulative_qty, Qty(200), "recovery continues from un-evicted cumulative");
            }
            other => panic!("expected Fill, got {other:?}"),
        }
    }

    #[test]
    fn reset_clears_evicted_counter() {
        let mut sim = Simulator::with_event_capacity(0, 4);
        for i in 1..=6u64 {
            let mut fx = fx_full();
            fx.order_id = i;
            let _ = sim.process_fixtures(&[fx]);
        }
        assert!(sim.evicted_events() > 0);
        assert!(!sim.events().is_empty());
        let cap = sim.max_events();
        sim.reset();
        assert_eq!(sim.evicted_events(), 0);
        assert!(sim.events().is_empty());
        assert_eq!(sim.max_events(), cap);
    }

    #[test]
    fn process_fixtures_batch_never_truncated_by_eviction() {
        let mut sim = Simulator::with_event_capacity(0, 2);
        let mut fx = fx_full();
        fx.fill_ratio = 1.0;
        let batch = sim.process_fixtures(&[fx.clone(), fx.clone(), fx]);
        assert_eq!(batch.len(), 3, "process_fixtures must return every generated event");
        assert!(sim.events().len() <= 2, "history capped but batch complete");
    }

    // Seeded SplitMix64 property loop (no proptest dependency due to zero Cargo.lock rule).
    fn splitmix64_next(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    #[test]
    fn retention_invariant_seeded_splitmix64_loop() {
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for _ in 0..2000u64 {
            let cap = 1 + (splitmix64_next(&mut state) % 64) as usize;
            let mut sim = Simulator::with_event_capacity(0, cap);
            let mut emitted: Vec<ExecutionEvent> = Vec::new();
            let n = 1 + (splitmix64_next(&mut state) % 50) as usize;
            for _ in 0..n {
                match splitmix64_next(&mut state) % 3 {
                    0 => {
                        let mut fx = fx_full();
                        fx.order_id = splitmix64_next(&mut state) % 8 + 1;
                        fx.fill_ratio = 0.3;
                        emitted.extend(sim.process_fixtures(&[fx]));
                    }
                    1 => {
                        let mut fx = fx_full();
                        fx.order_id = splitmix64_next(&mut state) % 8 + 1;
                        fx.should_reject = true;
                        fx.should_fill = false;
                        emitted.extend(sim.process_fixtures(&[fx]));
                    }
                    _ => {
                        emitted.push(sim.cancel_order(
                            splitmix64_next(&mut state) % 8 + 1,
                            "X".to_string(),
                        ));
                    }
                }
                assert!(sim.events().len() <= cap, "history must never exceed cap");
                for ev in sim.events() {
                    assert_eq!(ev.classification(), EventClassification::SIMULATION_ONLY);
                }
                let retained = sim.events();
                assert!(
                    emitted.ends_with(retained),
                    "retained history must be a contiguous suffix of emitted events"
                );
            }
        }
    }
}
