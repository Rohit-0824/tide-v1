//! PT-02 / K-011: Upstox Market Data Feed V3 Stage 1 offline fixture adapter.
//!
//! Offline only: zero network/WebSocket dependencies, zero credentials, zero
//! broker order routes, zero floating-point math, `#![forbid(unsafe_code)]`.
//!
//! Verified V3 modes: `ltpc`, `option_greeks`, `full` (5-level depth),
//! `full_d30` (30-level depth). `ltpc` and `option_greeks` snapshots NEVER
//! fabricate `SourceEvent::Trade` prints or OHLC volume.

use crate::contracts::{
    BookSide, InstrumentId, PriceLevelInput, RawSnapshot, SourceClass, SourceEvent, SourceTimeMs,
    StreamId, MAX_INSTRUMENTS,
};
use crate::port::{
    FixtureMarketDataAdapter, MarketDataPort, PortConnectionState, PortEnvelope, PortError,
    PortHealth, ProviderIdentity,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use thiserror::Error;

pub const UPSTOX_V3_PROVIDER_ID: &str = "upstox-v3-offline-fixture";
pub const UPSTOX_V3_MAX_FRAME_BYTES: usize = 64 * 1024;
pub const UPSTOX_V3_MAX_DEPTH_FULL: usize = 5;
pub const UPSTOX_V3_MAX_DEPTH_D30: usize = 30;
pub const UPSTOX_V3_MAX_FEEDS_PER_FRAME: usize = MAX_INSTRUMENTS;
pub const UPSTOX_V3_MAX_INSTRUMENT_KEY_LEN: usize = 64;

const ALLOWED_KEY_PREFIXES: &[&str] = &[
    "NSE_EQ|",
    "NSE_FO|",
    "BSE_EQ|",
    "BSE_FO|",
    "NSE_INDEX|",
    "BSE_INDEX|",
];

/// Upstox Market Data Feed V3 subscription/payload modes.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstoxV3Mode {
    Ltpc,
    OptionGreeks,
    Full,
    FullD30,
}

impl UpstoxV3Mode {
    pub const fn max_depth_levels(self) -> Option<usize> {
        match self {
            Self::Ltpc | Self::OptionGreeks => None,
            Self::Full => Some(UPSTOX_V3_MAX_DEPTH_FULL),
            Self::FullD30 => Some(UPSTOX_V3_MAX_DEPTH_D30),
        }
    }
}

/// Validated Upstox V3 instrument key (e.g., `NSE_EQ|INE002A01018`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct UpstoxInstrumentKey(String);

impl<'de> Deserialize<'de> for UpstoxInstrumentKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

impl UpstoxInstrumentKey {
    pub fn new(raw: &str) -> Result<Self, UpstoxV3Error> {
        if raw.is_empty() || raw.len() > UPSTOX_V3_MAX_INSTRUMENT_KEY_LEN {
            return Err(UpstoxV3Error::InvalidInstrumentKey(raw.to_owned()));
        }
        let Some(prefix) = ALLOWED_KEY_PREFIXES.iter().find(|p| raw.starts_with(**p)) else {
            return Err(UpstoxV3Error::InvalidInstrumentKey(raw.to_owned()));
        };
        let suffix = &raw[prefix.len()..];
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        {
            return Err(UpstoxV3Error::InvalidInstrumentKey(raw.to_owned()));
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn canonical_instrument_id(&self) -> Result<InstrumentId, UpstoxV3Error> {
        let normalized = self.0.replace('|', ":");
        InstrumentId::new(&normalized).map_err(|e| UpstoxV3Error::Port(PortError::Normalization(e)))
    }
}

/// Integer-paise LTPC snapshot (NOT an observed trade print).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstoxLtpcPayload {
    pub ltp_paise: i64,
    pub ltt_ms: SourceTimeMs,
    pub ltq_shares: i64,
    pub cp_paise: i64,
}

/// Fixed-point integer option Greeks snapshot (`*_e6` = scaled by 1e6, `iv_bps` = basis points).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstoxOptionGreeksPayload {
    pub ltpc: UpstoxLtpcPayload,
    pub delta_e6: i64,
    pub gamma_e6: i64,
    pub theta_e6: i64,
    pub vega_e6: i64,
    pub iv_bps: i64,
}

/// Bounded market-depth snapshot payload for `full` (<= 5) and `full_d30` (<= 30).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstoxDepthPayload {
    pub ltpc: UpstoxLtpcPayload,
    pub bids: Vec<PriceLevelInput>,
    pub asks: Vec<PriceLevelInput>,
    pub total_buy_qty: i64,
    pub total_sell_qty: i64,
    pub atp_paise: Option<i64>,
    pub volume_traded_today: Option<i64>,
    pub oi_shares: Option<i64>,
}

/// Tagged fixture payload matching one Upstox V3 mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "payload", rename_all = "snake_case")]
pub enum UpstoxFeedEntry {
    Ltpc(UpstoxLtpcPayload),
    OptionGreeks(UpstoxOptionGreeksPayload),
    Full(UpstoxDepthPayload),
    FullD30(UpstoxDepthPayload),
}

impl UpstoxFeedEntry {
    pub const fn mode(&self) -> UpstoxV3Mode {
        match self {
            Self::Ltpc(_) => UpstoxV3Mode::Ltpc,
            Self::OptionGreeks(_) => UpstoxV3Mode::OptionGreeks,
            Self::Full(_) => UpstoxV3Mode::Full,
            Self::FullD30(_) => UpstoxV3Mode::FullD30,
        }
    }
}

/// Offline JSON fixture frame representing one decoded Upstox V3 message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstoxV3Frame {
    pub feed_generation: u64,
    pub sequence: u64,
    pub frame_time_ms: SourceTimeMs,
    pub feeds: BTreeMap<String, UpstoxFeedEntry>,
}

