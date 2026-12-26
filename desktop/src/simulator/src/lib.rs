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

/// Deterministic synthetic execution generator. Produces ExecutionEvent
/// values from supplied fixtures and an explicit clock. Never connects to a
/// real broker, never reads credentials, never submits real orders.
pub struct Simulator {
    clock: SimulationClock,
    events: Vec<ExecutionEvent>,
    cumulative_fills: HashMap<u64, Qty>,
}

impl Simulator {
    pub fn new(start_ns: u64) -> Self {
        Self {
            clock: SimulationClock::new(start_ns),
            events: Vec::new(),
            cumulative_fills: HashMap::new(),
        }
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
                batch.push(event.clone());
                self.events.push(event);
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
                batch.push(event.clone());
                self.events.push(event);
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
        self.events.push(event.clone());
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
}
