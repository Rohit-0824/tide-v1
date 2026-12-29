use crate::book::{BookError, BoundedOrderBook};
use crate::instrument::{InstrumentError, InstrumentMetadata, InstrumentRegistry};
pub use core_types::{Price, Qty};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use thiserror::Error;

/// Hard ceiling for any configured mark age (60 seconds, frozen).
pub const HARD_MAX_MARK_AGE_MS: u64 = 60_000;
/// Default configured mark age when a caller does not choose one.
pub const DEFAULT_MAX_MARK_AGE_MS: u64 = 10_000;
/// Maximum distinct instruments tracked by one `Normalizer` (frozen).
pub const MAX_INSTRUMENTS: usize = 64;
/// Maximum retained depth levels per side (frozen).
pub const MAX_DEPTH_LEVELS_PER_SIDE: usize = 10;
/// Maximum total `(stream_id, instrument_id)` state keys held by one
/// `Normalizer`. Distinct instruments are already capped at
/// `MAX_INSTRUMENTS`; this bounds the total key count so many stream
/// ids for one instrument cannot grow state without bound.
pub const MAX_STREAMS: usize = 512;
/// Maximum raw levels accepted per side in one snapshot/delta input.
/// Inputs above this are rejected by a length pre-scan before any
/// duplicate scan or metadata loop. Generous versus the retained
/// `MAX_DEPTH_LEVELS_PER_SIDE` depth and the feed record bound.
pub const MAX_INPUT_LEVELS_PER_SIDE: usize = 1024;

/// Deterministic milliseconds on the risk/simulation clock at the risk
/// boundary. Always caller-supplied; this crate never reads a wall clock.
pub type RiskTimeMs = u64;
/// Milliseconds exactly as reported by the source, preserved verbatim on
/// every event and mark. Never rewritten to `risk_now_ms`, never renewed.
pub type SourceTimeMs = u64;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MarketDataError {
    #[error("invalid identifier: {0}")]
    InvalidIdentifier(&'static str),
    #[error("unknown source provenance never yields values")]
    UnknownSource,
    #[error("future source time: source_time_ms={source_time_ms} risk_now_ms={risk_now_ms}")]
    FutureSourceTime {
        source_time_ms: SourceTimeMs,
        risk_now_ms: RiskTimeMs,
    },
    #[error("stale source time: age_ms={age_ms} max_mark_age_ms={max_mark_age_ms}")]
    StaleSourceTime { age_ms: u64, max_mark_age_ms: u64 },
    #[error("non-positive price (paise): {price_paise}")]
    NonPositivePrice { price_paise: i64 },
    #[error("negative quantity (shares): {qty_shares}")]
    NegativeQuantity { qty_shares: i64 },
    #[error("non-positive trade quantity (shares): {qty_shares}")]
    NonPositiveTradeQuantity { qty_shares: i64 },
    #[error("duplicate price level on side {side:?} (paise): {price_paise}")]
    DuplicatePriceLevel { side: BookSide, price_paise: i64 },
    #[error("instrument limit exceeded: limit={limit}")]
    InstrumentLimitExceeded { limit: usize },
    #[error(
        "snapshot required before delta/trade for stream={stream_id} instrument={instrument_id}"
    )]
    MissingSnapshot {
        stream_id: String,
        instrument_id: String,
    },
    #[error("stream invalidated by gap for stream={stream_id} instrument={instrument_id}; validated snapshot required")]
    InvalidatedByGap {
        stream_id: String,
        instrument_id: String,
    },
    #[error("stream invalidated by reset for stream={stream_id} instrument={instrument_id}; validated snapshot required")]
    InvalidatedByReset {
        stream_id: String,
        instrument_id: String,
    },
    #[error("unsequenced event on sequenced stream={stream_id} instrument={instrument_id}")]
    UnsequencedOnSequencedStream {
        stream_id: String,
        instrument_id: String,
    },
    #[error("sequenced delta/trade without snapshot baseline for stream={stream_id} instrument={instrument_id}")]
    MissingSequenceBaseline {
        stream_id: String,
        instrument_id: String,
    },
    #[error("sequence gap: expected={expected} got={got}")]
    SequenceGap { expected: u64, got: u64 },
    #[error("duplicate or late sequence: expected={expected} got={got}")]
    SequenceDuplicateOrLate { expected: u64, got: u64 },
    #[error("sequence overflow at u64::MAX")]
    SequenceOverflow,
    #[error("invalid configured max_mark_age_ms: {0} (must be 1..=60000)")]
    InvalidMaxMarkAge(u64),
    #[error("instrument metadata: {0}")]
    InstrumentMetadata(#[from] InstrumentError),
    #[error("unregistered instrument: {instrument_id}")]
    UnregisteredInstrument { instrument_id: String },
    #[error(
        "source class mismatch for stream={stream_id} instrument={instrument_id}: expected={expected:?} got={got:?}"
    )]
    SourceClassMismatch {
        stream_id: String,
        instrument_id: String,
        expected: SourceClass,
        got: SourceClass,
    },
    #[error("source time regression: previous_ms={previous_ms} got_ms={got_ms}")]
    SourceTimeRegression {
        previous_ms: SourceTimeMs,
        got_ms: SourceTimeMs,
    },
    #[error("crossed book: best_bid_paise={best_bid_paise} best_ask_paise={best_ask_paise}")]
    CrossedBook {
        best_bid_paise: i64,
        best_ask_paise: i64,
    },
    #[error("book capacity overflow")]
    BookCapacityOverflow,
    #[error("invalid book quantity: price_paise={price_paise} qty_shares={qty_shares}")]
    InvalidBookQuantity { price_paise: i64, qty_shares: i64 },
    #[error("duplicate price level on side {side:?} (paise): {price_paise}")]
    BookDuplicatePriceLevel { side: BookSide, price_paise: i64 },
    #[error("empty book")]
    EmptyBook,
    #[error("input too large on side {side:?}: count={count} limit={limit}")]
    InputTooLarge {
        side: BookSide,
        count: usize,
        limit: usize,
    },
    #[error("stream limit exceeded: limit={limit}")]
    StreamLimitExceeded { limit: usize },
    #[error("feed apply limit exceeded: limit={limit}")]
    FeedApplyLimitExceeded { limit: usize },
}

fn valid_id(value: &str, what: &'static str) -> Result<(), MarketDataError> {
    if value.is_empty() || value.len() > 128 {
        return Err(MarketDataError::InvalidIdentifier(what));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct InstrumentId(String);

impl InstrumentId {
    pub fn new(value: &str) -> Result<Self, MarketDataError> {
        valid_id(value, "instrument_id")?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for InstrumentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for InstrumentId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(&value).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct StreamId(String);

impl StreamId {
    pub fn new(value: &str) -> Result<Self, MarketDataError> {
        valid_id(value, "stream_id")?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for StreamId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(&value).map_err(serde::de::Error::custom)
    }
}

/// Provenance class. Exactly three variants; there is no live variant.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SourceClass {
    Synthetic,
    HistoricalLocal,
    UnknownSource,
}

impl SourceClass {
    /// Only `Synthetic` and `HistoricalLocal` may ever yield values.
    pub fn may_yield_values(self) -> bool {
        matches!(self, Self::Synthetic | Self::HistoricalLocal)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BookSide {
    Bid,
    Ask,
}

/// Raw level as received from a source: paise/share integers not yet
/// checked. Normalization converts to `DepthLevel` with checked types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceLevelInput {
    pub price_paise: i64,
    pub qty_shares: i64,
}

/// Normalized level. Invariant after normalization: `qty > 0`
/// (an absolute-zero quantity removes the level and is never retained).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepthLevel {
    pub price: Price,
    pub qty: Qty,
}

/// Last-trade payload carried inside a raw snapshot (no separate sequence;
/// the snapshot sequence is the book baseline).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLastTrade {
    pub price_paise: i64,
    pub qty_shares: i64,
}

/// Normalized last trade stored on a usable mark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastTrade {
    pub price: Price,
    pub qty: Qty,
    pub source_time_ms: SourceTimeMs,
    pub sequence: Option<u64>,
}

/// Full-book replacement. The only event that can restore an instrument
/// after reset/gap, and only when fully validated (see `Normalizer`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSnapshot {
    pub stream_id: StreamId,
    pub instrument_id: InstrumentId,
    pub source_class: SourceClass,
    pub sequence: Option<u64>,
    pub source_time_ms: SourceTimeMs,
    pub bids: Vec<PriceLevelInput>,
    pub asks: Vec<PriceLevelInput>,
    pub last_trade: Option<RawLastTrade>,
}

/// Incremental book change. Level quantity is absolute: `> 0` upserts,
/// `== 0` removes the level at that price, `< 0` rejects the whole event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawDelta {
    pub stream_id: StreamId,
    pub instrument_id: InstrumentId,
    pub source_class: SourceClass,
    pub sequence: Option<u64>,
    pub source_time_ms: SourceTimeMs,
    pub bids: Vec<PriceLevelInput>,
    pub asks: Vec<PriceLevelInput>,
}

/// A single trade print. Quantity must be `> 0` (zero is not a trade).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTrade {
    pub stream_id: StreamId,
    pub instrument_id: InstrumentId,
    pub source_class: SourceClass,
    pub sequence: Option<u64>,
    pub source_time_ms: SourceTimeMs,
    pub price_paise: i64,
    pub qty_shares: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceEvent {
    Snapshot(RawSnapshot),
    Delta(RawDelta),
    Trade(RawTrade),
}

