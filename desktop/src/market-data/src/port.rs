//! Provider-neutral market-data port boundary (V6-10).
//!
//! Defines a read-only, bounded, deterministic [`MarketDataPort`] trait and
//! two interchangeable offline adapters ([`FixtureMarketDataAdapter`] and
//! [`MockMarketDataAdapter`]), plus [`PortNormalizerBridge`] which funnels
//! envelopes through [`Normalizer`] and fails closed (clearing cached marks
//! and requiring a fresh validated snapshot) on disconnects, reconnects,
//! malformed frames, provenance mismatches, stale/future frames, or crossed
//! books.
//!
//! There is no live source or order-submission capability on this port:
//! [`ProviderIdentity`] is structurally read-only and rejects
//! [`SourceClass::UnknownSource`].

use crate::contracts::{
    InstrumentId, MarketDataError, NormalizationOutcome, Normalizer, RiskMarkSnapshot, RiskTimeMs,
    SourceClass, SourceEvent, SourceTimeMs, MAX_INSTRUMENTS,
};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use thiserror::Error;

/// Hard upper bound for any adapter's bounded envelope queue.
pub const MAX_PORT_QUEUE_CAPACITY: usize = 256;
/// Maximum byte length for a provider identifier.
pub const MAX_PROVIDER_ID_LEN: usize = 64;

/// Read-only provenance identity for a [`MarketDataPort`] implementation.
///
/// Construction rejects empty/invalid IDs and [`SourceClass::UnknownSource`].
/// `read_only` is always `true`; no write or order-submission capability can
/// be represented on this type.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct ProviderIdentity {
    provider_id: String,
    source_class: SourceClass,
    read_only: bool,
}

impl ProviderIdentity {
    pub fn new(provider_id: &str, source_class: SourceClass) -> Result<Self, PortError> {
        if provider_id.is_empty()
            || provider_id.len() > MAX_PROVIDER_ID_LEN
            || !provider_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        {
            return Err(PortError::InvalidProviderId);
        }
        if !source_class.may_yield_values() {
            return Err(PortError::UnknownSourceRejected);
        }
        Ok(Self {
            provider_id: provider_id.to_owned(),
            source_class,
            read_only: true,
        })
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn source_class(&self) -> SourceClass {
        self.source_class
    }

    /// Always `true` for every constructed `ProviderIdentity`.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }
}

/// Observable connection lifecycle state for a [`MarketDataPort`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum PortConnectionState {
    Disconnected,
    Connected,
    Reconnecting,
    Failed,
}

/// Error classification for market-data port operations and bridge enforcement.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PortError {
    #[error("invalid provider identifier")]
    InvalidProviderId,
    #[error("unknown source provenance is rejected on market-data ports")]
    UnknownSourceRejected,
    #[error("invalid queue capacity: capacity={capacity} limit={limit}")]
    InvalidQueueCapacity { capacity: usize, limit: usize },
    #[error("port is already connected")]
    AlreadyConnected,
    #[error("port is disconnected")]
    Disconnected,
    #[error("port queue full: capacity={capacity}")]
    QueueFull { capacity: usize },
    #[error("subscription limit exceeded: limit={limit}")]
    SubscriptionLimitExceeded { limit: usize },
    #[error("source class mismatch: expected={expected:?} got={got:?}")]
    SourceClassMismatch {
        expected: SourceClass,
        got: SourceClass,
    },
    #[error("malformed market-data envelope: {detail}")]
    MalformedEvent { detail: String },
    #[error("normalization rejected event: {0}")]
    Normalization(#[from] MarketDataError),
}

/// Envelope delivered by a [`MarketDataPort`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum PortEnvelope {
    Event(SourceEvent),
    Malformed {
        instrument_id: Option<InstrumentId>,
        reason: String,
        received_at_ms: RiskTimeMs,
    },
    Disconnected {
        reason: String,
        at_ms: RiskTimeMs,
    },
    Reconnected {
        at_ms: RiskTimeMs,
    },
}