/// Normalized Stage 1 output preserving exact distinction between snapshot types.
/// There is intentionally NO `Trade` variant here: LTPC updates never fabricate trades.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum UpstoxNormalizedRecord {
    LtpSnapshot {
        instrument_key: UpstoxInstrumentKey,
        instrument_id: InstrumentId,
        feed_generation: u64,
        sequence: u64,
        source_time_ms: SourceTimeMs,
        ltp_paise: i64,
        ltt_ms: SourceTimeMs,
        ltq_shares: i64,
        cp_paise: i64,
    },
    OptionGreeksSnapshot {
        instrument_key: UpstoxInstrumentKey,
        instrument_id: InstrumentId,
        feed_generation: u64,
        sequence: u64,
        source_time_ms: SourceTimeMs,
        ltpc: UpstoxLtpcPayload,
        delta_e6: i64,
        gamma_e6: i64,
        theta_e6: i64,
        vega_e6: i64,
        iv_bps: i64,
    },
    DepthSnapshot {
        mode: UpstoxV3Mode,
        instrument_key: UpstoxInstrumentKey,
        feed_generation: u64,
        sequence: u64,
        source_event: SourceEvent,
        ltp_paise: i64,
        total_buy_qty: i64,
        total_sell_qty: i64,
        atp_paise: Option<i64>,
        volume_traded_today: Option<i64>,
        oi_shares: Option<i64>,
    },
}