impl SourceEvent {
    pub fn stream_id(&self) -> &StreamId {
        match self {
            Self::Snapshot(e) => &e.stream_id,
            Self::Delta(e) => &e.stream_id,
            Self::Trade(e) => &e.stream_id,
        }
    }

    pub fn instrument_id(&self) -> &InstrumentId {
        match self {
            Self::Snapshot(e) => &e.instrument_id,
            Self::Delta(e) => &e.instrument_id,
            Self::Trade(e) => &e.instrument_id,
        }
    }

    pub fn source_class(&self) -> SourceClass {
        match self {
            Self::Snapshot(e) => e.source_class,
            Self::Delta(e) => e.source_class,
            Self::Trade(e) => e.source_class,
        }
    }

    pub fn sequence(&self) -> Option<u64> {
        match self {
            Self::Snapshot(e) => e.sequence,
            Self::Delta(e) => e.sequence,
            Self::Trade(e) => e.sequence,
        }
    }

    pub fn source_time_ms(&self) -> SourceTimeMs {
        match self {
            Self::Snapshot(e) => e.source_time_ms,
            Self::Delta(e) => e.source_time_ms,
            Self::Trade(e) => e.source_time_ms,
        }
    }
}

/// Immutable normalization configuration. `max_mark_age_ms` must be in
/// `1..=60_000`; the 60 s hard maximum cannot be configured away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketDataConfig {
    max_mark_age_ms: u64,
}

impl MarketDataConfig {
    pub fn new(max_mark_age_ms: u64) -> Result<Self, MarketDataError> {
        if max_mark_age_ms == 0 || max_mark_age_ms > HARD_MAX_MARK_AGE_MS {
            return Err(MarketDataError::InvalidMaxMarkAge(max_mark_age_ms));
        }
        Ok(Self { max_mark_age_ms })
    }

    pub fn max_mark_age_ms(&self) -> u64 {
        self.max_mark_age_ms
    }
}

impl Default for MarketDataConfig {
    fn default() -> Self {
        Self {
            max_mark_age_ms: DEFAULT_MAX_MARK_AGE_MS,
        }
    }
}

impl<'de> Deserialize<'de> for MarketDataConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ConfigWire {
            max_mark_age_ms: u64,
        }
        let wire = ConfigWire::deserialize(deserializer)?;
        Self::new(wire.max_mark_age_ms).map_err(serde::de::Error::custom)
    }
}

/// Freshness of an existing usable mark at a stated risk time. The usable
/// state is named `Fresh` (never "Live"); decay is computed from the
/// preserved `source_time_ms`, so freshness is never renewed by re-query.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum MarkQuality {
    Fresh,
    Stale,
    FutureSourceTime,
}

/// Observable per-(stream, instrument) sequence state (frozen view).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub enum StreamStateView {
    Missing,
    NeedsSnapshot,
    ActiveUnsequenced,
    ActiveSequenced { expected_next_seq: u64 },
    InvalidatedGap,
    InvalidatedReset,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub enum AppliedKind {
    Snapshot,
    Delta,
    Trade,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NormalizationOutcome {
    pub kind: AppliedKind,
    pub sequence: Option<u64>,
    pub usable_mark_available: bool,
}

/// The only usable-mark type. Private fields, no public constructor, no
/// `Deserialize`: values come solely from `Normalizer` inside this crate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UsableMark {
    stream_id: StreamId,
    instrument_id: InstrumentId,
    price: Price,
    bid: Option<Price>,
    ask: Option<Price>,
    bids: Vec<DepthLevel>,
    asks: Vec<DepthLevel>,
    last_trade: Option<LastTrade>,
    source_class: SourceClass,
    source_time_ms: SourceTimeMs,
    normalized_at_risk_ms: RiskTimeMs,
    sequence: Option<u64>,
    max_mark_age_ms: u64,
}

impl UsableMark {
    pub(crate) fn from_normalized(
        stream_id: StreamId,
        instrument_id: InstrumentId,
        price: Price,
        bids: Vec<DepthLevel>,
        asks: Vec<DepthLevel>,
        last_trade: Option<LastTrade>,
        source_class: SourceClass,
        source_time_ms: SourceTimeMs,
        normalized_at_risk_ms: RiskTimeMs,
        sequence: Option<u64>,
        max_mark_age_ms: u64,
    ) -> Self {
        let bid = bids.first().map(|level| level.price);
        let ask = asks.first().map(|level| level.price);
        Self {
            stream_id,
            instrument_id,
            price,
            bid,
            ask,
            bids,
            asks,
            last_trade,
            source_class,
            source_time_ms,
            normalized_at_risk_ms,
            sequence,
            max_mark_age_ms,
        }
    }

    pub fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    pub fn instrument_id(&self) -> &InstrumentId {
        &self.instrument_id
    }

    pub fn price(&self) -> Price {
        self.price
    }

    pub fn bid(&self) -> Option<Price> {
        self.bid
    }

    pub fn ask(&self) -> Option<Price> {
        self.ask
    }

    pub fn bids(&self) -> &[DepthLevel] {
        &self.bids
    }

    pub fn asks(&self) -> &[DepthLevel] {
        &self.asks
    }

    pub fn last_trade(&self) -> Option<&LastTrade> {
        self.last_trade.as_ref()
    }

    pub fn source_class(&self) -> SourceClass {
        self.source_class
    }

    pub fn source_time_ms(&self) -> SourceTimeMs {
        self.source_time_ms
    }

    pub fn normalized_at_risk_ms(&self) -> RiskTimeMs {
        self.normalized_at_risk_ms
    }

    pub fn sequence(&self) -> Option<u64> {
        self.sequence
    }

    pub fn max_mark_age_ms(&self) -> u64 {
        self.max_mark_age_ms
    }

    /// Age anchored to preserved source time; `None` if the risk clock is
    /// behind the source time.
    pub fn age_ms_at(&self, risk_now_ms: RiskTimeMs) -> Option<u64> {
        risk_now_ms.checked_sub(self.source_time_ms)
    }

    pub fn is_fresh_at(&self, risk_now_ms: RiskTimeMs) -> bool {
        self.quality_at(risk_now_ms) == MarkQuality::Fresh
    }

    pub fn quality_at(&self, risk_now_ms: RiskTimeMs) -> MarkQuality {
        match self.age_ms_at(risk_now_ms) {
            None => MarkQuality::FutureSourceTime,
            Some(age) if age <= self.max_mark_age_ms => MarkQuality::Fresh,
            Some(_) => MarkQuality::Stale,
        }
    }

    /// Output-only boundary copy for risk consumers (W04/W05). Callers must
    /// obtain it from a fresh mark; `timestamp_ms` equals the preserved
    /// `source_time_ms`, so both clocks must be on a commensurate epoch.
    pub(crate) fn to_risk_snapshot(&self) -> RiskMarkSnapshot {
        RiskMarkSnapshot {
            stream_id: self.stream_id.clone(),
            instrument_id: self.instrument_id.clone(),
            price: self.price,
            bid: self.bid,
            ask: self.ask,
            timestamp_ms: self.source_time_ms,
            source_time_ms: self.source_time_ms,
            normalized_at_risk_ms: self.normalized_at_risk_ms,
            source_class: self.source_class,
            quality: MarkQuality::Fresh,
            max_mark_age_ms: self.max_mark_age_ms,
        }
    }
}

/// Plain output copy at the risk boundary. Serialize-only output (no
/// `Deserialize`); produced by `Normalizer::risk_snapshot_at` for fresh
/// marks only, so `quality` is always `Fresh` on values this crate emits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RiskMarkSnapshot {
    stream_id: StreamId,
    instrument_id: InstrumentId,
    price: Price,
    bid: Option<Price>,
    ask: Option<Price>,
    timestamp_ms: RiskTimeMs,
    source_time_ms: SourceTimeMs,
    normalized_at_risk_ms: RiskTimeMs,
    source_class: SourceClass,
    quality: MarkQuality,
    max_mark_age_ms: u64,
}

impl RiskMarkSnapshot {
    pub fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    pub fn instrument_id(&self) -> &InstrumentId {
        &self.instrument_id
    }

    pub fn instrument_id_str(&self) -> &str {
        self.instrument_id.as_str()
    }

    pub fn price(&self) -> Price {
        self.price
    }

    pub fn bid(&self) -> Option<Price> {
        self.bid
    }

    pub fn ask(&self) -> Option<Price> {
        self.ask
    }

    pub fn timestamp_ms(&self) -> RiskTimeMs {
        self.timestamp_ms
    }

    pub fn source_time_ms(&self) -> SourceTimeMs {
        self.source_time_ms
    }

    pub fn normalized_at_risk_ms(&self) -> RiskTimeMs {
        self.normalized_at_risk_ms
    }

    pub fn source_class(&self) -> SourceClass {
        self.source_class
    }

    pub fn quality(&self) -> MarkQuality {
        self.quality
    }

    /// Issuer-side configured freshness bound carried from the
    /// originating `UsableMark` (always in `1..=HARD_MAX_MARK_AGE_MS`
    /// for values this crate emits). Risk/valuation consumers must
    /// treat this as a ceiling and use
    /// `min(caller_max, self.max_mark_age_ms())`; a caller-supplied
    /// bound may only narrow, never widen, issuer freshness policy.
    pub fn max_mark_age_ms(&self) -> u64 {
        self.max_mark_age_ms
    }
}

#[derive(Debug)]
enum StreamStateInternal {
    NeedsSnapshot,
    Active { expected_next_seq: Option<u64> },
    InvalidatedGap,
    InvalidatedReset,
}