/// Snapshot of port queue and connection health counters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PortHealth {
    pub state: PortConnectionState,
    pub queued: usize,
    pub capacity: usize,
    pub dropped_overflow: u64,
    pub malformed_count: u64,
    /// Advances when a replacement connection becomes available, before its
    /// events or reconnect notice can be consumed.
    pub reconnect_count: u64,
    pub last_event_source_time_ms: Option<SourceTimeMs>,
    pub last_error: Option<String>,
}

impl PortHealth {
    /// Returns `true` only when connected and no envelopes were dropped.
    pub fn is_healthy(&self) -> bool {
        self.state == PortConnectionState::Connected && self.dropped_overflow == 0
    }
}

/// Provider-neutral, read-only market-data port.
pub trait MarketDataPort {
    fn identity(&self) -> &ProviderIdentity;
    fn connection_state(&self) -> PortConnectionState;
    fn health(&self) -> PortHealth;
    fn connect(&mut self) -> Result<(), PortError>;
    fn disconnect(&mut self, reason: &str) -> Result<(), PortError>;
    fn subscribe(&mut self, instrument_id: InstrumentId) -> Result<(), PortError>;
    fn unsubscribe(&mut self, instrument_id: &InstrumentId) -> bool;
    fn subscriptions(&self) -> Vec<InstrumentId>;
    fn poll_envelope(&mut self) -> Option<PortEnvelope>;
}

fn validate_capacity(capacity: usize) -> Result<usize, PortError> {
    if capacity == 0 || capacity > MAX_PORT_QUEUE_CAPACITY {
        return Err(PortError::InvalidQueueCapacity {
            capacity,
            limit: MAX_PORT_QUEUE_CAPACITY,
        });
    }
    Ok(capacity)
}

#[derive(Debug)]
struct BoundedPortCore {
    identity: ProviderIdentity,
    state: PortConnectionState,
    capacity: usize,
    queue: VecDeque<PortEnvelope>,
    pending_disconnect: Option<PortEnvelope>,
    pending_reconnect: Option<PortEnvelope>,
    needs_reconnect: bool,
    subscriptions: HashSet<InstrumentId>,
    dropped_overflow: u64,
    malformed_count: u64,
    reconnect_count: u64,
    last_event_source_time_ms: Option<SourceTimeMs>,
    last_error: Option<String>,
    clock_ms: RiskTimeMs,
}

impl BoundedPortCore {
    fn new(identity: ProviderIdentity, capacity: usize) -> Result<Self, PortError> {
        let capacity = validate_capacity(capacity)?;
        Ok(Self {
            identity,
            state: PortConnectionState::Disconnected,
            capacity,
            queue: VecDeque::with_capacity(capacity),
            pending_disconnect: None,
            pending_reconnect: None,
            needs_reconnect: false,
            subscriptions: HashSet::new(),
            dropped_overflow: 0,
            malformed_count: 0,
            reconnect_count: 0,
            last_event_source_time_ms: None,
            last_error: None,
            clock_ms: 0,
        })
    }

    fn health(&self) -> PortHealth {
        PortHealth {
            state: self.state,
            queued: self.queue.len(),
            capacity: self.capacity,
            dropped_overflow: self.dropped_overflow,
            malformed_count: self.malformed_count,
            reconnect_count: self.reconnect_count,
            last_event_source_time_ms: self.last_event_source_time_ms,
            last_error: self.last_error.clone(),
        }
    }

    fn connect(&mut self) -> Result<(), PortError> {
        if self.state == PortConnectionState::Connected {
            return Err(PortError::AlreadyConnected);
        }
        if self.needs_reconnect {
            self.reconnect_at(self.clock_ms);
        } else {
            self.state = PortConnectionState::Connected;
        }
        Ok(())
    }

    fn disconnect(&mut self, reason: &str) -> Result<(), PortError> {
        self.disconnect_at(reason.to_owned(), self.clock_ms);
        Ok(())
    }

    fn disconnect_at(&mut self, reason: String, at_ms: RiskTimeMs) {
        self.state = PortConnectionState::Disconnected;
        self.needs_reconnect = true;
        self.clock_ms = self.clock_ms.max(at_ms);
        self.last_error = Some(reason.clone());
        self.last_event_source_time_ms = None;
        self.queue.clear();
        // Retain the current reset boundary, even when the reader falls behind.
        self.pending_disconnect = Some(PortEnvelope::Disconnected { reason, at_ms });
        self.pending_reconnect = None;
    }