/// Fail-closed validation and continuity errors for Upstox V3 Stage 1 fixtures.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum UpstoxV3Error {
    #[error("frame exceeds maximum size: bytes={bytes} limit={limit}")]
    FrameTooLarge { bytes: usize, limit: usize },
    #[error("malformed Upstox V3 JSON fixture: {0}")]
    MalformedJson(String),
    #[error("invalid feed generation: {0}")]
    InvalidFeedGeneration(u64),
    #[error("stale feed generation: active={active} got={got}")]
    StaleFeedGeneration { active: u64, got: u64 },
    #[error("invalid sequence number: {0}")]
    InvalidSequence(u64),
    #[error("duplicate or out-of-order sequence: last={last} got={got}")]
    DuplicateOrOutOfOrderSequence { last: u64, got: u64 },
    #[error("sequence gap detected: expected={expected} got={got}")]
    SequenceGap { expected: u64, got: u64 },
    #[error("invalid frame timestamp: {0}")]
    InvalidTimestamp(SourceTimeMs),
    #[error("timestamp regression: last={last} got={got}")]
    TimestampRegression {
        last: SourceTimeMs,
        got: SourceTimeMs,
    },
    #[error("invalid feed map size: count={count} limit={limit}")]
    InvalidFeedCount { count: usize, limit: usize },
    #[error("invalid Upstox instrument key: {0}")]
    InvalidInstrumentKey(String),
    #[error("invalid LTPC snapshot fields: {0}")]
    InvalidLtpc(&'static str),
    #[error("invalid option greeks fields: {0}")]
    InvalidGreeks(&'static str),
    #[error("depth level limit exceeded for {mode:?} on {side:?}: count={count} limit={limit}")]
    DepthLimitExceeded {
        mode: UpstoxV3Mode,
        side: BookSide,
        count: usize,
        limit: usize,
    },
    #[error("invalid depth level on {side:?}: price_paise={price_paise} qty_shares={qty_shares}")]
    InvalidDepthLevel {
        side: BookSide,
        price_paise: i64,
        qty_shares: i64,
    },
    #[error("duplicate depth price level on {side:?}: price_paise={price_paise}")]
    DuplicateDepthLevel { side: BookSide, price_paise: i64 },
    #[error("crossed depth book: best_bid_paise={best_bid_paise} best_ask_paise={best_ask_paise}")]
    CrossedDepthBook {
        best_bid_paise: i64,
        best_ask_paise: i64,
    },
    #[error("invalid depth summary field: {0}")]
    InvalidDepthSummary(&'static str),
    #[error("invalid authorize URI: expected exactly {expected}, got {got}")]
    InvalidAuthorizeUri { expected: String, got: String },
    #[error("invalid WSS redirect URI: {0}")]
    InvalidWssUri(String),
    #[error("invalid provider ID: {0}")]
    InvalidProviderId(String),
    #[error("invalid queue capacity: capacity={capacity} limit={limit}")]
    InvalidQueueCapacity { capacity: usize, limit: usize },
    #[error("subscription limit exceeded for mode {mode:?}: count={count} limit={limit}")]
    SubscriptionLimitExceeded {
        mode: UpstoxV3Mode,
        count: usize,
        limit: usize,
    },
    #[error("duplicate subscription for instrument {instrument:?} in mode {mode:?}")]
    DuplicateSubscription {
        instrument: InstrumentId,
        mode: UpstoxV3Mode,
    },
    #[error("future timestamp: tick={tick} now={now} future_tolerance_ms={future_tolerance_ms}")]
    FutureTimestamp {
        tick: SourceTimeMs,
        now: SourceTimeMs,
        future_tolerance_ms: u64,
    },
    #[error("stale timestamp: tick={tick} now={last_good} max_staleness_ms={max_staleness_ms}")]
    StaleTimestamp {
        tick: SourceTimeMs,
        /// Reference timestamp (now_ms) used for staleness check.
        last_good: SourceTimeMs,
        max_staleness_ms: u64,
    },
    #[error("timestamp drift: tick={tick} now={last_good} max_drift_ms={max_drift_ms}")]
    TimestampDrift {
        tick: SourceTimeMs,
        /// Reference timestamp (now_ms) used for drift check.
        last_good: SourceTimeMs,
        max_drift_ms: u64,
    },
    #[error("session timestamp regression: last={last} got={got}")]
    SessionTimestampRegression {
        last: SourceTimeMs,
        got: SourceTimeMs,
    },
    #[error("session locked in NeedsOperator state: tick={tick} last_good={last_good}")]
    NeedsOperatorLocked {
        tick: SourceTimeMs,
        last_good: SourceTimeMs,
    },
    #[error("max reconnect attempts exceeded: attempts={attempts} max={max_attempts}")]
    MaxReconnectAttemptsExceeded {
        attempts: usize,
        max_attempts: usize,
    },
    #[error("port error: {0}")]
    Port(#[from] PortError),
}

fn validate_ltpc(
    ltpc: &UpstoxLtpcPayload,
    frame_time_ms: SourceTimeMs,
) -> Result<(), UpstoxV3Error> {
    if ltpc.ltp_paise <= 0 {
        return Err(UpstoxV3Error::InvalidLtpc("ltp_paise must be positive"));
    }
    if ltpc.cp_paise <= 0 {
        return Err(UpstoxV3Error::InvalidLtpc("cp_paise must be positive"));
    }
    if ltpc.ltq_shares < 0 {
        return Err(UpstoxV3Error::InvalidLtpc(
            "ltq_shares must be non-negative",
        ));
    }
    if ltpc.ltt_ms > frame_time_ms {
        return Err(UpstoxV3Error::InvalidLtpc(
            "ltt_ms must not exceed frame_time_ms",
        ));
    }
    Ok(())
}

fn validate_depth_side(
    mode: UpstoxV3Mode,
    side: BookSide,
    levels: &[PriceLevelInput],
    max_levels: usize,
) -> Result<Option<i64>, UpstoxV3Error> {
    if levels.len() > max_levels {
        return Err(UpstoxV3Error::DepthLimitExceeded {
            mode,
            side,
            count: levels.len(),
            limit: max_levels,
        });
    }
    let mut seen = HashSet::with_capacity(levels.len());
    let mut best: Option<i64> = None;
    for level in levels {
        if level.price_paise <= 0 || level.qty_shares < 0 {
            return Err(UpstoxV3Error::InvalidDepthLevel {
                side,
                price_paise: level.price_paise,
                qty_shares: level.qty_shares,
            });
        }
        if !seen.insert(level.price_paise) {
            return Err(UpstoxV3Error::DuplicateDepthLevel {
                side,
                price_paise: level.price_paise,
            });
        }
        if level.qty_shares > 0 {
            best = Some(match (side, best) {
                (BookSide::Bid, Some(cur)) => cur.max(level.price_paise),
                (BookSide::Ask, Some(cur)) => cur.min(level.price_paise),
                (_, None) => level.price_paise,
            });
        }
    }
    Ok(best)
}

/// Offline Stage 1 Upstox V3 fixture adapter wrapping [`FixtureMarketDataAdapter`].
#[derive(Debug)]
pub struct UpstoxV3FixtureAdapter {
    inner: FixtureMarketDataAdapter,
    stream_id: StreamId,
    source_class: SourceClass,
    active_generation: Option<u64>,
    last_sequence: u64,
    last_frame_time_ms: SourceTimeMs,
    generation_resets: u64,
}

impl UpstoxV3FixtureAdapter {
    pub fn new(
        stream_id: &str,
        source_class: SourceClass,
        queue_capacity: usize,
    ) -> Result<Self, UpstoxV3Error> {
        let stream_id = StreamId::new(stream_id)
            .map_err(|e| UpstoxV3Error::Port(PortError::Normalization(e)))?;
        let inner =
            FixtureMarketDataAdapter::new(UPSTOX_V3_PROVIDER_ID, source_class, queue_capacity)?;
        Ok(Self {
            inner,
            stream_id,
            source_class,
            active_generation: None,
            last_sequence: 0,
            last_frame_time_ms: 0,
            generation_resets: 0,
        })
    }

    pub fn active_generation(&self) -> Option<u64> {
        self.active_generation
    }

    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    pub fn generation_resets(&self) -> u64 {
        self.generation_resets
    }

    /// Parse and validate a bounded JSON fixture frame without mutating adapter state.
    pub fn parse_frame_json(raw_json: &str) -> Result<UpstoxV3Frame, UpstoxV3Error> {
        if raw_json.len() > UPSTOX_V3_MAX_FRAME_BYTES {
            return Err(UpstoxV3Error::FrameTooLarge {
                bytes: raw_json.len(),
                limit: UPSTOX_V3_MAX_FRAME_BYTES,
            });
        }
        let frame: UpstoxV3Frame = serde_json::from_str(raw_json)
            .map_err(|e| UpstoxV3Error::MalformedJson(e.to_string()))?;
        if frame.feed_generation == 0 {
            return Err(UpstoxV3Error::InvalidFeedGeneration(0));
        }
        if frame.sequence == 0 || frame.sequence == u64::MAX {
            return Err(UpstoxV3Error::InvalidSequence(frame.sequence));
        }
        if frame.frame_time_ms == 0 {
            return Err(UpstoxV3Error::InvalidTimestamp(0));
        }
        if frame.feeds.is_empty() || frame.feeds.len() > UPSTOX_V3_MAX_FEEDS_PER_FRAME {
            return Err(UpstoxV3Error::InvalidFeedCount {
                count: frame.feeds.len(),
                limit: UPSTOX_V3_MAX_FEEDS_PER_FRAME,
            });
        }
        Ok(frame)
    }

    /// Validate continuity + payload schemas, normalize all entries, and enqueue
    /// ONLY validated `DepthSnapshot` (`SourceEvent::Snapshot`) entries onto the
    /// bounded `MarketDataPort`. `Ltpc` and `OptionGreeks` never emit `Trade`.
    pub fn ingest_frame_json(
        &mut self,
        raw_json: &str,
    ) -> Result<Vec<UpstoxNormalizedRecord>, UpstoxV3Error> {
        let frame = Self::parse_frame_json(raw_json)?;

        // Check continuity BEFORE mutating state so rejected frames leave state intact.
        let mut generation_reset = false;
        match self.active_generation {
            None => {}
            Some(active) if frame.feed_generation < active => {
                return Err(UpstoxV3Error::StaleFeedGeneration {
                    active,
                    got: frame.feed_generation,
                });
            }
            Some(active) if frame.feed_generation > active => {
                generation_reset = true;
            }
            Some(_) => {
                if frame.sequence <= self.last_sequence {
                    return Err(UpstoxV3Error::DuplicateOrOutOfOrderSequence {
                        last: self.last_sequence,
                        got: frame.sequence,
                    });
                }
                let expected = self.last_sequence.saturating_add(1);
                if frame.sequence > expected {
                    return Err(UpstoxV3Error::SequenceGap {
                        expected,
                        got: frame.sequence,
                    });
                }
                if frame.frame_time_ms < self.last_frame_time_ms {
                    return Err(UpstoxV3Error::TimestampRegression {
                        last: self.last_frame_time_ms,
                        got: frame.frame_time_ms,
                    });
                }
            }
        }

        let mut normalized = Vec::with_capacity(frame.feeds.len());
        let mut snapshots_to_push = Vec::new();
        for (raw_key, entry) in &frame.feeds {
            let key = UpstoxInstrumentKey::new(raw_key)?;
            let instrument_id = key.canonical_instrument_id()?;
            match entry {
                UpstoxFeedEntry::Ltpc(ltpc) => {
                    validate_ltpc(ltpc, frame.frame_time_ms)?;
                    normalized.push(UpstoxNormalizedRecord::LtpSnapshot {
                        instrument_key: key,
                        instrument_id,
                        feed_generation: frame.feed_generation,
                        sequence: frame.sequence,
                        source_time_ms: frame.frame_time_ms,
                        ltp_paise: ltpc.ltp_paise,
                        ltt_ms: ltpc.ltt_ms,
                        ltq_shares: ltpc.ltq_shares,
                        cp_paise: ltpc.cp_paise,
                    });
                }
                UpstoxFeedEntry::OptionGreeks(greeks) => {
                    validate_ltpc(&greeks.ltpc, frame.frame_time_ms)?;
                    if greeks.iv_bps < 0 {
                        return Err(UpstoxV3Error::InvalidGreeks("iv_bps must be non-negative"));
                    }
                    normalized.push(UpstoxNormalizedRecord::OptionGreeksSnapshot {
                        instrument_key: key,
                        instrument_id,
                        feed_generation: frame.feed_generation,
                        sequence: frame.sequence,
                        source_time_ms: frame.frame_time_ms,
                        ltpc: greeks.ltpc.clone(),
                        delta_e6: greeks.delta_e6,
                        gamma_e6: greeks.gamma_e6,
                        theta_e6: greeks.theta_e6,
                        vega_e6: greeks.vega_e6,
                        iv_bps: greeks.iv_bps,
                    });
                }
                UpstoxFeedEntry::Full(depth) | UpstoxFeedEntry::FullD30(depth) => {
                    let mode = entry.mode();
                    let max_depth = mode.max_depth_levels().expect("depth mode");
                    validate_ltpc(&depth.ltpc, frame.frame_time_ms)?;
                    if depth.total_buy_qty < 0 || depth.total_sell_qty < 0 {
                        return Err(UpstoxV3Error::InvalidDepthSummary(
                            "total_buy_qty/total_sell_qty must be non-negative",
                        ));
                    }
                    if depth.atp_paise.is_some_and(|v| v <= 0) {
                        return Err(UpstoxV3Error::InvalidDepthSummary(
                            "atp_paise must be positive",
                        ));
                    }
                    if depth.volume_traded_today.is_some_and(|v| v < 0)
                        || depth.oi_shares.is_some_and(|v| v < 0)
                    {
                        return Err(UpstoxV3Error::InvalidDepthSummary(
                            "volume_traded_today/oi_shares must be non-negative",
                        ));
                    }
                    let best_bid =
                        validate_depth_side(mode, BookSide::Bid, &depth.bids, max_depth)?;
                    let best_ask =
                        validate_depth_side(mode, BookSide::Ask, &depth.asks, max_depth)?;
                    if let (Some(bid), Some(ask)) = (best_bid, best_ask) {
                        if bid >= ask {
                            return Err(UpstoxV3Error::CrossedDepthBook {
                                best_bid_paise: bid,
                                best_ask_paise: ask,
                            });
                        }
                    }
                    // Intentionally keep `last_trade: None` so LTPC snapshot fields never fabricate trades.
                    let event = SourceEvent::Snapshot(RawSnapshot {
                        stream_id: self.stream_id.clone(),
                        instrument_id,
                        source_class: self.source_class,
                        sequence: Some(frame.sequence),
                        source_time_ms: frame.frame_time_ms,
                        bids: depth.bids.clone(),
                        asks: depth.asks.clone(),
                        last_trade: None,
                    });
                    snapshots_to_push.push(event.clone());
                    normalized.push(UpstoxNormalizedRecord::DepthSnapshot {
                        mode,
                        instrument_key: key,
                        feed_generation: frame.feed_generation,
                        sequence: frame.sequence,
                        source_event: event,
                        ltp_paise: depth.ltpc.ltp_paise,
                        total_buy_qty: depth.total_buy_qty,
                        total_sell_qty: depth.total_sell_qty,
                        atp_paise: depth.atp_paise,
                        volume_traded_today: depth.volume_traded_today,
                        oi_shares: depth.oi_shares,
                    });
                }
            }
        }

        // Pre-check remaining queue capacity before committing sequence/state.
        let health = self.inner.health();
        if health.queued.saturating_add(snapshots_to_push.len()) > health.capacity {
            return Err(UpstoxV3Error::Port(PortError::QueueFull {
                capacity: health.capacity,
            }));
        }

        for event in snapshots_to_push {
            self.inner.push_event(event)?;
        }
        if generation_reset {
            self.generation_resets = self.generation_resets.saturating_add(1);
        }
        self.active_generation = Some(frame.feed_generation);
        self.last_sequence = frame.sequence;
        self.last_frame_time_ms = frame.frame_time_ms;
        Ok(normalized)
    }

    /// Ingest a raw JSON frame and emit a `PortEnvelope::Malformed` envelope if validation fails.
    /// Backpressure (`PortError::QueueFull`) is returned directly without pushing `Malformed`.
    pub fn ingest_or_record_malformed(
        &mut self,
        raw_json: &str,
        received_at_ms: SourceTimeMs,
    ) -> Result<Vec<UpstoxNormalizedRecord>, UpstoxV3Error> {
        match self.ingest_frame_json(raw_json) {
            Ok(records) => Ok(records),
            Err(err) => {
                if !matches!(err, UpstoxV3Error::Port(PortError::QueueFull { .. })) {
                    let _ = self.inner.push_envelope(PortEnvelope::Malformed {
                        instrument_id: None,
                        reason: err.to_string(),
                        received_at_ms,
                    });
                }
                Err(err)
            }
        }
    }
}

impl MarketDataPort for UpstoxV3FixtureAdapter {
    fn identity(&self) -> &ProviderIdentity {
        self.inner.identity()
    }

    fn connection_state(&self) -> PortConnectionState {
        self.inner.connection_state()
    }

    fn health(&self) -> PortHealth {
        self.inner.health()
    }

    fn connect(&mut self) -> Result<(), PortError> {
        self.inner.connect()
    }

    fn disconnect(&mut self, reason: &str) -> Result<(), PortError> {
        self.inner.disconnect(reason)
    }

    fn subscribe(&mut self, instrument_id: InstrumentId) -> Result<(), PortError> {
        self.inner.subscribe(instrument_id)
    }

    fn unsubscribe(&mut self, instrument_id: &InstrumentId) -> bool {
        self.inner.unsubscribe(instrument_id)
    }

    fn subscriptions(&self) -> Vec<InstrumentId> {
        self.inner.subscriptions()
    }

    fn poll_envelope(&mut self) -> Option<PortEnvelope> {
        self.inner.poll_envelope()
    }
}

// ============================================================================
// PT-02 / K-017: Stage 2 live-feed foundation (pure-Rust, read-only, zero network)
// ============================================================================

/// Official Upstox V3 authorize endpoint (exact match required).
pub const UPSTOX_V3_AUTHORIZE_URI: &str =
    "https://api.upstox.com/v3/feed/market-data-feed/authorize";

/// Official WSS redirect path (without subdomain, optional port, or query).
pub const UPSTOX_V3_WSS_PATH: &str = "/market-data-feeder/v3/upstox-developer-api/feeds";

/// Official Upstox V3 per-mode subscription caps (solo = only that mode active).
pub const UPSTOX_V3_MAX_LTPC: usize = 5000;
pub const UPSTOX_V3_MAX_FULL: usize = 2000;
pub const UPSTOX_V3_MAX_FULL_D30: usize = 50;
pub const UPSTOX_V3_MAX_OPTION_GREEKS: usize = 3000;

/// Mixed-mode (combined) caps when more than one mode is active simultaneously.
pub const UPSTOX_V3_MIXED_LTPC: usize = 2000;
pub const UPSTOX_V3_MIXED_FULL: usize = 1500;
pub const UPSTOX_V3_MIXED_FULL_D30: usize = 25;
pub const UPSTOX_V3_MIXED_OPTION_GREEKS: usize = 2000;

/// Default queue capacity for a read-only Upstox V3 session.
pub const UPSTOX_V3_DEFAULT_QUEUE_CAPACITY: usize = 256;

/// Read-only configuration for an Upstox V3 market-data session.
///
/// All URIs are validated at construction. No network, credentials, or
/// broker order routes are represented on this type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstoxV3ReadOnlyConfig {
    pub provider_id: String,
    pub authorize_uri: String,
    pub wss_redirect_uri: String,
    pub queue_capacity: usize,
    pub max_reconnect_ms: u64,
    pub heartbeat_timeout_ms: u64,
    pub book_freshness_ms: u64,
}

impl UpstoxV3ReadOnlyConfig {
    /// Construct a config with fail-closed URI validation.
    pub fn new(
        provider_id: &str,
        authorize_uri: &str,
        wss_redirect_uri: &str,
        queue_capacity: usize,
    ) -> Result<Self, UpstoxV3Error> {
        validate_authorize_uri(authorize_uri)?;
        validate_wss_redirect_uri(wss_redirect_uri)?;
        if provider_id.is_empty() || provider_id.len() > 64 {
            return Err(UpstoxV3Error::InvalidProviderId(provider_id.to_owned()));
        }
        if queue_capacity == 0 || queue_capacity > UPSTOX_V3_DEFAULT_QUEUE_CAPACITY {
            return Err(UpstoxV3Error::InvalidQueueCapacity {
                capacity: queue_capacity,
                limit: UPSTOX_V3_DEFAULT_QUEUE_CAPACITY,
            });
        }
        Ok(Self {
            provider_id: provider_id.to_owned(),
            authorize_uri: authorize_uri.to_owned(),
            wss_redirect_uri: wss_redirect_uri.to_owned(),
            queue_capacity,
            max_reconnect_ms: 30_000,
            heartbeat_timeout_ms: 15_000,
            book_freshness_ms: 500,
        })
    }

    /// Re-validate all URIs on an existing config.
    pub fn validate(&self) -> Result<(), UpstoxV3Error> {
        validate_authorize_uri(&self.authorize_uri)?;
        validate_wss_redirect_uri(&self.wss_redirect_uri)?;
        Ok(())
    }
}

/// Validate the authorize URI against the exact official endpoint.
pub fn validate_authorize_uri(uri: &str) -> Result<(), UpstoxV3Error> {
    if uri != UPSTOX_V3_AUTHORIZE_URI {
        return Err(UpstoxV3Error::InvalidAuthorizeUri {
            expected: UPSTOX_V3_AUTHORIZE_URI.to_owned(),
            got: uri.to_owned(),
        });
    }
    Ok(())
}

/// Validate the WSS redirect URI against the official pattern:
/// `wss://<single-sub>.upstox.com(:443)?/market-data-feeder/v3/upstox-developer-api/feeds`
/// with only `requestId` and `code` query params, no fragment, no whitespace,
/// no extra path segments.
pub fn validate_wss_redirect_uri(uri: &str) -> Result<(), UpstoxV3Error> {
    if uri.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    }
    if uri.contains('#') {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    }
    let rest = uri
        .strip_prefix("wss://")
        .ok_or_else(|| UpstoxV3Error::InvalidWssUri(uri.to_owned()))?;
    let (host_part, rest) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (hostname, _port) = match host_part.rsplit_once(':') {
        Some((h, p)) if p == "443" => (h, Some(443)),
        _ => (host_part, None),
    };
    let host_parts: Vec<&str> = hostname.split('.').collect();
    if host_parts.len() != 3 || host_parts[1] != "upstox" || host_parts[2] != "com" {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    }
    let sub = host_parts[0];
    if sub.is_empty() || !sub.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    }
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    if path != UPSTOX_V3_WSS_PATH {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    }
    let Some(q) = query else {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    };
    if q.is_empty() {
        return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
    }
    let mut seen_request_id = false;
    let mut seen_code = false;
    for pair in q.split('&') {
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned())),
        };
        if value.is_empty() {
            return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
        }
        match key {
            "requestId" => {
                if seen_request_id {
                    return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
                }
                seen_request_id = true;
            }
            "code" => {
                if seen_code {
                    return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned()));
                }
                seen_code = true;
            }
            _ => return Err(UpstoxV3Error::InvalidWssUri(uri.to_owned())),
        }
    }
    Ok(())
}