#[derive(Debug)]
struct InternalState {
    state: StreamStateInternal,
    book: BoundedOrderBook,
    last_trade: Option<LastTrade>,
    mark: Option<UsableMark>,
    bound_source_class: Option<SourceClass>,
    book_time_ms: Option<SourceTimeMs>,
    last_source_time_ms: Option<SourceTimeMs>,
}

impl InternalState {
    fn new_needs_snapshot() -> Self {
        Self {
            state: StreamStateInternal::NeedsSnapshot,
            book: BoundedOrderBook::new(),
            last_trade: None,
            mark: None,
            bound_source_class: None,
            book_time_ms: None,
            last_source_time_ms: None,
        }
    }

    fn clear_book(&mut self) {
        self.book = BoundedOrderBook::new();
        self.last_trade = None;
        self.mark = None;
        self.book_time_ms = None;
    }

    fn invalidate_gap(&mut self) {
        self.state = StreamStateInternal::InvalidatedGap;
        self.clear_book();
    }

    fn invalidate_reset(&mut self) {
        self.state = StreamStateInternal::InvalidatedReset;
        self.clear_book();
    }
}

/// Stateful normalizer. One instance tracks at most `MAX_INSTRUMENTS`
/// distinct instruments. Sequence keys are `(stream_id, instrument_id)`.
///
/// The single authoritative book per key is `book::BoundedOrderBook`
/// (W12, integrated by W11); `UsableMark` depth vectors are output copies
/// derived from it, never a second mutable book.
///
/// Mark anchoring (no stale renewal): a mark's preserved source time is
/// the time of the event that last *changed the price source* — the last
/// book-changing snapshot/delta when the book is non-empty, otherwise the
/// last trade. A trade, an empty delta, or a no-op delta (removing an
/// absent level / re-upserting the same quantity) never advances that
/// anchor, so an unrelated or no-op event cannot make a stale quote
/// fresh. A validated snapshot always re-asserts the book at its own
/// source time and therefore re-anchors.
///
/// Exact sequence policy (frozen):
/// - A key with no state is `NeedsSnapshot`; delta/trade are rejected.
/// - A snapshot establishes the baseline: sequenced (`expected = seq + 1`,
///   checked) or unsequenced (`expected = None`).
/// - Sequenced delta/trade must equal `expected`; `>` is a gap (invalidates and
///   clears, error `SequenceGap`), `<` is duplicate/late (rejected, state
///   unchanged). Advancing past `u64::MAX` is `SequenceOverflow`, unchanged.
/// - Unsequenced events on a sequenced-active key are rejected; sequenced
///   delta/trade on an unsequenced-active key are rejected
///   (`MissingSequenceBaseline`). An unsequenced-active key accepts only
///   unsequenced delta/trade; a sequenced snapshot transitions it.
/// - After gap/reset only an accepted, fully validated snapshot restores.
/// - Validation/rejection is atomic (no partial book mutation), except the
///   gap transition itself, which clears the key as documented above.
///
/// Source identity: the first applied event binds the key's `SourceClass`;
/// later events on the same key with a different class are rejected
/// (`SourceClassMismatch`), including across gap/reset recovery.
/// Per-key source times must be non-decreasing across applied events
/// (`SourceTimeRegression`); a restarted source with a regressed clock
/// must use a new `stream_id`.
///
/// Metadata: `Normalizer::new` keeps the legacy (W01/W05) behavior with no
/// metadata gate until the first successful `register_instrument`,
/// which enables the gate; there is no usable-mark path that bypasses
/// a registry in use. `Normalizer::with_registry` requires validated
/// W04 `InstrumentMetadata` before application: the instrument must be
/// registered, the event source class must equal the metadata class, the
/// metadata window must cover both source and risk times, and every source
/// price/quantity must pass tick/circuit/lot checks. Total state is
/// bounded by `MAX_INSTRUMENTS` distinct instruments and `MAX_STREAMS`
/// `(stream, instrument)` keys; raw snapshot/delta inputs above
/// `MAX_INPUT_LEVELS_PER_SIDE` levels per side are rejected pre-scan.
#[derive(Debug)]
pub struct Normalizer {
    config: MarketDataConfig,
    streams: HashMap<(StreamId, InstrumentId), InternalState>,
    instruments: HashSet<InstrumentId>,
    registry: InstrumentRegistry,
    metadata_required: bool,
}

fn validate_levels(levels: &[PriceLevelInput], side: BookSide) -> Result<(), MarketDataError> {
    if levels.len() > MAX_INPUT_LEVELS_PER_SIDE {
        return Err(MarketDataError::InputTooLarge {
            side,
            count: levels.len(),
            limit: MAX_INPUT_LEVELS_PER_SIDE,
        });
    }
    let mut seen: HashSet<i64> = HashSet::new();
    for level in levels {
        if level.price_paise <= 0 {
            return Err(MarketDataError::NonPositivePrice {
                price_paise: level.price_paise,
            });
        }
        if level.qty_shares < 0 {
            return Err(MarketDataError::NegativeQuantity {
                qty_shares: level.qty_shares,
            });
        }
        if !seen.insert(level.price_paise) {
            return Err(MarketDataError::DuplicatePriceLevel {
                side,
                price_paise: level.price_paise,
            });
        }
    }
    Ok(())
}

fn validate_trade(price_paise: i64, qty_shares: i64) -> Result<(), MarketDataError> {
    if price_paise <= 0 {
        return Err(MarketDataError::NonPositivePrice { price_paise });
    }
    if qty_shares <= 0 {
        return Err(MarketDataError::NonPositiveTradeQuantity { qty_shares });
    }
    Ok(())
}

fn map_book_error(err: BookError) -> MarketDataError {
    match err {
        BookError::CrossedBook { best_bid, best_ask } => MarketDataError::CrossedBook {
            best_bid_paise: best_bid.0,
            best_ask_paise: best_ask.0,
        },
        BookError::DuplicatePriceLevel { side, price } => {
            MarketDataError::BookDuplicatePriceLevel {
                side,
                price_paise: price.0,
            }
        }
        BookError::CapacityOverflow => MarketDataError::BookCapacityOverflow,
        BookError::InvalidQuantity { price, qty } => MarketDataError::InvalidBookQuantity {
            price_paise: price.0,
            qty_shares: qty.0,
        },
        BookError::EmptyBook => MarketDataError::EmptyBook,
        BookError::InputTooLarge { side, count, limit } => {
            MarketDataError::InputTooLarge { side, count, limit }
        }
        BookError::InvalidPrice { price } => MarketDataError::NonPositivePrice {
            price_paise: price.0,
        },
    }
}

fn check_identity(
    state: &InternalState,
    stream_id: &StreamId,
    instrument_id: &InstrumentId,
    source_class: SourceClass,
    source_time_ms: SourceTimeMs,
) -> Result<(), MarketDataError> {
    if let Some(bound) = state.bound_source_class {
        if bound != source_class {
            return Err(MarketDataError::SourceClassMismatch {
                stream_id: stream_id.to_string(),
                instrument_id: instrument_id.to_string(),
                expected: bound,
                got: source_class,
            });
        }
    }
    if let Some(previous_ms) = state.last_source_time_ms {
        if source_time_ms < previous_ms {
            return Err(MarketDataError::SourceTimeRegression {
                previous_ms,
                got_ms: source_time_ms,
            });
        }
    }
    Ok(())
}

fn metadata_check_level(
    metadata: &InstrumentMetadata,
    level: &PriceLevelInput,
) -> Result<(), MarketDataError> {
    metadata.check_price(Price(level.price_paise))?;
    if level.qty_shares > 0 {
        metadata.check_quantity(Qty(level.qty_shares))?;
    }
    Ok(())
}

impl Normalizer {
    pub fn new(config: MarketDataConfig) -> Self {
        Self {
            config,
            streams: HashMap::new(),
            instruments: HashSet::new(),
            registry: InstrumentRegistry::new(),
            metadata_required: false,
        }
    }

    /// Validated-metadata mode: every event must first pass W04 metadata
    /// checks (registered instrument, matching source class, validity
    /// window at source and risk times, tick/circuit/lot) before any
    /// application. This is the integrated W11 path for W14/W16.
    pub fn with_registry(config: MarketDataConfig, registry: InstrumentRegistry) -> Self {
        Self {
            config,
            streams: HashMap::new(),
            instruments: HashSet::new(),
            registry,
            metadata_required: true,
        }
    }

    /// Registers validated metadata. A successful registration enables
    /// the metadata gate (`metadata_required` becomes true) even on a
    /// `Normalizer::new` instance: once a registry is in use there is
    /// no path to a usable mark that bypasses registered provenance,
    /// tick, circuit, and lot checks. A rejected registration
    /// (conflict, capacity) leaves both the registry and the mode
    /// unchanged. Legacy unchecked mode remains available only by
    /// never registering.
    pub fn register_instrument(
        &mut self,
        metadata: InstrumentMetadata,
    ) -> Result<(), InstrumentError> {
        self.registry.register(metadata)?;
        self.metadata_required = true;
        Ok(())
    }

    pub fn instrument_registry(&self) -> &InstrumentRegistry {
        &self.registry
    }

    pub fn metadata_required(&self) -> bool {
        self.metadata_required
    }