    fn reconnect_at(&mut self, at_ms: RiskTimeMs) {
        self.clock_ms = self.clock_ms.max(at_ms);
        self.queue.clear();
        self.last_event_source_time_ms = None;
        self.reconnect_count = self.reconnect_count.saturating_add(1);
        self.needs_reconnect = false;
        self.state = PortConnectionState::Connected;
        self.pending_reconnect = Some(PortEnvelope::Reconnected { at_ms });
    }

    fn subscribe(&mut self, instrument_id: InstrumentId) -> Result<(), PortError> {
        if !self.subscriptions.contains(&instrument_id)
            && self.subscriptions.len() >= MAX_INSTRUMENTS
        {
            return Err(PortError::SubscriptionLimitExceeded {
                limit: MAX_INSTRUMENTS,
            });
        }
        self.subscriptions.insert(instrument_id);
        Ok(())
    }

    fn unsubscribe(&mut self, instrument_id: &InstrumentId) -> bool {
        self.subscriptions.remove(instrument_id)
    }

    fn subscriptions(&self) -> Vec<InstrumentId> {
        let mut out: Vec<InstrumentId> = self.subscriptions.iter().cloned().collect();
        out.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        out
    }

    fn push_event(&mut self, event: SourceEvent) -> Result<(), PortError> {
        if !event.source_class().may_yield_values() {
            return Err(PortError::UnknownSourceRejected);
        }
        if event.source_class() != self.identity.source_class() {
            return Err(PortError::SourceClassMismatch {
                expected: self.identity.source_class(),
                got: event.source_class(),
            });
        }
        self.push_envelope(PortEnvelope::Event(event))
    }

    fn push_envelope(&mut self, envelope: PortEnvelope) -> Result<(), PortError> {
        // Control notifications take effect on arrival rather than waiting
        // behind data that belongs to the retired connection.
        let envelope = match envelope {
            PortEnvelope::Disconnected { reason, at_ms } => {
                self.disconnect_at(reason, at_ms);
                return Ok(());
            }
            PortEnvelope::Reconnected { at_ms } => {
                self.reconnect_at(at_ms);
                return Ok(());
            }
            data => data,
        };
        if self.queue.len() >= self.capacity {
            self.dropped_overflow = self.dropped_overflow.saturating_add(1);
            let err = PortError::QueueFull {
                capacity: self.capacity,
            };
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        self.queue.push_back(envelope);
        Ok(())
    }

    fn poll_envelope(&mut self) -> Option<PortEnvelope> {
        if let Some(notice) = self.pending_disconnect.take().or_else(|| self.pending_reconnect.take()) {
            return Some(notice);
        }
        if self.state != PortConnectionState::Connected {
            return None;
        }
        while let Some(env) = self.queue.pop_front() {
            match &env {
                PortEnvelope::Event(event) => {
                    if !self.subscriptions.contains(event.instrument_id()) {
                        continue;
                    }
                    self.last_event_source_time_ms = Some(event.source_time_ms());
                    self.clock_ms = self.clock_ms.max(event.source_time_ms());
                    return Some(env);
                }
                PortEnvelope::Malformed {
                    reason,
                    received_at_ms,
                    ..
                } => {
                    self.malformed_count = self.malformed_count.saturating_add(1);
                    self.last_error = Some(reason.clone());
                    self.clock_ms = self.clock_ms.max(*received_at_ms);
                    return Some(env);
                }
                PortEnvelope::Disconnected { reason, at_ms } => {
                    self.state = PortConnectionState::Disconnected;
                    self.last_error = Some(reason.clone());
                    self.clock_ms = self.clock_ms.max(*at_ms);
                    return Some(env);
                }
                PortEnvelope::Reconnected { at_ms } => {
                    self.reconnect_count = self.reconnect_count.saturating_add(1);
                    self.clock_ms = self.clock_ms.max(*at_ms);
                    return Some(env);
                }
            }
        }
        None
    }
}

/// Deterministic offline fixture adapter implementing [`MarketDataPort`].
#[derive(Debug)]
pub struct FixtureMarketDataAdapter {
    core: BoundedPortCore,
}

impl FixtureMarketDataAdapter {
    pub fn new(provider_id: &str, source_class: SourceClass, capacity: usize) -> Result<Self, PortError> {
        let identity = ProviderIdentity::new(provider_id, source_class)?;
        Ok(Self {
            core: BoundedPortCore::new(identity, capacity)?,
        })
    }