/// Per-mode subscription cap lookup.
/// `combined` is true when more than one mode has active subscriptions.
pub const fn upstox_v3_mode_cap(mode: UpstoxV3Mode, combined: bool) -> usize {
    if combined {
        match mode {
            UpstoxV3Mode::Ltpc => UPSTOX_V3_MIXED_LTPC,
            UpstoxV3Mode::Full => UPSTOX_V3_MIXED_FULL,
            UpstoxV3Mode::FullD30 => UPSTOX_V3_MIXED_FULL_D30,
            UpstoxV3Mode::OptionGreeks => UPSTOX_V3_MIXED_OPTION_GREEKS,
        }
    } else {
        match mode {
            UpstoxV3Mode::Ltpc => UPSTOX_V3_MAX_LTPC,
            UpstoxV3Mode::Full => UPSTOX_V3_MAX_FULL,
            UpstoxV3Mode::FullD30 => UPSTOX_V3_MAX_FULL_D30,
            UpstoxV3Mode::OptionGreeks => UPSTOX_V3_MAX_OPTION_GREEKS,
        }
    }
}

/// Provenance metadata for every subscription change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubscriptionProvenance {
    /// Always `"upstox-v3-read-only"`.
    pub source: String,
    /// Always `true` — SIMULATION_ONLY, no live market data.
    pub simulated: bool,
    /// Last mutation time on the session's monotonic clock.
    pub last_updated_ms: SourceTimeMs,
    /// Total successful subscriptions across all modes.
    pub total_subscriptions: u64,
    /// Total rejected subscription attempts across all modes.
    pub total_rejections: u64,
}