    /// The authoritative book for a key, if the key is known. Slice
    /// accessors on the returned book never allocate or leak.
    pub fn book(&self, stream_id: &str, instrument_id: &str) -> Option<&BoundedOrderBook> {
        self.streams
            .get(&(
                StreamId(stream_id.to_owned()),
                InstrumentId(instrument_id.to_owned()),
            ))
            .map(|state| &state.book)
    }

    pub fn config(&self) -> &MarketDataConfig {
        &self.config
    }

    pub fn registered_instrument_count(&self) -> usize {
        self.instruments.len()
    }

    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    fn ensure_capacity_for(&self, instrument_id: &InstrumentId) -> Result<(), MarketDataError> {
        if !self.instruments.contains(instrument_id) && self.instruments.len() >= MAX_INSTRUMENTS {
            return Err(MarketDataError::InstrumentLimitExceeded {
                limit: MAX_INSTRUMENTS,
            });
        }
        Ok(())
    }

    fn ensure_stream_capacity_for(
        &self,
        key: &(StreamId, InstrumentId),
    ) -> Result<(), MarketDataError> {
        if !self.streams.contains_key(key) && self.streams.len() >= MAX_STREAMS {
            return Err(MarketDataError::StreamLimitExceeded { limit: MAX_STREAMS });
        }
        Ok(())
    }

    fn rebuild_mark(
        state: &mut InternalState,
        max_mark_age_ms: u64,
        stream_id: &StreamId,
        instrument_id: &InstrumentId,
        source_class: SourceClass,
        risk_now_ms: RiskTimeMs,
        sequence: Option<u64>,
    ) -> bool {
        let price = state
            .book
            .mid_price()
            .or_else(|| state.last_trade.as_ref().map(|trade| trade.price));
        let anchor_ms = if state.book.best_bid().is_some() || state.book.best_ask().is_some() {
            state.book_time_ms
        } else {
            state.last_trade.as_ref().map(|trade| trade.source_time_ms)
        };
        state.mark = match (price, anchor_ms) {
            (Some(price), Some(anchor_ms)) => Some(UsableMark::from_normalized(
                stream_id.clone(),
                instrument_id.clone(),
                price,
                state.book.bids().to_vec(),
                state.book.asks().to_vec(),
                state.last_trade.clone(),
                source_class,
                anchor_ms,
                risk_now_ms,
                sequence,
                max_mark_age_ms,
            )),
            _ => None,
        };
        state
            .mark
            .as_ref()
            .is_some_and(|mark| mark.is_fresh_at(risk_now_ms))
    }

    fn sequence_gate(
        state: &mut InternalState,
        sequence: Option<u64>,
        stream_id: &StreamId,
        instrument_id: &InstrumentId,
    ) -> Result<Option<u64>, MarketDataError> {
        let missing = || MarketDataError::MissingSnapshot {
            stream_id: stream_id.to_string(),
            instrument_id: instrument_id.to_string(),
        };
        #[derive(Clone, Copy)]
        enum Gate {
            NeedsSnapshot,
            InvalidatedGap,
            InvalidatedReset,
            Active(Option<u64>),
        }
        let gate = match &state.state {
            StreamStateInternal::NeedsSnapshot => Gate::NeedsSnapshot,
            StreamStateInternal::InvalidatedGap => Gate::InvalidatedGap,
            StreamStateInternal::InvalidatedReset => Gate::InvalidatedReset,
            StreamStateInternal::Active { expected_next_seq } => Gate::Active(*expected_next_seq),
        };
        match gate {
            Gate::NeedsSnapshot => Err(missing()),
            Gate::InvalidatedGap => Err(MarketDataError::InvalidatedByGap {
                stream_id: stream_id.to_string(),
                instrument_id: instrument_id.to_string(),
            }),
            Gate::InvalidatedReset => Err(MarketDataError::InvalidatedByReset {
                stream_id: stream_id.to_string(),
                instrument_id: instrument_id.to_string(),
            }),
            Gate::Active(expected) => match (expected, sequence) {
                (Some(expected), Some(got)) if got == expected => got
                    .checked_add(1)
                    .map(Some)
                    .ok_or(MarketDataError::SequenceOverflow),
                (Some(expected), Some(got)) if got > expected => {
                    state.invalidate_gap();
                    Err(MarketDataError::SequenceGap { expected, got })
                }
                (Some(expected), Some(got)) => {
                    Err(MarketDataError::SequenceDuplicateOrLate { expected, got })
                }
                (Some(_), None) => Err(MarketDataError::UnsequencedOnSequencedStream {
                    stream_id: stream_id.to_string(),
                    instrument_id: instrument_id.to_string(),
                }),
                (None, Some(_)) => Err(MarketDataError::MissingSequenceBaseline {
                    stream_id: stream_id.to_string(),
                    instrument_id: instrument_id.to_string(),
                }),
                (None, None) => Ok(None),
            },
        }
    }

    fn metadata_gate(
        &self,
        event: &SourceEvent,
        risk_now_ms: RiskTimeMs,
    ) -> Result<(), MarketDataError> {
        if !self.metadata_required {
            return Ok(());
        }
        let metadata = self.registry.get(event.instrument_id()).ok_or_else(|| {
            MarketDataError::UnregisteredInstrument {
                instrument_id: event.instrument_id().to_string(),
            }
        })?;
        if metadata.source_class() != event.source_class() {
            return Err(MarketDataError::SourceClassMismatch {
                stream_id: event.stream_id().to_string(),
                instrument_id: event.instrument_id().to_string(),
                expected: metadata.source_class(),
                got: event.source_class(),
            });
        }
        metadata.validate_at(event.source_time_ms())?;
        metadata.validate_at(risk_now_ms)?;
        match event {
            SourceEvent::Snapshot(e) => {
                for level in e.bids.iter().chain(e.asks.iter()) {
                    metadata_check_level(metadata, level)?;
                }
                if let Some(trade) = &e.last_trade {
                    metadata.check_price(Price(trade.price_paise))?;
                    metadata.check_quantity(Qty(trade.qty_shares))?;
                }
            }
            SourceEvent::Delta(e) => {
                for level in e.bids.iter().chain(e.asks.iter()) {
                    metadata_check_level(metadata, level)?;
                }
            }
            SourceEvent::Trade(e) => {
                metadata.check_price(Price(e.price_paise))?;
                metadata.check_quantity(Qty(e.qty_shares))?;
            }
        }
        Ok(())
    }

    /// Canonical normalization entry point.
    ///
    /// Deterministic check order (all rejections leave state/book
    /// unchanged, except a detected sequence gap, which invalidates and
    /// clears): 1. `UnknownSource`, 2. future source time, 3. stale
    /// source time (age from preserved source time vs `risk_now_ms`),
    /// 4. input-size pre-scan then structural levels/trade, 5. validated
    /// metadata (in `with_registry` mode, or legacy mode once any
    /// instrument has been registered), 6. instrument capacity,
    /// 7. stream-key capacity (snapshots creating a new key),
    /// 8. per-key source identity (class binding + non-decreasing source
    /// time), 9. state/sequence gate, 10. authoritative-book application
    /// (crossed/capacity rejections are atomic and do not advance the
    /// sequence). `usable_mark_available` reports a stored mark that is
    /// fresh at `risk_now_ms`, not merely present.
    pub fn normalize(
        &mut self,
        event: SourceEvent,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        if event.source_class() == SourceClass::UnknownSource {
            return Err(MarketDataError::UnknownSource);
        }
        let source_time_ms = event.source_time_ms();
        if source_time_ms > risk_now_ms {
            return Err(MarketDataError::FutureSourceTime {
                source_time_ms,
                risk_now_ms,
            });
        }
        let age_ms = risk_now_ms - source_time_ms;
        if age_ms > self.config.max_mark_age_ms {
            return Err(MarketDataError::StaleSourceTime {
                age_ms,
                max_mark_age_ms: self.config.max_mark_age_ms,
            });
        }
        match &event {
            SourceEvent::Snapshot(e) => {
                validate_levels(&e.bids, BookSide::Bid)?;
                validate_levels(&e.asks, BookSide::Ask)?;
                if let Some(trade) = &e.last_trade {
                    validate_trade(trade.price_paise, trade.qty_shares)?;
                }
            }
            SourceEvent::Delta(e) => {
                validate_levels(&e.bids, BookSide::Bid)?;
                validate_levels(&e.asks, BookSide::Ask)?;
            }
            SourceEvent::Trade(e) => {
                validate_trade(e.price_paise, e.qty_shares)?;
            }
        }
        self.metadata_gate(&event, risk_now_ms)?;
        self.ensure_capacity_for(event.instrument_id())?;
        if let SourceEvent::Snapshot(e) = &event {
            let key = (e.stream_id.clone(), e.instrument_id.clone());
            self.ensure_stream_capacity_for(&key)?;
        }
        match event {
            SourceEvent::Snapshot(e) => self.apply_snapshot_inner(e, risk_now_ms),
            SourceEvent::Delta(e) => self.apply_delta_inner(e, risk_now_ms),
            SourceEvent::Trade(e) => self.apply_trade_inner(e, risk_now_ms),
        }
    }

    pub fn apply_snapshot(
        &mut self,
        event: RawSnapshot,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        self.normalize(SourceEvent::Snapshot(event), risk_now_ms)
    }

    pub fn apply_delta(
        &mut self,
        event: RawDelta,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        self.normalize(SourceEvent::Delta(event), risk_now_ms)
    }

    pub fn apply_trade(
        &mut self,
        event: RawTrade,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        self.normalize(SourceEvent::Trade(event), risk_now_ms)
    }

