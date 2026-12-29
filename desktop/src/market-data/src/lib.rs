#![forbid(unsafe_code)]

//! Shared market-data source contract for M05, integrated by W11.
//!
//! Privacy rule: only normalization inside this crate may produce a
//! usable mark. `UsableMark` has private fields, no public constructor,
//! and no `Deserialize` implementation; the sole construction path is
//! `Normalizer::normalize` (and its `apply_*` wrappers) accepting a
//! validated `SourceEvent` plus an explicit deterministic
//! `risk_now_ms`. Raw events are plain inputs. `RiskMarkSnapshot` is an
//! output-only copy obtained from a fresh `UsableMark`.
//!
//! Modules: `contracts` (types + the actual `Normalizer`),
//! `instrument` (W04 validated metadata), `book` (W12
//! `BoundedOrderBook`, the Normalizer's sole internal book),
//! `feed` (W05 offline `SyntheticFeed`), `analytics` (W13).
//!
//! `Normalizer::with_registry` is the integrated path: validated W04
//! metadata is enforced before application (registration, source-class
//! identity, validity window, tick/circuit/lot). `Normalizer::new`
//! keeps the legacy W01/W05 mode without the metadata gate until the
//! first successful `register_instrument`, which enables the gate —
//! once a registry is in use, no usable mark bypasses it. Per-key
//! source-class binding and non-decreasing source times are always
//! enforced. Total keys are bounded by `MAX_STREAMS` and snapshot/delta
//! inputs by `MAX_INPUT_LEVELS_PER_SIDE` per side (pre-scan).
//! `RiskMarkSnapshot` additionally carries the issuer's
//! `max_mark_age_ms`; valuation consumers must `min()` any
//! caller-supplied bound with it, never widen it. A mark's source time anchors to the event that last
//! changed its price source, so trades, empty deltas, and no-op deltas
//! never renew a stale mark; only a validated snapshot or a
//! book-changing delta re-anchors it.
//!
//! No live source exists: `SourceClass` is exactly `Synthetic`,
//! `HistoricalLocal`, or `UnknownSource`. `UnknownSource` events never
//! produce values, never register instruments, and never mutate state.
//! Freshness is named `Fresh`, never "Live", and is anchored to the
//! preserved price-source time; re-observing an event never renews it.

pub mod analytics;
pub mod book;
pub mod contracts;
pub mod feed;
pub mod feed_supervisor;
pub mod historical;
pub mod instrument;
pub mod port;
pub mod replay;
pub mod upstox_v3;

pub use analytics::{
    compute_ask_depth, compute_bid_depth, compute_book_analytics, compute_imbalance,
    compute_mid_price, compute_spread, compute_spread_bps, compute_volatility, AnalyticsError,
    BookAnalytics, BoundedPriceHistory, BoundedUpdateRate, Depth, Imbalance, MidPrice, Spread,
    SpreadBps, Volatility, MAX_UPDATE_RATE_WINDOWS, MAX_VOLATILITY_SNAPSHOTS,
};
pub use book::{BookError, BoundedOrderBook};
pub use contracts::{
    AppliedKind, BookSide, DepthLevel, InstrumentId, LastTrade, MarkQuality, MarketDataConfig,
    MarketDataError, NormalizationOutcome, Normalizer, PriceLevelInput, RawDelta, RawLastTrade,
    RawSnapshot, RawTrade, RiskMarkSnapshot, RiskTimeMs, SourceClass, SourceEvent, SourceTimeMs,
    StreamId, StreamStateView, UsableMark, DEFAULT_MAX_MARK_AGE_MS, HARD_MAX_MARK_AGE_MS,
    MAX_DEPTH_LEVELS_PER_SIDE, MAX_INPUT_LEVELS_PER_SIDE, MAX_INSTRUMENTS, MAX_STREAMS,
};
pub use feed::{SyntheticClock, SyntheticFeed, MAX_EPISODES, MAX_RECORD_BYTES};
pub use feed_supervisor::{
    FeedAction, FeedEvent, FeedFailure, FeedStatus, FeedSupervisor, BOOK_FRESHNESS_MS,
    CONNECT_TIMEOUT_MS, HEARTBEAT_TIMEOUT_MS, MAX_JITTER_MS, MAX_RECONNECT_MS,
};
pub use historical::{
    sha256_hex, DatasetManifest, DatasetProvenance, GapKind, GapReport, HistoricalError,
    HistoricalIngestor, HistoricalRecord, HistoricalStore, IngestOptions, IngestedDataset,
    OutOfOrderPolicy, StorageQuota, TimestampDomain, MAX_HISTORICAL_DATASETS, MAX_HISTORICAL_ROWS,
    MIN_HISTORICAL_EPOCH_MS,
};
pub use instrument::{
    InstrumentError, InstrumentMetadata, InstrumentRegistry, RawInstrumentMetadata,
};
pub use port::{
    FixtureMarketDataAdapter, MarketDataPort, MockMarketDataAdapter, PortConnectionState,
    PortEnvelope, PortError, PortHealth, PortNormalizerBridge, ProviderIdentity,
    MAX_PORT_QUEUE_CAPACITY, MAX_PROVIDER_ID_LEN,
};
pub use upstox_v3::{
    UpstoxDepthPayload, UpstoxFeedEntry, UpstoxInstrumentKey, UpstoxLtpcPayload,
    UpstoxNormalizedRecord, UpstoxOptionGreeksPayload, UpstoxV3FixtureAdapter,
    UpstoxV3MarketSessionState, UpstoxV3ReadOnlyConfig, UpstoxV3ReconnectBackoff,
    UpstoxV3SessionStatus, UpstoxV3SubscriptionManager, UpstoxV3Error, UpstoxV3Frame,
    UpstoxV3Mode, UPSTOX_V3_AUTHORIZE_URI, UPSTOX_V3_MAX_DEPTH_D30, UPSTOX_V3_MAX_DEPTH_FULL,
    UPSTOX_V3_MAX_FEEDS_PER_FRAME, UPSTOX_V3_MAX_FRAME_BYTES, UPSTOX_V3_PROVIDER_ID,
    validate_authorize_uri, validate_wss_redirect_uri, upstox_v3_mode_cap,
};