impl Default for SubscriptionProvenance {
    fn default() -> Self {
        Self {
            source: "upstox-v3-read-only".to_owned(),
            simulated: true,
            last_updated_ms: 0,
            total_subscriptions: 0,
            total_rejections: 0,
        }
    }
}

/// Enforces official Upstox V3 per-mode subscription caps with provenance
/// metadata. Read-only: no order routes, no live feeds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstoxV3SubscriptionManager {
    mode_caps: std::collections::BTreeMap<UpstoxV3Mode, usize>,
    mode_counts: std::collections::BTreeMap<UpstoxV3Mode, usize>,
    subscriptions: std::collections::BTreeMap<(crate::contracts::InstrumentId, UpstoxV3Mode), ()>,
    provenance: SubscriptionProvenance,
}

impl UpstoxV3SubscriptionManager {
    pub fn new() -> Self {
        let mut mode_caps = std::collections::BTreeMap::new();
        mode_caps.insert(UpstoxV3Mode::Ltpc, UPSTOX_V3_MAX_LTPC);
        mode_caps.insert(UpstoxV3Mode::Full, UPSTOX_V3_MAX_FULL);
        mode_caps.insert(UpstoxV3Mode::FullD30, UPSTOX_V3_MAX_FULL_D30);
        mode_caps.insert(UpstoxV3Mode::OptionGreeks, UPSTOX_V3_MAX_OPTION_GREEKS);
        let mut mode_counts = std::collections::BTreeMap::new();
        mode_counts.insert(UpstoxV3Mode::Ltpc, 0);
        mode_counts.insert(UpstoxV3Mode::Full, 0);
        mode_counts.insert(UpstoxV3Mode::FullD30, 0);
        mode_counts.insert(UpstoxV3Mode::OptionGreeks, 0);
        Self {
            mode_caps,
            mode_counts,
            subscriptions: std::collections::BTreeMap::new(),
            provenance: SubscriptionProvenance::default(),
        }
    }