    pub fn push_event(&mut self, event: SourceEvent) -> Result<(), PortError> {
        self.core.push_event(event)
    }

    pub fn push_envelope(&mut self, envelope: PortEnvelope) -> Result<(), PortError> {
        self.core.push_envelope(envelope)
    }
}

impl MarketDataPort for FixtureMarketDataAdapter {
    fn identity(&self) -> &ProviderIdentity {
        &self.core.identity
    }

    fn connection_state(&self) -> PortConnectionState {
        self.core.state
    }

    fn health(&self) -> PortHealth {
        self.core.health()
    }

    fn connect(&mut self) -> Result<(), PortError> {
        self.core.connect()
    }

    fn disconnect(&mut self, reason: &str) -> Result<(), PortError> {
        self.core.disconnect(reason)
    }

    fn subscribe(&mut self, instrument_id: InstrumentId) -> Result<(), PortError> {
        self.core.subscribe(instrument_id)
    }

    fn unsubscribe(&mut self, instrument_id: &InstrumentId) -> bool {
        self.core.unsubscribe(instrument_id)
    }

    fn subscriptions(&self) -> Vec<InstrumentId> {
        self.core.subscriptions()
    }

    fn poll_envelope(&mut self) -> Option<PortEnvelope> {
        self.core.poll_envelope()
    }
}

/// Deterministic fault-injecting mock adapter implementing [`MarketDataPort`].
#[derive(Debug)]
pub struct MockMarketDataAdapter {
    core: BoundedPortCore,
}

impl MockMarketDataAdapter {
    pub fn new(provider_id: &str, source_class: SourceClass, capacity: usize) -> Result<Self, PortError> {
        let identity = ProviderIdentity::new(provider_id, source_class)?;
        Ok(Self {
            core: BoundedPortCore::new(identity, capacity)?,
        })
    }

    pub fn enqueue_event(&mut self, event: SourceEvent) -> Result<(), PortError> {
        self.core.push_event(event)
    }

    pub fn enqueue_envelope(&mut self, envelope: PortEnvelope) -> Result<(), PortError> {
        self.core.push_envelope(envelope)
    }

    pub fn inject_malformed(
        &mut self,
        instrument_id: Option<InstrumentId>,
        reason: &str,
        received_at_ms: RiskTimeMs,
    ) -> Result<(), PortError> {
        self.core.push_envelope(PortEnvelope::Malformed {
            instrument_id,
            reason: reason.to_owned(),
            received_at_ms,
        })
    }

    pub fn inject_disconnect(&mut self, reason: &str, at_ms: RiskTimeMs) {
        self.core.disconnect_at(reason.to_owned(), at_ms);
    }

    pub fn inject_reconnect(&mut self, at_ms: RiskTimeMs) {
        self.core.reconnect_at(at_ms);
    }
}

impl MarketDataPort for MockMarketDataAdapter {
    fn identity(&self) -> &ProviderIdentity {
        &self.core.identity
    }

    fn connection_state(&self) -> PortConnectionState {
        self.core.state
    }

    fn health(&self) -> PortHealth {
        self.core.health()
    }

    fn connect(&mut self) -> Result<(), PortError> {
        self.core.connect()
    }

    fn disconnect(&mut self, reason: &str) -> Result<(), PortError> {
        self.core.disconnect(reason)
    }

    fn subscribe(&mut self, instrument_id: InstrumentId) -> Result<(), PortError> {
        self.core.subscribe(instrument_id)
    }