    fn apply_snapshot_inner(
        &mut self,
        event: RawSnapshot,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        let key = (event.stream_id.clone(), event.instrument_id.clone());
        if let Some(state) = self.streams.get(&key) {
            check_identity(
                state,
                &event.stream_id,
                &event.instrument_id,
                event.source_class,
                event.source_time_ms,
            )?;
            if matches!(
                state.state,
                StreamStateInternal::Active {
                    expected_next_seq: Some(_)
                }
            ) && event.sequence.is_none()
            {
                return Err(MarketDataError::UnsequencedOnSequencedStream {
                    stream_id: event.stream_id.to_string(),
                    instrument_id: event.instrument_id.to_string(),
                });
            }
        }
        let expected_next_seq = match event.sequence {
            Some(seq) => Some(
                seq.checked_add(1)
                    .ok_or(MarketDataError::SequenceOverflow)?,
            ),
            None => None,
        };
        let mut book = BoundedOrderBook::new();
        book.apply_snapshot(&event.bids, &event.asks)
            .map_err(map_book_error)?;
        let last_trade = event.last_trade.as_ref().map(|trade| LastTrade {
            price: Price(trade.price_paise),
            qty: Qty(trade.qty_shares),
            source_time_ms: event.source_time_ms,
            sequence: event.sequence,
        });
        self.instruments.insert(event.instrument_id.clone());
        let mut state = InternalState::new_needs_snapshot();
        state.state = StreamStateInternal::Active { expected_next_seq };
        state.book = book;
        state.last_trade = last_trade;
        state.bound_source_class = Some(event.source_class);
        state.book_time_ms = Some(event.source_time_ms);
        state.last_source_time_ms = Some(event.source_time_ms);
        let available = Self::rebuild_mark(
            &mut state,
            self.config.max_mark_age_ms,
            &event.stream_id,
            &event.instrument_id,
            event.source_class,
            risk_now_ms,
            event.sequence,
        );
        self.streams.insert(key, state);
        Ok(NormalizationOutcome {
            kind: AppliedKind::Snapshot,
            sequence: event.sequence,
            usable_mark_available: available,
        })
    }

    fn apply_delta_inner(
        &mut self,
        event: RawDelta,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        let key = (event.stream_id.clone(), event.instrument_id.clone());
        let max_mark_age_ms = self.config.max_mark_age_ms;
        let state = self
            .streams
            .get_mut(&key)
            .ok_or_else(|| MarketDataError::MissingSnapshot {
                stream_id: event.stream_id.to_string(),
                instrument_id: event.instrument_id.to_string(),
            })?;
        check_identity(
            state,
            &event.stream_id,
            &event.instrument_id,
            event.source_class,
            event.source_time_ms,
        )?;
        let next_expected = Self::sequence_gate(
            state,
            event.sequence,
            &event.stream_id,
            &event.instrument_id,
        )?;
        let mut candidate = state.book;
        candidate
            .apply_delta(&event.bids, &event.asks)
            .map_err(map_book_error)?;
        let changed =
            candidate.bids() != state.book.bids() || candidate.asks() != state.book.asks();
        state.book = candidate;
        if changed {
            state.book_time_ms = Some(event.source_time_ms);
        }
        state.state = StreamStateInternal::Active {
            expected_next_seq: next_expected,
        };
        state.bound_source_class = Some(event.source_class);
        state.last_source_time_ms = Some(event.source_time_ms);
        let available = Self::rebuild_mark(
            state,
            max_mark_age_ms,
            &event.stream_id,
            &event.instrument_id,
            event.source_class,
            risk_now_ms,
            event.sequence,
        );
        Ok(NormalizationOutcome {
            kind: AppliedKind::Delta,
            sequence: event.sequence,
            usable_mark_available: available,
        })
    }

    fn apply_trade_inner(
        &mut self,
        event: RawTrade,
        risk_now_ms: RiskTimeMs,
    ) -> Result<NormalizationOutcome, MarketDataError> {
        let key = (event.stream_id.clone(), event.instrument_id.clone());
        let max_mark_age_ms = self.config.max_mark_age_ms;
        let state = self
            .streams
            .get_mut(&key)
            .ok_or_else(|| MarketDataError::MissingSnapshot {
                stream_id: event.stream_id.to_string(),
                instrument_id: event.instrument_id.to_string(),
            })?;
        check_identity(
            state,
            &event.stream_id,
            &event.instrument_id,
            event.source_class,
            event.source_time_ms,
        )?;
        let next_expected = Self::sequence_gate(
            state,
            event.sequence,
            &event.stream_id,
            &event.instrument_id,
        )?;
        state.last_trade = Some(LastTrade {
            price: Price(event.price_paise),
            qty: Qty(event.qty_shares),
            source_time_ms: event.source_time_ms,
            sequence: event.sequence,
        });
        state.state = StreamStateInternal::Active {
            expected_next_seq: next_expected,
        };
        state.bound_source_class = Some(event.source_class);
        state.last_source_time_ms = Some(event.source_time_ms);
        let available = Self::rebuild_mark(
            state,
            max_mark_age_ms,
            &event.stream_id,
            &event.instrument_id,
            event.source_class,
            risk_now_ms,
            event.sequence,
        );
        Ok(NormalizationOutcome {
            kind: AppliedKind::Trade,
            sequence: event.sequence,
            usable_mark_available: available,
        })
    }

    /// Stored mark regardless of freshness (check `is_fresh_at`, or use
    /// `usable_mark_at` / `risk_snapshot_at`).
    pub fn mark(&self, stream_id: &str, instrument_id: &str) -> Option<&UsableMark> {
        self.streams
            .get(&(
                StreamId(stream_id.to_owned()),
                InstrumentId(instrument_id.to_owned()),
            ))
            .and_then(|state| state.mark.as_ref())
    }

    pub fn usable_mark_at(
        &self,
        stream_id: &str,
        instrument_id: &str,
        risk_now_ms: RiskTimeMs,
    ) -> Option<&UsableMark> {
        self.mark(stream_id, instrument_id)
            .filter(|mark| mark.is_fresh_at(risk_now_ms))
    }

    pub fn risk_snapshot_at(
        &self,
        stream_id: &str,
        instrument_id: &str,
        risk_now_ms: RiskTimeMs,
    ) -> Option<RiskMarkSnapshot> {
        self.usable_mark_at(stream_id, instrument_id, risk_now_ms)
            .map(|mark| mark.to_risk_snapshot())
    }

    pub fn stream_state(&self, stream_id: &str, instrument_id: &str) -> StreamStateView {
        let key = (
            StreamId(stream_id.to_owned()),
            InstrumentId(instrument_id.to_owned()),
        );
        match self.streams.get(&key) {
            None => StreamStateView::Missing,
            Some(state) => match state.state {
                StreamStateInternal::NeedsSnapshot => StreamStateView::NeedsSnapshot,
                StreamStateInternal::Active {
                    expected_next_seq: None,
                } => StreamStateView::ActiveUnsequenced,
                StreamStateInternal::Active {
                    expected_next_seq: Some(expected_next_seq),
                } => StreamStateView::ActiveSequenced { expected_next_seq },
                StreamStateInternal::InvalidatedGap => StreamStateView::InvalidatedGap,
                StreamStateInternal::InvalidatedReset => StreamStateView::InvalidatedReset,
            },
        }
    }

    /// Invalidates and clears one key; only a validated snapshot restores.
    /// Returns `false` if the key was never seen.
    pub fn reset_stream(&mut self, stream_id: &str, instrument_id: &str) -> bool {
        let key = (
            StreamId(stream_id.to_owned()),
            InstrumentId(instrument_id.to_owned()),
        );
        match self.streams.get_mut(&key) {
            Some(state) => {
                state.invalidate_reset();
                true
            }
            None => false,
        }
    }

    /// Invalidates and clears every known key (keys and the instrument
    /// registry are retained). Only validated snapshots restore.
    pub fn reset_all(&mut self) {
        for state in self.streams.values_mut() {
            state.invalidate_reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(price_paise: i64, qty_shares: i64) -> PriceLevelInput {
        PriceLevelInput {
            price_paise,
            qty_shares,
        }
    }

    fn snap(
        stream: &str,
        instrument: &str,
        sequence: Option<u64>,
        source_time_ms: u64,
        bids: &[(i64, i64)],
        asks: &[(i64, i64)],
    ) -> SourceEvent {
        SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(stream).unwrap(),
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence,
            source_time_ms,
            bids: bids.iter().map(|&(p, q)| level(p, q)).collect(),
            asks: asks.iter().map(|&(p, q)| level(p, q)).collect(),
            last_trade: None,
        })
    }

    fn delta(
        stream: &str,
        instrument: &str,
        sequence: Option<u64>,
        source_time_ms: u64,
        bids: &[(i64, i64)],
        asks: &[(i64, i64)],
    ) -> SourceEvent {
        SourceEvent::Delta(RawDelta {
            stream_id: StreamId::new(stream).unwrap(),
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence,
            source_time_ms,
            bids: bids.iter().map(|&(p, q)| level(p, q)).collect(),
            asks: asks.iter().map(|&(p, q)| level(p, q)).collect(),
        })
    }

    fn trade(
        stream: &str,
        instrument: &str,
        sequence: Option<u64>,
        source_time_ms: u64,
        price_paise: i64,
        qty_shares: i64,
    ) -> SourceEvent {
        SourceEvent::Trade(RawTrade {
            stream_id: StreamId::new(stream).unwrap(),
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence,
            source_time_ms,
            price_paise,
            qty_shares,
        })
    }