    /// Subscribe `instrument_id` under `mode`. Enforces per-mode caps.
    pub fn subscribe(
        &mut self,
        instrument_id: &crate::contracts::InstrumentId,
        mode: UpstoxV3Mode,
        now_ms: SourceTimeMs,
    ) -> Result<(), UpstoxV3Error> {
        let key = (instrument_id.clone(), mode);
        if self.subscriptions.contains_key(&key) {
            self.provenance.total_rejections = self.provenance.total_rejections.saturating_add(1);
            self.provenance.last_updated_ms = now_ms;
            return Err(UpstoxV3Error::DuplicateSubscription {
                instrument: instrument_id.clone(),
                mode,
            });
        }
        let other_modes_active = self.mode_counts.iter().any(|(m, c)| *m != mode && *c > 0);
        let combined = other_modes_active;
        let count = self.mode_counts.get(&mode).copied().unwrap_or(0);
        let limit = upstox_v3_mode_cap(mode, combined);
        if count >= limit {
            self.provenance.total_rejections = self.provenance.total_rejections.saturating_add(1);
            self.provenance.last_updated_ms = now_ms;
            return Err(UpstoxV3Error::SubscriptionLimitExceeded { mode, count, limit });
        }
        // Also check: if this is the first subscription in a new mode, existing modes
        // may need to tighten. Verify all existing modes still fit under combined caps.
        if count == 0 && other_modes_active {
            // New mode being added — check all existing modes fit under combined caps.
            for (m, c) in &self.mode_counts {
                if *m == mode { continue; }
                if *c > 0 {
                    let mixed_limit = upstox_v3_mode_cap(*m, true);
                    if *c > mixed_limit {
                        self.provenance.total_rejections = self.provenance.total_rejections.saturating_add(1);
                        self.provenance.last_updated_ms = now_ms;
                        return Err(UpstoxV3Error::SubscriptionLimitExceeded { mode: *m, count: *c, limit: mixed_limit });
                    }
                }
            }
        }
        self.subscriptions.insert(key, ());
        *self.mode_counts.get_mut(&mode).unwrap() = count + 1;
        self.provenance.total_subscriptions = self.provenance.total_subscriptions.saturating_add(1);
        self.provenance.last_updated_ms = now_ms;
        Ok(())
    }