    fn unsubscribe(&mut self, instrument_id: &InstrumentId) -> bool {
        self.core.unsubscribe(instrument_id)
    }

    fn subscriptions(&self) -> Vec<InstrumentId> {
        self.core.subscriptions()
    }

    fn poll_envelope(&mut self) -> Option<PortEnvelope> {
        self.core.poll_envelope()
    }
}

/// Fail-closed bridge connecting any [`MarketDataPort`] to [`Normalizer`].
#[derive(Debug)]
pub struct PortNormalizerBridge<P: MarketDataPort> {
    port: P,
    normalizer: Normalizer,
    observed_reconnect_count: u64,
}

impl<P: MarketDataPort> PortNormalizerBridge<P> {
    pub fn new(port: P, normalizer: Normalizer) -> Self {
        let observed_reconnect_count = port.health().reconnect_count;
        Self {
            port,
            normalizer,
            observed_reconnect_count,
        }
    }

    pub fn port(&self) -> &P {
        &self.port
    }

    pub fn port_mut(&mut self) -> &mut P {
        &mut self.port
    }

    pub fn normalizer(&self) -> &Normalizer {
        &self.normalizer
    }

    pub fn normalizer_mut(&mut self) -> &mut Normalizer {
        &mut self.normalizer
    }

    /// Returns a fresh risk mark snapshot only when the port is connected and
    /// the normalizer holds a fresh validated mark at `risk_now_ms`.
    pub fn risk_snapshot_at(
        &self,
        stream_id: &str,
        instrument_id: &str,
        risk_now_ms: RiskTimeMs,
    ) -> Option<RiskMarkSnapshot> {
        let health = self.port.health();
        if health.state != PortConnectionState::Connected
            || health.reconnect_count != self.observed_reconnect_count
        {
            return None;
        }
        self.normalizer
            .risk_snapshot_at(stream_id, instrument_id, risk_now_ms)
    }

    /// Polls one envelope from the port and routes it through [`Normalizer`].
    ///
    /// Disconnects, reconnects, malformed frames, provenance violations,
    /// stale/future timestamps, and crossed books reset all cached streams so
    /// a fresh validated snapshot is required before usable marks resume.
    pub fn step(&mut self, risk_now_ms: RiskTimeMs) -> Result<Option<NormalizationOutcome>, PortError> {
        let reconnect_count = self.port.health().reconnect_count;
        if reconnect_count != self.observed_reconnect_count {
            self.normalizer.reset_all();
            self.observed_reconnect_count = reconnect_count;
        }
        match self.port.poll_envelope() {
            None => {
                if self.port.connection_state() != PortConnectionState::Connected {
                    self.normalizer.reset_all();
                }
                Ok(None)
            }
            Some(PortEnvelope::Disconnected { .. }) => {
                self.normalizer.reset_all();
                Err(PortError::Disconnected)
            }
            Some(PortEnvelope::Reconnected { .. }) => {
                self.normalizer.reset_all();
                Ok(None)
            }
            Some(PortEnvelope::Malformed { reason, .. }) => {
                self.normalizer.reset_all();
                Err(PortError::MalformedEvent { detail: reason })
            }
            Some(PortEnvelope::Event(event)) => {
                let got = event.source_class();
                if !got.may_yield_values() {
                    self.normalizer.reset_all();
                    return Err(PortError::UnknownSourceRejected);
                }
                let expected = self.port.identity().source_class();
                if got != expected {
                    self.normalizer.reset_all();
                    return Err(PortError::SourceClassMismatch { expected, got });
                }
                match self.normalizer.normalize(event, risk_now_ms) {
                    Ok(outcome) => Ok(Some(outcome)),
                    Err(err) => {
                        if matches!(
                            err,
                            MarketDataError::StaleSourceTime { .. }
                                | MarketDataError::FutureSourceTime { .. }
                                | MarketDataError::UnknownSource
                                | MarketDataError::SourceClassMismatch { .. }
                                | MarketDataError::CrossedBook { .. }
                        ) {
                            self.normalizer.reset_all();
                        }
                        Err(PortError::Normalization(err))
                    }
                }
            }
        }
    }
}
