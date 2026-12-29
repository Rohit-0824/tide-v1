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
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    #[error("port error: {0}")]
    Port(#[from] PortError),
}

fn validate_ltpc(ltpc: &UpstoxLtpcPayload, frame_time_ms: SourceTimeMs) -> Result<(), UpstoxV3Error> {
    if ltpc.ltp_paise <= 0 {
        return Err(UpstoxV3Error::InvalidLtpc("ltp_paise must be positive"));
    }
    if ltpc.cp_paise <= 0 {
        return Err(UpstoxV3Error::InvalidLtpc("cp_paise must be positive"));
    }
    if ltpc.ltq_shares < 0 {
        return Err(UpstoxV3Error::InvalidLtpc("ltq_shares must be non-negative"));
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
        let stream_id =
            StreamId::new(stream_id).map_err(|e| UpstoxV3Error::Port(PortError::Normalization(e)))?;
        let inner = FixtureMarketDataAdapter::new(UPSTOX_V3_PROVIDER_ID, source_class, queue_capacity)?;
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