    /// Unsubscribe `instrument_id` from `mode`. Returns `false` if not subscribed.
    pub fn unsubscribe(
        &mut self,
        instrument_id: &crate::contracts::InstrumentId,
        mode: UpstoxV3Mode,
        now_ms: SourceTimeMs,
    ) -> bool {
        let key = (instrument_id.clone(), mode);
        if self.subscriptions.remove(&key).is_some() {
            *self.mode_counts.get_mut(&mode).unwrap() -= 1;
            self.provenance.last_updated_ms = now_ms;
            true
        } else {
            false
        }
    }

    /// Atomically change `instrument_id` from its current mode to `new_mode`.
    /// If already subscribed in `new_mode`, returns `DuplicateSubscription`.
    /// Otherwise unsubscribes from any existing mode (if any), checks the cap
    /// for `new_mode`, and subscribes. All-or-nothing: on cap breach no state
    /// changes and `SubscriptionLimitExceeded` is returned.
    pub fn change_mode(
        &mut self,
        instrument_id: &crate::contracts::InstrumentId,
        new_mode: UpstoxV3Mode,
        now_ms: SourceTimeMs,
    ) -> Result<(), UpstoxV3Error> {
        let new_key = (instrument_id.clone(), new_mode);
        if self.subscriptions.contains_key(&new_key) {
            self.provenance.total_rejections = self.provenance.total_rejections.saturating_add(1);
            self.provenance.last_updated_ms = now_ms;
            return Err(UpstoxV3Error::DuplicateSubscription {
                instrument: instrument_id.clone(),
                mode: new_mode,
            });
        }
        // Collect ALL existing subscriptions for this instrument (deterministic).
        let old_modes: Vec<UpstoxV3Mode> = self
            .subscriptions
            .keys()
            .filter_map(|(id, mode)| {
                if id == instrument_id {
                    Some(*mode)
                } else {
                    None
                }
            })
            .collect();
        // Pre-check cap for the new mode BEFORE mutating state.
        // Determine if combined mode is needed (other modes active besides old modes of this instrument).
        let old_modes_set: std::collections::BTreeSet<UpstoxV3Mode> = old_modes.iter().copied().collect();
        let other_modes_active = self.mode_counts.iter().any(|(m, c)| {
            *c > 0 && !old_modes_set.contains(m) && *m != new_mode
        });
        // After adding new_mode, combined if any other mode (besides old modes being removed) is active.
        let combined_after = other_modes_active || (old_modes_set.len() > 1);
        let count = self.mode_counts.get(&new_mode).copied().unwrap_or(0);
        // Adjust count: subtract old mode counts if new_mode was already counted in old modes.
        let effective_count = if old_modes_set.contains(&new_mode) {
            count.saturating_sub(1)
        } else {
            count
        };
        let limit = upstox_v3_mode_cap(new_mode, combined_after);
        if effective_count >= limit {
            self.provenance.total_rejections = self.provenance.total_rejections.saturating_add(1);
            self.provenance.last_updated_ms = now_ms;
            return Err(UpstoxV3Error::SubscriptionLimitExceeded {
                mode: new_mode,
                count: effective_count,
                limit,
            });
        }
        // Also verify all remaining modes fit under combined caps after mutation.
        if combined_after {
            for (m, c) in &self.mode_counts {
                if old_modes_set.contains(m) && *m != new_mode { continue; }
                let adjusted = if *m == new_mode { effective_count + 1 } else { *c };
                let mixed_limit = upstox_v3_mode_cap(*m, true);
                if adjusted > mixed_limit {
                    self.provenance.total_rejections = self.provenance.total_rejections.saturating_add(1);
                    self.provenance.last_updated_ms = now_ms;
                    return Err(UpstoxV3Error::SubscriptionLimitExceeded {
                        mode: *m,
                        count: adjusted,
                        limit: mixed_limit,
                    });
                }
            }
        }
        // Remove all old subscriptions for this instrument.
        for old in &old_modes {
            let old_key = (instrument_id.clone(), *old);
            self.subscriptions.remove(&old_key);
            *self.mode_counts.get_mut(old).unwrap() -= 1;
        }
        // Insert new subscription.
        self.subscriptions.insert(new_key, ());
        *self.mode_counts.get_mut(&new_mode).unwrap() = count + 1;
        self.provenance.total_subscriptions = self.provenance.total_subscriptions.saturating_add(1);
        self.provenance.last_updated_ms = now_ms;
        Ok(())
    }

    /// Current subscription count for `mode`.
    pub fn mode_count(&self, mode: UpstoxV3Mode) -> usize {
        self.mode_counts.get(&mode).copied().unwrap_or(0)
    }

    /// Cap for `mode`.
    pub fn mode_cap(&self, mode: UpstoxV3Mode) -> usize {
        let other_active = self.mode_counts.iter().any(|(m, c)| *m != mode && *c > 0);
        upstox_v3_mode_cap(mode, other_active)
    }

    /// All subscribed instrument IDs for `mode`.
    pub fn instruments_for_mode(&self, mode: UpstoxV3Mode) -> Vec<crate::contracts::InstrumentId> {
        self.subscriptions
            .keys()
            .filter(|(_, m)| *m == mode)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Total subscriptions across all modes.
    pub fn total_subscribed(&self) -> usize {
        self.subscriptions.len()
    }

    /// Read-only provenance metadata.
    pub fn provenance(&self) -> &SubscriptionProvenance {
        &self.provenance
    }
}

/// Session status observed by the Upstox V3 market session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstoxV3SessionStatus {
    Stopped,
    Authorizing,
    Streaming,
    Stale,
    Drifted,
    Future,
    NeedsOperator,
}

/// Market session state with future/stale/drift/monotonic timestamp guards.
///
/// All timestamps are on the session's monotonic clock (`SourceTimeMs`).
/// Read-only provenance: no trading authority is implied.
pub struct UpstoxV3MarketSessionState {
    status: UpstoxV3SessionStatus,
    generation: u64,
    last_good_tick_ms: Option<SourceTimeMs>,
    last_now_ms: Option<SourceTimeMs>,
    max_drift_ms: u64,
    max_staleness_ms: u64,
    future_tolerance_ms: u64,
}