    #[test]
    fn config_hard_max_is_60000() {
        assert!(MarketDataConfig::new(0).is_err());
        assert!(MarketDataConfig::new(60_001).is_err());
        assert_eq!(
            MarketDataConfig::new(60_000).unwrap().max_mark_age_ms(),
            60_000
        );
        assert_eq!(MarketDataConfig::default().max_mark_age_ms(), 10_000);
    }

    #[test]
    fn snapshot_creates_fresh_mid_mark() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        let out = n
            .normalize(
                snap(
                    "s1",
                    "RELIANCE",
                    Some(41),
                    1_000,
                    &[(99_900, 10)],
                    &[(100_100, 5)],
                ),
                1_500,
            )
            .unwrap();
        assert!(out.usable_mark_available);
        let mark = n.usable_mark_at("s1", "RELIANCE", 1_500).unwrap();
        assert_eq!(mark.price(), Price(100_000));
        assert_eq!(mark.quality_at(1_500), MarkQuality::Fresh);
        let risk = n.risk_snapshot_at("s1", "RELIANCE", 1_500).unwrap();
        assert_eq!(risk.timestamp_ms(), 1_000);
        assert_eq!(risk.source_time_ms(), 1_000);
        assert_eq!(risk.quality(), MarkQuality::Fresh);
        assert_eq!(
            n.stream_state("s1", "RELIANCE"),
            StreamStateView::ActiveSequenced {
                expected_next_seq: 42
            }
        );
    }

    #[test]
    fn unknown_source_never_yields_values() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        let mut event = snap("s1", "RELIANCE", Some(1), 1_000, &[(100, 1)], &[(101, 1)]);
        if let SourceEvent::Snapshot(e) = &mut event {
            e.source_class = SourceClass::UnknownSource;
        }
        assert_eq!(
            n.normalize(event, 1_000),
            Err(MarketDataError::UnknownSource)
        );
        assert!(n.mark("s1", "RELIANCE").is_none());
        assert_eq!(n.registered_instrument_count(), 0);
        assert_eq!(n.stream_state("s1", "RELIANCE"), StreamStateView::Missing);
    }

    #[test]
    fn gap_invalidates_and_only_snapshot_restores() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("s1", "INFY", Some(10), 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        assert_eq!(
            n.normalize(
                delta("s1", "INFY", Some(12), 1_100, &[(101, 1)], &[]),
                1_100
            ),
            Err(MarketDataError::SequenceGap {
                expected: 11,
                got: 12
            })
        );
        assert_eq!(
            n.stream_state("s1", "INFY"),
            StreamStateView::InvalidatedGap
        );
        assert!(n.mark("s1", "INFY").is_none());
        assert!(matches!(
            n.normalize(
                delta("s1", "INFY", Some(12), 1_200, &[(101, 1)], &[]),
                1_200
            ),
            Err(MarketDataError::InvalidatedByGap { .. })
        ));
        n.normalize(
            snap("s1", "INFY", Some(20), 1_300, &[(200, 1)], &[(202, 1)]),
            1_300,
        )
        .unwrap();
        assert_eq!(n.mark("s1", "INFY").unwrap().price(), Price(201));
    }

    #[test]
    fn stale_snapshot_does_not_restore_after_gap() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("s1", "INFY", Some(10), 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        let _ = n.normalize(
            delta("s1", "INFY", Some(99), 1_100, &[(101, 1)], &[]),
            1_100,
        );
        assert!(matches!(
            n.normalize(
                snap("s1", "INFY", Some(30), 1_100, &[(200, 1)], &[(202, 1)]),
                99_999
            ),
            Err(MarketDataError::StaleSourceTime { .. })
        ));
        assert_eq!(
            n.stream_state("s1", "INFY"),
            StreamStateView::InvalidatedGap
        );
    }

    #[test]
    fn reset_invalidates_until_snapshot() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("s1", "TCS", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        assert!(n.reset_stream("s1", "TCS"));
        assert_eq!(
            n.stream_state("s1", "TCS"),
            StreamStateView::InvalidatedReset
        );
        assert!(matches!(
            n.normalize(trade("s1", "TCS", None, 1_100, 101, 3), 1_100),
            Err(MarketDataError::InvalidatedByReset { .. })
        ));
        n.normalize(
            snap("s1", "TCS", None, 1_200, &[(300, 1)], &[(302, 1)]),
            1_200,
        )
        .unwrap();
        assert_eq!(n.mark("s1", "TCS").unwrap().price(), Price(301));
    }

    #[test]
    fn zero_qty_is_absolute_removal_and_never_retained() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap(
                "s1",
                "SBIN",
                None,
                1_000,
                &[(100, 5), (99, 7)],
                &[(101, 1), (102, 0)],
            ),
            1_000,
        )
        .unwrap();
        let mark = n.mark("s1", "SBIN").unwrap();
        assert_eq!(mark.asks().len(), 1);
        assert!(mark.bids().iter().all(|level| level.qty.0 > 0));
        n.normalize(delta("s1", "SBIN", None, 1_100, &[(100, 0)], &[]), 1_100)
            .unwrap();
        let mark = n.mark("s1", "SBIN").unwrap();
        assert_eq!(mark.bids().len(), 1);
        assert_eq!(mark.bids()[0].price, Price(99));
    }

    #[test]
    fn freshness_is_anchored_to_source_time_and_never_renews() {
        let mut n = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
        n.normalize(
            snap("s1", "HDFC", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_400,
        )
        .unwrap();
        let mark = n.mark("s1", "HDFC").unwrap();
        assert_eq!(mark.source_time_ms(), 1_000);
        assert_eq!(mark.normalized_at_risk_ms(), 1_400);
        assert!(mark.is_fresh_at(2_000));
        assert_eq!(mark.quality_at(2_001), MarkQuality::Stale);
        assert!(n.usable_mark_at("s1", "HDFC", 2_001).is_none());
        assert!(n.mark("s1", "HDFC").is_some());
    }

    #[test]
    fn unsequenced_distinguished_from_sequenced() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("seq", "AAA", Some(5), 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        assert!(matches!(
            n.normalize(delta("seq", "AAA", None, 1_100, &[(101, 1)], &[]), 1_100),
            Err(MarketDataError::UnsequencedOnSequencedStream { .. })
        ));
        n.normalize(
            snap("unseq", "AAA", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        assert_eq!(
            n.stream_state("unseq", "AAA"),
            StreamStateView::ActiveUnsequenced
        );
        assert!(matches!(
            n.normalize(
                delta("unseq", "AAA", Some(6), 1_100, &[(101, 1)], &[]),
                1_100
            ),
            Err(MarketDataError::MissingSequenceBaseline { .. })
        ));
        n.normalize(delta("unseq", "AAA", None, 1_100, &[(101, 1)], &[]), 1_100)
            .unwrap();
    }

    #[test]
    fn delta_before_snapshot_is_missing_snapshot() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        assert!(matches!(
            n.normalize(delta("s1", "NEW", Some(1), 1_000, &[(100, 1)], &[]), 1_000),
            Err(MarketDataError::MissingSnapshot { .. })
        ));
        assert_eq!(n.registered_instrument_count(), 0);
    }

    #[test]
    fn duplicate_price_level_rejected_atomically() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        assert!(matches!(
            n.normalize(
                snap("s1", "DUP", None, 1_000, &[(100, 1), (100, 2)], &[]),
                1_000
            ),
            Err(MarketDataError::DuplicatePriceLevel { .. })
        ));
        assert_eq!(n.stream_state("s1", "DUP"), StreamStateView::Missing);
    }

    #[test]
    fn depth_keeps_best_ten_per_side_sorted() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        let bids: Vec<(i64, i64)> = (1..=12).map(|i| (100 + i, 1)).collect();
        let asks: Vec<(i64, i64)> = (1..=12).map(|i| (200 + i, 1)).collect();
        n.normalize(snap("s1", "DEPTH", None, 1_000, &bids, &asks), 1_000)
            .unwrap();
        let mark = n.mark("s1", "DEPTH").unwrap();
        assert_eq!(mark.bids().len(), MAX_DEPTH_LEVELS_PER_SIDE);
        assert_eq!(mark.bids()[0].price, Price(112));
        assert_eq!(mark.asks()[0].price, Price(201));
    }

    #[test]
    fn instrument_limit_is_64() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        for i in 0..MAX_INSTRUMENTS {
            let name = format!("I{i:02}");
            n.normalize(
                snap("s1", &name, None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000,
            )
            .unwrap();
        }
        assert_eq!(
            n.normalize(
                snap("s1", "EXTRA", None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000
            ),
            Err(MarketDataError::InstrumentLimitExceeded {
                limit: MAX_INSTRUMENTS
            })
        );
    }

    #[test]
    fn future_source_time_rejected() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        assert!(matches!(
            n.normalize(
                snap("s1", "FUT", None, 2_000, &[(100, 1)], &[(102, 1)]),
                1_000
            ),
            Err(MarketDataError::FutureSourceTime { .. })
        ));
    }

    fn raw_meta(instrument: &str) -> crate::instrument::RawInstrumentMetadata {
        crate::instrument::RawInstrumentMetadata {
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            tick_size_paise: 1,
            lot_size_shares: 1,
            lower_circuit_paise: None,
            upper_circuit_paise: None,
            valid_from_ms: 0,
            valid_until_ms: None,
        }
    }

    fn registry_with(
        metas: Vec<crate::instrument::InstrumentMetadata>,
    ) -> crate::instrument::InstrumentRegistry {
        let mut registry = crate::instrument::InstrumentRegistry::new();
        for meta in metas {
            registry.register(meta).unwrap();
        }
        registry
    }

    fn set_class(event: &mut SourceEvent, class: SourceClass) {
        match event {
            SourceEvent::Snapshot(e) => e.source_class = class,
            SourceEvent::Delta(e) => e.source_class = class,
            SourceEvent::Trade(e) => e.source_class = class,
        }
    }

    #[test]
    fn metadata_required_rejects_unregistered_instrument() {
        let mut n = Normalizer::with_registry(
            MarketDataConfig::default(),
            crate::instrument::InstrumentRegistry::new(),
        );
        assert!(n.metadata_required());
        assert_eq!(
            n.normalize(
                snap("s1", "RELIANCE", None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000
            ),
            Err(MarketDataError::UnregisteredInstrument {
                instrument_id: "RELIANCE".to_owned()
            })
        );
        assert_eq!(n.stream_state("s1", "RELIANCE"), StreamStateView::Missing);
        assert_eq!(n.registered_instrument_count(), 0);
    }

    #[test]
    fn metadata_source_mismatch_and_off_tick_rejected_before_application() {
        let mut raw = raw_meta("RELIANCE");
        raw.tick_size_paise = 5;
        raw.lower_circuit_paise = Some(9_000);
        raw.upper_circuit_paise = Some(11_000);
        let meta = crate::instrument::InstrumentMetadata::new(raw).unwrap();
        let mut n =
            Normalizer::with_registry(MarketDataConfig::default(), registry_with(vec![meta]));
        let mut historical = snap(
            "s1",
            "RELIANCE",
            None,
            1_000,
            &[(10_000, 1)],
            &[(10_010, 1)],
        );
        set_class(&mut historical, SourceClass::HistoricalLocal);
        assert_eq!(
            n.normalize(historical, 1_000),
            Err(MarketDataError::SourceClassMismatch {
                stream_id: "s1".to_owned(),
                instrument_id: "RELIANCE".to_owned(),
                expected: SourceClass::Synthetic,
                got: SourceClass::HistoricalLocal,
            })
        );
        assert_eq!(
            n.normalize(
                snap(
                    "s1",
                    "RELIANCE",
                    None,
                    1_000,
                    &[(10_001, 1)],
                    &[(10_010, 1)]
                ),
                1_000
            ),
            Err(MarketDataError::InstrumentMetadata(
                InstrumentError::PriceOffTick {
                    price_paise: 10_001,
                    tick_size_paise: 5
                }
            ))
        );
        assert_eq!(n.stream_state("s1", "RELIANCE"), StreamStateView::Missing);
        n.normalize(
            snap(
                "s1",
                "RELIANCE",
                None,
                1_000,
                &[(10_000, 1)],
                &[(10_010, 1)],
            ),
            1_000,
        )
        .unwrap();
        assert_eq!(n.mark("s1", "RELIANCE").unwrap().price(), Price(10_005));
    }

    #[test]
    fn metadata_validity_window_covers_source_and_risk_times() {
        let mut raw = raw_meta("AAA");
        raw.valid_from_ms = 1_000;
        raw.valid_until_ms = Some(2_000);
        let meta = crate::instrument::InstrumentMetadata::new(raw).unwrap();
        let mut n =
            Normalizer::with_registry(MarketDataConfig::default(), registry_with(vec![meta]));
        assert!(matches!(
            n.normalize(snap("s1", "AAA", None, 500, &[(100, 1)], &[(102, 1)]), 500),
            Err(MarketDataError::InstrumentMetadata(
                InstrumentError::NotYetValid { .. }
            ))
        ));
        assert!(matches!(
            n.normalize(
                snap("s1", "AAA", None, 1_500, &[(100, 1)], &[(102, 1)]),
                2_500
            ),
            Err(MarketDataError::InstrumentMetadata(
                InstrumentError::ValidityExpired { .. }
            ))
        ));
        assert_eq!(n.stream_state("s1", "AAA"), StreamStateView::Missing);
        n.normalize(
            snap("s1", "AAA", None, 1_500, &[(100, 1)], &[(102, 1)]),
            1_999,
        )
        .unwrap();
        assert!(n.mark("s1", "AAA").is_some());
    }

    #[test]
    fn metadata_lot_and_circuit_rejections_do_not_consume_sequence() {
        let mut raw = raw_meta("RELIANCE");
        raw.tick_size_paise = 5;
        raw.lot_size_shares = 25;
        raw.lower_circuit_paise = Some(9_000);
        raw.upper_circuit_paise = Some(11_000);
        let meta = crate::instrument::InstrumentMetadata::new(raw).unwrap();
        let mut n =
            Normalizer::with_registry(MarketDataConfig::default(), registry_with(vec![meta]));
        n.normalize(
            snap(
                "s1",
                "RELIANCE",
                Some(10),
                1_000,
                &[(10_000, 25)],
                &[(10_010, 25)],
            ),
            1_000,
        )
        .unwrap();
        assert!(matches!(
            n.normalize(
                delta("s1", "RELIANCE", Some(11), 1_100, &[(10_005, 30)], &[]),
                1_100
            ),
            Err(MarketDataError::InstrumentMetadata(
                InstrumentError::QuantityNotLotMultiple { .. }
            ))
        ));
        assert_eq!(
            n.stream_state("s1", "RELIANCE"),
            StreamStateView::ActiveSequenced {
                expected_next_seq: 11
            }
        );
        n.normalize(
            delta("s1", "RELIANCE", Some(11), 1_200, &[(10_005, 25)], &[]),
            1_200,
        )
        .unwrap();
        assert!(matches!(
            n.normalize(trade("s1", "RELIANCE", Some(12), 1_300, 11_005, 25), 1_300),
            Err(MarketDataError::InstrumentMetadata(
                InstrumentError::PriceOutsideCircuitBand { .. }
            ))
        ));
        n.normalize(trade("s1", "RELIANCE", Some(12), 1_400, 10_005, 50), 1_400)
            .unwrap();
    }

    #[test]
    fn legacy_source_binding_and_time_regression_rejected_atomically() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("s1", "AAA", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        let mut historical = delta("s1", "AAA", None, 1_100, &[(101, 1)], &[]);
        set_class(&mut historical, SourceClass::HistoricalLocal);
        assert!(matches!(
            n.normalize(historical, 1_100),
            Err(MarketDataError::SourceClassMismatch {
                expected: SourceClass::Synthetic,
                got: SourceClass::HistoricalLocal,
                ..
            })
        ));
        assert_eq!(
            n.normalize(delta("s1", "AAA", None, 900, &[(101, 1)], &[]), 1_100),
            Err(MarketDataError::SourceTimeRegression {
                previous_ms: 1_000,
                got_ms: 900
            })
        );
        assert_eq!(n.mark("s1", "AAA").unwrap().bid(), Some(Price(100)));
        n.normalize(delta("s1", "AAA", None, 1_000, &[(101, 1)], &[]), 1_000)
            .unwrap();
        assert_eq!(n.mark("s1", "AAA").unwrap().bid(), Some(Price(101)));
    }

    #[test]
    fn crossed_book_rejected_atomically_without_consuming_sequence() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        assert_eq!(
            n.normalize(
                snap("s1", "AAA", Some(10), 1_000, &[(102, 1)], &[(100, 1)]),
                1_000
            ),
            Err(MarketDataError::CrossedBook {
                best_bid_paise: 102,
                best_ask_paise: 100
            })
        );
        assert_eq!(n.stream_state("s1", "AAA"), StreamStateView::Missing);
        assert_eq!(n.registered_instrument_count(), 0);
        n.normalize(
            snap("s1", "AAA", Some(10), 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        assert_eq!(
            n.normalize(delta("s1", "AAA", Some(11), 1_100, &[(102, 1)], &[]), 1_100),
            Err(MarketDataError::CrossedBook {
                best_bid_paise: 102,
                best_ask_paise: 102
            })
        );
        assert_eq!(
            n.stream_state("s1", "AAA"),
            StreamStateView::ActiveSequenced {
                expected_next_seq: 11
            }
        );
        assert_eq!(n.book("s1", "AAA").unwrap().best_bid(), Some(Price(100)));
        n.normalize(delta("s1", "AAA", Some(11), 1_200, &[(101, 1)], &[]), 1_200)
            .unwrap();
        let mark = n.mark("s1", "AAA").unwrap();
        assert_eq!(n.book("s1", "AAA").unwrap().bids(), mark.bids());
        assert_eq!(n.book("s1", "AAA").unwrap().asks(), mark.asks());
    }

    #[test]
    fn gap_recovery_requires_same_source_validated_snapshot() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("s1", "INFY", Some(10), 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        let _ = n.normalize(
            delta("s1", "INFY", Some(99), 1_100, &[(101, 1)], &[]),
            1_100,
        );
        assert_eq!(
            n.stream_state("s1", "INFY"),
            StreamStateView::InvalidatedGap
        );
        let mut historical = snap("s1", "INFY", Some(20), 1_300, &[(200, 1)], &[(202, 1)]);
        set_class(&mut historical, SourceClass::HistoricalLocal);
        assert!(matches!(
            n.normalize(historical, 1_300),
            Err(MarketDataError::SourceClassMismatch { .. })
        ));
        assert_eq!(
            n.stream_state("s1", "INFY"),
            StreamStateView::InvalidatedGap
        );
        assert!(n.mark("s1", "INFY").is_none());
        n.normalize(
            snap("s1", "INFY", Some(20), 1_400, &[(200, 1)], &[(202, 1)]),
            1_400,
        )
        .unwrap();
        assert_eq!(n.mark("s1", "INFY").unwrap().price(), Price(201));
    }

    #[test]
    fn trade_and_noop_delta_do_not_renew_stale_book_mark() {
        let mut n = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
        n.normalize(
            snap("s1", "HDFC", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        n.normalize(trade("s1", "HDFC", None, 1_900, 101, 3), 1_900)
            .unwrap();
        let mark = n.mark("s1", "HDFC").unwrap();
        assert_eq!(mark.source_time_ms(), 1_000);
        assert_eq!(mark.last_trade().unwrap().source_time_ms, 1_900);
        n.normalize(delta("s1", "HDFC", None, 1_950, &[], &[]), 1_950)
            .unwrap();
        n.normalize(delta("s1", "HDFC", None, 1_960, &[(99, 0)], &[]), 1_960)
            .unwrap();
        let mark = n.mark("s1", "HDFC").unwrap();
        assert_eq!(mark.source_time_ms(), 1_000);
        assert_eq!(mark.quality_at(2_001), MarkQuality::Stale);
        assert!(n.usable_mark_at("s1", "HDFC", 2_001).is_none());
        n.normalize(delta("s1", "HDFC", None, 2_000, &[(100, 5)], &[]), 2_000)
            .unwrap();
        let mark = n.mark("s1", "HDFC").unwrap();
        assert_eq!(mark.source_time_ms(), 2_000);
        assert!(mark.is_fresh_at(3_000));
        assert_eq!(mark.quality_at(3_001), MarkQuality::Stale);
        let mut renewed = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
        renewed
            .normalize(
                snap("s1", "HDFC", None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000,
            )
            .unwrap();
        renewed
            .normalize(
                snap("s1", "HDFC", None, 1_900, &[(100, 1)], &[(102, 1)]),
                1_900,
            )
            .unwrap();
        assert!(renewed.mark("s1", "HDFC").unwrap().is_fresh_at(2_900));
        assert_eq!(
            renewed.mark("s1", "HDFC").unwrap().quality_at(2_901),
            MarkQuality::Stale
        );
    }

    #[test]
    fn trade_only_mark_is_anchored_to_trade_time() {
        let mut n = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
        let out = n
            .normalize(snap("s1", "EMPTY", None, 1_000, &[], &[]), 1_000)
            .unwrap();
        assert!(!out.usable_mark_available);
        assert!(n.mark("s1", "EMPTY").is_none());
        n.normalize(trade("s1", "EMPTY", None, 1_500, 105, 2), 1_500)
            .unwrap();
        let mark = n.mark("s1", "EMPTY").unwrap();
        assert_eq!(mark.price(), Price(105));
        assert_eq!(mark.source_time_ms(), 1_500);
        n.normalize(delta("s1", "EMPTY", None, 2_400, &[], &[]), 2_400)
            .unwrap();
        let mark = n.mark("s1", "EMPTY").unwrap();
        assert_eq!(mark.source_time_ms(), 1_500);
        assert!(mark.is_fresh_at(2_500));
        assert_eq!(mark.quality_at(2_501), MarkQuality::Stale);
    }

    #[test]
    fn delta_capacity_overflow_is_atomic() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        let bids: Vec<(i64, i64)> = (100..110).map(|price| (price, 1)).collect();
        n.normalize(snap("s1", "DEEP", None, 1_000, &bids, &[(200, 1)]), 1_000)
            .unwrap();
        assert_eq!(
            n.normalize(delta("s1", "DEEP", None, 1_100, &[(99, 1)], &[]), 1_100),
            Err(MarketDataError::BookCapacityOverflow)
        );
        let book = n.book("s1", "DEEP").unwrap();
        assert_eq!(book.bid_len(), MAX_DEPTH_LEVELS_PER_SIDE);
        assert_eq!(book.best_bid(), Some(Price(109)));
        n.normalize(delta("s1", "DEEP", None, 1_200, &[(109, 0)], &[]), 1_200)
            .unwrap();
        assert_eq!(n.book("s1", "DEEP").unwrap().bid_len(), 9);
    }

    #[test]
    fn reset_interruption_recovers_only_on_fresh_snapshot() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.normalize(
            snap("s1", "TCS", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        assert!(n.reset_stream("s1", "TCS"));
        assert!(matches!(
            n.normalize(trade("s1", "TCS", None, 1_100, 101, 3), 1_100),
            Err(MarketDataError::InvalidatedByReset { .. })
        ));
        assert!(matches!(
            n.normalize(
                snap("s1", "TCS", None, 1_100, &[(300, 1)], &[(302, 1)]),
                99_999
            ),
            Err(MarketDataError::StaleSourceTime { .. })
        ));
        assert_eq!(
            n.stream_state("s1", "TCS"),
            StreamStateView::InvalidatedReset
        );
        n.normalize(
            snap("s1", "TCS", None, 1_200, &[(300, 1)], &[(302, 1)]),
            1_200,
        )
        .unwrap();
        assert_eq!(n.mark("s1", "TCS").unwrap().price(), Price(301));
    }

    #[test]
    fn register_instrument_conflict_retains_original_metadata() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        n.register_instrument(crate::instrument::InstrumentMetadata::new(raw_meta("AAA")).unwrap())
            .unwrap();
        let mut conflicting = raw_meta("AAA");
        conflicting.tick_size_paise = 5;
        assert_eq!(
            n.register_instrument(crate::instrument::InstrumentMetadata::new(conflicting).unwrap()),
            Err(InstrumentError::ConflictingMetadata {
                instrument_id: "AAA".to_owned()
            })
        );
        assert_eq!(
            n.instrument_registry().get_by_str("AAA"),
            Some(&crate::instrument::InstrumentMetadata::new(raw_meta("AAA")).unwrap())
        );
        assert!(n.metadata_required());
    }

    #[test]
    fn register_instrument_enables_gate_no_registry_bypass() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        assert!(!n.metadata_required());
        n.register_instrument(crate::instrument::InstrumentMetadata::new(raw_meta("AAA")).unwrap())
            .unwrap();
        assert!(n.metadata_required());
        assert_eq!(
            n.normalize(
                snap("s1", "BBB", None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000
            ),
            Err(MarketDataError::UnregisteredInstrument {
                instrument_id: "BBB".to_owned()
            })
        );
        n.normalize(
            snap("s1", "AAA", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
    }

    #[test]
    fn stream_limit_bounds_total_keys_and_existing_key_still_works() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        for i in 0..MAX_STREAMS {
            n.normalize(
                snap(
                    &format!("stream{i}"),
                    "AAA",
                    None,
                    1_000,
                    &[(100, 1)],
                    &[(102, 1)],
                ),
                1_000,
            )
            .unwrap();
        }
        assert_eq!(n.stream_count(), MAX_STREAMS);
        assert_eq!(
            n.normalize(
                snap("one-too-many", "AAA", None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000
            ),
            Err(MarketDataError::StreamLimitExceeded { limit: MAX_STREAMS })
        );
        assert_eq!(n.stream_count(), MAX_STREAMS);
        n.normalize(
            snap("stream0", "AAA", None, 1_100, &[(200, 1)], &[(202, 1)]),
            1_100,
        )
        .unwrap();
        assert_eq!(n.mark("stream0", "AAA").unwrap().price(), Price(201));
    }

    #[test]
    fn oversized_snapshot_rejected_pre_scan_before_duplicate_check() {
        let mut n = Normalizer::new(MarketDataConfig::default());
        let bids = vec![level(100, 1); MAX_INPUT_LEVELS_PER_SIDE + 1];
        let event = SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new("s1").unwrap(),
            instrument_id: InstrumentId::new("BIG").unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms: 1_000,
            bids,
            asks: vec![],
            last_trade: None,
        });
        assert_eq!(
            n.normalize(event, 1_000),
            Err(MarketDataError::InputTooLarge {
                side: BookSide::Bid,
                count: MAX_INPUT_LEVELS_PER_SIDE + 1,
                limit: MAX_INPUT_LEVELS_PER_SIDE,
            })
        );
        assert_eq!(n.stream_state("s1", "BIG"), StreamStateView::Missing);
        assert_eq!(n.registered_instrument_count(), 0);
    }

    #[test]
    fn risk_snapshot_carries_issuer_max_mark_age() {
        let mut n = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
        n.normalize(
            snap("s1", "AAA", None, 1_000, &[(100, 1)], &[(102, 1)]),
            1_000,
        )
        .unwrap();
        let risk = n.risk_snapshot_at("s1", "AAA", 1_500).unwrap();
        assert_eq!(risk.max_mark_age_ms(), 1_000);
        assert_eq!(risk.quality(), MarkQuality::Fresh);
    }

    #[test]
    fn outcome_available_means_fresh_at_risk_now_not_merely_present() {
        let mut n = Normalizer::new(MarketDataConfig::new(1_000).unwrap());
        let out = n
            .normalize(
                snap("s1", "HDFC", None, 1_000, &[(100, 1)], &[(102, 1)]),
                1_000,
            )
            .unwrap();
        assert!(out.usable_mark_available);
        let out = n
            .normalize(delta("s1", "HDFC", None, 2_001, &[(99, 0)], &[]), 2_001)
            .unwrap();
        assert!(!out.usable_mark_available);
        let mark = n.mark("s1", "HDFC").unwrap();
        assert_eq!(mark.quality_at(2_001), MarkQuality::Stale);
    }
}