impl UpstoxV3MarketSessionState {
    pub fn new(generation: u64) -> Self {
        Self {
            status: UpstoxV3SessionStatus::Stopped,
            generation,
            last_good_tick_ms: None,
            last_now_ms: None,
            max_drift_ms: 5_000,
            max_staleness_ms: 30_000,
            future_tolerance_ms: 100,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn status(&self) -> UpstoxV3SessionStatus {
        self.status
    }

    pub fn last_good_tick_ms(&self) -> Option<SourceTimeMs> {
        self.last_good_tick_ms
    }

    /// Observe a market tick. Enforces future, stale, drift, and monotonic
    /// guards. Returns `Ok` only when the tick is accepted and state advances.
    pub fn observe_tick(
        &mut self,
        tick_ms: SourceTimeMs,
        now_ms: SourceTimeMs,
    ) -> Result<(), UpstoxV3Error> {
        // NeedsOperator is a locked state: ticks cannot recover without reset.
        if self.status == UpstoxV3SessionStatus::NeedsOperator {
            self.status = UpstoxV3SessionStatus::NeedsOperator;
            return Err(UpstoxV3Error::NeedsOperatorLocked {
                tick: tick_ms,
                last_good: self.last_good_tick_ms.unwrap_or(tick_ms),
            });
        }
        // Future guard: tick must not exceed now + tolerance.
        let future_limit = now_ms.saturating_add(self.future_tolerance_ms);
        if tick_ms > future_limit {
            self.status = UpstoxV3SessionStatus::Future;
            return Err(UpstoxV3Error::FutureTimestamp {
                tick: tick_ms,
                now: now_ms,
                future_tolerance_ms: self.future_tolerance_ms,
            });
        }
        // Monotonic now_ms guard: clock must not regress.
        if let Some(last_now) = self.last_now_ms {
            if now_ms < last_now {
                self.status = UpstoxV3SessionStatus::Drifted;
                return Err(UpstoxV3Error::SessionTimestampRegression {
                    last: last_now,
                    got: now_ms,
                });
            }
        }
        // Stale guard: tick too old relative to now.
        if now_ms.saturating_sub(tick_ms) > self.max_staleness_ms {
            self.status = UpstoxV3SessionStatus::Stale;
            return Err(UpstoxV3Error::StaleTimestamp {
                tick: tick_ms,
                last_good: now_ms,
                max_staleness_ms: self.max_staleness_ms,
            });
        }
        // Drift guard: tick too far from now.
        if tick_ms.abs_diff(now_ms) > self.max_drift_ms {
            self.status = UpstoxV3SessionStatus::Drifted;
            return Err(UpstoxV3Error::TimestampDrift {
                tick: tick_ms,
                last_good: now_ms,
                max_drift_ms: self.max_drift_ms,
            });
        }
        // Monotonic tick guard: tick must not regress relative to last good.
        if let Some(last) = self.last_good_tick_ms {
            if tick_ms < last {
                self.status = UpstoxV3SessionStatus::Drifted;
                return Err(UpstoxV3Error::SessionTimestampRegression { last, got: tick_ms });
            }
        }
        self.last_good_tick_ms = Some(tick_ms);
        self.last_now_ms = Some(now_ms);
        self.status = UpstoxV3SessionStatus::Streaming;
        Ok(())
    }

    /// Mark the session as authorizing (generation advanced by caller).
    pub fn begin_authorization(&mut self, generation: u64) {
        if generation <= self.generation {
            return; // generation must advance monotonically
        }
        // NeedsOperator is a locked state: authorization does NOT clear it.
        if self.status == UpstoxV3SessionStatus::NeedsOperator {
            return; // operator must explicitly authorize recovery
        }
        self.generation = generation;
        self.status = UpstoxV3SessionStatus::Authorizing;
    }

    /// Mark the session as requiring operator intervention.
    pub fn require_operator(&mut self) {
        self.status = UpstoxV3SessionStatus::NeedsOperator;
    }

    /// Reset session state after a successful reconnect.
    pub fn reset_after_reconnect(&mut self, generation: u64, now_ms: SourceTimeMs) {
        if generation <= self.generation {
            return; // generation must advance monotonically
        }
        // Reject now_ms regression without mutating state.
        if let Some(last_now) = self.last_now_ms {
            if now_ms < last_now {
                return; // now_ms must not regress
            }
        }
        // NeedsOperator is a locked state: reconnect does NOT clear it.
        if self.status == UpstoxV3SessionStatus::NeedsOperator {
            return; // operator must explicitly authorize recovery
        }
        self.generation = generation;
        // Do NOT overwrite last_good_tick_ms with now_ms: keep the real
        // last good tick so valid ticks within max_drift_ms are accepted.
        self.last_now_ms = Some(now_ms);
        self.status = UpstoxV3SessionStatus::Streaming;
    }
}

/// Exponential reconnect backoff with a hard cap. Pure-Rust, no timers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstoxV3ReconnectBackoff {
    base_ms: u64,
    max_ms: u64,
    attempt: usize,
    max_attempts: usize,
}

impl Default for UpstoxV3ReconnectBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl UpstoxV3ReconnectBackoff {
    pub fn new() -> Self {
        Self {
            base_ms: 1_000,
            max_ms: 30_000,
            attempt: 0,
            max_attempts: 8,
        }
    }

    /// Returns the delay in ms before the next reconnect attempt, advancing
    /// the attempt counter. Returns `None` when attempts are exhausted.
    pub fn next_delay_ms(&mut self) -> Option<u64> {
        if self.attempt >= self.max_attempts {
            return None;
        }
        let delay = (self.base_ms as u128)
            .saturating_mul(2u128.saturating_pow(self.attempt as u32))
            .min(self.max_ms as u128) as u64;
        self.attempt = self.attempt.saturating_add(1);
        Some(delay)
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    pub fn attempts(&self) -> usize {
        self.attempt
    }

    pub fn exhausted(&self) -> bool {
        self.attempt >= self.max_attempts
    }
}
