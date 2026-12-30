#![forbid(unsafe_code)]

//! Application Control Service and View Contract for Vajra Autonomous Trading (M04, W04).
//!
//! `ControlService` is the single authoritative owner of mutable financial
//! state. It exclusively owns the `OrderManager` (which in turn owns the
//! ledger, risk engine, event journal, and simulator) plus the application
//! session state and the current mark set. GUI, CLI, and simulation workers
//! never touch the OMS/ledger directly: every normal operation is a bounded
//! [`ControlCommand`] handled by the service, and every change is published
//! as an immutable, coherent [`AccountSnapshot`] plus bounded
//! [`ControlEvent`]s. The optional actor wrapper ([`spawn_control_service`])
//! runs the service on its own thread behind a bounded channel so a GUI can
//! never mutate account state from a stale view.
//!
//! Money is checked integer paise internally (`core_types::Money`); display
//! formatting goes through the canonical `to_inr_decimal_string()` path.
//! Unknown values stay `None` (JSON `null`) and are rendered "Unavailable"
//! by callers — never fabricated zero. Live trading is disabled
//! (SIMULATION_ONLY); the service rejects any configuration enabling it.
//!
//! Market state (M05 W16): the service owns a bounded offline
//! `market_data::Normalizer` in validated-metadata mode
//! (`with_registry`, empty at open). No mark is seeded at open and no
//! caller-supplied `MarkSnapshot` can enter valuation: marks exist only
//! after explicit `RegisterMarketInstrument` + `ApplyMarketEvents`
//! commands (or the explicit demo scenario, which applies its own
//! labeled demo snapshot). Valuation uses the W14 checked path
//! (`valued_financial_summary_with_normalizer`); stale, missing,
//! duplicate, future, invalid, or overflowing marks leave aggregates
//! `None` (unknown). Applying/registering market events never submits
//! orders or moves cash/positions. After events are accepted by the
//! normalizer and their bindings committed, the resulting validated
//! marks are forwarded to OMS observation
//! (`observe_normalized_market`): a complete valuation ratchets the MTM
//! peak and, on drawdown breach, OMS durably persists peak+lock before
//! canceling pending orders (positions preserved) and engaging the
//! emergency lock; this service then mirrors the file lock. Unknown
//! coverage never ratchets or trips. See `apply_market_events`.
//! SQLite serializes durable emergency intent against order admission.
//! The account owner reconciles cancellation and maintains the legacy mirror.

pub mod ai_provider;
pub mod auth;
pub mod governor;
pub mod authenticated_control;

use core_types::{Money, Price, Qty, Side};
use market_data::{
    compute_book_analytics, AppliedKind, BookAnalytics as MarketBookAnalytics, BoundedPriceHistory,
    BoundedUpdateRate, InstrumentId, InstrumentMetadata, InstrumentRegistry, MarkQuality, MarketDataConfig,
    Normalizer, PriceLevelInput, RawDelta, RawInstrumentMetadata, RawSnapshot, RawTrade,
    SourceEvent, StreamId, StreamStateView, HARD_MAX_MARK_AGE_MS,
    FeedAction, FeedEvent, FeedFailure, FeedStatus, FeedSupervisor, MAX_INSTRUMENTS,
};
use oms::ledger::{
    FinancialSummary, PositionValuation, PositionValuationState, ValuedFinancialSummary,
};
use oms::{ObservationOutcome, OrderManager, OrderState, Position as OmsPosition, UnlockAuthorization};
pub use event_journal::{checked_u128_to_u64, OwnershipError, OwnershipGuard};
use event_journal::reject_reparse_components;
mod replay_control;
pub use replay_control::{ReplayCommand, ReplayRegistration, ReplayView};
mod supervisor;
pub use supervisor::{
    AutonomousPaperTickReport, PaperObservation, PaperOrderIntent, PaperStrategyDecision,
    PaperStrategyEvaluator, PreflightStopReason, QualifiedPaperOrderIntent, RuntimeHealthConfig,
    RuntimeHealthGuard, RuntimeHealthState, StrategyAbstentionReason, StrategyIdentity,
    StrategySignal, StrategySignalMetadata, SupervisorDrainReport, SupervisorReadiness,
    SupervisorTickOutcome,
};
pub use market_data::replay::{ReplaySpeed, ReplayState};
pub use market_data::SourceClass;
use risk_engine::{MarketDataSnapshot, RiskConfig};
use serde::{Deserialize, Serialize};
use ai_provider::{GroundedContext, LlmProviderPort};
use simulator::FillFixture;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_CONFIG_PATH: &str = "data/config.json";
pub const DEFAULT_DATA_DIR: &str = "data";
pub const DEMO_SYMBOL: &str = "RELIANCE";
pub const SIM_START_NS: u64 = 1_000_000_000;
pub const SNAPSHOT_SCHEMA_VERSION: &str = "1.0";
pub const TRADING_CLASSIFICATION_SIMULATION_ONLY: &str = "SIMULATION_ONLY";

/// Bounded retained activity events (oldest dropped first).
pub const MAX_ACTIVITY_EVENTS: usize = 200;
/// Bounded financial-history read.
pub const MAX_HISTORY_ENTRIES: usize = 500;
/// Bounded audit-event read.
pub const MAX_AUDIT_EVENTS_PER_READ: usize = 200;
/// Bounded actor command channel.
pub const COMMAND_CHANNEL_CAPACITY: usize = 16;
/// Bounded actor event channel.
pub const EVENT_CHANNEL_CAPACITY: usize = 32;
/// Upper bound on fixtures accepted in one tick command.
pub const MAX_FIXTURES_PER_TICK: usize = 64;
/// Upper bound on offline market events accepted in one apply command.
pub const MAX_MARKET_EVENTS_PER_BATCH: usize = 64;
/// Hard bound on explicit `(stream_id, instrument_id)` mark bindings:
/// at most one stream per instrument, at most `MAX_INSTRUMENTS` total.
pub const MAX_MARK_BINDINGS: usize = MAX_INSTRUMENTS;
/// Stream id used only by the explicit demo scenario's labeled snapshot.
/// Never bound implicitly at open.
pub const DEMO_MARKET_STREAM_ID: &str = "hft-app-explicit-demo";
/// Minimum recommended UI refresh interval. Critical safety events are
/// published immediately and do not wait for this interval.
pub const MIN_UI_REFRESH_INTERVAL_MS: u64 = 250;

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn current_timestamp_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

pub fn generate_session_id() -> u128 {
    loop {
        let now = current_timestamp_ms();
        let pid = u64::from(std::process::id());
        let counter = SESSION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mixed = now ^ (pid << 21) ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let candidate = oms::derive_account_id(mixed) & (i64::MAX as u64);
        if candidate != 0 && derive_account_id_checked(u128::from(candidate)).is_ok() {
            return u128::from(candidate);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Starting,
    Running,
    Paused,
    Stopping,
    Faulted,
    Recovering,
}

impl SessionStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(self, SessionStatus::Idle)
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            SessionStatus::Starting
                | SessionStatus::Running
                | SessionStatus::Paused
                | SessionStatus::Stopping
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    pub session_id: u128,
    pub status: SessionStatus,
    pub created_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub stopped_at_ms: Option<u64>,
    pub fault_reason: Option<String>,
    pub recovery_attempts: u32,
}

impl SessionState {
    pub fn new(session_id: u128) -> Self {
        Self {
            session_id,
            status: SessionStatus::Idle,
            created_at_ms: current_timestamp_ms(),
            started_at_ms: None,
            stopped_at_ms: None,
            fault_reason: None,
            recovery_attempts: 0,
        }
    }

    pub fn transition_to(
        &mut self,
        new_status: SessionStatus,
        reason: Option<String>,
    ) -> Result<(), String> {
        let valid = match (self.status, new_status) {
            (SessionStatus::Idle, SessionStatus::Starting) => true,
            (SessionStatus::Starting, SessionStatus::Running) => true,
            (SessionStatus::Running, SessionStatus::Paused) => true,
            (SessionStatus::Paused, SessionStatus::Running) => true,
            (SessionStatus::Running, SessionStatus::Stopping) => true,
            (SessionStatus::Paused, SessionStatus::Stopping) => true,
            (SessionStatus::Stopping, SessionStatus::Idle) => true,
            (SessionStatus::Running, SessionStatus::Faulted) => true,
            (SessionStatus::Paused, SessionStatus::Faulted) => true,
            (SessionStatus::Faulted, SessionStatus::Recovering) => true,
            (SessionStatus::Recovering, SessionStatus::Idle) => true,
            (SessionStatus::Faulted, SessionStatus::Idle) => true,
            (s, t) if s == t => true,
            _ => false,
        };

        if !valid {
            return Err(format!(
                "Invalid transition: {:?} -> {:?}",
                self.status, new_status
            ));
        }

        self.status = new_status;
        match new_status {
            SessionStatus::Starting => self.started_at_ms = Some(current_timestamp_ms()),
            SessionStatus::Running => {}
            SessionStatus::Paused => {}
            SessionStatus::Stopping => {}
            SessionStatus::Idle => self.stopped_at_ms = Some(current_timestamp_ms()),
            SessionStatus::Faulted => self.fault_reason = reason,
            SessionStatus::Recovering => self.recovery_attempts += 1,
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub risk: RiskConfig,
    pub data_dir: String,
    pub journal_path: String,
    pub emergency_lock_path: String,
    pub demo_capital: Money,
    #[serde(default)]
    pub paper_fee_policy: core_types::fees::FeePolicyVersion,
    #[serde(default)]
    pub charge_rule_registry: Option<core_types::fees::ChargeRuleRegistry>,
    #[serde(default)]
    pub fee_resolution_context: Option<core_types::fees::FeeResolutionContext>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let session_id = generate_session_id();
        Self {
            risk: RiskConfig {
                max_capital: Money(10_000_000_00),
                max_order_size: Money(1_000_000_00),
                max_position_exposure: Money(5_000_000_00),
                max_daily_loss: Money(500_000_00),
                max_drawdown: Money(1_000_000_00),
                max_mtm_drawdown: Money(2_000_000_00),
                max_mark_age_ms: 10000,
                stale_data_threshold_ms: 5000,
                max_order_rate_per_sec: 10,
                live_trading_enabled: false,
                session_id,
            },
            data_dir: DEFAULT_DATA_DIR.to_string(),
            journal_path: format!("{}/journal.jsonl", DEFAULT_DATA_DIR),
            emergency_lock_path: format!("{}/emergency.lock", DEFAULT_DATA_DIR),
            demo_capital: Money(10_000_000_00),
            paper_fee_policy: core_types::fees::FeePolicyVersion::LegacyShare20V1,
            charge_rule_registry: None,
            fee_resolution_context: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Auth(#[from] auth::AuthError),
    #[error(transparent)]
    Replay(#[from] market_data::replay::ReplayError),
    #[error("config error: {0}")]
    Config(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("risk engine error: {0}")]
    RiskEngine(String),
    #[error("oms error: {0}")]
    Oms(#[from] oms::OmsError),
    #[error("journal error: {0}")]
    Journal(#[from] event_journal::JournalError),
    #[error("market data error: {0}")]
    MarketData(#[from] market_data::MarketDataError),
    #[error("instrument metadata error: {0}")]
    InstrumentMetadata(#[from] market_data::InstrumentError),
    #[error("invalid state transition: {0}")]
    InvalidTransition(String),
    #[error("emergency lock engaged")]
    EmergencyLock,
    #[error("ownership error: {0}")]
    Ownership(#[from] OwnershipError),
    #[error("session not found: {0}")]
    SessionNotFound(u128),
    #[error("control service channel closed")]
    ChannelClosed,
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<String> for AppError {
    fn from(s: String) -> Self {
        AppError::Internal(s)
    }
}

impl From<&str> for AppError {
    fn from(s: &str) -> Self {
        AppError::Internal(s.to_string())
    }
}

fn transition_err(e: String) -> AppError {
    AppError::InvalidTransition(e)
}

pub fn load_config(path: &Path) -> Result<AppConfig, AppError> {
    if !path.exists() {
        return Err(AppError::Config(format!(
            "Config file not found: {}",
            path.display()
        )));
    }
    let content = fs::read_to_string(path)?;
    let config: AppConfig = serde_json::from_str(&content)?;
    validate_config(&config)?;
    Ok(config)
}

/// Resolve the desktop's stored paths against the configuration directory.
/// The caller selects this policy explicitly for an existing desktop account.
pub fn resolve_desktop_data_paths(config: &mut AppConfig, path: &Path) -> Result<(), AppError> {
    let absolute = std::path::absolute(path)?;
    let base = absolute.parent().ok_or_else(|| {
        AppError::Config("desktop config requires a parent directory".into())
    })?;
    let resolve = |value: &str| -> Result<String, AppError> {
        let path = Path::new(value);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else if path.has_root() || matches!(path.components().next(), Some(std::path::Component::Prefix(_))) {
            return Err(AppError::Config("desktop data path must be absolute or relative to its configuration directory".into()));
        } else {
            base.join(path)
        };
        resolved.into_os_string().into_string().map_err(|_| {
            AppError::Config("desktop data path cannot be represented as Unicode".into())
        })
    };
    let data_dir = resolve(&config.data_dir)?;
    let journal_path = resolve(&config.journal_path)?;
    let emergency_lock_path = resolve(&config.emergency_lock_path)?;
    config.data_dir = data_dir;
    config.journal_path = journal_path;
    config.emergency_lock_path = emergency_lock_path;
    Ok(())
}

pub fn load_desktop_account_config(path: &Path) -> Result<AppConfig, AppError> {
    let mut config = load_config(path)?;
    resolve_desktop_data_paths(&mut config, path)?;
    Ok(config)
}

pub fn validate_config_errors(config: &AppConfig) -> Vec<String> {
    let mut errors = Vec::new();
    if config.risk.max_capital.0 <= 0 {
        errors.push("max_capital must be positive".to_string());
    }
    if config.risk.max_order_size.0 <= 0 {
        errors.push("max_order_size must be positive".to_string());
    }
    if config.risk.max_position_exposure.0 <= 0 {
        errors.push("max_position_exposure must be positive".to_string());
    }
    if config.risk.max_daily_loss.0 <= 0 {
        errors.push("max_daily_loss must be positive".to_string());
    }
    if config.risk.max_drawdown.0 <= 0 {
        errors.push("max_drawdown must be positive".to_string());
    }
    if config.risk.max_mtm_drawdown.0 <= 0 {
        errors.push("max_mtm_drawdown must be positive".to_string());
    }
    if config.risk.max_mark_age_ms == 0 {
        errors.push("max_mark_age_ms must be positive".to_string());
    }
    if config.risk.stale_data_threshold_ms == 0 {
        errors.push("stale_data_threshold_ms must be positive".to_string());
    }
    if config.risk.max_order_rate_per_sec == 0 {
        errors.push("max_order_rate_per_sec must be positive".to_string());
    }
    if config.risk.live_trading_enabled {
        errors.push(
            "live_trading_enabled must be false (live trading disabled by default)".to_string(),
        );
    }
    match derive_account_id_checked(config.risk.session_id) {
        Err(AppError::Config(reason)) => errors.push(reason),
        Err(other) => errors.push(other.to_string()),
        Ok(_) => {}
    }
    match validate_virtual_capital(config.demo_capital, config.risk.live_trading_enabled) {
        Err(AppError::Config(reason)) => errors.push(reason),
        Err(other) => errors.push(other.to_string()),
        Ok(_) => {}
    }
    errors
}

/// Validates user-defined virtual starting capital at the service boundary.
/// Fail-closed: zero/negative capital is rejected, live trading is rejected
/// (SIMULATION_ONLY), and the i64 paise bound is enforced by the checked parser.
pub fn validate_virtual_capital(amount: Money, live_trading_enabled: bool) -> Result<Money, AppError> {
    if live_trading_enabled {
        return Err(AppError::Config(
            "virtual capital is simulation-only: live trading must remain disabled".into(),
        ));
    }
    if amount.0 <= 0 {
        return Err(AppError::Config("virtual capital must be greater than zero".into()));
    }
    Ok(amount)
}

/// Parse a user-entered virtual capital string ("rupees.paise", up to two
/// decimals) into checked integer paise. Negative, signed, malformed, trailing
/// dot, zero, and overflow inputs are rejected fail-closed without panicking.
pub fn parse_virtual_capital(input: &str) -> Result<Money, String> {
    // Reject leading/trailing whitespace strictly (matching core_types::parse_scaled_decimal).
    if input.is_empty() {
        return Err("Enter a positive INR amount.".into());
    }
    if input.starts_with('-') || input.starts_with('+') {
        return Err("Enter a positive unsigned INR amount.".into());
    }
    let (rupees, fraction) = match input.split_once('.') {
        Some((r, f)) if f.is_empty() => {
            return Err("Enter at least one digit after the decimal point.".into());
        }
        Some((r, f)) => (r, f),
        None => (input, ""),
    };
    if rupees.is_empty()
        || !rupees.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 2
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("Enter a positive INR amount with at most two decimal places.".into());
    }
    let rupees_val: i64 = rupees
        .parse()
        .map_err(|_| "virtual capital amount is too large".to_string())?;
    let frac_paise: i64 = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<i64>().map_err(|_| "invalid decimal digits".to_string())? * 10,
        _ => fraction.parse::<i64>().map_err(|_| "invalid decimal digits".to_string())?,
    };
    let paise = rupees_val
        .checked_mul(100)
        .and_then(|r| r.checked_add(frac_paise))
        .ok_or_else(|| "virtual capital exceeds the i64 paise bound".to_string())?;
    if paise <= 0 {
        return Err("virtual capital must be greater than zero".into());
    }
    Ok(Money(paise))
}

pub fn validate_config(config: &AppConfig) -> Result<(), AppError> {
    let errors = validate_config_errors(config);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(AppError::Config(errors.join("; ")))
    }
}

pub fn save_config(config: &AppConfig, path: &Path) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = serde_json::to_string_pretty(config)?;
    fs::write(path, content)?;
    Ok(())
}

pub fn check_emergency_lock(path: &Path) -> Result<bool, AppError> {
    Ok(path.try_exists()?)
}

/// Commit emergency intent from any process without constructing a mutable OMS.
pub fn request_emergency_stop(config: &AppConfig) -> Result<(), AppError> {
    validate_config(config)?;
    let db_path = Path::new(&config.journal_path).with_extension("sqlite");
    event_journal::EventJournal::request_emergency_stop(&db_path)?;
    Ok(())
}

pub fn engage_emergency_lock(path: &Path) -> Result<(), AppError> {
    use std::io::Write;
    reject_reparse_components(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            write!(file, "{}", current_timestamp_ms())?;
            file.sync_all()?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn disengage_emergency_lock(path: &Path) -> Result<(), AppError> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

const OMS_DERIVE_CLAMP_COLLISION_SESSIONS: [u64; 2] =
    [6_359_183_157_047_340_434, 13_960_766_469_387_642_820];

fn checked_identity_ids(session_id: u128) -> Result<(u64, u64), String> {
    if session_id == 0 {
        return Err("session_id must be non-zero".to_string());
    }
    let session64 = checked_u128_to_u64(session_id).map_err(|_| {
        format!(
            "session_id {} exceeds u64 stored identity domain (hi={} would be discarded by legacy truncation)",
            session_id,
            session_id >> 64
        )
    })?;
    if session64 > i64::MAX as u64 {
        return Err(format!(
            "session_id {} exceeds i64 INTEGER storage domain",
            session64
        ));
    }
    if OMS_DERIVE_CLAMP_COLLISION_SESSIONS.contains(&session64) {
        return Err(format!(
            "session_id {} maps to the OMS derive clamp-collision account; choose a different session_id",
            session64
        ));
    }
    let account_id = oms::derive_account_id(session64);
    if account_id > i64::MAX as u64 {
        return Err(format!(
            "session_id {} derives account_id {} exceeding i64 INTEGER storage domain; choose a different session_id",
            session64, account_id
        ));
    }
    Ok((session64, account_id))
}

pub fn derive_account_id_checked(session_id: u128) -> Result<u64, AppError> {
    checked_identity_ids(session_id)
        .map(|(_, account_id)| account_id)
        .map_err(AppError::Config)
}

pub fn checked_storage_session_id(session_id: u128) -> Result<u64, AppError> {
    checked_identity_ids(session_id)
        .map(|(session64, _)| session64)
        .map_err(AppError::Config)
}

/// Canonical INR display for an optional amount. `None` is "Unavailable",
/// never a fabricated zero.
pub fn format_money_option_inr(value: &Option<Money>) -> String {
    match value {
        Some(m) => m.to_inr_decimal_string(),
        None => "Unavailable".to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataFreshness {
    Fresh,
    Stale,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageHealth {
    Healthy,
    NoJournal,
    Blocked,
    Unknown,
}

impl StorageHealth {
    pub fn as_str(&self) -> &'static str {
        match self {
            StorageHealth::Healthy => "healthy",
            StorageHealth::NoJournal => "no_journal",
            StorageHealth::Blocked => "blocked",
            StorageHealth::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryState {
    Ready,
    Blocked,
}

impl RecoveryState {
    pub fn as_str(&self) -> &'static str {
        match self {
            RecoveryState::Ready => "ready",
            RecoveryState::Blocked => "blocked",
        }
    }
}

/// Immutable, coherent point-in-time view of the account. All fields are
/// captured under the service's single ownership lock-step: a snapshot can
/// never mix values from two different ledger generations. `generation`
/// increments on every mutation so consumers can poll cheaply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSnapshot {
    pub schema_version: String,
    pub trading_classification: String,
    pub account_id: u64,
    pub session_id: u128,
    pub session_state: SessionStatus,
    pub generation: u64,
    pub cash_balance: Option<Money>,
    pub available_funds: Option<Money>,
    pub reserved_funds: Option<Money>,
    pub position_cost_basis: Option<Money>,
    pub market_value: Option<Money>,
    pub account_equity: Option<Money>,
    pub realized_pnl: Option<Money>,
    pub unrealized_pnl: Option<Money>,
    pub net_pnl: Option<Money>,
    #[serde(default)]
    pub gross_pnl: Option<Money>,
    pub fees: Option<Money>,
    pub risk_status: String,
    pub emergency_lock: bool,
    pub storage_health: StorageHealth,
    pub recovery_state: RecoveryState,
    pub recovery_error: Option<String>,
    pub last_update_ms: u64,
    pub data_freshness: DataFreshness,
    pub starting_capital: Option<Money>,
    pub positions: Vec<OmsPosition>,
    #[serde(default)]
    pub feed_status: String,
}

/// Immutable generation snapshot (M05 W16): an owned, coherent bundle of
/// the account view, the W14 per-position valuation evidence, the
/// explicit mark bindings, and the freshness deadline, all evaluated at
/// `generated_at_ms` against one service state. Once returned it never
/// changes; later market/account mutations only affect later snapshots.
/// `freshness_deadline_ms` is the earliest `source_time + issuer
/// max_mark_age` over bound marks (`None` when no bound mark exists):
/// at or after that instant the valuation must be re-read — the same
/// generation re-evaluated later yields stale/unknown, never renewed
/// freshness. When flat, coverage is vacuously complete and the
/// deadline is `None` if no instrument is bound. Serialize-only:
/// `PositionValuation` has no `Deserialize` (W14), so this bundle is
/// an output view, never an input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GenerationSnapshot {
    pub schema_version: String,
    pub trading_classification: String,
    pub generation: u64,
    pub market_generation: u64,
    pub generated_at_ms: u64,
    pub freshness_deadline_ms: Option<u64>,
    pub data_freshness: DataFreshness,
    pub complete: bool,
    pub mark_bindings: Vec<(String, String)>,
    pub position_valuations: Vec<PositionValuation>,
    pub book_analytics: Option<BookAnalyticsSnapshot>,
    pub account: AccountSnapshot,
}

/// Backend-owned projection of one position's valuation evidence for
/// presentation. Consumers outside this crate never need OMS types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PositionValuationView {
    pub instrument_id: String,
    pub quantity: Qty,
    pub cost_basis: Money,
    /// `fresh`, `stale`, `future_source_time`, `missing`, `duplicate_marks`,
    /// `invalid_mark` or `overflow`.
    pub state: String,
    pub market_value: Option<Money>,
    pub unrealized_pnl: Option<Money>,
    pub source_time_ms: Option<u64>,
}

impl GenerationSnapshot {
    pub fn position_valuation_views(&self) -> Vec<PositionValuationView> {
        self.position_valuations
            .iter()
            .map(|v| {
                let (state, market_value, unrealized_pnl, source_time_ms) = match &v.state {
                    PositionValuationState::Fresh {
                        market_value,
                        unrealized_pnl,
                        source_time_ms,
                        ..
                    } => (
                        "fresh",
                        Some(*market_value),
                        Some(*unrealized_pnl),
                        Some(*source_time_ms),
                    ),
                    PositionValuationState::Stale { source_time_ms } => {
                        ("stale", None, None, Some(*source_time_ms))
                    }
                    PositionValuationState::FutureSourceTime { source_time_ms } => {
                        ("future_source_time", None, None, Some(*source_time_ms))
                    }
                    PositionValuationState::Missing => ("missing", None, None, None),
                    PositionValuationState::DuplicateMarks => ("duplicate_marks", None, None, None),
                    PositionValuationState::InvalidMark => ("invalid_mark", None, None, None),
                    PositionValuationState::Overflow => ("overflow", None, None, None),
                };
                PositionValuationView {
                    instrument_id: v.instrument_id.clone(),
                    quantity: v.quantity,
                    cost_basis: v.cost_basis,
                    state: state.to_string(),
                    market_value,
                    unrealized_pnl,
                    source_time_ms,
                }
            })
            .collect()
    }
}

/// Compact backend-owned book analytics snapshot (W11 DTO). Mirrors
/// `market_data::BookAnalytics` without exposing the feed/book internals.
/// All fields are optional/unknown; never fabricated zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookAnalyticsSnapshot {
    pub best_bid_paise: Option<i64>,
    pub best_ask_paise: Option<i64>,
    pub source_class: Option<SourceClass>,
    pub sequence: Option<u64>,
    pub spread_paise: Option<i64>,
    pub mid_price_paise: Option<i64>,
    pub spread_bps: Option<i64>,
    pub bid_depth_qty: Option<i64>,
    pub bid_depth_levels: usize,
    pub ask_depth_qty: Option<i64>,
    pub ask_depth_levels: usize,
    pub imbalance_ratio_bps: Option<i64>,
    pub volatility_rms_bps: Option<i64>,
    pub update_rate: Option<u64>,
}

impl From<&MarketBookAnalytics> for BookAnalyticsSnapshot {
    fn from(a: &MarketBookAnalytics) -> Self {
        Self {
            best_bid_paise: None,
            best_ask_paise: None,
            source_class: None,
            sequence: None,
            spread_paise: a.spread.map(|s| s.paise),
            mid_price_paise: a.mid_price.map(|m| m.paise),
            spread_bps: a.spread_bps.map(|b| b.bps),
            bid_depth_qty: a.bid_depth.map(|d| d.total_qty),
            bid_depth_levels: a.bid_depth.map(|d| d.levels_count).unwrap_or(0),
            ask_depth_qty: a.ask_depth.map(|d| d.total_qty),
            ask_depth_levels: a.ask_depth.map(|d| d.levels_count).unwrap_or(0),
            imbalance_ratio_bps: a.imbalance.map(|i| i.ratio_bps),
            volatility_rms_bps: a.volatility.map(|v| v.rms_return_bps),
            update_rate: a.update_rate,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskStateView {
    pub schema_version: String,
    pub trading_classification: String,
    pub account_id: u64,
    pub session_id: u128,
    pub emergency_lock: bool,
    pub recovery_blocked: bool,
    pub risk_status: String,
    pub cash_balance: Option<Money>,
    pub available_funds: Option<Money>,
    pub reserved_funds: Option<Money>,
    pub realized_pnl: Option<Money>,
    pub daily_pnl: Option<Money>,
    pub cumulative_fees: Option<Money>,
    pub max_peak_equity: Option<Money>,
    pub max_capital: Money,
    pub max_order_size: Money,
    pub max_position_exposure: Money,
    pub max_daily_loss: Money,
    pub max_drawdown: Money,
    pub max_mtm_drawdown: Money,
    pub max_mark_age_ms: u64,
    pub stale_data_threshold_ms: u64,
    pub max_order_rate_per_sec: u32,
    pub live_trading_enabled: bool,
    pub processed_decision_count: usize,
    pub positions_count: usize,
}

/// Upper bound on distinct symbols tracked for observed-trade OHLC bars.
pub const MAX_OHLC_SYMBOLS: usize = 64;
/// Upper bound on retained OHLC bars per symbol (oldest evicted first).
pub const MAX_OHLC_BARS_PER_SYMBOL: usize = 1024;
/// Default OHLC bucket width (1 minute).
pub const DEFAULT_OHLC_BUCKET_MS: u64 = 60_000;

/// One observed-trade OHLC bar aggregated from accepted `SourceEvent::Trade`
/// events. Never fabricated from quotes, mid-prices, or snapshots without trades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OhlcBarView {
    pub bucket_start_ms: u64,
    pub open_paise: i64,
    pub high_paise: i64,
    pub low_paise: i64,
    pub close_paise: i64,
    pub volume_qty: i64,
}

/// Immutable read-only projection of observed-trade OHLC bars for one symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OhlcSeriesView {
    pub symbol: String,
    pub bucket_ms: u64,
    pub bars: Vec<OhlcBarView>,
    pub available: bool,
}

/// Honest qualification status projection (V6-18 / Goal K screen).
///
/// This build has no eligible real NSE dataset and no independently reviewed
/// qualified strategy registered, so the truthful status is `UNQUALIFIED`.
/// Qualification can never be bypassed by an AI proposal or an experiment
/// artifact; the value is derived from the backend registry, not supplied by
/// the caller or by AI.
#[derive(Clone, Debug, PartialEq)]
pub struct QualificationStatusView {
    pub schema_version: String,
    /// Overall six-state: EMPTY, QUALIFIED, REJECTED, INVALID_EXPERIMENT,
    /// INSUFFICIENT_EVIDENCE, MALFORMED_SCHEMA (UNQUALIFIED for the honest
    /// missing-manifest case, which is also EMPTY).
    pub state: String,
    pub qualification_status: String,
    pub qualified_strategy_count: usize,
    pub registered_strategy_count: usize,
    pub eligible_dataset_available: bool,
    pub independent_review_complete: bool,
    pub reason: String,
    pub simulation_only: bool,
    pub authorizes_live_trading: bool,
    pub mutates_oms_or_risk: bool,
    /// Load/parse error for the optional qualification manifest, if any.
    /// `None` when no manifest was attempted or it loaded cleanly.
    pub manifest_load_error: Option<String>,
    /// Per-experiment projection entries from the authoritative registry.
    pub experiments: Vec<QualificationExperimentView>,
}

/// One experiment in the read-only qualification projection (V6-18).
/// Derived from the authoritative checkpoint outcomes + registry manifest/result;
/// never fabricated, always SIMULATION_ONLY, authorizes no live trading.
#[derive(Clone, Debug, PartialEq)]
pub struct QualificationExperimentView {
    pub experiment_id: String,
    pub attempt_id: String,
    pub strategy_identity: serde_json::Value,
    pub candidate_sha256: Option<String>,
    pub stage: Option<String>,
    pub outcome: String,
    pub failed_checks: Vec<String>,
    pub reason: String,
    pub sample_info: Option<serde_json::Value>,
    pub trial_count: usize,
    pub cost_assumptions: Option<serde_json::Value>,
    pub identity_resolved: bool,
    pub simulation_only: bool,
    pub authorizes_live_trading: bool,
    pub mutates_oms_or_risk: bool,
}

#[derive(serde::Deserialize)]
struct ProjectionFile {
    schema_version: String,
    #[serde(default)]
    qualification_status: Option<String>,
    #[serde(default)]
    registered_strategy_count: Option<usize>,
    #[serde(default)]
    qualified_strategy_count: Option<usize>,
    #[serde(default)]
    eligible_dataset_available: Option<bool>,
    #[serde(default)]
    independent_review_complete: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    simulation_only: Option<bool>,
    #[serde(default)]
    authorizes_live_trading: Option<bool>,
    #[serde(default)]
    mutates_oms_or_risk: Option<bool>,
    #[serde(default)]
    experiments: Vec<ProjectionExperiment>,
}

#[derive(serde::Deserialize)]
struct ProjectionExperiment {
    experiment_id: String,
    #[serde(default)]
    attempt_id: Option<String>,
    #[serde(default)]
    strategy_identity: Option<serde_json::Value>,
    #[serde(default)]
    candidate_sha256: Option<String>,
    #[serde(default)]
    stage: Option<String>,
    outcome: String,
    #[serde(default)]
    failed_checks: Vec<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    sample_info: Option<serde_json::Value>,
    #[serde(default)]
    trial_count: Option<usize>,
    #[serde(default)]
    cost_assumptions: Option<serde_json::Value>,
    #[serde(default)]
    identity_resolved: Option<bool>,
    #[serde(default)]
    simulation_only: Option<bool>,
    #[serde(default)]
    authorizes_live_trading: Option<bool>,
    #[serde(default)]
    mutates_oms_or_risk: Option<bool>,
}

#[derive(serde::Deserialize)]
struct QualificationPublicationFile {
    status: String,
    #[serde(default)]
    projection_sha256: Option<String>,
}

/// Fail-closed bounded projection reader: rejects symlinks, requires a
/// regular file, bounds size (limit+1), and distinguishes ErrorKind::NotFound
/// from other I/O errors.
const MAX_PROJECTION_BYTES: u64 = 16 * 1024 * 1024;

fn read_bounded_projection_file(path: &Path, limit: u64) -> Result<String, String> {
    event_journal::reject_reparse_components(path)
        .map_err(|e| format!("unsafe projection path {}: {e}", path.display()))?;
    if path.is_symlink() {
        return Err(format!("projection path is a symlink; refusing {}", path.display()));
    }
    let metadata = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return if e.kind() == std::io::ErrorKind::NotFound {
                Err(format!("projection file not found: {}", path.display()))
            } else {
                Err(format!("projection I/O error: {e}"))
            };
        }
    };
    if !metadata.file_type().is_file() {
        return Err(format!("projection path is not a regular file: {}", path.display()));
    }
    if metadata.len() > limit {
        return Err(format!(
            "projection file exceeds size bound ({} bytes): {}",
            limit,
            path.display()
        ));
    }
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return Err(format!("projection open error: {e}")),
    };
    let mut content = String::new();
    if let Err(e) = file.take(limit + 1).read_to_string(&mut content) {
        return Err(format!("projection read error: {e}"));
    }
    if content.len() > limit as usize {
        return Err(format!(
            "projection file exceeds size bound ({} bytes): {}",
            limit,
            path.display()
        ));
    }
    Ok(content)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// A projection is authoritative only when the publisher recorded an OK
/// publication whose projection_sha256 matches the manifest digest. A missing
/// publication record is allowed for non-QUALIFIED legacy views but never for
/// QUALIFIED: fail closed rather than show a stale qualification.
fn qualification_publication_block_reason(
    manifest_path: &Path,
    manifest_content: &str,
    view: &QualificationStatusView,
) -> Option<String> {
    let publication_path = manifest_path.with_file_name("qualification_projection_publication.json");
    let content = match read_bounded_projection_file(&publication_path, MAX_PROJECTION_BYTES) {
        Ok(c) => c,
        Err(e) => {
            return if e.starts_with("projection file not found") && view.qualification_status == "QUALIFIED" {
                Some(
                    "qualification publication record missing; refusing to trust a QUALIFIED projection"
                        .to_string(),
                )
            } else if e.starts_with("projection file not found") {
                None
            } else {
                Some(format!("qualification publication unavailable: {e}"))
            };
        }
    };
    let publication: QualificationPublicationFile = match serde_json::from_str(&content) {
        Ok(publication) => publication,
        Err(err) => return Some(format!("qualification publication is unreadable: {err}")),
    };
    if publication.status != "OK" {
        return Some(format!(
            "qualification publication status is {}; refusing stale projection",
            publication.status
        ));
    }
    // projection_sha256 verification: when QUALIFIED, the publication must
    // record a projection_sha256 that matches the manifest digest; a missing
    // or mismatched digest fails closed (never trust a stale QUALIFIED).
    if view.qualification_status == "QUALIFIED" {
        let recorded = match &publication.projection_sha256 {
            Some(r) => r,
            None => {
                return Some(
                    "qualification publication missing projection_sha256; refusing to trust a QUALIFIED projection"
                        .to_string(),
                )
            }
        };
        let actual = sha256_hex(manifest_content.as_bytes());
        if recorded.trim() != actual {
            return Some(format!(
                "qualification projection sha256 digest mismatch (recorded={recorded}, actual={actual}); refusing stale projection"
            ));
        }
    }
    None
}

/// Parse and validate the V6-18 qualification projection, mapping it to the
/// six UI states with fail-closed precedence
/// INVALID_EXPERIMENT > INSUFFICIENT_EVIDENCE > QUALIFIED > REJECTED > EMPTY.
/// A QUALIFIED claim without a resolved identity is downgraded to INVALID.
fn parse_qualification_projection(content: &str) -> Result<QualificationStatusView, String> {
    if content.len() > MAX_PROJECTION_BYTES as usize {
        return Err(format!(
            "qualification projection exceeds size bound of {MAX_PROJECTION_BYTES} bytes"
        ));
    }
    let file: ProjectionFile = serde_json::from_str(content)
        .map_err(|e| format!("malformed qualification projection: {e}"))?;
    if file.schema_version != "v1" {
        return Err(format!(
            "unsupported qualification projection schema_version={:?}",
            file.schema_version
        ));
    }
    // Entry-level fail-closed: a projection must be explicitly simulation-only.
    if file.simulation_only != Some(true) {
        return Err("projection simulation_only must be true; refusing to parse".to_string());
    }
    if file.authorizes_live_trading == Some(true) {
        return Err("projection claims forbidden live trading authority".to_string());
    }
    if file.mutates_oms_or_risk == Some(true) {
        return Err("projection claims forbidden OMS or risk mutation authority".to_string());
    }
    let mut experiments: Vec<QualificationExperimentView> = Vec::new();
    let mut any_invalid = false;
    let mut any_insufficient = false;
    let mut any_rejected = false;
    let mut any_qualified = false;
    let projection_simulation_only = file.simulation_only.unwrap_or(false);
    for pe in &file.experiments {
        let identity_resolved = pe.identity_resolved.unwrap_or(false);
        let experiment_simulation_only = pe.simulation_only.unwrap_or(false);
        let mut failed = pe.failed_checks.clone();
        let mut reason = pe.reason.clone().unwrap_or_default();
        let mut effective = pe.outcome.clone();
        if pe.outcome == "QUALIFIED" && !identity_resolved {
            effective = "INVALID_EXPERIMENT".to_string();
            failed.push("identity_unresolved".to_string());
            reason = "Qualified claim without resolved experiment identity; invalidated.".to_string();
            any_invalid = true;
        }
        if !experiment_simulation_only {
            effective = "INVALID_EXPERIMENT".to_string();
            failed.push("simulation_only_not_true".to_string());
            reason = "Experiment is not simulation-only; invalidated.".to_string();
            any_invalid = true;
        }
        if !projection_simulation_only {
            effective = "INVALID_EXPERIMENT".to_string();
            failed.push("projection_simulation_only_not_true".to_string());
            reason = "Projection is not simulation-only; invalidated.".to_string();
            any_invalid = true;
        }
        let claims_live_trading = pe.authorizes_live_trading == Some(true);
        let claims_mutation = pe.mutates_oms_or_risk == Some(true);
        if claims_live_trading {
            failed.push("authorizes_live_trading_true".to_string());
        }
        if claims_mutation {
            failed.push("mutates_oms_or_risk_true".to_string());
        }
        if claims_live_trading || claims_mutation {
            effective = "INVALID_EXPERIMENT".to_string();
            reason = "Experiment claims authority outside SIMULATION_ONLY.".to_string();
        }
        match effective.as_str() {
            "INVALID_EXPERIMENT" => any_invalid = true,
            "INSUFFICIENT_EVIDENCE" => any_insufficient = true,
            "REJECTED" => any_rejected = true,
            "QUALIFIED" => any_qualified = true,
            other => {
                // Unknown outcome string is treated as invalid, never qualified.
                let _ = other;
                any_invalid = true;
                effective = "INVALID_EXPERIMENT".to_string();
                failed.push("unknown_outcome".to_string());
            }
        }
        experiments.push(QualificationExperimentView {
            experiment_id: pe.experiment_id.clone(),
            attempt_id: pe.attempt_id.clone().unwrap_or_default(),
            strategy_identity: pe.strategy_identity.clone().unwrap_or(serde_json::Value::Null),
            candidate_sha256: pe.candidate_sha256.clone(),
            stage: pe.stage.clone(),
            outcome: effective,
            failed_checks: failed,
            reason,
            sample_info: pe.sample_info.clone(),
            trial_count: pe.trial_count.unwrap_or(0),
            cost_assumptions: pe.cost_assumptions.clone(),
            identity_resolved,
            simulation_only: experiment_simulation_only,
            // A projection is descriptive only; it can never authorize live
            // trading or mutate OMS/risk, regardless of its claims.
            authorizes_live_trading: false,
            mutates_oms_or_risk: false,
        });
    }
    // Fail-closed aggregate precedence, consistent with the Python producer.
    let overall = if any_invalid {
        "INVALID_EXPERIMENT"
    } else if any_insufficient {
        "INSUFFICIENT_EVIDENCE"
    } else if any_qualified {
        "QUALIFIED"
    } else if any_rejected {
        "REJECTED"
    } else if experiments.is_empty() {
        "EMPTY"
    } else {
        "UNQUALIFIED"
    };
    let qualified_count = experiments.iter().filter(|e| e.outcome == "QUALIFIED").count();
    let reason = match overall {
        "EMPTY" => "No authoritative qualification projection found.".to_string(),
        "INVALID_EXPERIMENT" => "At least one experiment failed identity or SIMULATION_ONLY validation.".to_string(),
        "QUALIFIED" => format!("{qualified_count} qualified experiment(s) under authoritative V6-18 outcomes."),
        "INSUFFICIENT_EVIDENCE" => "One or more experiments have insufficient evidence; none qualified.".to_string(),
        "REJECTED" => "One or more experiments rejected; none qualified.".to_string(),
        other => file.reason.clone().unwrap_or_else(|| format!("No qualified experiment ({other}).")),
    };
    Ok(QualificationStatusView {
        schema_version: file.schema_version.clone(),
        state: overall.to_string(),
        qualification_status: overall.to_string(),
        qualified_strategy_count: qualified_count,
        registered_strategy_count: experiments.len(),
        eligible_dataset_available: file.eligible_dataset_available.unwrap_or(false),
        independent_review_complete: file.independent_review_complete.unwrap_or(false),
        reason,
        simulation_only: projection_simulation_only,
        authorizes_live_trading: false, // a projection never authorizes live trading
        mutates_oms_or_risk: false,
        manifest_load_error: None,
        experiments,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinancialHistoryEntry {
    pub order_id: u64,
    pub symbol: String,
    pub side: String,
    pub price: Price,
    pub qty: Qty,
    pub filled_qty: Qty,
    pub state: String,
    pub reserved_capital: Money,
    pub created_at_ns: u64,
    pub updated_at_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinancialHistory {
    pub schema_version: String,
    pub trading_classification: String,
    pub account_id: u64,
    pub session_id: u128,
    pub generated_at_ms: u64,
    pub total_order_count: usize,
    pub entries: Vec<FinancialHistoryEntry>,
    pub starting_capital: Option<Money>,
    pub cash_balance: Option<Money>,
    pub realized_pnl: Option<Money>,
    pub cumulative_fees: Option<Money>,
    pub positions: Vec<OmsPosition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlEventKind {
    ServiceOpened,
    SimulationStarted,
    SimulationPaused,
    SimulationResumed,
    SimulationStopped,
    SimulationFaulted,
    DemoStep,
    SimulatorTick,
    MarksUpdated,
    EmergencyLockEngaged,
    ReduceOnlyExitSubmitted,
    EmergencyUnlocked,
    MarketFeedAction,
    /// Emitted when the bounded event-sink channel is full and a ControlEvent
    /// could not be forwarded to subscribers. The dropped event itself remains
    /// in the retained activity log; this marker makes drops visible in the
    /// audit trail.
    EventsDropped { count: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlEvent {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub kind: ControlEventKind,
    pub title: String,
    pub detail: Option<String>,
    pub critical: bool,
    #[serde(default)]
    pub feed_action: Option<FeedAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEventView {
    pub id: i64,
    pub event_type: String,
    pub payload: String,
    pub classification: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityAndAuditEvents {
    pub activity: Vec<ControlEvent>,
    pub audit_events: Vec<AuditEventView>,
    pub dropped_event_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationValidationView {
    pub schema_version: String,
    pub trading_classification: String,
    pub valid: bool,
    pub errors: Vec<String>,
    pub live_trading_enabled: bool,
    pub session_id: u128,
    pub bound_to_open_service: bool,
}

/// Plain view-model mirror of desktop-ui `AccountSummaryData` (same field
/// names/types) so the future GUI wiring is a mechanical 1:1 mapping with
/// no logic in between.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountSummaryViewData {
    pub account_value: Option<Money>,
    pub net_pnl: Option<Money>,
    pub available_funds: Option<Money>,
    pub cash_balance: Option<Money>,
}

impl From<&AccountSnapshot> for AccountSummaryViewData {
    fn from(s: &AccountSnapshot) -> Self {
        Self {
            account_value: s.account_equity,
            net_pnl: s.net_pnl,
            available_funds: s.available_funds,
            cash_balance: s.cash_balance,
        }
    }
}

/// Plain view-model mirror of desktop-ui `RiskSummaryData` fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskSummaryViewData {
    pub status_label: String,
    pub max_daily_loss: Option<Money>,
    pub max_position_exposure: Option<Money>,
    pub available_funds: Option<Money>,
    pub emergency_locked: bool,
}

impl From<&RiskStateView> for RiskSummaryViewData {
    fn from(r: &RiskStateView) -> Self {
        Self {
            status_label: r.risk_status.clone(),
            max_daily_loss: Some(r.max_daily_loss),
            max_position_exposure: Some(r.max_position_exposure),
            available_funds: r.available_funds,
            emergency_locked: r.emergency_lock,
        }
    }
}

/// Plain mirror of desktop-ui `ActivityItem` (kind mapping to the GUI's
/// `StatusKind` is a mechanical match in W05 wiring).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityViewItem {
    pub timestamp_label: String,
    pub title: String,
    pub detail: Option<String>,
    pub kind: ControlEventKind,
    pub critical: bool,
}

pub fn activity_items_from_events(events: &[ControlEvent]) -> Vec<ActivityViewItem> {
    events
        .iter()
        .map(|e| ActivityViewItem {
            timestamp_label: e.timestamp_ms.to_string(),
            title: e.title.clone(),
            detail: e.detail.clone(),
            kind: e.kind,
            critical: e.critical,
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub struct DemoResult {
    pub schema_version: &'static str,
    pub classification: &'static str,
    pub valid_order_id: Option<u64>,
    pub valid_order_filled: bool,
    pub invalid_order_rejected: bool,
    pub starting_capital: Money,
    pub final_cash_balance: Money,
    pub realized_pnl: Money,
    pub cumulative_fees: Money,
    pub reserved_funds: Money,
    pub available_funds: Money,
    pub equity: Option<Money>,
    pub unrealized_pnl: Option<Money>,
    pub net_pnl: Option<Money>,
    pub final_positions: Vec<OmsPosition>,
    pub events: Vec<String>,
}

/// Result of the explicit offline feed demo. Contains the applied
/// event count, the bound stream/instrument, and the computed book
/// analytics from the normalizer state. All fields are optional/unknown;
/// never fabricated zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflineFeedDemoResult {
    pub schema_version: &'static str,
    pub classification: &'static str,
    pub stream_id: String,
    pub instrument_id: String,
    pub applied_events: usize,
    pub book_analytics: BookAnalyticsSnapshot,
}

#[derive(Debug, Clone)]
pub struct EmergencyLockView {
    pub canceled_order_ids: Vec<u64>,
    pub unknown_order_ids: Vec<u64>,
    pub emergency_locked: bool,
    pub preserved_positions: Vec<OmsPosition>,
    pub lock_path: String,
    pub snapshot: AccountSnapshot,
}

/// Every normal UI/CLI/worker operation. Handled only by `ControlService`.
#[derive(Debug, Clone)]
pub enum ControlCommand {
    ReadAccountSnapshot,
    ReadCurrentSession,
    StartSimulation,
    PauseSimulation,
    ResumeSimulation,
    StopSimulation,
    StartSupervisedSimulation {
        stream_id: String,
        instrument_id: String,
    },
    StartMarketFeed {
        stream_id: String,
        instrument_id: String,
    },
    StopMarketFeed,
    PollMarketFeed {
        jitter_ms: u64,
    },
    MarketFeedTransportEvent {
        generation: u64,
        event: FeedTransportEvent,
        jitter_ms: u64,
    },
    EngageEmergencyLock,
    /// Cancel an active paper order through the OMS. Terminal or unknown
    /// orders are rejected by the OMS; reservation release is OMS-owned.
    CancelOrder {
        order_id: u64,
    },
    /// Submit a controlled reduce-only exit (SELL bounded by confirmed
    /// inventory). Permitted while the emergency latch is engaged.
    SubmitReduceOnlyExit {
        idempotency_key: String,
        symbol: String,
        price: Price,
        qty: Qty,
    },
    /// Request an authorized emergency unlock (explicit local operator
    /// boundary; the OMS re-validates reconciliation before clearing).
    UnlockEmergency {
        operator_authorized: bool,
        reason: String,
    },
    ReadFinancialHistory {
        limit: usize,
    },
    ReadRiskState,
    /// Read-only honest qualification status (V6-18/Goal K). Never authorizes.
    ReadQualificationStatus,
    /// Read-only observed-trade OHLC series projection for `symbol`.
    ReadOhlcSeries {
        symbol: String,
    },
    ReadActivityAndAuditEvents {
        limit: usize,
    },
    ValidateSimulationConfiguration {
        proposed: Option<AppConfig>,
    },
    RunDemoScenario,
    TickSimulation {
        delta_ns: u64,
        fixtures: Vec<FillFixture>,
    },
    /// Register validated offline instrument metadata (W04) with the
    /// owned normalizer. Read-only w.r.t. OMS/ledger: no orders, no
    /// positions, no risk-limit changes.
    RegisterMarketInstrument {
        metadata: RawInstrumentMetadata,
    },
    /// Apply a bounded batch of offline `SourceEvent`s (snapshot/delta/
    /// trade) through the owned normalizer at the command `now_ms`.
    /// Read-only w.r.t. OMS/ledger. Unregistered, stale, future,
    /// crossed, or binding-conflicting events are rejected fail-closed.
    ApplyMarketEvents {
        events: Vec<SourceEvent>,
    },
    ApplyMarketFeedEvents {
        generation: u64,
        events: Vec<SourceEvent>,
    },
    /// Read an immutable `GenerationSnapshot` at the command `now_ms`.
    ReadGenerationSnapshot,
    /// Request a deterministic AI explanation from the Tier 0 template
    /// provider (read-only, SIMULATION_ONLY, zero OMS/risk authority).
    Explain {
        context: GroundedContext,
    },
    /// Run a bounded explicit offline feed demo: register an instrument,
    /// apply a small deterministic sequence of snapshot/delta events via
    /// the normalizer's public APIs, and return the resulting book
    /// analytics populated from the normalizer state. No orders are
    /// submitted; no OMS/ledger/risk state is mutated.
    RunOfflineFeedDemo,
    Replay(ReplayCommand),
}

/// Transport callbacks accepted from a local read-only feed adapter.
/// Validated books are never caller-supplied; they enter through the normalizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedTransportEvent {
    Connected,
    MarketEligible(bool),
    Heartbeat,
    Failed(FeedFailure),
}

#[derive(Debug)]
pub enum ControlResponse {
    Snapshot(AccountSnapshot),
    Session(SessionState),
    MarketFeed {
        status: FeedStatus,
        action: FeedAction,
    },
    SimulationStarted {
        session: SessionState,
        snapshot: AccountSnapshot,
    },
    SimulationPaused {
        session: SessionState,
        snapshot: AccountSnapshot,
    },
    SimulationResumed {
        session: SessionState,
        snapshot: AccountSnapshot,
    },
    SimulationStopped {
        session: SessionState,
        snapshot: AccountSnapshot,
    },
    EmergencyLockEngaged(Box<EmergencyLockView>),
    /// Signed-out emergency acknowledgement contains no financial information.
    EmergencyAcknowledged { locked: bool },
    ReduceOnlyExitSubmitted {
        order_id: u64,
        snapshot: AccountSnapshot,
    },
    OrderCanceled {
        order_id: u64,
        snapshot: AccountSnapshot,
    },
    EmergencyUnlocked {
        snapshot: AccountSnapshot,
    },
    FinancialHistory(Box<FinancialHistory>),
    RiskState(Box<RiskStateView>),
    QualificationStatus(Box<QualificationStatusView>),
    OhlcSeries(Box<OhlcSeriesView>),
    ActivityAndAudit(Box<ActivityAndAuditEvents>),
    ConfigurationValidation(ConfigurationValidationView),
    DemoScenario(Box<DemoResult>),
    SimulatorTicked {
        snapshot: AccountSnapshot,
    },
    MarketInstrumentRegistered {
        snapshot: AccountSnapshot,
    },
    MarketEventsApplied {
        applied: usize,
        snapshot: AccountSnapshot,
    },
    GenerationSnapshot(Box<GenerationSnapshot>),
    OfflineFeedDemo(Box<OfflineFeedDemoResult>),
    Replay(Option<ReplayView>),
    Explanation(ai_provider::Explanation),
}

/// The authoritative owner of mutable financial state.
pub struct ControlService {
    config: AppConfig,
    oms: OrderManager,
    session: SessionState,
    /// Connection lifecycle only; all account and risk state remains in OMS.
    feed: FeedSupervisor,
    feed_required: bool,
    supervised_session: bool,
    feed_binding: Option<(String, String)>,
    emergency_reconciled: bool,
    /// Bounded offline market state (W11 normalizer, validated-metadata
    /// mode). Empty/no marks at open; never seeded with a demo mark.
    normalizer: Normalizer,
    market_observations: HashMap<String, (BoundedPriceHistory, BoundedUpdateRate)>,
    /// Bounded observed-trade OHLC bars keyed by instrument id.
    ohlc_bars: BTreeMap<String, VecDeque<OhlcBarView>>,
    /// Exactly one `(stream_id, instrument_id)` per bound instrument.
    mark_bindings: Vec<(String, String)>,
    /// Bumps on every successful register/apply and on a batch failure
    /// that applied a prefix or gap-invalidated a stream.
    market_generation: u64,
    activity: VecDeque<ControlEvent>,
    event_sequence: u64,
    generation: u64,
    last_update_ms: u64,
    demo_run_counter: u64,
    dropped_event_count: u64,
    event_sink: Option<SyncSender<ControlEvent>>,
    replay: Option<replay_control::ActiveReplay>,
    replay_run_id: u64,
    supervisor_pause_reason: Option<String>,
    health_guard: RuntimeHealthGuard,
    last_monotonic_ms: Option<u64>,
    last_heartbeat_ms: Option<u64>,
    /// Actor-owned bounded autonomous scheduler (persistent across ticks).
    bounded_scheduler: supervisor::BoundedAutonomousScheduler,
}

impl ControlService {
    pub fn open(config: AppConfig) -> Result<Self, AppError> {
        validate_config(&config)?;
        let session_id128 = config.risk.session_id;
        let instance_nonce = supervisor::generate_instance_nonce()?;
        let (session_id64, account_id) =
            checked_identity_ids(session_id128).map_err(AppError::Config)?;

        let data_path = Path::new(&config.data_dir);
        reject_reparse_components(data_path)?;
        fs::create_dir_all(data_path)?;

        // The OMS journal acquires the writer lock before schema or account work.
        let mut oms = OrderManager::open_blocked_on_error(
            config.risk.clone(),
            Some(PathBuf::from(&config.journal_path)),
            session_id64,
            account_id,
            config.demo_capital,
            SIM_START_NS,
        )?;
        oms.set_validated_fee_policy(config.paper_fee_policy);
        if let Some(reg) = config.charge_rule_registry.clone() {
            oms.set_charge_rule_registry(reg);
        }
        if let Some(ctx) = config.fee_resolution_context.clone() {
            oms.set_fee_resolution_context(ctx);
        }

        // Validated-metadata mode from the start, with an empty registry:
        // no instrument can yield a mark until explicitly registered.
        // The issuer freshness bound can only narrow the risk config's
        // bound, never exceed the 60 s hard maximum.
        let issuer_max_mark_age_ms = config.risk.max_mark_age_ms.min(HARD_MAX_MARK_AGE_MS);
        let normalizer = Normalizer::with_registry(
            MarketDataConfig::new(issuer_max_mark_age_ms)?,
            InstrumentRegistry::new(),
        );

        let replay_run_id = oms.max_matcher_run_id();
        let mut svc = Self {
            config,
            oms,
            session: SessionState::new(session_id128),
            feed: FeedSupervisor::new(),
            feed_required: false,
            supervised_session: false,
            feed_binding: None,
            emergency_reconciled: false,
            normalizer,
            market_observations: HashMap::new(),
            ohlc_bars: BTreeMap::new(),
            mark_bindings: Vec::new(),
            market_generation: 0,
            activity: VecDeque::new(),
            event_sequence: 0,
            generation: 0,
            last_update_ms: current_timestamp_ms(),
            demo_run_counter: 0,
            dropped_event_count: 0,
            event_sink: None,
            replay: None,
            replay_run_id,
            supervisor_pause_reason: None,
            health_guard: RuntimeHealthGuard::new(RuntimeHealthConfig::default()),
            last_monotonic_ms: None,
            last_heartbeat_ms: None,
            bounded_scheduler: supervisor::BoundedAutonomousScheduler::new(
                RuntimeHealthConfig::default().max_queue_depth,
                supervisor::CohortId(supervisor::encode_cohort_id("session", &[
                    &session_id128.to_string(),
                    &instance_nonce,
                ])),
            ),
        };

        svc.reconcile_emergency(current_timestamp_ms())?;
        if !svc.oms.is_recovery_blocked() && !svc.emergency_locked() {
            svc.cancel_active_entries(current_timestamp_ms())?;
        }
        svc.sync_session_gate();
        Ok(svc)
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn account_id(&self) -> u64 {
        self.oms.account_id()
    }

    pub fn session_state(&self) -> &SessionState {
        &self.session
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn market_generation(&self) -> u64 {
        self.market_generation
    }

    /// Explicit `(stream_id, instrument_id)` bindings, at most one stream
    /// per instrument. Read-only clone.
    pub fn mark_bindings(&self) -> Vec<(String, String)> {
        self.mark_bindings.clone()
    }

    /// Single fresh quote for an instrument from the owned normalizer state
    /// (exactly one stream binding required). `None` when unbound, duplicated,
    /// stale, future or missing.
    fn quote_for(&self, symbol: &str, now_ms: u64) -> Option<MarketDataSnapshot> {
        let mut streams = self.mark_bindings.iter().filter(|(_, instrument)| instrument == symbol);
        let (stream, _) = streams.next()?;
        if streams.next().is_some() {
            return None;
        }
        let mark = self.normalizer.usable_mark_at(stream, symbol, now_ms)?;
        Some(MarketDataSnapshot {
            instrument_id: symbol.to_string(),
            bid: mark.bid()?,
            ask: mark.ask()?,
            timestamp_ms: mark.source_time_ms(),
        })
    }

    /// Earliest freshness deadline over bound marks:
    /// `source_time_ms + issuer max_mark_age_ms` (checked). `None` when
    /// no bound mark is stored.
    pub fn freshness_deadline_ms(&self) -> Option<u64> {
        self.freshness_deadline_from(0)
    }

    fn freshness_deadline_from(&self, now_ms: u64) -> Option<u64> {
        self.mark_bindings.iter().filter_map(|(stream, instrument)| {
            let mark = self.normalizer.mark(stream, instrument)?;
            mark.source_time_ms().checked_add(mark.max_mark_age_ms())
        }).filter(|deadline| *deadline >= now_ms).min()
    }

    /// Read-only view of the owned OMS. Mutation requires `&mut` access
    /// that only the service itself holds internally; external callers
    /// must use commands.
    pub fn order_manager(&self) -> &OrderManager {
        &self.oms
    }

    fn emergency_locked(&self) -> bool {
        self.oms.risk_engine().is_emergency_locked()
            || self.oms.journal().map_or(false, |j| j.load_emergency_lock().unwrap_or(true))
            || check_emergency_lock(Path::new(&self.config.emergency_lock_path)).unwrap_or(true)
    }

    fn reconcile_emergency(&mut self, now_ms: u64) -> Result<(), AppError> {
        if !self.emergency_reconciled && !self.oms.is_recovery_blocked() && self.emergency_locked() {
            self.engage_emergency_lock(now_ms)?;
        }
        Ok(())
    }

    fn push_activity(
        &mut self,
        kind: ControlEventKind,
        title: String,
        detail: Option<String>,
        critical: bool,
        now_ms: u64,
    ) {
        self.push_activity_with_feed_action(kind, title, detail, critical, now_ms, None);
    }

    fn push_feed_action(&mut self, action: FeedAction, now_ms: u64) {
        if action == FeedAction::None {
            return;
        }
        self.push_activity_with_feed_action(
            ControlEventKind::MarketFeedAction,
            "Market feed action".to_string(),
            Some(format!("status={:?}", self.feed.status())),
            false,
            now_ms,
            Some(action),
        );
    }

    fn push_activity_with_feed_action(
        &mut self,
        kind: ControlEventKind,
        title: String,
        detail: Option<String>,
        critical: bool,
        now_ms: u64,
        feed_action: Option<FeedAction>,
    ) {
        self.event_sequence += 1;
        self.generation += 1;
        self.last_update_ms = now_ms;
        let event = ControlEvent {
            sequence: self.event_sequence,
            timestamp_ms: now_ms,
            kind,
            title,
            detail,
            critical,
            feed_action,
        };
        if self.activity.len() >= MAX_ACTIVITY_EVENTS {
            self.activity.pop_front();
        }
        self.activity.push_back(event.clone());
        if let Some(tx) = &self.event_sink {
            if tx.try_send(event).is_err() {
                // Bounded channel: never block the authoritative owner.
                // The event remains in the retained activity log; an
                // EventsDropped marker is appended so drops are visible in
                // the audit trail, not just a counter.
                self.dropped_event_count += 1;
                if self.activity.len() >= MAX_ACTIVITY_EVENTS {
                    self.activity.pop_front();
                }
                self.activity.push_back(ControlEvent {
                    sequence: self.event_sequence + 1,
                    timestamp_ms: now_ms,
                    kind: ControlEventKind::EventsDropped {
                        count: self.dropped_event_count,
                    },
                    title: "Events dropped".to_string(),
                    detail: Some(format!(
                        "bounded event-sink channel full; {} events dropped",
                        self.dropped_event_count
                    )),
                    critical: true,
                    feed_action: None,
                });
            }
        }
    }

    fn transition(&mut self, to: SessionStatus, reason: Option<String>) -> Result<(), AppError> {
        self.session
            .transition_to(to, reason)
            .map_err(transition_err)?;
        self.sync_session_gate();
        Ok(())
    }

    /// Mirrors the authoritative offline application lifecycle into the OMS
    /// session gate: risk-increasing admission is possible only while the
    /// simulation session is genuinely Running. Provider-specific exchange
    /// session verification remains a future market-session-service
    /// integration; no user flag can override this mapping.
    fn sync_session_gate(&mut self) {
        let status = match self.session.status {
            SessionStatus::Running => risk_engine::SessionStatus::Open,
            _ => risk_engine::SessionStatus::Closed,
        };
        self.oms.set_session_status(status);
    }

    /// W14 validated valuation over the owned normalizer + explicit
    /// bindings. `None` only when recovery is blocked; otherwise stale/
    /// missing/duplicate/future/invalid/overflow coverage is expressed
    /// inside `ValuedFinancialSummary` (aggregates `None`, never zero).
    fn valued_summary(&self, now_ms: u64) -> Option<ValuedFinancialSummary> {
        if self.oms.is_recovery_blocked() {
            return None;
        }
        Some(self.oms.valued_financial_summary_with_normalizer(
            &self.normalizer,
            &self.mark_bindings,
            now_ms,
        ))
    }

    fn financial_summary(&self, now_ms: u64) -> Option<FinancialSummary> {
        self.valued_summary(now_ms).map(|v| v.financial)
    }

    fn risk_status_string(
        &self,
        blocked: bool,
        emergency: bool,
        summary: &Option<FinancialSummary>,
    ) -> String {
        if blocked {
            "recovery_blocked".to_string()
        } else if emergency {
            "emergency_locked".to_string()
        } else if let Some(s) = summary {
            if !s.positions.is_empty() && s.equity.is_none() {
                "unknown_valuation".to_string()
            } else {
                "healthy".to_string()
            }
        } else {
            "recovery_blocked".to_string()
        }
    }

    fn data_freshness(
        &self,
        blocked: bool,
        valued: &Option<ValuedFinancialSummary>,
    ) -> DataFreshness {
        if blocked {
            return DataFreshness::Unknown;
        }
        let Some(v) = valued else {
            return DataFreshness::Unknown;
        };
        if v.complete {
            return DataFreshness::Fresh;
        }
        if v.position_valuations
            .iter()
            .any(|p| matches!(p.state, PositionValuationState::Stale { .. }))
        {
            DataFreshness::Stale
        } else {
            DataFreshness::Unknown
        }
    }

    pub fn account_snapshot(&self, now_ms: u64) -> AccountSnapshot {
        let blocked = self.oms.is_recovery_blocked();
        let emergency = self.emergency_locked();
        let valued = self.valued_summary(now_ms);
        let summary = valued.as_ref().map(|v| v.financial.clone());

        let positions: Vec<OmsPosition> = match &summary {
            Some(s) => s
                .positions
                .iter()
                .map(|p| {
                    let available = self.oms.sellable_quantity(&p.instrument_id);
                    let available = Qty(available.0.clamp(0, p.quantity.0.max(0)));
                    let reserved = Qty(p.quantity.0.checked_sub(available.0).unwrap_or(0).max(0));
                    OmsPosition {
                        instrument_id: p.instrument_id.clone(),
                        quantity: p.quantity,
                        reserved_qty: reserved,
                        available_qty: available,
                        cost_basis: p.cost_basis,
                        avg_price: p.avg_cost_price,
                    }
                })
                .collect(),
            None => Vec::new(),
        };

        let position_cost_basis: Option<Money> = summary.as_ref().and_then(|s| {
            let total: i128 = s.positions.iter().map(|p| p.cost_basis.0 as i128).sum();
            if total > i64::MAX as i128 || total < i64::MIN as i128 {
                None
            } else {
                Some(Money(total as i64))
            }
        });

        let flat = |f: fn(&FinancialSummary) -> Option<Money>| -> Option<Money> {
            summary.as_ref().and_then(f)
        };
        let account_equity = flat(|s| s.equity);
        let cash = flat(|s| Some(s.cash_balance));
        let market_value = match (account_equity, cash) {
            (Some(eq), Some(c)) => eq.checked_sub(c),
            _ => None,
        };

        let storage_health = if blocked {
            StorageHealth::Blocked
        } else {
            let sqlite = Path::new(&self.config.journal_path).with_extension("sqlite");
            if sqlite.exists() || Path::new(&self.config.journal_path).exists() {
                StorageHealth::Healthy
            } else {
                StorageHealth::NoJournal
            }
        };

        AccountSnapshot {
            schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
            trading_classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.to_string(),
            account_id: self.oms.account_id(),
            session_id: self.config.risk.session_id,
            session_state: self.session.status,
            generation: self.generation,
            cash_balance: cash,
            available_funds: flat(|s| Some(s.available_funds)),
            reserved_funds: flat(|s| Some(s.reserved_funds)),
            position_cost_basis: if blocked { None } else { position_cost_basis },
            market_value,
            account_equity,
            realized_pnl: flat(|s| Some(s.realized_pnl)),
            unrealized_pnl: flat(|s| s.unrealized_pnl),
            net_pnl: flat(|s| s.net_pnl),
            gross_pnl: match (flat(|s| s.net_pnl), flat(|s| Some(s.cumulative_fees))) {
                (Some(net), Some(fees)) => net.checked_add(fees),
                _ => None,
            },
            fees: flat(|s| Some(s.cumulative_fees)),
            risk_status: self.risk_status_string(blocked, emergency, &summary),
            emergency_lock: emergency,
            storage_health,
            recovery_state: if blocked {
                RecoveryState::Blocked
            } else {
                RecoveryState::Ready
            },
            recovery_error: if blocked {
                self.oms.recovery_error().map(|s| s.to_string())
            } else {
                None
            },
            last_update_ms: self.last_update_ms,
            data_freshness: self.data_freshness(blocked, &valued),
            starting_capital: if blocked {
                None
            } else {
                summary.as_ref().map(|s| s.starting_capital)
            },
            positions,
            feed_status: format!("{:?}", self.feed.status()),
        }
    }

    /// Immutable generation snapshot at `now_ms`: account view, W14
    /// per-position valuations, bindings, and freshness deadline from
    /// one coherent service state. The returned value is owned and
    /// never mutated by later service changes.
    pub fn generation_snapshot(&self, now_ms: u64) -> GenerationSnapshot {
        let valued = self.valued_summary(now_ms);
        let account = self.account_snapshot(now_ms);
        let (complete, position_valuations) = match &valued {
            Some(v) => (v.complete, v.position_valuations.clone()),
            None => (false, Vec::new()),
        };
        // Populate book analytics from the first bound instrument's normalizer state
        let book_analytics = self
            .mark_bindings
            .iter()
            .find_map(|(stream_id, instrument_id)| {
                self.book_analytics(stream_id, instrument_id, now_ms)
            });
        let data_freshness = if self.mark_bindings.is_empty() {
            DataFreshness::Unknown
        } else {
            let mut status = DataFreshness::Fresh;
            for (stream, instrument) in &self.mark_bindings {
                match self.normalizer.mark(stream, instrument).map(|mark| mark.quality_at(now_ms)) {
                    Some(MarkQuality::Fresh) => {}
                    Some(MarkQuality::Stale) => { status = DataFreshness::Stale; break; }
                    _ => status = DataFreshness::Unknown,
                }
            }
            status
        };
        GenerationSnapshot {
            schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
            trading_classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.to_string(),
            generation: self.generation,
            market_generation: self.market_generation,
            generated_at_ms: now_ms,
            freshness_deadline_ms: self.freshness_deadline_from(now_ms),
            data_freshness,
            complete,
            mark_bindings: self.mark_bindings.clone(),
            position_valuations,
            book_analytics,
            account,
        }
    }

    /// Cheap change poll for event-driven UIs: returns a fresh snapshot
    /// when the service generation has advanced past `last_seen`, or
    /// when `now_ms` has passed the freshness deadline (the returned
    /// snapshot then shows stale/unknown valuation at `now_ms`).
    pub fn poll_snapshot(&self, last_seen_generation: u64, now_ms: u64) -> Option<AccountSnapshot> {
        let past_deadline = self
            .freshness_deadline_ms()
            .is_some_and(|deadline| now_ms > deadline);
        if self.generation > last_seen_generation || past_deadline {
            Some(self.account_snapshot(now_ms))
        } else {
            None
        }
    }

    fn check_recovery_and_emergency(&self) -> Result<(), AppError> {
        if self.oms.is_recovery_blocked() {
            return Err(AppError::Oms(oms::OmsError::RecoveryBlocked(
                self.oms
                    .recovery_error()
                    .unwrap_or("recovery failed")
                    .to_string(),
            )));
        }
        // RiskEngine compliance guard: risk-increasing operations are rejected
        // while the durable emergency latch is engaged.
        if self.oms.risk_engine().is_emergency_locked() {
            return Err(AppError::EmergencyLock);
        }
        Ok(())
    }

    fn check_not_blocked(&self) -> Result<(), AppError> {
        self.check_recovery_and_emergency()?;
        // RiskEngine compliance guard: risk-increasing operations are rejected
        // unless the simulation session is genuinely Running.
        if self.session.status != SessionStatus::Running {
            return Err(AppError::InvalidTransition(
                "risk-increasing operations require a Running simulation session".into(),
            ));
        }
        Ok(())
    }

    fn cancel_active_entries(&mut self, now_ms: u64) -> Result<(), AppError> {
        let active_entries = self
            .oms
            .orders_sorted()
            .into_iter()
            .filter(|order| order.side == Side::Buy && order.state.is_active())
            .map(|order| order.order_id)
            .collect::<Vec<_>>();
        for order_id in active_entries {
            if let Err(error) = self.oms.cancel_order(order_id, now_ms.saturating_mul(1_000_000)) {
                self.engage_emergency_lock(now_ms)?;
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn reset_feed_market(&mut self, now_ms: u64) {
        if let Some((stream_id, instrument_id)) = self.feed_binding.as_ref() {
            if self.normalizer.reset_stream(stream_id, instrument_id) {
                self.market_observations.remove(instrument_id);
                self.market_generation = self.market_generation.saturating_add(1);
                self.push_activity(
                    ControlEventKind::MarksUpdated,
                    "Feed generation invalidated".to_string(),
                    Some(format!("stream={stream_id} instrument={instrument_id}")),
                    false,
                    now_ms,
                );
            }
        }
    }

    fn apply_feed_action(&mut self, action: FeedAction, now_ms: u64) -> Result<(), AppError> {
        if matches!(action, FeedAction::DisconnectAndReset { .. }) {
            self.reset_feed_market(now_ms);
            if self.session.status == SessionStatus::Running {
                self.pause_simulation(now_ms)?;
            } else {
                self.cancel_active_entries(now_ms)?;
            }
        }
        self.push_feed_action(action, now_ms);
        Ok(())
    }

    fn watchdog_market_feed(&mut self, now_ms: u64) -> Result<(), AppError> {
        if self.feed_required {
            let action = self.feed.poll(now_ms, 0);
            self.apply_feed_action(action, now_ms)?;
        }
        Ok(())
    }

    fn start_simulation(&mut self, now_ms: u64) -> Result<ControlResponse, AppError> {
        if self.emergency_locked() {
            return Err(AppError::EmergencyLock);
        }
        if self.oms.is_recovery_blocked() {
            return Err(AppError::Oms(oms::OmsError::RecoveryBlocked(
                self.oms
                    .recovery_error()
                    .unwrap_or("recovery failed")
                    .to_string(),
            )));
        }
        if self.feed_required && !self.feed.book_ready_at(now_ms) {
            return Err(AppError::InvalidTransition(
                "start requires a fresh validated market feed".to_string(),
            ));
        }
        self.transition(SessionStatus::Starting, None)?;
        self.transition(SessionStatus::Running, None)?;
        self.supervised_session = self.feed_required;
        self.push_activity(
            ControlEventKind::SimulationStarted,
            "Simulation started".to_string(),
            Some(format!("account_id={}", self.oms.account_id())),
            false,
            now_ms,
        );
        Ok(ControlResponse::SimulationStarted {
            session: self.session.clone(),
            snapshot: self.account_snapshot(now_ms),
        })
    }

    fn pause_simulation(&mut self, now_ms: u64) -> Result<ControlResponse, AppError> {
        self.transition(SessionStatus::Paused, None)?;
        self.cancel_active_entries(now_ms)?;
        self.push_activity(
            ControlEventKind::SimulationPaused,
            "Simulation paused".to_string(),
            None,
            false,
            now_ms,
        );
        Ok(ControlResponse::SimulationPaused {
            session: self.session.clone(),
            snapshot: self.account_snapshot(now_ms),
        })
    }

    fn resume_simulation(&mut self, now_ms: u64) -> Result<ControlResponse, AppError> {
        // Defense in depth: a latched emergency must never be reopened by a
        // resume, even though tick/submit paths also check the latch.
        if self.emergency_locked() {
            return Err(AppError::EmergencyLock);
        }
        if (self.supervised_session || self.feed_required) && !self.feed.book_ready_at(now_ms) {
            return Err(AppError::InvalidTransition(
                "supervised resume requires an explicitly recovered fresh feed".to_string(),
            ));
        }
        self.transition(SessionStatus::Running, None)?;
        self.push_activity(
            ControlEventKind::SimulationResumed,
            "Simulation resumed".to_string(),
            None,
            false,
            now_ms,
        );
        Ok(ControlResponse::SimulationResumed {
            session: self.session.clone(),
            snapshot: self.account_snapshot(now_ms),
        })
    }

    fn stop_simulation(&mut self, now_ms: u64) -> Result<ControlResponse, AppError> {
        self.cancel_active_entries(now_ms)?;
        if self.feed_required {
            let action = self.feed.stop();
            self.apply_feed_action(action, now_ms)?;
        }
        match self.session.status {
            SessionStatus::Idle => Ok(ControlResponse::SimulationStopped {
                session: self.session.clone(),
                snapshot: self.account_snapshot(now_ms),
            }),
            SessionStatus::Running | SessionStatus::Paused | SessionStatus::Faulted => {
                if self.session.status == SessionStatus::Faulted {
                    self.transition(SessionStatus::Idle, None)?;
                } else {
                    self.transition(SessionStatus::Stopping, None)?;
                    self.transition(SessionStatus::Idle, None)?;
                }
                self.push_activity(
                    ControlEventKind::SimulationStopped,
                    "Simulation stopped".to_string(),
                    None,
                    false,
                    now_ms,
                );
                self.supervised_session = false;
                Ok(ControlResponse::SimulationStopped {
                    session: self.session.clone(),
                    snapshot: self.account_snapshot(now_ms),
                })
            }
            other => Err(AppError::InvalidTransition(format!(
                "cannot stop simulation from {:?}",
                other
            ))),
        }
    }

    fn engage_emergency_lock(&mut self, now_ms: u64) -> Result<ControlResponse, AppError> {
        // OMS emergency stop is authoritative: cancels pending orders
        // (positions preserved, INV-4), engages the risk-engine lock, and
        // persists risk+audit state. The file lock mirrors it for other
        // processes. Critical path publishes immediately.
        let report = match self.oms.emergency_stop(current_timestamp_ns()) {
            Ok(report) => report,
            Err(error) => {
                // The independent interlock remains available even when OMS
                // recovery or cancellation cannot complete. Never claim that
                // cancellation was confirmed after this fallback.
                let durable = request_emergency_stop(&self.config);
                let mirror = engage_emergency_lock(Path::new(&self.config.emergency_lock_path));
                if let Err(latch_error) = durable.and(mirror) {
                    return Err(AppError::Internal(format!(
                        "emergency stop failed: {error}; fallback interlock failed: {latch_error}"
                    )));
                }
                return Err(error.into());
            }
        };
        engage_emergency_lock(Path::new(&self.config.emergency_lock_path))?;
        if self.feed_required {
            let action = self.feed.stop();
            self.apply_feed_action(action, now_ms)?;
        }
        self.emergency_reconciled = true;
        self.push_activity(
            ControlEventKind::EmergencyLockEngaged,
            "Emergency lock engaged".to_string(),
            Some(
                "Pending simulated orders canceled; positions preserved; new orders blocked."
                    .to_string(),
            ),
            true,
            now_ms,
        );
        let snapshot = self.account_snapshot(now_ms);
        Ok(ControlResponse::EmergencyLockEngaged(Box::new(
            EmergencyLockView {
                canceled_order_ids: report.canceled_order_ids,
                unknown_order_ids: report.unknown_order_ids,
                emergency_locked: report.emergency_locked,
                preserved_positions: report.preserved_positions,
                lock_path: self.config.emergency_lock_path.clone(),
                snapshot,
            },
        )))
    }

    /// Authoritative cancellation: the OMS validates the order identity and
    /// state, performs the cancellation, releases the remaining reservation
    /// durably, and only then is success reported. Failures propagate
    /// unchanged; the reservation is never released on a failed cancel.
    fn cancel_order(&mut self, order_id: u64, now_ms: u64) -> Result<ControlResponse, AppError> {
        // Cancel is risk-reducing unwind (emergency_stop already cancels
        // pending orders); it is not gated on the emergency latch or a
        // Running session. It is still refused while OMS recovery has failed.
        if self.oms.is_recovery_blocked() {
            return Err(AppError::Oms(oms::OmsError::RecoveryBlocked(
                self.oms
                    .recovery_error()
                    .unwrap_or("recovery failed")
                    .to_string(),
            )));
        }
        self.oms
            .cancel_order(order_id, now_ms.saturating_mul(1_000_000))?;
        Ok(ControlResponse::OrderCanceled {
            order_id,
            snapshot: self.account_snapshot(now_ms),
        })
    }

    /// Submit a bounded reduce-only exit through the OMS. Allowed while the
    /// emergency latch is engaged (risk-reducing only); inventory, rate and
    /// market-mark guards still apply. Ordinary strategy orders stay blocked.
    fn submit_reduce_only_exit(
        &mut self,
        idempotency_key: String,
        symbol: String,
        price: Price,
        qty: Qty,
        now_ms: u64,
    ) -> Result<ControlResponse, AppError> {
        // Reduce-only exit is risk-reducing: explicitly allowed while the
        // emergency latch is engaged (see doc above). Reconciliation and
        // authorization are enforced upstream in handle_command_if.
        let quote = self.quote_for(&symbol, now_ms);
        let order_id = self.oms.submit_reduce_only_exit(
            &idempotency_key,
            symbol,
            price,
            qty,
            quote.as_ref(),
            now_ms.saturating_mul(1_000_000),
            now_ms,
        )?;
        self.push_activity(
            ControlEventKind::ReduceOnlyExitSubmitted,
            "Reduce-only exit submitted".to_string(),
            Some(format!("order={} key={}", order_id, idempotency_key)),
            true,
            now_ms,
        );
        Ok(ControlResponse::ReduceOnlyExitSubmitted {
            order_id,
            snapshot: self.account_snapshot(now_ms),
        })
    }

    /// Authorized emergency unlock: the durable OMS/journal latch is cleared
    /// first (with audit), then the file mirror. Any failure leaves the
    /// restrictions in place. Unlock never resumes strategies or submits orders.
    fn unlock_emergency(
        &mut self,
        operator_authorized: bool,
        reason: String,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
    ) -> Result<ControlResponse, AppError> {
        // Unlock clears the latch: it must bypass the emergency-locked guard
        // (check_not_blocked would reject it exactly when it is needed).
        // Authorization and the re-latch-on-revoked path below still apply.
        let auth = UnlockAuthorization {
            operator_authorized,
            // The OMS re-validates the actual financial state before clearing.
            financial_state_reconciled: true,
        };
        self.oms.unlock_emergency_if(&auth, &reason, still_authorized)?;
        self.emergency_reconciled = false;
        if let Err(error) = disengage_emergency_lock(Path::new(&self.config.emergency_lock_path)) {
            // The mirror remains a stop signal. Restore the OMS latch so an
            // incomplete unlock also remains locked across restart.
            self.oms.engage_emergency_lock()?;
            return Err(error);
        }
        if !still_authorized() {
            // Authorization may be revoked during the commit or mirror removal.
            // Restore the durable latch before any subsequent entry admission.
            let mirror = engage_emergency_lock(Path::new(&self.config.emergency_lock_path));
            let durable = self.oms.engage_emergency_lock();
            durable?;
            mirror?;
            return Err(auth::AuthError::Failed.into());
        }
        self.push_activity(
            ControlEventKind::EmergencyUnlocked,
            "Emergency lock released".to_string(),
            Some(reason),
            true,
            now_ms,
        );
        Ok(ControlResponse::EmergencyUnlocked {
            snapshot: self.account_snapshot(now_ms),
        })
    }

    /// Explicitly register validated offline instrument metadata.
    /// Read-only w.r.t. OMS/ledger/risk limits.
    fn register_market_instrument(
        &mut self,
        raw: RawInstrumentMetadata,
        now_ms: u64,
    ) -> Result<ControlResponse, AppError> {
        let metadata = InstrumentMetadata::new(raw)?;
        let instrument_id = metadata.instrument_id().to_string();
        self.normalizer.register_instrument(metadata)?;
        self.market_generation += 1;
        self.push_activity(
            ControlEventKind::MarksUpdated,
            "Market instrument registered".to_string(),
            Some(format!("instrument={}", instrument_id)),
            false,
            now_ms,
        );
        Ok(ControlResponse::MarketInstrumentRegistered {
            snapshot: self.account_snapshot(now_ms),
        })
    }

    /// Commit bindings for an applied event prefix (exactly one stream
    /// per instrument; conflict was pre-scanned before any application).
    fn commit_bindings_for(&mut self, events: &[SourceEvent]) {
        for event in events {
            let binding = (
                event.stream_id().to_string(),
                event.instrument_id().to_string(),
            );
            if !self.mark_bindings.contains(&binding)
                && !self
                    .mark_bindings
                    .iter()
                    .any(|(_, instrument)| instrument == &binding.1)
            {
                self.mark_bindings.push(binding);
            }
        }
    }

    /// Forward accepted, authorized, validated marks to OMS observation.
    ///
    /// Authorization here means: the events were accepted by the owned
    /// normalizer, their one-stream-per-instrument bindings are
    /// committed, the service is not recovery-blocked, and no emergency
    /// lock is already engaged (otherwise observation is skipped; the
    /// marks remain in the normalizer for valuation display). The valued
    /// summary is recomputed over all bindings at `now_ms` and handed to
    /// `oms.observe_validated_marks`, which no-ops on `Unknown` coverage
    /// and, on a complete MTM/cost breach, durably persists peak+lock
    /// before canceling pending orders (persist failure propagates and
    /// blocks; nothing is canceled). On breach this service additionally
    /// engages the file-lock mirror (W06 two-phase pattern) and publishes
    /// a critical activity event.
    fn observe_validated_marks_after_apply(&mut self, now_ms: u64) -> Result<(), AppError> {
        if self.oms.is_recovery_blocked()
            || self.emergency_locked()
            || self.oms.risk_engine().is_emergency_locked()
        {
            return Ok(());
        }
        let outcome = self.oms.observe_normalized_market(
            &self.normalizer,
            &self.mark_bindings,
            now_ms,
        )?;
        if matches!(
            outcome,
            ObservationOutcome::Complete {
                breached: true,
                ..
            }
        ) {
            engage_emergency_lock(Path::new(&self.config.emergency_lock_path))?;
            self.emergency_reconciled = true;
            self.push_activity(
                ControlEventKind::EmergencyLockEngaged,
                "Emergency lock engaged".to_string(),
                Some(
                    "Validated drawdown breach; OMS persisted peak+lock and canceled pending orders, positions preserved; new orders blocked."
                        .to_string(),
                ),
                true,
                now_ms,
            );
        }
        Ok(())
    }

    /// Apply a bounded batch of offline events through the owned
    /// normalizer at `now_ms`. This never submits orders or moves
    /// cash/positions. Batch binding conflicts and bound violations are
    /// rejected before any application; a mid-batch normalizer rejection
    /// stops the batch, commits bindings only for the applied prefix,
    /// bumps the market generation if state may have changed (prefix
    /// applied or a sequence gap invalidated a stream), and returns the
    /// error. Remaining events in the batch are not applied.
    /// Observe after each accepted update so a later event in the same
    /// batch cannot hide a peak or drawdown. Persistence errors stop the batch.
    fn apply_market_events(
        &mut self,
        events: Vec<SourceEvent>,
        now_ms: u64,
        feed_generation: Option<u64>,
    ) -> Result<ControlResponse, AppError> {
        if events.is_empty() {
            return Err(AppError::Config(
                "market event batch must not be empty".to_string(),
            ));
        }
        if events.len() > MAX_MARKET_EVENTS_PER_BATCH {
            return Err(AppError::Config(format!(
                "market event batch {} exceeds bound {}",
                events.len(),
                MAX_MARKET_EVENTS_PER_BATCH
            )));
        }
        if let Some(generation) = feed_generation {
            if !self.feed_required
                || !self.feed.accepts_market_batch(generation, now_ms)
                || (!self.feed.book_ready_at(now_ms)
                    && !matches!(events.first(), Some(SourceEvent::Snapshot(_))))
            {
                return Err(AppError::InvalidTransition(
                    "market feed batch does not match an active generation".into(),
                ));
            }
        }
        // Pre-scan: at most one stream per instrument across existing
        // bindings and this batch; total bindings bounded.
        let mut planned: Vec<(String, String)> = self.mark_bindings.clone();
        for event in &events {
            if feed_generation.is_some()
                && now_ms.saturating_sub(event.source_time_ms()) >= market_data::BOOK_FRESHNESS_MS
            {
                return Err(AppError::InvalidTransition(
                    "market feed batch contains stale observations".into(),
                ));
            }
            let stream_id = event.stream_id().to_string();
            let instrument_id = event.instrument_id().to_string();
            if let Some((stream, instrument)) = &self.feed_binding {
                let matches_instrument = instrument == &instrument_id;
                if (feed_generation.is_some() && (!matches_instrument || stream != &stream_id))
                    || (feed_generation.is_none() && self.feed_required && matches_instrument)
                {
                    return Err(AppError::InvalidTransition(
                        "market event batch does not match its input binding".into(),
                    ));
                }
            }
            if let Some((bound_stream, _)) = planned
                .iter()
                .find(|(_, instrument)| instrument == &instrument_id)
            {
                if bound_stream != &stream_id {
                    return Err(AppError::Config(format!(
                        "instrument {} already bound to stream {}; refusing second stream {}",
                        instrument_id, bound_stream, stream_id
                    )));
                }
            } else {
                if planned.len() >= MAX_MARK_BINDINGS {
                    return Err(AppError::Config(format!(
                        "mark binding bound {} exceeded",
                        MAX_MARK_BINDINGS
                    )));
                }
                planned.push((stream_id, instrument_id));
            }
        }
        let total = events.len();
        let mut applied = 0;
        for event in events {
            match self.normalizer.normalize(event.clone(), now_ms) {
                Ok(outcome) => {
                    self.commit_bindings_for(std::slice::from_ref(&event));
                    self.record_market_observation(&event);
                    self.record_ohlc_trade(&event);
                    if applied == 0 {
                        self.market_generation += 1;
                    }
                    applied += 1;
                    if let Some(generation) = feed_generation {
                        let source_age_ms =
                            now_ms.saturating_sub(event.source_time_ms());
                        if matches!(outcome.kind, AppliedKind::Snapshot | AppliedKind::Delta) {
                            let action = self.feed.event(
                                generation,
                                FeedEvent::ValidatedBook {
                                    full_snapshot: outcome.kind == AppliedKind::Snapshot,
                                    source_age_ms,
                                },
                                now_ms,
                                0,
                            );
                            self.apply_feed_action(action, now_ms)?;
                            if matches!(action, FeedAction::DisconnectAndReset { .. }) {
                                return Err(AppError::InvalidTransition(
                                    "market feed disconnected during batch application".into(),
                                ));
                            }
                        }
                    }
                    self.observe_validated_marks_after_apply(now_ms)?;
                }
                Err(err) => {
                    let gap_invalidated =
                        matches!(err, market_data::MarketDataError::SequenceGap { .. });
                    if let Some(generation) = feed_generation {
                        let action = self.feed.event(
                            generation,
                            FeedEvent::Failed(FeedFailure::InvalidMarketData),
                            now_ms,
                            0,
                        );
                        self.apply_feed_action(action, now_ms)?;
                    }
                    if gap_invalidated {
                        self.market_observations.remove(event.instrument_id().as_str());
                    }
                    if applied == 0 && gap_invalidated {
                        self.market_generation += 1;
                    }
                    if applied != 0 || gap_invalidated {
                        self.push_activity(
                            ControlEventKind::MarksUpdated,
                            "Market events partially applied".to_string(),
                            Some(format!("applied={applied}/{total} error={err}")),
                            false,
                            now_ms,
                        );
                    }
                    return Err(AppError::MarketData(err));
                }
            }
        }
        self.push_activity(
            ControlEventKind::MarksUpdated,
            "Market events applied".to_string(),
            Some(format!("applied={applied}")),
            false,
            now_ms,
        );
        Ok(ControlResponse::MarketEventsApplied {
            applied,
            snapshot: self.account_snapshot(now_ms),
        })
    }

    /// Explicit-demo-only market snapshot: registers `DEMO_SYMBOL`
    /// (Synthetic, tick 1 paise, lot 1) if absent and applies a labeled
    /// two-sided demo snapshot on `DEMO_MARKET_STREAM_ID` at
    /// `now_ms`, so the demo scenario's valuation flows through the
    /// same W14 checked path as offline observations. Never called at
    /// open or from any non-demo path. The midpoint equals the demo fill price.
    fn apply_explicit_demo_market_snapshot(&mut self, now_ms: u64) -> Result<(), AppError> {
        if let Some((stream_id, _)) = self
            .mark_bindings
            .iter()
            .find(|(_, instrument)| instrument == DEMO_SYMBOL)
        {
            if stream_id != DEMO_MARKET_STREAM_ID {
                return Err(AppError::Internal(format!(
                    "demo symbol already bound to stream {}; explicit demo snapshot refused",
                    stream_id
                )));
            }
        }
        let instrument_id = InstrumentId::new(DEMO_SYMBOL)?;
        if self
            .normalizer
            .instrument_registry()
            .get(&instrument_id)
            .is_none()
        {
            let metadata = InstrumentMetadata::new(RawInstrumentMetadata {
                instrument_id: instrument_id.clone(),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            })?;
            self.normalizer.register_instrument(metadata)?;
        }
        let event = SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(DEMO_MARKET_STREAM_ID)?,
            instrument_id,
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms: now_ms,
            bids: vec![PriceLevelInput {
                price_paise: 2499_99,
                qty_shares: 100,
            }],
            asks: vec![PriceLevelInput {
                price_paise: 2500_01,
                qty_shares: 100,
            }],
            last_trade: None,
        });
        self.apply_market_events(vec![event], now_ms, None)?;
        Ok(())
    }

    fn run_demo_scenario(
        &mut self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
    ) -> Result<ControlResponse, AppError> {
        match self.session.status {
            SessionStatus::Running => {}
            SessionStatus::Paused => {
                return Err(AppError::InvalidTransition(
                    "simulation paused; resume before running scenario".to_string(),
                ))
            }
            other => {
                return Err(AppError::InvalidTransition(format!(
                    "start simulation before running scenario (state: {:?})",
                    other
                )))
            }
        }
        if self.emergency_locked() {
            return Err(AppError::EmergencyLock);
        }
        self.check_not_blocked()?;

        self.demo_run_counter += 1;
        let run = self.demo_run_counter;
        let account_id = self.oms.account_id();
        let mut step_events: Vec<String> = Vec::new();

        let result = (|| -> Result<DemoResult, AppError> {
            let mut results = DemoResult {
                schema_version: SNAPSHOT_SCHEMA_VERSION,
                classification: TRADING_CLASSIFICATION_SIMULATION_ONLY,
                valid_order_id: None,
                valid_order_filled: false,
                invalid_order_rejected: false,
                starting_capital: self.config.demo_capital,
                final_cash_balance: Money::ZERO,
                realized_pnl: Money::ZERO,
                cumulative_fees: Money::ZERO,
                reserved_funds: Money::ZERO,
                available_funds: Money::ZERO,
                equity: None,
                unrealized_pnl: None,
                net_pnl: None,
                final_positions: Vec::new(),
                events: Vec::new(),
            };
            step_events.push("Demo scenario started".to_string());

            self.apply_explicit_demo_market_snapshot(now_ms)?;
            if !still_authorized() {
                return Err(auth::AuthError::Failed.into());
            }
            let valid_key = format!("control-demo-valid-{}-{}", account_id, run);
            let valid_order_id = self.oms.submit_order_validated(
                &valid_key,
                DEMO_SYMBOL.to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                self.oms.simulator_clock(),
                &self.normalizer,
                &self.mark_bindings,
                now_ms,
            )?;
            results.valid_order_id = Some(valid_order_id);
            step_events.push(format!(
                "Submitted valid order {} (idempotency key: {})",
                valid_order_id, valid_key
            ));

            let fixture = FillFixture {
                order_id: valid_order_id,
                symbol: DEMO_SYMBOL.to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            };
            if !still_authorized() {
                return Err(auth::AuthError::Failed.into());
            }
            self.oms.tick_simulator(100_000_000, &[fixture])?;
            step_events.push("Simulator tick processed fill fixture".to_string());

            let order = self
                .oms
                .get_order(valid_order_id)
                .ok_or_else(|| AppError::Internal("valid order missing after fill".to_string()))?
                .clone();
            results.valid_order_filled = order.state == OrderState::Filled;
            step_events.push(format!(
                "Valid order {} filled: {}",
                valid_order_id, results.valid_order_filled
            ));

            let invalid_key = format!("control-demo-invalid-{}-{}", account_id, run);
            if !still_authorized() {
                return Err(auth::AuthError::Failed.into());
            }
            let invalid_result = self.oms.submit_order_validated(
                &invalid_key,
                DEMO_SYMBOL.to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(10000),
                self.oms.simulator_clock(),
                &self.normalizer,
                &self.mark_bindings,
                now_ms,
            );
            results.invalid_order_rejected = invalid_result.is_err();
            step_events.push(format!(
                "Invalid order rejected: {}",
                results.invalid_order_rejected
            ));

            self.observe_validated_marks_after_apply(now_ms)?;
            let summary = self
                .financial_summary(now_ms)
                .ok_or_else(|| AppError::Internal("demo valuation unavailable".to_string()))?;
            results.starting_capital = summary.starting_capital;
            results.final_cash_balance = summary.cash_balance;
            results.realized_pnl = summary.realized_pnl;
            results.cumulative_fees = summary.cumulative_fees;
            results.reserved_funds = summary.reserved_funds;
            results.available_funds = summary.available_funds;
            results.equity = summary.equity;
            results.unrealized_pnl = summary.unrealized_pnl;
            results.net_pnl = summary.net_pnl;
            results.final_positions = summary
                .positions
                .iter()
                .map(|p| {
                    let available = self.oms.sellable_quantity(&p.instrument_id);
                    let available = Qty(available.0.clamp(0, p.quantity.0.max(0)));
                    let reserved = Qty(p.quantity.0.checked_sub(available.0).unwrap_or(0).max(0));
                    OmsPosition {
                        instrument_id: p.instrument_id.clone(),
                        quantity: p.quantity,
                        reserved_qty: reserved,
                        available_qty: available,
                        cost_basis: p.cost_basis,
                        avg_price: p.avg_cost_price,
                    }
                })
                .collect();
            step_events.push("Demo scenario completed".to_string());
            results.events = step_events.clone();
            Ok(results)
        })();

        match result {
            Ok(r) => {
                self.push_activity(
                    ControlEventKind::DemoStep,
                    "Simulation scenario completed".to_string(),
                    Some(format!("valid_filled={}", r.valid_order_filled)),
                    false,
                    now_ms,
                );
                Ok(ControlResponse::DemoScenario(Box::new(r)))
            }
            Err(AppError::Auth(error)) => Err(error.into()),
            Err(e) => {
                let reason = e.to_string();
                let _ = self
                    .session
                    .transition_to(SessionStatus::Faulted, Some(reason.clone()));
                self.sync_session_gate();
                self.push_activity(
                    ControlEventKind::SimulationFaulted,
                    "Simulation faulted".to_string(),
                    Some(reason),
                    true,
                    now_ms,
                );
                Err(e)
            }
        }
    }

    /// Runs a bounded explicit offline feed demo: registers an instrument,
    /// applies a small deterministic sequence of snapshot/delta events via
    /// the regular market-event path, including protective risk observation.
    fn run_offline_feed_demo(&mut self, now_ms: u64) -> Result<ControlResponse, AppError> {
        if self.emergency_locked() {
            return Err(AppError::EmergencyLock);
        }
        self.check_not_blocked()?;

        // Demo instrument and stream identifiers
        const DEMO_INSTRUMENT: &str = "TCS";
        const DEMO_STREAM: &str = "offline-feed-demo";

        // Register instrument metadata (Synthetic, tick 1 paise, lot 1)
        let instrument_id = InstrumentId::new(DEMO_INSTRUMENT)?;
        if self
            .normalizer
            .instrument_registry()
            .get(&instrument_id)
            .is_none()
        {
            let metadata = InstrumentMetadata::new(RawInstrumentMetadata {
                instrument_id: instrument_id.clone(),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            })?;
            self.normalizer.register_instrument(metadata)?;
        }

        // Build a bounded deterministic event sequence using the fixture as base
        // Event 1: Initial snapshot (from valid.json fixture structure)
        let mut events: Vec<SourceEvent> = Vec::new();
        let base_time = now_ms;
        events.push(SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(DEMO_STREAM)?,
            instrument_id: instrument_id.clone(),
            source_class: SourceClass::Synthetic,
            sequence: Some(1),
            source_time_ms: base_time,
            bids: vec![PriceLevelInput {
                price_paise: 2500_00,
                qty_shares: 100,
            }],
            asks: vec![PriceLevelInput {
                price_paise: 2500_05,
                qty_shares: 80,
            }],
            last_trade: None,
        }));

        // Event 2: Delta - improve bid
        events.push(SourceEvent::Delta(RawDelta {
            stream_id: StreamId::new(DEMO_STREAM)?,
            instrument_id: instrument_id.clone(),
            source_class: SourceClass::Synthetic,
            sequence: Some(2),
            source_time_ms: base_time,
            bids: vec![PriceLevelInput {
                price_paise: 2500_01,
                qty_shares: 150,
            }],
            asks: vec![],
        }));

        // Event 3: Delta - improve ask
        events.push(SourceEvent::Delta(RawDelta {
            stream_id: StreamId::new(DEMO_STREAM)?,
            instrument_id: instrument_id.clone(),
            source_class: SourceClass::Synthetic,
            sequence: Some(3),
            source_time_ms: base_time,
            bids: vec![],
            asks: vec![PriceLevelInput {
                price_paise: 2500_04,
                qty_shares: 120,
            }],
        }));

        // Event 4: Trade
        events.push(SourceEvent::Trade(RawTrade {
            stream_id: StreamId::new(DEMO_STREAM)?,
            instrument_id: instrument_id.clone(),
            source_class: SourceClass::Synthetic,
            sequence: Some(4),
            source_time_ms: base_time,
            price_paise: 2500_02,
            qty_shares: 50,
        }));

        let applied = events.len();
        let mut next_sequence = match self.normalizer.stream_state(DEMO_STREAM, DEMO_INSTRUMENT) {
            StreamStateView::ActiveSequenced { expected_next_seq } => expected_next_seq,
            _ => 1,
        };
        for event in &mut events {
            match event {
                SourceEvent::Snapshot(snapshot) => snapshot.sequence = Some(next_sequence),
                SourceEvent::Delta(delta) => delta.sequence = Some(next_sequence),
                SourceEvent::Trade(trade) => trade.sequence = Some(next_sequence),
            }
            next_sequence = next_sequence.checked_add(1)
                .ok_or_else(|| AppError::Internal("offline feed sequence exhausted".into()))?;
        }
        self.apply_market_events(events, now_ms, None)?;
        let book_analytics = self.book_analytics(DEMO_STREAM, DEMO_INSTRUMENT, now_ms)
            .unwrap_or_default();

        self.push_activity(
            ControlEventKind::MarksUpdated,
            "Offline feed demo completed".to_string(),
            Some(format!(
                "instrument={} stream={} applied={}",
                DEMO_INSTRUMENT, DEMO_STREAM, applied
            )),
            false,
            now_ms,
        );

        Ok(ControlResponse::OfflineFeedDemo(Box::new(
            OfflineFeedDemoResult {
                schema_version: SNAPSHOT_SCHEMA_VERSION,
                classification: TRADING_CLASSIFICATION_SIMULATION_ONLY,
                stream_id: DEMO_STREAM.to_string(),
                instrument_id: DEMO_INSTRUMENT.to_string(),
                applied_events: applied,
                book_analytics,
            },
        )))
    }

    fn record_market_observation(&mut self, event: &SourceEvent) {
        let instrument = event.instrument_id().as_str();
        let stream = event.stream_id().as_str();
        let (history, update_rate) = self.market_observations.entry(instrument.to_owned())
            .or_insert_with(|| (BoundedPriceHistory::new(), BoundedUpdateRate::new(1000)));
        let now = event.source_time_ms();
        let _ = update_rate.record(now);
        if let Some(price) = self.normalizer.book(stream, instrument).and_then(|book| book.mid_price()) {
            let _ = history.push(price, now);
        }
    }

    fn record_ohlc_trade(&mut self, event: &SourceEvent) {
        let SourceEvent::Trade(trade) = event else {
            return;
        };
        if trade.price_paise <= 0 || trade.qty_shares <= 0 {
            return;
        }
        let symbol = trade.instrument_id.as_str();
        if !self.ohlc_bars.contains_key(symbol) && self.ohlc_bars.len() >= MAX_OHLC_SYMBOLS {
            return;
        }
        let bucket_start_ms =
            (trade.source_time_ms / DEFAULT_OHLC_BUCKET_MS) * DEFAULT_OHLC_BUCKET_MS;
        let bars = self.ohlc_bars.entry(symbol.to_owned()).or_default();
        if let Some(last) = bars.back_mut() {
            if last.bucket_start_ms == bucket_start_ms {
                if trade.price_paise > last.high_paise {
                    last.high_paise = trade.price_paise;
                }
                if trade.price_paise < last.low_paise {
                    last.low_paise = trade.price_paise;
                }
                last.close_paise = trade.price_paise;
                last.volume_qty = last.volume_qty.saturating_add(trade.qty_shares);
                return;
            }
            if trade.source_time_ms < last.bucket_start_ms {
                return;
            }
        }
        if bars.len() >= MAX_OHLC_BARS_PER_SYMBOL {
            bars.pop_front();
        }
        bars.push_back(OhlcBarView {
            bucket_start_ms,
            open_paise: trade.price_paise,
            high_paise: trade.price_paise,
            low_paise: trade.price_paise,
            close_paise: trade.price_paise,
            volume_qty: trade.qty_shares,
        });
    }

    fn ohlc_series_view(&self, symbol: &str) -> OhlcSeriesView {
        let bars: Vec<OhlcBarView> = self
            .ohlc_bars
            .get(symbol)
            .map(|q| q.iter().copied().collect())
            .unwrap_or_default();
        let available = !bars.is_empty();
        OhlcSeriesView {
            symbol: symbol.to_string(),
            bucket_ms: DEFAULT_OHLC_BUCKET_MS,
            bars,
            available,
        }
    }

    fn book_analytics(
        &self,
        stream_id: &str,
        instrument_id: &str,
        now_ms: u64,
    ) -> Option<BookAnalyticsSnapshot> {
        let mark = self.normalizer.usable_mark_at(stream_id, instrument_id, now_ms)?;
        let book = self.normalizer.book(stream_id, instrument_id)?;
        let (history, update_rate) = self.market_observations.get(instrument_id)?;
        let analytics = compute_book_analytics(book, history, update_rate);
        Some(BookAnalyticsSnapshot {
            best_bid_paise: mark.bid().map(|price| price.0),
            best_ask_paise: mark.ask().map(|price| price.0),
            source_class: Some(mark.source_class()),
            sequence: mark.sequence(),
            ..BookAnalyticsSnapshot::from(&analytics)
        })
    }

    fn financial_history(&self, limit: usize, now_ms: u64) -> FinancialHistory {
        let bounded = limit.clamp(1, MAX_HISTORY_ENTRIES);
        let blocked = self.oms.is_recovery_blocked();
        let (total, recent) = if blocked {
            (0, Vec::new())
        } else {
            (self.oms.order_count(), self.oms.recent_orders(bounded))
        };
        let retained: Vec<FinancialHistoryEntry> = recent
            .into_iter()
            .map(|o| FinancialHistoryEntry {
                order_id: o.order_id,
                symbol: o.symbol.clone(),
                side: format!("{:?}", o.side),
                price: o.price,
                qty: o.qty,
                filled_qty: o.filled_qty,
                state: o.state.as_str().to_string(),
                reserved_capital: o.reserved_capital,
                created_at_ns: o.created_at_ns,
                updated_at_ns: o.updated_at_ns,
            })
            .collect();

        let (starting, cash, realized, fees, positions) = if blocked {
            (None, None, None, None, Vec::new())
        } else {
            let ledger = self.oms.ledger();
            (
                Some(ledger.starting_capital),
                Some(ledger.cash_balance),
                Some(ledger.realized_pnl),
                Some(ledger.cumulative_fees),
                self.oms.positions(),
            )
        };

        FinancialHistory {
            schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
            trading_classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.to_string(),
            account_id: self.oms.account_id(),
            session_id: self.config.risk.session_id,
            generated_at_ms: now_ms,
            total_order_count: total,
            entries: retained,
            starting_capital: starting,
            cash_balance: cash,
            realized_pnl: realized,
            cumulative_fees: fees,
            positions,
        }
    }

    fn risk_state_view(&self, now_ms: u64) -> RiskStateView {
        let blocked = self.oms.is_recovery_blocked();
        let emergency = self.emergency_locked();
        let summary = self.financial_summary(now_ms);
        let state = self.oms.risk_engine().get_session_state();
        let known = |v: Money| -> Option<Money> {
            if blocked {
                None
            } else {
                Some(v)
            }
        };
        RiskStateView {
            schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
            trading_classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.to_string(),
            account_id: self.oms.account_id(),
            session_id: self.config.risk.session_id,
            emergency_lock: emergency,
            recovery_blocked: blocked,
            risk_status: self.risk_status_string(blocked, emergency, &summary),
            cash_balance: known(state.cash_balance),
            available_funds: if blocked {
                None
            } else {
                state.available_funds()
            },
            reserved_funds: known(state.reserved_capital),
            realized_pnl: known(state.realized_pnl),
            daily_pnl: known(state.daily_pnl),
            cumulative_fees: known(state.cumulative_fees),
            max_peak_equity: known(state.max_peak_equity),
            max_capital: self.config.risk.max_capital,
            max_order_size: self.config.risk.max_order_size,
            max_position_exposure: self.config.risk.max_position_exposure,
            max_daily_loss: self.config.risk.max_daily_loss,
            max_drawdown: self.config.risk.max_drawdown,
            max_mtm_drawdown: self.config.risk.max_mtm_drawdown,
            max_mark_age_ms: self.config.risk.max_mark_age_ms,
            stale_data_threshold_ms: self.config.risk.stale_data_threshold_ms,
            max_order_rate_per_sec: self.config.risk.max_order_rate_per_sec,
            live_trading_enabled: self.config.risk.live_trading_enabled,
            processed_decision_count: state.processed_idempotency_keys.len(),
            positions_count: state.positions.len(),
        }
    }

    /// Honest qualification status (V6-18 / Goal K). Derives the six-state
    /// projection from the validated `qualification_status.json` written by the
    /// authoritative supervisor; never fabricated, never authorizes live
    /// trading, never mutates OMS/risk. Missing/corrupt sources produce
    /// EMPTY/MALFORMED_SCHEMA, never QUALIFIED.
    fn qualification_status_view(&self) -> QualificationStatusView {
        let manifest_path = Path::new(&self.config.data_dir).join("qualification_status.json");
        let content = match read_bounded_projection_file(&manifest_path, MAX_PROJECTION_BYTES) {
            Ok(c) => c,
            Err(e) => {
                if e.starts_with("projection file not found") {
                    return QualificationStatusView {
                        schema_version: "v1".to_string(),
                        state: "EMPTY".to_string(),
                        qualification_status: "UNQUALIFIED".to_string(),
                        qualified_strategy_count: 0,
                        registered_strategy_count: 0,
                        eligible_dataset_available: false,
                        independent_review_complete: false,
                        reason: "No eligible real NSE dataset is loaded; qualification requires eligible data plus independent review."
                            .to_string(),
                        simulation_only: true,
                        authorizes_live_trading: false,
                        mutates_oms_or_risk: false,
                        manifest_load_error: None,
                        experiments: Vec::new(),
                    };
                }
                return QualificationStatusView {
                    schema_version: "v1".to_string(),
                    state: "MALFORMED_SCHEMA".to_string(),
                    qualification_status: "MALFORMED_SCHEMA".to_string(),
                    qualified_strategy_count: 0,
                    registered_strategy_count: 0,
                    eligible_dataset_available: false,
                    independent_review_complete: false,
                    reason: e.clone(),
                    simulation_only: true,
                    authorizes_live_trading: false,
                    mutates_oms_or_risk: false,
                    manifest_load_error: Some(e),
                    experiments: Vec::new(),
                };
            }
        };
        match parse_qualification_projection(&content) {
            Ok(mut view) => {
                if let Some(reason) =
                    qualification_publication_block_reason(Path::new(&manifest_path), &content, &view)
                {
                    view.state = "INSUFFICIENT_EVIDENCE".to_string();
                    view.qualification_status = "INSUFFICIENT_EVIDENCE".to_string();
                    view.qualified_strategy_count = 0;
                    view.reason = reason;
                    view.experiments.clear();
                }
                // Fail-closed downgrade: QUALIFIED requires both eligible
                // dataset and independent review to be present.
                if view.qualification_status == "QUALIFIED"
                    && (!view.eligible_dataset_available || !view.independent_review_complete)
                {
                    view.state = "INSUFFICIENT_EVIDENCE".to_string();
                    view.qualification_status = "INSUFFICIENT_EVIDENCE".to_string();
                    view.qualified_strategy_count = 0;
                    view.reason = "Qualified projection requires eligible dataset plus independent review; not available."
                        .to_string();
                    view.experiments.clear();
                }
                view
            }
            Err(err) => QualificationStatusView {
                schema_version: "v1".to_string(),
                state: "MALFORMED_SCHEMA".to_string(),
                qualification_status: "MALFORMED_SCHEMA".to_string(),
                qualified_strategy_count: 0,
                registered_strategy_count: 0,
                eligible_dataset_available: false,
                independent_review_complete: false,
                reason: err.clone(),
                simulation_only: true,
                authorizes_live_trading: false,
                mutates_oms_or_risk: false,
                manifest_load_error: Some(err),
                experiments: Vec::new(),
            },
        }
    }

    fn validate_configuration(&self, proposed: &Option<AppConfig>) -> ConfigurationValidationView {
        let mut errors = Vec::new();
        let mut bound = true;
        match proposed {
            Some(p) => {
                errors.extend(validate_config_errors(p));
                if p.journal_path != self.config.journal_path
                    || p.demo_capital != self.config.demo_capital
                    || p.risk.session_id != self.config.risk.session_id
                {
                    bound = false;
                    errors.push(
                        "proposed configuration is not bound to the open control service account; open a new service for an isolated simulation"
                            .to_string(),
                    );
                }
                ConfigurationValidationView {
                    schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
                    trading_classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.to_string(),
                    valid: errors.is_empty(),
                    errors,
                    live_trading_enabled: p.risk.live_trading_enabled,
                    session_id: p.risk.session_id,
                    bound_to_open_service: bound,
                }
            }
            None => {
                errors.extend(validate_config_errors(&self.config));
                ConfigurationValidationView {
                    schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
                    trading_classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.to_string(),
                    valid: errors.is_empty(),
                    errors,
                    live_trading_enabled: self.config.risk.live_trading_enabled,
                    session_id: self.config.risk.session_id,
                    bound_to_open_service: true,
                }
            }
        }
    }

    pub fn handle_command(
        &mut self,
        command: ControlCommand,
        now_ms: u64,
    ) -> Result<ControlResponse, AppError> {
        self.handle_command_if(command, now_ms, &|| true)
    }

    fn handle_command_if(
        &mut self,
        command: ControlCommand,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
    ) -> Result<ControlResponse, AppError> {
        if !matches!(&command, ControlCommand::EngageEmergencyLock) {
            self.reconcile_emergency(now_ms)?;
            if !still_authorized() {
                return Err(auth::AuthError::Failed.into());
            }
        }
        if self.health_guard.reauth_required()
            && matches!(
                &command,
                ControlCommand::StartSimulation
                    | ControlCommand::StartSupervisedSimulation { .. }
                    | ControlCommand::ResumeSimulation
                    | ControlCommand::RunDemoScenario
                    | ControlCommand::TickSimulation { .. }
            )
        {
            return Err(AppError::InvalidTransition(
                "suspend/wake re-authorization required before resuming risk-increasing commands"
                    .into(),
            ));
        }
        if self.replay.is_some() && matches!(
            &command,
            ControlCommand::StartSimulation
                | ControlCommand::StartSupervisedSimulation { .. }
                | ControlCommand::StartMarketFeed { .. }
                | ControlCommand::ResumeSimulation
                | ControlCommand::SubmitReduceOnlyExit { .. }
                | ControlCommand::RunDemoScenario
                | ControlCommand::RunOfflineFeedDemo
                | ControlCommand::TickSimulation { .. }
                | ControlCommand::RegisterMarketInstrument { .. }
                | ControlCommand::ApplyMarketEvents { .. }
                | ControlCommand::ApplyMarketFeedEvents { .. }
                | ControlCommand::MarketFeedTransportEvent { .. }
                | ControlCommand::PollMarketFeed { .. }
        ) {
            return Err(AppError::InvalidTransition(
                "this replay is data-only; close it before using other paper or market inputs".into(),
            ));
        }
        let market_now_ms = self.replay_market_time().unwrap_or(now_ms);
        match command {
            ControlCommand::ReadAccountSnapshot => {
                Ok(ControlResponse::Snapshot(self.account_snapshot(market_now_ms)))
            }
            ControlCommand::ReadCurrentSession => {
                Ok(ControlResponse::Session(self.session.clone()))
            }
            ControlCommand::StartSimulation => self.start_simulation(now_ms),
            ControlCommand::PauseSimulation => self.pause_simulation(now_ms),
            ControlCommand::ResumeSimulation => self.resume_simulation(now_ms),
            ControlCommand::StopSimulation => self.stop_simulation(now_ms),
            ControlCommand::StartSupervisedSimulation {
                stream_id,
                instrument_id,
            } => {
                if self.feed_binding.as_ref() != Some(&(stream_id, instrument_id)) {
                    return Err(AppError::InvalidTransition(
                        "supervised start requires the active feed binding".into(),
                    ));
                }
                if !self.feed.book_ready_at(now_ms) {
                    return Err(AppError::InvalidTransition(
                        "supervised start requires a fresh validated book".into(),
                    ));
                }
                self.feed_required = true;
                let response = self.start_simulation(now_ms)?;
                self.supervised_session = true;
                Ok(response)
            }
            ControlCommand::StartMarketFeed {
                stream_id,
                instrument_id,
            } => {
                StreamId::new(&stream_id)?;
                InstrumentId::new(&instrument_id)?;
                if !matches!(
                    self.session.status,
                    SessionStatus::Idle | SessionStatus::Paused
                ) {
                    return Err(AppError::InvalidTransition(
                        "market feed can only start while the paper session is idle or paused"
                            .into(),
                    ));
                }
                if self.feed_binding.as_ref().is_some_and(|binding| {
                    binding != &(stream_id.clone(), instrument_id.clone())
                }) {
                    return Err(AppError::InvalidTransition(
                        "stop the existing feed before changing its binding".into(),
                    ));
                }
                self.feed_binding = Some((stream_id, instrument_id));
                self.feed_required = true;
                let action = self.feed.start(now_ms);
                self.apply_feed_action(action, now_ms)?;
                Ok(ControlResponse::MarketFeed {
                    status: self.feed.status(),
                    action,
                })
            }
            ControlCommand::StopMarketFeed => {
                if self.session.status == SessionStatus::Running {
                    self.pause_simulation(now_ms)?;
                }
                let action = self.feed.stop();
                self.apply_feed_action(action, now_ms)?;
                self.feed_binding = None;
                self.feed_required = false;
                Ok(ControlResponse::MarketFeed {
                    status: self.feed.status(),
                    action,
                })
            }
            ControlCommand::PollMarketFeed { jitter_ms } => {
                let action = self.feed.poll(now_ms, jitter_ms);
                self.apply_feed_action(action, now_ms)?;
                Ok(ControlResponse::MarketFeed {
                    status: self.feed.status(),
                    action,
                })
            }
            ControlCommand::MarketFeedTransportEvent {
                generation,
                event,
                jitter_ms,
            } => {
                let event = match event {
                    FeedTransportEvent::Connected => FeedEvent::Connected,
                    FeedTransportEvent::MarketEligible(eligible) => {
                        FeedEvent::MarketEligible(eligible)
                    }
                    FeedTransportEvent::Heartbeat => FeedEvent::Heartbeat,
                    FeedTransportEvent::Failed(failure) => FeedEvent::Failed(failure),
                };
                let action = self.feed.event(generation, event, now_ms, jitter_ms);
                self.apply_feed_action(action, now_ms)?;
                Ok(ControlResponse::MarketFeed {
                    status: self.feed.status(),
                    action,
                })
            }
            ControlCommand::EngageEmergencyLock => self.engage_emergency_lock(now_ms),
            ControlCommand::CancelOrder { order_id } => self.cancel_order(order_id, now_ms),
            ControlCommand::SubmitReduceOnlyExit { idempotency_key, symbol, price, qty } => {
                self.submit_reduce_only_exit(idempotency_key, symbol, price, qty, now_ms)
            }
            ControlCommand::UnlockEmergency { operator_authorized, reason } => {
                self.unlock_emergency(operator_authorized, reason, now_ms, still_authorized)
            }
            ControlCommand::ReadFinancialHistory { limit } => Ok(
                ControlResponse::FinancialHistory(Box::new(self.financial_history(limit, now_ms))),
            ),
            ControlCommand::ReadRiskState => Ok(ControlResponse::RiskState(Box::new(
                self.risk_state_view(market_now_ms),
            ))),
            ControlCommand::ReadQualificationStatus => Ok(ControlResponse::QualificationStatus(
                Box::new(self.qualification_status_view()),
            )),
            ControlCommand::ReadOhlcSeries { symbol } => Ok(ControlResponse::OhlcSeries(
                Box::new(self.ohlc_series_view(&symbol)),
            )),
            ControlCommand::ReadActivityAndAuditEvents { limit } => {
                let bounded = limit.clamp(1, MAX_AUDIT_EVENTS_PER_READ);
                let activity: Vec<ControlEvent> = self
                    .activity
                    .iter()
                    .rev()
                    .take(bounded)
                    .cloned()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let audit_events: Vec<AuditEventView> = self
                    .oms
                    .audit_events(bounded)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| AuditEventView {
                        id: a.id,
                        event_type: a.event_type,
                        payload: a.payload,
                        classification: a.classification,
                    })
                    .collect();
                Ok(ControlResponse::ActivityAndAudit(Box::new(
                    ActivityAndAuditEvents {
                        activity,
                        audit_events,
                        dropped_event_count: self.dropped_event_count,
                    },
                )))
            }
            ControlCommand::ValidateSimulationConfiguration { proposed } => Ok(
                ControlResponse::ConfigurationValidation(self.validate_configuration(&proposed)),
            ),
            ControlCommand::RunDemoScenario => self.run_demo_scenario(now_ms, still_authorized),
            ControlCommand::TickSimulation { delta_ns, fixtures } => {
                if self.session.status == SessionStatus::Paused {
                    return Err(AppError::InvalidTransition(
                        "simulation paused; resume before ticking".to_string(),
                    ));
                }
                if self.session.status != SessionStatus::Running {
                    return Err(AppError::InvalidTransition(format!(
                        "tick requires a running simulation (state: {:?})",
                        self.session.status
                    )));
                }
                if fixtures.len() > MAX_FIXTURES_PER_TICK {
                    return Err(AppError::Config(format!(
                        "tick fixture batch {} exceeds bound {}",
                        fixtures.len(),
                        MAX_FIXTURES_PER_TICK
                    )));
                }
                if self.emergency_locked() {
                    return Err(AppError::EmergencyLock);
                }
                self.oms.tick_simulator(delta_ns, &fixtures)?;
                self.push_activity(
                    ControlEventKind::SimulatorTick,
                    "Simulator tick processed".to_string(),
                    Some(format!("fixtures={}", fixtures.len())),
                    false,
                    now_ms,
                );
                Ok(ControlResponse::SimulatorTicked {
                    snapshot: self.account_snapshot(now_ms),
                })
            }
            ControlCommand::RegisterMarketInstrument { metadata } => {
                self.register_market_instrument(metadata, now_ms)
            }
            ControlCommand::ApplyMarketEvents { events } => {
                self.apply_market_events(events, now_ms, None)
            }
            ControlCommand::ApplyMarketFeedEvents { generation, events } => {
                self.apply_market_events(events, now_ms, Some(generation))
            }
            ControlCommand::ReadGenerationSnapshot => Ok(ControlResponse::GenerationSnapshot(
                Box::new(self.generation_snapshot(market_now_ms)),
            )),
            ControlCommand::Explain { context } => {
                let provider = ai_provider::Tier0TemplateProvider;
                match provider.explain(&context) {
                    Ok(exp) => Ok(ControlResponse::Explanation(exp)),
                    Err(e) => Err(AppError::Config(e.to_string())),
                }
            }
            ControlCommand::RunOfflineFeedDemo => self.run_offline_feed_demo(now_ms),
            ControlCommand::Replay(command) => self.handle_replay(command, still_authorized),
        }
    }

    pub fn handle_command_now(
        &mut self,
        command: ControlCommand,
    ) -> Result<ControlResponse, AppError> {
        self.handle_command(command, current_timestamp_ms())
    }
}

enum ActorMessage {
    Command {
        command: ControlCommand,
        reply: SyncSender<Result<ControlResponse, AppError>>,
    },
    Shutdown,
}

/// Handle to the actor thread that solely owns a `ControlService`.
/// `call` is bounded: it fails with `ChannelClosed` once the service
/// thread has exited instead of blocking forever.
pub struct ControlServiceHandle {
    tx: SyncSender<ActorMessage>,
}

impl ControlServiceHandle {
    pub fn call(&self, command: ControlCommand) -> Result<ControlResponse, AppError> {
        let (reply_tx, reply_rx) = sync_channel(1);
        self.tx
            .send(ActorMessage::Command {
                command,
                reply: reply_tx,
            })
            .map_err(|_| AppError::ChannelClosed)?;
        reply_rx.recv().map_err(|_| AppError::ChannelClosed)?
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(ActorMessage::Shutdown);
    }
}

pub type SpawnedControlService = (
    ControlServiceHandle,
    Receiver<ControlEvent>,
    std::thread::JoinHandle<Result<(), AppError>>,
);

/// Spawn the control service on its own thread behind bounded channels.
/// Returns the command handle, the event receiver (critical safety
/// events arrive here immediately), and the thread join handle.
pub fn spawn_control_service(config: AppConfig) -> Result<SpawnedControlService, AppError> {
    validate_config(&config)?;
    let (cmd_tx, cmd_rx) = sync_channel::<ActorMessage>(COMMAND_CHANNEL_CAPACITY);
    let (event_tx, event_rx) = sync_channel::<ControlEvent>(EVENT_CHANNEL_CAPACITY);
    let join = std::thread::spawn(move || {
        let mut svc = ControlService::open(config)?;
        svc.event_sink = Some(event_tx);
        svc.push_activity(
            ControlEventKind::ServiceOpened,
            "Control service ready".to_string(),
            None,
            false,
            current_timestamp_ms(),
        );
        loop {
            match cmd_rx.recv_timeout(std::time::Duration::from_millis(MIN_UI_REFRESH_INTERVAL_MS)) {
                Ok(ActorMessage::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ActorMessage::Command { command, reply }) => {
                    let res = svc.handle_command(command, current_timestamp_ms());
                    let _ = reply.send(res);
                }
                Err(RecvTimeoutError::Timeout) => {
                    // On failure leave reconciliation pending. Commands surface the
                    // same error, and the journal interlock still gates admission.
                    let _ = svc.reconcile_emergency(current_timestamp_ms());
                    svc.watchdog_market_feed(current_timestamp_ms())?;
                }
            }
        }
        Ok(())
    });
    Ok((ControlServiceHandle { tx: cmd_tx }, event_rx, join))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn test_dir(tag: &str) -> PathBuf {
        let mut base = std::env::temp_dir();
        let unique = format!(
            "hft-app-control-{}-{}-{:?}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        base.push(unique);
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn test_config(dir: &Path) -> AppConfig {
        let mut config = AppConfig::default();
        config.data_dir = dir.to_string_lossy().to_string();
        config.journal_path = format!("{}/journal.jsonl", dir.display());
        config.emergency_lock_path = format!("{}/emergency.lock", dir.display());
        config
    }

    fn offline_metadata(instrument: &str) -> RawInstrumentMetadata {
        RawInstrumentMetadata {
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

    fn offline_snapshot(
        stream_id: &str,
        instrument: &str,
        source_time_ms: u64,
        bid_paise: i64,
    ) -> SourceEvent {
        SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(stream_id).unwrap(),
            instrument_id: InstrumentId::new(instrument).unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms,
            bids: vec![PriceLevelInput {
                price_paise: bid_paise,
                qty_shares: 100,
            }],
            asks: Vec::new(),
            last_trade: None,
        })
    }

    fn start_fake_market_feed(
        service: &mut ControlService,
        stream_id: &str,
        instrument_id: &str,
        now_ms: u64,
    ) -> u64 {
        let response = service
            .handle_command(
                ControlCommand::StartMarketFeed {
                    stream_id: stream_id.to_string(),
                    instrument_id: instrument_id.to_string(),
                },
                now_ms,
            )
            .unwrap();
        let generation = match response {
            ControlResponse::MarketFeed {
                action: FeedAction::Authorize { generation },
                ..
            } => generation,
            other => panic!("expected feed authorization, got {:?}", std::mem::discriminant(&other)),
        };
        service
            .handle_command(
                ControlCommand::RegisterMarketInstrument {
                    metadata: offline_metadata(instrument_id),
                },
                now_ms,
            )
            .unwrap();
        service
            .handle_command(
                ControlCommand::MarketFeedTransportEvent {
                    generation,
                    event: FeedTransportEvent::Connected,
                    jitter_ms: 0,
                },
                now_ms,
            )
            .unwrap();
        service
            .handle_command(
                ControlCommand::MarketFeedTransportEvent {
                    generation,
                    event: FeedTransportEvent::MarketEligible(true),
                    jitter_ms: 0,
                },
                now_ms,
            )
            .unwrap();
        let mut snapshot = offline_snapshot(stream_id, instrument_id, now_ms, 10_000);
        if let SourceEvent::Snapshot(snapshot) = &mut snapshot {
            snapshot.asks.push(PriceLevelInput {
                price_paise: 10_100,
                qty_shares: 100,
            });
        }
        service
            .handle_command(
                ControlCommand::ApplyMarketFeedEvents {
                    generation,
                    events: vec![snapshot],
                },
                now_ms,
            )
            .unwrap();
        assert_eq!(
            service.feed.status(),
            FeedStatus::BookReady { generation }
        );
        generation
    }

    #[test]
    fn test_config_validation_passes() {
        let dir = test_dir("cfg-ok");
        let config = test_config(&dir);
        let path = dir.join("config.json");
        save_config(&config, &path).unwrap();
        assert!(load_config(&path).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_account_config_resolves_all_paths_from_the_config_directory() {
        let dir = test_dir("cfg-desktop-relative");
        let path = dir.join("tide-desktop.json");
        let config = AppConfig::default();
        save_config(&config, &path).unwrap();
        let legacy = load_config(&path).unwrap();
        assert_eq!(legacy.journal_path, config.journal_path);
        let desktop = load_desktop_account_config(&path).unwrap();
        assert_eq!(Path::new(&desktop.data_dir), dir.join(&config.data_dir));
        assert_eq!(Path::new(&desktop.journal_path), dir.join(&config.journal_path));
        assert_eq!(Path::new(&desktop.emergency_lock_path), dir.join(&config.emergency_lock_path));
        assert!(!desktop.risk.live_trading_enabled);
        assert!(!Path::new(&desktop.journal_path).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_config_validation_fails_on_live_trading() {
        let dir = test_dir("cfg-live");
        let mut config = test_config(&dir);
        config.risk.live_trading_enabled = true;
        let path = dir.join("config.json");
        save_config(&config, &path).unwrap();
        assert!(load_config(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_config_validation_fails_on_missing_file() {
        assert!(load_config(Path::new("nonexistent_config.json")).is_err());
    }

    #[test]
    fn identity_valid_domain_derivation_unchanged() {
        assert_eq!(derive_account_id_checked(1).unwrap(), 7179163421162001120);
        assert_eq!(derive_account_id_checked(2).unwrap(), 4646201506935093709);
        assert_eq!(derive_account_id_checked(777).unwrap(), 1094414126516838363);
        assert_eq!(derive_account_id_checked(5).unwrap(), 7700560105411520951);
        assert_eq!(checked_storage_session_id(1).unwrap(), 1);
    }

    #[test]
    fn identity_rejects_zero_session() {
        assert!(derive_account_id_checked(0).is_err());
        let dir = test_dir("id-zero");
        let mut config = test_config(&dir);
        config.risk.session_id = 0;
        let errors = validate_config_errors(&config);
        assert!(errors.iter().any(|e| e.contains("must be non-zero")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_rejects_session_with_high_half() {
        let colliding = 29847458893032750096u128;
        let err = derive_account_id_checked(colliding).unwrap_err();
        assert!(err
            .to_string()
            .contains("exceeds u64 stored identity domain"));
        let dir = test_dir("id-hi");
        let mut config = test_config(&dir);
        config.risk.session_id = (1u128 << 64) | 5;
        assert!(ControlService::open(config).is_err());
        assert!(!dir.join("journal.sqlite").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_rejects_derived_account_above_i64() {
        let err = derive_account_id_checked(42).unwrap_err();
        assert!(err
            .to_string()
            .contains("derives account_id 14216130040228855828"));
        let dir = test_dir("id-topbit");
        let mut config = test_config(&dir);
        config.risk.session_id = 42;
        assert!(ControlService::open(config).is_err());
        assert!(!dir.join("journal.sqlite").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_rejects_oms_clamp_collision_sessions() {
        assert!(derive_account_id_checked(6359183157047340434).is_err());
        assert!(derive_account_id_checked(13960766469387642820).is_err());
        assert_eq!(
            derive_account_id_checked(6359183157047340435).unwrap(),
            4680480529341648234
        );
    }

    #[test]
    fn identity_open_valid_session_persists_and_reopens() {
        let dir = test_dir("id-valid-open");
        let mut config = test_config(&dir);
        config.risk.session_id = 1;
        let svc = ControlService::open(config.clone()).unwrap();
        let snap = svc.account_snapshot(current_timestamp_ms());
        assert_eq!(snap.account_id, 7179163421162001120);
        assert_eq!(snap.session_id, 1);
        drop(svc);
        let svc = ControlService::open(config.clone()).unwrap();
        assert_eq!(svc.account_id(), 7179163421162001120);
        drop(svc);
        let mut aliased = config;
        aliased.risk.session_id = 1 | (1u128 << 64);
        assert!(ControlService::open(aliased).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_sessions_in_checked_domain() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..256 {
            let session_id = generate_session_id();
            assert_eq!(session_id >> 64, 0);
            assert!(derive_account_id_checked(session_id).is_ok());
            assert!(checked_storage_session_id(session_id).unwrap() <= i64::MAX as u64);
            assert!(seen.insert(session_id));
        }
    }

    #[test]
    fn test_session_state_transitions_including_pause() {
        let mut state = SessionState::new(1);
        state.transition_to(SessionStatus::Starting, None).unwrap();
        state.transition_to(SessionStatus::Running, None).unwrap();
        state.transition_to(SessionStatus::Paused, None).unwrap();
        assert_eq!(state.status, SessionStatus::Paused);
        state.transition_to(SessionStatus::Running, None).unwrap();
        state.transition_to(SessionStatus::Stopping, None).unwrap();
        state.transition_to(SessionStatus::Idle, None).unwrap();
        state.transition_to(SessionStatus::Starting, None).unwrap();
        state.transition_to(SessionStatus::Running, None).unwrap();
        state
            .transition_to(SessionStatus::Faulted, Some("risk breach".to_string()))
            .unwrap();
        assert_eq!(state.fault_reason, Some("risk breach".to_string()));
        state
            .transition_to(SessionStatus::Recovering, None)
            .unwrap();
        state.transition_to(SessionStatus::Idle, None).unwrap();
    }

    #[test]
    fn test_invalid_transitions_rejected() {
        let mut state = SessionState::new(1);
        assert!(state.transition_to(SessionStatus::Running, None).is_err());
        assert!(state.transition_to(SessionStatus::Faulted, None).is_err());
        assert!(state.transition_to(SessionStatus::Paused, None).is_err());
    }

    #[test]
    fn test_emergency_lock_file_helpers() {
        let dir = test_dir("lock");
        let lock_path = dir.join("emergency.lock");
        assert!(!check_emergency_lock(&lock_path).unwrap());
        engage_emergency_lock(&lock_path).unwrap();
        assert!(check_emergency_lock(&lock_path).unwrap());
        disengage_emergency_lock(&lock_path).unwrap();
        assert!(!check_emergency_lock(&lock_path).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_fresh_service_all_required_fields_known() {
        let dir = test_dir("snap-fresh");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let svc = ControlService::open(config.clone()).unwrap();
        let snap = svc.account_snapshot(now);
        assert_eq!(snap.schema_version, "1.0");
        assert_eq!(snap.trading_classification, "SIMULATION_ONLY");
        assert_eq!(
            snap.account_id,
            derive_account_id_checked(config.risk.session_id).unwrap()
        );
        assert_eq!(snap.session_id, config.risk.session_id);
        assert_eq!(snap.session_state, SessionStatus::Idle);
        assert_eq!(snap.cash_balance, Some(config.demo_capital));
        assert_eq!(snap.available_funds, Some(config.demo_capital));
        assert_eq!(snap.reserved_funds, Some(Money::ZERO));
        assert_eq!(snap.position_cost_basis, Some(Money::ZERO));
        assert_eq!(snap.market_value, Some(Money::ZERO));
        assert_eq!(snap.account_equity, Some(config.demo_capital));
        assert_eq!(snap.realized_pnl, Some(Money::ZERO));
        assert_eq!(snap.unrealized_pnl, Some(Money::ZERO));
        assert_eq!(snap.net_pnl, Some(Money::ZERO));
        assert_eq!(snap.fees, Some(Money::ZERO));
        assert_eq!(snap.risk_status, "healthy");
        assert!(!snap.emergency_lock);
        assert_eq!(snap.storage_health, StorageHealth::Healthy);
        assert_eq!(snap.recovery_state, RecoveryState::Ready);
        assert!(snap.last_update_ms > 0);
        assert_eq!(snap.data_freshness, DataFreshness::Fresh);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_unknown_not_zero_when_recovery_blocked() {
        let dir = test_dir("snap-blocked");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let _svc1 = ControlService::open(config.clone()).unwrap();
        drop(_svc1);
        // Same journal, different starting capital: OMS blocks recovery.
        let mut mismatched = config.clone();
        mismatched.demo_capital = Money(config.demo_capital.0 / 2);
        let svc = ControlService::open(mismatched).unwrap();
        assert!(svc.order_manager().is_recovery_blocked());
        let snap = svc.account_snapshot(now);
        assert_eq!(snap.recovery_state, RecoveryState::Blocked);
        assert!(snap.recovery_error.is_some());
        assert_eq!(snap.cash_balance, None);
        assert_eq!(snap.available_funds, None);
        assert_eq!(snap.account_equity, None);
        assert_eq!(snap.net_pnl, None);
        assert_eq!(snap.fees, None);
        assert_eq!(snap.data_freshness, DataFreshness::Unknown);
        assert_eq!(snap.risk_status, "recovery_blocked");
        assert_eq!(snap.storage_health, StorageHealth::Blocked);
        assert_eq!(format_money_option_inr(&snap.account_equity), "Unavailable");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_pause_resume_stop_lifecycle() {
        let dir = test_dir("lifecycle");
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(test_config(&dir)).unwrap();

        // Pause from Idle is an invalid transition.
        assert!(svc
            .handle_command(ControlCommand::PauseSimulation, now)
            .is_err());

        match svc
            .handle_command(ControlCommand::StartSimulation, now)
            .unwrap()
        {
            ControlResponse::SimulationStarted { session, .. } => {
                assert_eq!(session.status, SessionStatus::Running);
            }
            other => panic!(
                "expected SimulationStarted, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
        // Double start is rejected, not a second owner.
        assert!(svc
            .handle_command(ControlCommand::StartSimulation, now)
            .is_err());

        match svc
            .handle_command(ControlCommand::PauseSimulation, now)
            .unwrap()
        {
            ControlResponse::SimulationPaused { session, .. } => {
                assert_eq!(session.status, SessionStatus::Paused);
            }
            _ => panic!("expected SimulationPaused"),
        }
        match svc
            .handle_command(ControlCommand::ResumeSimulation, now)
            .unwrap()
        {
            ControlResponse::SimulationResumed { session, .. } => {
                assert_eq!(session.status, SessionStatus::Running);
            }
            _ => panic!("expected SimulationResumed"),
        }
        match svc
            .handle_command(ControlCommand::StopSimulation, now)
            .unwrap()
        {
            ControlResponse::SimulationStopped { session, .. } => {
                assert_eq!(session.status, SessionStatus::Idle);
            }
            _ => panic!("expected SimulationStopped"),
        }
        // Stop from Idle is an idempotent no-op.
        assert!(svc
            .handle_command(ControlCommand::StopSimulation, now)
            .is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn supervised_lifecycle_requires_feed_and_explicit_recovery() {
        let dir = test_dir("supervised-recovery");
        let now = current_timestamp_ms();
        let mut service = ControlService::open(test_config(&dir)).unwrap();
        assert!(service
            .handle_command(
                ControlCommand::StartSupervisedSimulation {
                    stream_id: "paper-feed".into(),
                    instrument_id: "TCS".into(),
                },
                now,
            )
            .is_err());

        let generation = start_fake_market_feed(&mut service, "paper-feed", "TCS", now);
        service
            .handle_command(
                ControlCommand::StartSupervisedSimulation {
                    stream_id: "paper-feed".into(),
                    instrument_id: "TCS".into(),
                },
                now,
            )
            .unwrap();
        assert_eq!(service.session.status, SessionStatus::Running);

        let stale_at = now + market_data::BOOK_FRESHNESS_MS;
        let stale = service
            .handle_command(
                ControlCommand::PollMarketFeed { jitter_ms: 0 },
                stale_at,
            )
            .unwrap();
        assert!(matches!(
            stale,
            ControlResponse::MarketFeed {
                action: FeedAction::DisconnectAndReset { generation: g },
                ..
            } if g == generation
        ));
        assert_eq!(service.session.status, SessionStatus::Paused);
        assert_eq!(service.normalizer.stream_state("paper-feed", "TCS"), StreamStateView::InvalidatedReset);

        let retry_at = stale_at + 1_000;
        let retry = service
            .handle_command(
                ControlCommand::PollMarketFeed { jitter_ms: 0 },
                retry_at,
            )
            .unwrap();
        let recovered_generation = match retry {
            ControlResponse::MarketFeed {
                action: FeedAction::Authorize { generation },
                ..
            } => generation,
            other => panic!("expected explicit reauthorization action, got {:?}", std::mem::discriminant(&other)),
        };
        for event in [
            FeedTransportEvent::Connected,
            FeedTransportEvent::MarketEligible(true),
        ] {
            service
                .handle_command(
                    ControlCommand::MarketFeedTransportEvent {
                        generation: recovered_generation,
                        event,
                        jitter_ms: 0,
                    },
                    retry_at,
                )
                .unwrap();
        }
        let mut recovered = offline_snapshot(
            "paper-feed",
            "TCS",
            retry_at + 1,
            10_000,
        );
        if let SourceEvent::Snapshot(snapshot) = &mut recovered {
            snapshot.asks.push(PriceLevelInput {
                price_paise: 10_100,
                qty_shares: 100,
            });
        }
        let market_generation = service.market_generation;
        for stale in [
            ControlCommand::ApplyMarketEvents {
                events: vec![recovered.clone()],
            },
            ControlCommand::ApplyMarketFeedEvents {
                generation: recovered_generation - 1,
                events: vec![recovered.clone()],
            },
        ] {
            assert!(service.handle_command(stale, retry_at + 1).is_err());
            assert_eq!(service.market_generation, market_generation);
            assert_eq!(service.feed.status(), FeedStatus::Warming {
                generation: recovered_generation,
            });
            assert!(service
                .handle_command(ControlCommand::ResumeSimulation, retry_at + 1)
                .is_err());
        }
        service
            .handle_command(
                ControlCommand::ApplyMarketFeedEvents {
                    generation: recovered_generation,
                    events: vec![recovered],
                },
                retry_at + 1,
            )
            .unwrap();
        assert!(matches!(
            service.feed.status(),
            FeedStatus::BookReady { generation } if generation == recovered_generation
        ));
        service
            .handle_command(ControlCommand::ResumeSimulation, retry_at + 1)
            .unwrap();
        assert_eq!(service.session.status, SessionStatus::Running);
        service
            .handle_command(ControlCommand::StopSimulation, retry_at + 1)
            .unwrap();
        assert_eq!(service.session.status, SessionStatus::Idle);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_normalized_feed_data_suspends_supervisor() {
        let dir = test_dir("supervised-invalid-feed");
        let now = current_timestamp_ms();
        let mut service = ControlService::open(test_config(&dir)).unwrap();
        let generation = start_fake_market_feed(&mut service, "paper-feed", "INFY", now);
        service
            .handle_command(
                ControlCommand::StartSupervisedSimulation {
                    stream_id: "paper-feed".into(),
                    instrument_id: "INFY".into(),
                },
                now,
            )
            .unwrap();
        let mut invalid = offline_snapshot("paper-feed", "INFY", now + 1, 10_000);
        if let SourceEvent::Snapshot(snapshot) = &mut invalid {
            snapshot.source_class = SourceClass::UnknownSource;
        }
        assert!(service
            .handle_command(
                ControlCommand::ApplyMarketFeedEvents {
                    generation,
                    events: vec![invalid],
                },
                now + 1,
            )
            .is_err());
        assert_eq!(service.session.status, SessionStatus::Paused);
        assert!(matches!(
            service.feed.status(),
            FeedStatus::Waiting { .. }
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovered_active_entries_are_durably_canceled_before_restart() {
        let dir = test_dir("supervised-restart-cancel");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let order_id;
        {
            let mut service = ControlService::open(config.clone()).unwrap();
            start_fake_market_feed(&mut service, "paper-feed", "WIPRO", now);
            service
                .handle_command(
                    ControlCommand::StartSupervisedSimulation {
                        stream_id: "paper-feed".into(),
                        instrument_id: "WIPRO".into(),
                    },
                    now,
                )
                .unwrap();
            order_id = service
                .oms
                .submit_order_validated(
                    "supervised-restart-order",
                    "WIPRO".into(),
                    Side::Buy,
                    Price(10_000),
                    Qty(10),
                    service.oms.simulator_clock(),
                    &service.normalizer,
                    &service.mark_bindings,
                    now,
                )
                .unwrap();
            assert!(service.oms.get_order(order_id).unwrap().state.is_active());
        }
        let service = ControlService::open(config).unwrap();
        assert_eq!(
            service.oms.get_order(order_id).unwrap().state,
            OrderState::Canceled
        );
        assert_eq!(service.session.status, SessionStatus::Idle);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_blocks_demo_and_tick_resume_allows_tick() {
        let dir = test_dir("pause-blocks");
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::PauseSimulation, now)
            .unwrap();
        assert!(svc
            .handle_command(ControlCommand::RunDemoScenario, now)
            .is_err());
        assert!(matches!(
            svc.handle_command(
                ControlCommand::TickSimulation {
                    delta_ns: 1_000_000,
                    fixtures: vec![]
                },
                now
            ),
            Err(AppError::InvalidTransition(_))
        ));
        svc.handle_command(ControlCommand::ResumeSimulation, now)
            .unwrap();
        assert!(svc
            .handle_command(
                ControlCommand::TickSimulation {
                    delta_ns: 1_000_000,
                    fixtures: vec![]
                },
                now
            )
            .is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn demo_scenario_values_match_ledger_and_snapshot() {
        let dir = test_dir("demo");
        let config = test_config(&dir);
        let mut svc = ControlService::open(config.clone()).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        let result = match svc
            .handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap()
        {
            ControlResponse::DemoScenario(r) => r,
            _ => panic!("expected DemoScenario"),
        };
        let expected_cash = config.demo_capital.0 - (2500_00 * 100 + 20 * 100);
        assert!(result.valid_order_id.is_some());
        assert!(result.valid_order_filled);
        assert!(result.invalid_order_rejected);
        assert_eq!(result.final_cash_balance.0, expected_cash);
        assert_eq!(result.cumulative_fees.0, 2_000);
        assert_eq!(result.realized_pnl.0, 0);
        assert_eq!(result.final_positions.len(), 1);
        assert_eq!(
            result.final_positions[0].cost_basis.0,
            2500_00 * 100 + 2_000
        );
        assert_eq!(result.equity, Some(Money(expected_cash + 2500_00 * 100)));
        assert_eq!(result.unrealized_pnl, Some(Money(-2_000)));
        assert_eq!(result.net_pnl, Some(Money(-2_000)));

        let snap = svc.account_snapshot(now);
        assert_eq!(snap.session_state, SessionStatus::Running);
        assert_eq!(snap.cash_balance, Some(Money(expected_cash)));
        assert_eq!(snap.position_cost_basis, Some(Money(2500_00 * 100 + 2_000)));
        assert_eq!(snap.market_value, Some(Money(2500_00 * 100)));
        assert_eq!(snap.fees, Some(Money(2_000)));
        assert_eq!(snap.data_freshness, DataFreshness::Fresh);
        assert_eq!(snap.positions.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_equity_unknown_when_validated_mark_stale() {
        let dir = test_dir("snap-stale");
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap();

        // Past the issuer deadline (source + min(risk max, 60s)):
        // valuation unknown, never zero, freshness Stale.
        let far_future = now + 10_000_000;
        let stale = svc.account_snapshot(far_future);
        assert_eq!(stale.account_equity, None);
        assert_eq!(stale.unrealized_pnl, None);
        assert_eq!(stale.net_pnl, None);
        assert_eq!(stale.market_value, None);
        assert_eq!(stale.data_freshness, DataFreshness::Stale);
        assert_eq!(stale.risk_status, "unknown_valuation");
        assert!(stale.cash_balance.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_seeds_no_demo_mark_and_unregistered_events_rejected() {
        let dir = test_dir("no-seed");
        let base = 5_000_000u64;
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        let gs = svc.generation_snapshot(base);
        assert!(gs.mark_bindings.is_empty());
        assert_eq!(gs.freshness_deadline_ms, None);
        assert_eq!(gs.market_generation, 0);
        assert!(gs.complete);
        assert_eq!(gs.account.account_equity, Some(svc.config().demo_capital));

        let rejected = svc.handle_command(
            ControlCommand::ApplyMarketEvents {
                events: vec![offline_snapshot("offline-1", "TCS", base, 3000_00)],
            },
            base,
        );
        assert!(matches!(
            rejected,
            Err(AppError::MarketData(
                market_data::MarketDataError::UnregisteredInstrument { .. }
            ))
        ));
        assert_eq!(svc.market_generation(), 0);
        assert!(svc.mark_bindings().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_register_apply_deadline_and_generation_immutability() {
        let dir = test_dir("offline-apply");
        let base = 6_000_000u64;
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        svc.handle_command(
            ControlCommand::RegisterMarketInstrument {
                metadata: offline_metadata("TCS"),
            },
            base,
        )
        .unwrap();
        match svc
            .handle_command(
                ControlCommand::ApplyMarketEvents {
                    events: vec![offline_snapshot("offline-1", "TCS", base, 3000_00)],
                },
                base,
            )
            .unwrap()
        {
            ControlResponse::MarketEventsApplied { applied, .. } => assert_eq!(applied, 1),
            _ => panic!("expected MarketEventsApplied"),
        }
        // Issuer bound is min(risk max_mark_age_ms=10_000, 60_000).
        let gs1 = svc.generation_snapshot(base + 1_000);
        assert_eq!(gs1.freshness_deadline_ms, Some(base + 10_000));
        assert_eq!(
            gs1.mark_bindings,
            vec![("offline-1".to_string(), "TCS".to_string())]
        );
        assert!(gs1.complete);

        // Later mutation does not mutate the earlier owned snapshot.
        svc.handle_command(
            ControlCommand::ApplyMarketEvents {
                events: vec![offline_snapshot("offline-1", "TCS", base + 2_000, 3100_00)],
            },
            base + 2_000,
        )
        .unwrap();
        let gs2 = svc.generation_snapshot(base + 2_000);
        assert!(gs2.market_generation > gs1.market_generation);
        assert_eq!(gs2.freshness_deadline_ms, Some(base + 12_000));
        assert_eq!(gs1.freshness_deadline_ms, Some(base + 10_000));
        assert_eq!(gs1.generated_at_ms, base + 1_000);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn market_batch_bounds_and_binding_conflict_rejected_before_apply() {
        let dir = test_dir("batch-bounds");
        let base = 7_000_000u64;
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        svc.handle_command(
            ControlCommand::RegisterMarketInstrument {
                metadata: offline_metadata("TCS"),
            },
            base,
        )
        .unwrap();
        let gen_before = svc.market_generation();

        let oversized: Vec<SourceEvent> = (0..=MAX_MARKET_EVENTS_PER_BATCH)
            .map(|_| offline_snapshot("offline-1", "TCS", base, 3000_00))
            .collect();
        assert!(matches!(
            svc.handle_command(
                ControlCommand::ApplyMarketEvents { events: oversized },
                base
            ),
            Err(AppError::Config(_))
        ));

        let conflicting = vec![
            offline_snapshot("stream-a", "TCS", base, 3000_00),
            offline_snapshot("stream-b", "TCS", base, 3000_00),
        ];
        assert!(matches!(
            svc.handle_command(
                ControlCommand::ApplyMarketEvents {
                    events: conflicting
                },
                base
            ),
            Err(AppError::Config(_))
        ));
        assert_eq!(svc.market_generation(), gen_before);
        assert!(svc.mark_bindings().is_empty());
        assert_eq!(svc.freshness_deadline_ms(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emergency_lock_immediate_preserves_positions_and_blocks_demo() {
        let dir = test_dir("emergency");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(config.clone()).unwrap();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap();
        let gen_before = svc.generation();

        let view = match svc
            .handle_command(ControlCommand::EngageEmergencyLock, now)
            .unwrap()
        {
            ControlResponse::EmergencyLockEngaged(v) => v,
            _ => panic!("expected EmergencyLockEngaged"),
        };
        assert!(view.emergency_locked);
        assert_eq!(view.preserved_positions.len(), 1);
        assert!(view.snapshot.emergency_lock);
        assert_eq!(view.snapshot.risk_status, "emergency_locked");
        assert!(view.snapshot.generation > gen_before);
        assert!(check_emergency_lock(Path::new(&config.emergency_lock_path)).unwrap());

        // Retained activity carries the critical event immediately.
        let act = match svc
            .handle_command(
                ControlCommand::ReadActivityAndAuditEvents { limit: 50 },
                now,
            )
            .unwrap()
        {
            ControlResponse::ActivityAndAudit(a) => a,
            _ => panic!("expected ActivityAndAudit"),
        };
        assert!(act
            .activity
            .iter()
            .any(|e| e.kind == ControlEventKind::EmergencyLockEngaged && e.critical));
        assert!(act
            .audit_events
            .iter()
            .any(|a| a.event_type == "emergency_stop"));

        // New scenario work is blocked while locked.
        assert!(matches!(
            svc.handle_command(ControlCommand::RunDemoScenario, now),
            Err(AppError::EmergencyLock)
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_market_expiry_recovery_and_drawdown_survive_reopen() {
        let dir = test_dir("validated-breach");
        let mut config = test_config(&dir);
        config.risk.max_mtm_drawdown = Money(1_000_000);
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(config.clone()).unwrap();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap();
        assert!(!svc.emergency_locked());

        let ControlResponse::OfflineFeedDemo(offline) = svc
            .handle_command(ControlCommand::RunOfflineFeedDemo, now).unwrap() else {
                panic!("expected normalized offline demo");
            };
        assert_eq!(offline.applied_events, 4);
        assert_eq!(offline.book_analytics.best_bid_paise, Some(2500_01));
        assert_eq!(offline.book_analytics.best_ask_paise, Some(2500_04));
        assert_eq!(offline.book_analytics.spread_paise, Some(3));

        let recovered_at = now + config.risk.max_mark_age_ms + 1;
        let stale = svc.generation_snapshot(recovered_at);
        assert_eq!(stale.account.account_equity, None);
        assert_eq!(stale.data_freshness, DataFreshness::Stale);
        assert!(stale.book_analytics.is_none());
        svc.handle_command(
            ControlCommand::ApplyMarketEvents {
                events: vec![offline_snapshot(DEMO_MARKET_STREAM_ID, DEMO_SYMBOL, recovered_at, 2500_00)],
            },
            recovered_at,
        ).unwrap();
        assert!(svc.account_snapshot(recovered_at).account_equity.is_some());

        // The demo scenario bound RELIANCE to the explicit demo stream
        // and holds 100 shares marked at 2500_00. A fresh accepted
        // snapshot at 100_00 drops MTM equity by 24_002_000 paise
        // (incl. demo fees). A subsequent recovery in the batch cannot
        // erase the breach or clear the lock.
        let applied_at = recovered_at + 1_000;
        match svc
            .handle_command(
                ControlCommand::ApplyMarketEvents {
                    events: vec![
                        offline_snapshot(DEMO_MARKET_STREAM_ID, DEMO_SYMBOL, applied_at, 100_00),
                        offline_snapshot(DEMO_MARKET_STREAM_ID, DEMO_SYMBOL, applied_at, 2500_00),
                    ],
                },
                applied_at,
            )
            .unwrap()
        {
            ControlResponse::MarketEventsApplied { applied, snapshot } => {
                assert_eq!(applied, 2);
                assert!(snapshot.emergency_lock);
                assert_eq!(snapshot.risk_status, "emergency_locked");
                assert_eq!(snapshot.positions.len(), 1);
                assert_eq!(snapshot.positions[0].quantity, Qty(100));
            }
            _ => panic!("expected MarketEventsApplied"),
        }
        assert!(svc.emergency_locked());
        assert!(check_emergency_lock(Path::new(&config.emergency_lock_path)).unwrap());
        assert!(matches!(
            svc.handle_command(ControlCommand::RunDemoScenario, applied_at),
            Err(AppError::EmergencyLock)
        ));
        let terminal = svc.account_snapshot(applied_at);
        svc.handle_command(ControlCommand::StopSimulation, applied_at).unwrap();
        drop(svc);
        let reopened = ControlService::open(config).unwrap();
        let snapshot = reopened.account_snapshot(applied_at);
        assert!(snapshot.emergency_lock);
        assert_eq!(snapshot.cash_balance, terminal.cash_balance);
        assert_eq!(snapshot.positions, terminal.positions);
        assert_eq!(snapshot.account_equity, None);
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_configuration_current_and_proposed() {
        let dir = test_dir("validate");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let gen_before = svc.generation();

        match svc
            .handle_command(
                ControlCommand::ValidateSimulationConfiguration { proposed: None },
                now,
            )
            .unwrap()
        {
            ControlResponse::ConfigurationValidation(v) => {
                assert!(v.valid, "errors: {:?}", v.errors);
                assert!(!v.live_trading_enabled);
            }
            _ => panic!("expected ConfigurationValidation"),
        }

        let mut bad = config.clone();
        bad.risk.live_trading_enabled = true;
        match svc
            .handle_command(
                ControlCommand::ValidateSimulationConfiguration {
                    proposed: Some(bad),
                },
                now,
            )
            .unwrap()
        {
            ControlResponse::ConfigurationValidation(v) => {
                assert!(!v.valid);
                assert!(v.errors.iter().any(|e| e.contains("live_trading_enabled")));
            }
            _ => panic!("expected ConfigurationValidation"),
        }

        // Validation is read-only: no generation advance.
        assert_eq!(svc.generation(), gen_before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn financial_history_bounded_and_risk_state_matches_config() {
        let dir = test_dir("history-risk");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(config.clone()).unwrap();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap();

        let hist = match svc
            .handle_command(ControlCommand::ReadFinancialHistory { limit: 1 }, now)
            .unwrap()
        {
            ControlResponse::FinancialHistory(h) => h,
            _ => panic!("expected FinancialHistory"),
        };
        assert_eq!(hist.total_order_count, 2);
        assert_eq!(hist.entries.len(), 1);
        assert_eq!(hist.entries[0].state, "Rejected");
        assert_eq!(
            hist.cash_balance,
            Some(Money(config.demo_capital.0 - 25_002_000))
        );

        let risk = match svc
            .handle_command(ControlCommand::ReadRiskState, now)
            .unwrap()
        {
            ControlResponse::RiskState(r) => r,
            _ => panic!("expected RiskState"),
        };
        assert_eq!(risk.max_daily_loss, config.risk.max_daily_loss);
        assert_eq!(
            risk.max_position_exposure,
            config.risk.max_position_exposure
        );
        assert!(!risk.live_trading_enabled);
        assert!(!risk.emergency_lock);
        assert_eq!(
            risk.available_funds,
            Some(Money(config.demo_capital.0 - 25_002_000))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_status_is_honest_unqualified_and_zero_authority() {
        let dir = test_dir("qualification-status");
        let config = test_config(&dir);
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = match svc
            .handle_command(ControlCommand::ReadQualificationStatus, now)
            .unwrap()
        {
            ControlResponse::QualificationStatus(v) => v,
            _ => panic!("expected QualificationStatus"),
        };
        assert_eq!(v.qualification_status, "UNQUALIFIED");
        assert_eq!(v.qualified_strategy_count, 0);
        assert_eq!(v.registered_strategy_count, 0);
        assert!(!v.eligible_dataset_available);
        assert!(!v.independent_review_complete);
        assert!(v.reason.contains("No eligible real NSE dataset"));
        assert!(v.simulation_only);
        assert!(!v.authorizes_live_trading);
        assert!(!v.mutates_oms_or_risk);
        assert_eq!(v.schema_version, "v1");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ohlc_producer_aggregates_observed_trades_and_stays_unavailable_without_trades() {
        let dir = test_dir("ohlc-producer");
        let config = test_config(&dir);
        let base_ms = (current_timestamp_ms() / DEFAULT_OHLC_BUCKET_MS) * DEFAULT_OHLC_BUCKET_MS;
        let mut svc = ControlService::open(config).unwrap();

        svc.handle_command(
            ControlCommand::RegisterMarketInstrument {
                metadata: offline_metadata("INFY"),
            },
            base_ms,
        )
        .unwrap();
        svc.handle_command(
            ControlCommand::RegisterMarketInstrument {
                metadata: offline_metadata("TCS"),
            },
            base_ms,
        )
        .unwrap();

        // Snapshot only (no trades) for TCS -> OHLC must remain unavailable.
        svc.handle_command(
            ControlCommand::ApplyMarketEvents {
                events: vec![offline_snapshot("s-tcs", "TCS", base_ms + 100, 10_000)],
            },
            base_ms + 100,
        )
        .unwrap();
        let tcs_view = match svc
            .handle_command(
                ControlCommand::ReadOhlcSeries {
                    symbol: "TCS".to_string(),
                },
                base_ms + 100,
            )
            .unwrap()
        {
            ControlResponse::OhlcSeries(v) => v,
            _ => panic!("expected OhlcSeries"),
        };
        assert!(!tcs_view.available);
        assert!(tcs_view.bars.is_empty());

        // Four observed trades in one valid bucket for INFY (preceded by a valid snapshot).
        let mut events = vec![offline_snapshot("s-infy", "INFY", base_ms, 10_000)];
        let trades: Vec<SourceEvent> = [
            (10_000_i64, 2_i64, 1_000_u64),
            (10_200, 3, 2_000),
            (9_900, 1, 3_000),
            (10_100, 4, 4_000),
        ]
        .into_iter()
        .map(|(price_paise, qty_shares, offset_ms)| {
            SourceEvent::Trade(RawTrade {
                stream_id: StreamId::new("s-infy").unwrap(),
                instrument_id: InstrumentId::new("INFY").unwrap(),
                source_class: SourceClass::Synthetic,
                sequence: None,
                source_time_ms: base_ms + offset_ms,
                price_paise,
                qty_shares,
            })
        })
        .collect();
        events.extend(trades);
        svc.handle_command(ControlCommand::ApplyMarketEvents { events }, base_ms + 4_000)
            .unwrap();

        let infy_view = match svc
            .handle_command(
                ControlCommand::ReadOhlcSeries {
                    symbol: "INFY".to_string(),
                },
                base_ms + 4_000,
            )
            .unwrap()
        {
            ControlResponse::OhlcSeries(v) => v,
            _ => panic!("expected OhlcSeries"),
        };
        assert!(infy_view.available);
        assert_eq!(infy_view.bucket_ms, DEFAULT_OHLC_BUCKET_MS);
        assert_eq!(infy_view.bars.len(), 1);
        let bar = infy_view.bars[0];
        assert_eq!(bar.bucket_start_ms, base_ms);
        assert_eq!(bar.open_paise, 10_000);
        assert_eq!(bar.high_paise, 10_200);
        assert_eq!(bar.low_paise, 9_900);
        assert_eq!(bar.close_paise, 10_100);
        assert_eq!(bar.volume_qty, 10);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_projection_maps_to_six_states_and_never_authorizes_live() {
        let dir = test_dir("qualification-projection");
        let config = test_config(&dir);
        // Write a valid projection: one QUALIFIED (resolved identity), one
        // REJECTED, one INSUFFICIENT, one INVALID (unresolved identity).
        let projection = r#"{
            "schema_version": "v1",
            "simulation_only": true,
            "eligible_dataset_available": true,
            "independent_review_complete": true,
            "experiments": [
                {"experiment_id":"e1","attempt_id":"a1","strategy_identity":{"strategy_id":"s1"},
                 "candidate_sha256":"c1","stage":"validation","outcome":"QUALIFIED",
                 "failed_checks":[],"reason":"authoritative qualified","trial_count":0,
                 "sample_info":{"session_count":2,"net_p_agents":100},"identity_resolved":true,
                 "simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false},
                {"experiment_id":"e2","attempt_id":"a2","outcome":"REJECTED",
                 "failed_checks":["STALE_HOLDOUT"],"reason":"rejected","identity_resolved":true,
                 "simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false},
                {"experiment_id":"e3","attempt_id":"a3","outcome":"INSUFFICIENT_EVIDENCE",
                 "failed_checks":["LOW_SAMPLE"],"reason":"insufficient","identity_resolved":true,
                 "simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false},
                {"experiment_id":"e999","attempt_id":"ax","outcome":"QUALIFIED",
                 "failed_checks":[],"reason":"bad identity","identity_resolved":false,
                 "simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false}
            ]
        }"#;
        fs::write(Path::new(&config.data_dir).join("qualification_status.json"), projection).unwrap();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = match svc
            .handle_command(ControlCommand::ReadQualificationStatus, current_timestamp_ms())
            .unwrap()
        {
            ControlResponse::QualificationStatus(v) => v,
            _ => panic!("expected QualificationStatus"),
        };
        // Fail-closed: the invalid identity forces INVALID_EXPERIMENT overall,
        // and the qualified e1 must not be silently counted as authorizing live.
        assert_eq!(v.state, "INVALID_EXPERIMENT");
        assert_eq!(v.qualification_status, "INVALID_EXPERIMENT");
        assert_eq!(v.registered_strategy_count, 4);
        // e1 is legitimately QUALIFIED (resolved identity); e999 is invalid and
        // not counted. Overall is INVALID (fail-closed) due to e999.
        assert_eq!(v.qualified_strategy_count, 1);
        assert_eq!(v.experiments.len(), 4);
        let e1 = v.experiments.iter().find(|e| e.experiment_id == "e1").unwrap();
        assert_eq!(e1.outcome, "QUALIFIED");
        assert!(e1.simulation_only);
        assert!(!e1.authorizes_live_trading);
        assert!(!e1.mutates_oms_or_risk);
        let e999 = v.experiments.iter().find(|e| e.experiment_id == "e999").unwrap();
        assert_eq!(e999.outcome, "INVALID_EXPERIMENT");
        assert!(!e999.identity_resolved);
        // Never authorizes live or mutates, regardless of projection claims.
        assert!(!v.authorizes_live_trading);
        assert!(!v.mutates_oms_or_risk);
        assert!(v.simulation_only);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_projection_malformed_is_not_qualified() {
        let dir = test_dir("qualification-malformed");
        let config = test_config(&dir);
        fs::write(
            Path::new(&config.data_dir).join("qualification_status.json"),
            "{ this is not json ]",
        )
        .unwrap();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = match svc
            .handle_command(ControlCommand::ReadQualificationStatus, current_timestamp_ms())
            .unwrap()
        {
            ControlResponse::QualificationStatus(v) => v,
            _ => panic!("expected QualificationStatus"),
        };
        assert_eq!(v.state, "MALFORMED_SCHEMA");
        assert_eq!(v.qualification_status, "MALFORMED_SCHEMA");
        assert!(v.manifest_load_error.is_some());
        assert_ne!(v.qualification_status, "QUALIFIED");
        assert_eq!(v.qualified_strategy_count, 0);
        assert!(!v.authorizes_live_trading);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_projection_requires_ok_publication() {
        let dir = test_dir("qualification-publication");
        let config = test_config(&dir);
        let projection_path = Path::new(&config.data_dir).join("qualification_status.json");
        let publication_path =
            Path::new(&config.data_dir).join("qualification_projection_publication.json");
        let projection = r#"{
                "schema_version": "v1",
                "simulation_only": true,
                "eligible_dataset_available": true,
                "independent_review_complete": true,
                "experiments": [
                    {"experiment_id":"e1","attempt_id":"a1","strategy_identity":{"strategy_id":"s1"},
                     "candidate_sha256":"c1","stage":"validation","outcome":"QUALIFIED",
                     "failed_checks":[],"reason":"authoritative qualified","trial_count":0,
                     "sample_info":{},"identity_resolved":true,
                     "simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false}
                ]
            }"#;
        fs::write(&projection_path, projection).unwrap();

        let read = |svc: &mut ControlService| -> QualificationStatusView {
            match svc
                .handle_command(ControlCommand::ReadQualificationStatus, current_timestamp_ms())
                .unwrap()
            {
                ControlResponse::QualificationStatus(v) => *v,
                _ => panic!("expected QualificationStatus"),
            }
        };

        let manifest_digest = sha256_hex(projection.as_bytes());

        // No publication record: a QUALIFIED projection is not trusted.
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = read(&mut svc);
        assert_eq!(v.state, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualification_status, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualified_strategy_count, 0);
        assert!(v.reason.contains("publication"));
        drop(svc);

        // OK publication with matching projection_sha256: trusted QUALIFIED.
        fs::write(
            &publication_path,
            format!(
                r#"{{"status":"OK","projection_sha256":"{}"}}"#,
                manifest_digest
            )
            .as_str(),
        )
        .unwrap();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = read(&mut svc);
        assert_eq!(v.state, "QUALIFIED");
        assert_eq!(v.qualified_strategy_count, 1);
        drop(svc);

        // Mismatched projection_sha256: fail closed, never trust a stale QUALIFIED.
        fs::write(
            &publication_path,
            r#"{"status":"OK","projection_sha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
        )
        .unwrap();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = read(&mut svc);
        assert_eq!(v.state, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualified_strategy_count, 0);
        assert!(v.reason.contains("digest mismatch"));
        drop(svc);

        // Missing projection_sha256: fail closed when QUALIFIED.
        fs::write(&publication_path, r#"{"status":"OK"}"#).unwrap();
        let mut svc = ControlService::open(config).unwrap();
        let v = read(&mut svc);
        assert_eq!(v.state, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualified_strategy_count, 0);
        assert!(v.reason.contains("missing projection_sha256"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_projection_downgrades_qualified_without_eligible_and_review() {
        let dir = test_dir("qualification-downgrade");
        let config = test_config(&dir);
        // QUALIFIED claim but missing eligible_dataset / independent_review -> downgraded.
        let projection = r#"{
            "schema_version": "v1",
            "simulation_only": true,
            "eligible_dataset_available": false,
            "independent_review_complete": false,
            "experiments": [
                {"experiment_id":"e1","attempt_id":"a1","strategy_identity":{"strategy_id":"s1"},
                 "candidate_sha256":"c1","stage":"validation","outcome":"QUALIFIED",
                 "failed_checks":[],"reason":"authoritative qualified","trial_count":0,
                 "sample_info":{},"identity_resolved":true,
                 "simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false}
            ]
        }"#;
        let manifest_path = Path::new(&config.data_dir).join("qualification_status.json");
        let publication_path =
            Path::new(&config.data_dir).join("qualification_projection_publication.json");
        fs::write(&manifest_path, projection).unwrap();
        let manifest_digest = sha256_hex(projection.as_bytes());
        fs::write(
            &publication_path,
            format!(
                r#"{{"status":"OK","projection_sha256":"{}"}}"#,
                manifest_digest
            )
            .as_str(),
        )
        .unwrap();

        let mut svc = ControlService::open(config).unwrap();
        let v = match svc
            .handle_command(ControlCommand::ReadQualificationStatus, current_timestamp_ms())
            .unwrap()
        {
            ControlResponse::QualificationStatus(v) => v,
            _ => panic!("expected QualificationStatus"),
        };
        // Downgraded to INSUFFICIENT_EVIDENCE: no eligible data / no review.
        assert_eq!(v.state, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualification_status, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualified_strategy_count, 0);
        assert!(v.reason.contains("eligible dataset plus independent review"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_projection_insufficient_and_rejected_states() {
        let dir = test_dir("qualification-states");
        let config = test_config(&dir);
        let projection = r#"{
            "schema_version": "v1",
            "simulation_only": true,
            "experiments": [
                {"experiment_id":"e1","outcome":"INSUFFICIENT_EVIDENCE","identity_resolved":true,"simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false},
                {"experiment_id":"e2","outcome":"REJECTED","identity_resolved":true,"simulation_only":true,"authorizes_live_trading":false,"mutates_oms_or_risk":false}
            ]
        }"#;
        fs::write(Path::new(&config.data_dir).join("qualification_status.json"), projection).unwrap();
        let mut svc = ControlService::open(config.clone()).unwrap();
        let v = match svc
            .handle_command(ControlCommand::ReadQualificationStatus, current_timestamp_ms())
            .unwrap()
        {
            ControlResponse::QualificationStatus(v) => v,
            _ => panic!("expected QualificationStatus"),
        };
        // Precedence: INSUFFICIENT > REJECTED when no QUALIFIED and no INVALID.
        assert_eq!(v.state, "INSUFFICIENT_EVIDENCE");
        assert_eq!(v.qualified_strategy_count, 0);
        assert!(!v.authorizes_live_trading);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualification_projection_rejects_invalid_root_metadata() {
        let base = serde_json::json!({"schema_version": "v1", "simulation_only": true});
        let cases = [
            ("schema_version", serde_json::json!("v2")),
            ("simulation_only", serde_json::json!(false)),
            ("authorizes_live_trading", serde_json::json!(true)),
            ("mutates_oms_or_risk", serde_json::json!(true)),
            ("authorizes_live_trading", serde_json::json!("false")),
            ("mutates_oms_or_risk", serde_json::json!(1)),
        ];
        for (key, value) in cases {
            let mut projection = base.clone();
            projection[key] = value;
            assert!(parse_qualification_projection(&projection.to_string()).is_err(), "{key}");
        }
        assert!(parse_qualification_projection(r#"{"schema_version":"v1"}"#).is_err());
        assert!(parse_qualification_projection("{").is_err());
    }

    #[test]
    fn qualification_projection_invalidates_contradictory_experiments() {
        let base = serde_json::json!({
            "schema_version": "v1", "simulation_only": true,
            "experiments": [
                {"experiment_id":"eligible", "outcome":"QUALIFIED", "identity_resolved":true,
                 "simulation_only":true},
                {"experiment_id":"invalid", "outcome":"REJECTED", "identity_resolved":true,
                 "simulation_only":true}
            ]
        });
        for flag in ["authorizes_live_trading", "mutates_oms_or_risk"] {
            let mut projection = base.clone();
            projection["experiments"][1][flag] = serde_json::json!(true);
            let view = parse_qualification_projection(&projection.to_string()).unwrap();
            assert_eq!(view.qualification_status, "INVALID_EXPERIMENT", "{flag}");
            assert_eq!(view.qualified_strategy_count, 1);
            assert_eq!(view.experiments[1].outcome, "INVALID_EXPERIMENT");
            assert!(view.experiments[1].failed_checks.contains(&format!("{flag}_true")));
            assert!(!view.experiments[1].authorizes_live_trading);
            assert!(!view.experiments[1].mutates_oms_or_risk);

            projection["experiments"][1][flag] = serde_json::json!("false");
            assert!(parse_qualification_projection(&projection.to_string()).is_err(), "{flag}");
        }
    }

    #[test]
    fn qualification_projection_v1_accepts_absent_false_and_null_authority_flags() {
        let base = serde_json::json!({
            "schema_version":"v1", "simulation_only":true,
            "experiments":[{"experiment_id":"legacy", "outcome":"QUALIFIED",
                            "identity_resolved":true, "simulation_only":true}]
        });
        for value in [None, Some(serde_json::json!(false)), Some(serde_json::Value::Null)] {
            let mut projection = base.clone();
            if let Some(value) = value {
                for flag in ["authorizes_live_trading", "mutates_oms_or_risk"] {
                    projection[flag] = value.clone();
                    projection["experiments"][0][flag] = value.clone();
                }
            }
            let view = parse_qualification_projection(&projection.to_string()).unwrap();
            assert_eq!(view.qualification_status, "QUALIFIED");
            assert_eq!(view.qualified_strategy_count, 1);
            assert!(!view.authorizes_live_trading && !view.mutates_oms_or_risk);
            assert!(!view.experiments[0].authorizes_live_trading);
            assert!(!view.experiments[0].mutates_oms_or_risk);
        }
    }

    #[test]
    fn qualification_projection_enforces_size_at_parser_and_file_boundaries() {
        let dir = test_dir("qualification-size-bound");
        let config = test_config(&dir);
        let mut projection = String::from(r#"{"schema_version":"v1","simulation_only":true}"#);
        projection.push_str(&" ".repeat(MAX_PROJECTION_BYTES as usize + 1 - projection.len()));
        fs::write(Path::new(&config.data_dir).join("qualification_status.json"), &projection).unwrap();
        let svc = ControlService::open(config).unwrap();
        assert_eq!(svc.qualification_status_view().state, "MALFORMED_SCHEMA");
        drop(svc);
        fs::remove_dir_all(&dir).unwrap();
        let error = parse_qualification_projection(&projection).unwrap_err();
        assert!(error.contains("size bound"));
    }

    #[test]
    fn qualification_authority_claim_stops_desktop_admission_paths() {
        struct CountingEvaluator {
            identity: StrategyIdentity,
            calls: usize,
        }
        impl PaperStrategyEvaluator for CountingEvaluator {
            fn identity(&self) -> &StrategyIdentity {
                &self.identity
            }

            fn evaluate(&mut self, _: &PaperObservation) -> PaperStrategyDecision {
                self.calls += 1;
                PaperStrategyDecision::Abstain(StrategyAbstentionReason::WarmupIncomplete)
            }
        }

        let identity = StrategyIdentity {
            strategy_id: "fixture-paper".into(), strategy_version: "1.0.0".into(),
            experiment_id: "fixture-experiment".into(), attempt_id: "fixture-attempt".into(),
            candidate_sha256: "a".repeat(64),
        };
        let dir = test_dir("qualification-authority");
        let config = test_config(&dir);
        let mut svc = ControlService::open(config).unwrap();
        let generation = start_fake_market_feed(&mut svc, "paper-feed", "TCS", 100);
        svc.supervisor_start(100, &|| true, true).unwrap();
        let mut projection = serde_json::json!({
            "schema_version":"v1", "simulation_only":true,
            "eligible_dataset_available":true, "independent_review_complete":true,
            "experiments":[{"experiment_id":identity.experiment_id, "attempt_id":identity.attempt_id,
                "strategy_identity":{"strategy_id":identity.strategy_id, "strategy_version":identity.strategy_version},
                "candidate_sha256":identity.candidate_sha256, "identity_resolved":true,
                "outcome":"QUALIFIED", "simulation_only":true}]
        });
        let publish = |projection: &serde_json::Value| {
            let content = projection.to_string();
            fs::write(dir.join("qualification_status.json"), &content).unwrap();
            let receipt = serde_json::json!({"status":"OK", "projection_sha256":sha256_hex(content.as_bytes())});
            fs::write(dir.join("qualification_projection_publication.json"), receipt.to_string()).unwrap();
        };
        publish(&projection);
        let mut evaluator = CountingEvaluator { identity: identity.clone(), calls: 0 };
        let control = svc.autonomous_paper_tick(100, 0, &|| true, "TCS", &mut [&mut evaluator]).unwrap();
        assert_eq!(control.evaluated_count, 1);
        assert_eq!(evaluator.calls, 1);

        projection["experiments"][0]["mutates_oms_or_risk"] = serde_json::json!(true);
        publish(&projection);
        let report = svc.autonomous_paper_tick(101, 0, &|| true, "TCS", &mut [&mut evaluator]).unwrap();
        assert_eq!(report.evaluated_count, 0);
        assert_eq!(evaluator.calls, 1);
        assert_eq!(report.tick_outcome.orders_submitted, 0);
        assert_eq!(report.abstentions, vec![(identity.strategy_id.clone(), StrategyAbstentionReason::UnqualifiedStrategy)]);
        let view = match svc.handle_command(ControlCommand::ReadQualificationStatus, 101).unwrap() {
            ControlResponse::QualificationStatus(view) => view,
            _ => panic!("expected qualification status"),
        };
        assert_eq!(view.state, "INVALID_EXPERIMENT");
        let signal = StrategySignal {
            identity,
            metadata: StrategySignalMetadata {
                signal_id: "fixture-signal".into(), classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.into(),
                generated_at_ms: 101, reduce_only: false, rationale: None, feed_generation: generation,
                market_generation: svc.market_generation(), tick_sequence: svc.scheduler_tick_sequence(),
            },
            symbol: "TCS".into(), side: Side::Buy, price: Price(10_000), qty: Qty(1),
        };
        assert!(supervisor::build_qualified_paper_intent(&view, &signal).is_err());
        assert!(svc.submit_qualified_strategy_signals(101, 0, &|| true, &[signal]).is_err());
        assert!(svc.oms.orders_sorted().is_empty());
        drop(svc);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn poll_snapshot_only_when_generation_changes_and_snapshots_are_immutable() {
        let dir = test_dir("poll");
        let now = current_timestamp_ms();
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        let snap1 = svc.account_snapshot(now);
        assert!(svc.poll_snapshot(snap1.generation, now).is_none());

        svc.handle_command(ControlCommand::PauseSimulation, now)
            .unwrap();
        let snap2 = svc
            .poll_snapshot(snap1.generation, now)
            .expect("generation advanced");
        assert_eq!(snap2.session_state, SessionStatus::Paused);
        // Earlier snapshot object is unchanged (immutable/coherent clone).
        assert_eq!(snap1.session_state, SessionStatus::Running);
        assert!(snap2.generation > snap1.generation);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn actor_handle_roundtrip_and_critical_event_delivery() {
        let dir = test_dir("actor");
        let config = test_config(&dir);
        let (handle, event_rx, join) = spawn_control_service(config).unwrap();

        match handle.call(ControlCommand::ReadAccountSnapshot).unwrap() {
            ControlResponse::Snapshot(s) => {
                assert_eq!(s.trading_classification, "SIMULATION_ONLY");
                assert!(s.cash_balance.is_some());
            }
            _ => panic!("expected Snapshot"),
        }
        match handle.call(ControlCommand::EngageEmergencyLock).unwrap() {
            ControlResponse::EmergencyLockEngaged(v) => {
                assert!(v.emergency_locked);
                assert!(v.snapshot.emergency_lock);
            }
            _ => panic!("expected EmergencyLockEngaged"),
        }
        let mut saw_critical = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match event_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ev) => {
                    if ev.kind == ControlEventKind::EmergencyLockEngaged && ev.critical {
                        saw_critical = true;
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
        assert!(
            saw_critical,
            "critical emergency event not delivered on event channel"
        );
        handle.shutdown();
        assert!(join.join().unwrap().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn money_formatting_canonical_and_unavailable() {
        assert_eq!(
            format_money_option_inr(&Some(Money(12_50_000_00))),
            "1250000.00"
        );
        assert_eq!(format_money_option_inr(&None), "Unavailable");
        assert_eq!(format_money_option_inr(&Some(Money(-5))), "-0.05");
    }

    // M04.2: reduce-only command surface is bounded and keeps the latch.
    #[test]
    fn reduce_only_command_is_bounded_and_keeps_lock() {
        let dir = test_dir("ro-cmd");
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now).unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now).unwrap();
        svc.handle_command(ControlCommand::EngageEmergencyLock, now).unwrap();
        let ControlResponse::ReduceOnlyExitSubmitted { order_id, snapshot } = svc
            .handle_command(
                ControlCommand::SubmitReduceOnlyExit {
                    idempotency_key: "ro-cmd-1".into(),
                    symbol: DEMO_SYMBOL.into(),
                    price: Price(2500_00),
                    qty: Qty(40),
                },
                now,
            )
            .unwrap()
        else {
            panic!("expected ReduceOnlyExitSubmitted");
        };
        assert!(order_id > 0);
        assert!(snapshot.emergency_lock);
        // 60 shares remain sellable after the 40-share exit reservation.
        assert_eq!(svc.order_manager().sellable_quantity(DEMO_SYMBOL), Qty(60));
        assert!(svc
            .handle_command(
                ControlCommand::SubmitReduceOnlyExit {
                    idempotency_key: "ro-cmd-2".into(),
                    symbol: DEMO_SYMBOL.into(),
                    price: Price(2500_00),
                    qty: Qty(61),
                },
                now,
            )
            .is_err());
        // Unknown inventory is rejected.
        assert!(svc
            .handle_command(
                ControlCommand::SubmitReduceOnlyExit {
                    idempotency_key: "ro-cmd-3".into(),
                    symbol: "TCS".into(),
                    price: Price(2500_00),
                    qty: Qty(1),
                },
                now,
            )
            .is_err());
        assert!(svc.emergency_locked());
        let _ = fs::remove_dir_all(&dir);
    }

    // M04.2: authorized unlock clears durably; unauthorized does not.
    #[test]
    fn unlock_command_requires_authorization_and_clears_durably() {
        let dir = test_dir("unlock-cmd");
        let config = test_config(&dir);
        let mut svc = ControlService::open(config.clone()).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now).unwrap();
        svc.handle_command(ControlCommand::EngageEmergencyLock, now).unwrap();
        assert!(svc
            .handle_command(
                ControlCommand::UnlockEmergency {
                    operator_authorized: false,
                    reason: "no auth".into(),
                },
                now,
            )
            .is_err());
        assert!(svc.account_snapshot(now).emergency_lock);
        let ControlResponse::EmergencyUnlocked { snapshot } = svc
            .handle_command(
                ControlCommand::UnlockEmergency {
                    operator_authorized: true,
                    reason: "operator reconciled".into(),
                },
                now,
            )
            .unwrap()
        else {
            panic!("expected EmergencyUnlocked");
        };
        assert!(!snapshot.emergency_lock);
        assert!(!check_emergency_lock(Path::new(&config.emergency_lock_path)).unwrap());
        drop(svc);
        // Restart does not resurrect the cleared latch.
        let reopened = ControlService::open(config.clone()).unwrap();
        assert!(!reopened.account_snapshot(now).emergency_lock);
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn failed_emergency_mirror_removal_restores_durable_latch() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = test_dir("unlock-mirror-busy");
        let config = test_config(&dir);
        let mut svc = ControlService::open(config.clone()).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::EngageEmergencyLock, now).unwrap();
        let mirror = fs::OpenOptions::new().read(true).share_mode(0)
            .open(&config.emergency_lock_path).unwrap();
        assert!(svc.handle_command(ControlCommand::UnlockEmergency {
            operator_authorized: true,
            reason: "fixture review complete".into(),
        }, now).is_err());
        assert!(svc.oms.risk_engine().is_emergency_locked());
        assert!(svc.oms.journal().unwrap().load_emergency_lock().unwrap());
        assert!(!svc.emergency_reconciled);
        drop(mirror);
        drop(svc);
        let reopened = ControlService::open(config).unwrap();
        assert!(reopened.emergency_locked());
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn revoked_epoch_after_unlock_commit_restores_durable_latch() {
        let dir = test_dir("unlock-revoked-after-commit");
        let config = test_config(&dir);
        let mut svc = ControlService::open(config.clone()).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::EngageEmergencyLock, now).unwrap();
        let checks = std::cell::Cell::new(0);
        let result = svc.unlock_emergency(true, "fixture review complete".into(), now, &|| {
            checks.set(checks.get() + 1);
            checks.get() == 1
        });
        assert!(matches!(result, Err(AppError::Auth(auth::AuthError::Failed))));
        assert!(svc.emergency_locked());
        assert!(svc.oms.journal().unwrap().load_emergency_lock().unwrap());
        assert!(check_emergency_lock(Path::new(&config.emergency_lock_path)).unwrap());
        drop(svc);
        let reopened = ControlService::open(config).unwrap();
        assert!(reopened.emergency_locked());
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    // M05.1: cancellation is routed through the OMS and releases the
    // remaining reservation durably; repeat cancellation is terminal.
    #[test]
    fn cancel_order_command_is_authoritative_and_releases_reservation() {
        let dir = test_dir("cancel-cmd");
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now).unwrap();
        // The demo establishes a validated mark binding for DEMO_SYMBOL.
        svc.handle_command(ControlCommand::RunDemoScenario, now).unwrap();
        let order_id = svc
            .oms
            .submit_order_validated(
                "cancel-active-1",
                DEMO_SYMBOL.to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(10),
                svc.oms.simulator_clock(),
                &svc.normalizer,
                &svc.mark_bindings,
                now,
            )
            .unwrap();
        let reserved_before = svc.account_snapshot(now).reserved_funds.unwrap();
        let ControlResponse::OrderCanceled { order_id: canceled, snapshot } = svc
            .handle_command(ControlCommand::CancelOrder { order_id }, now)
            .unwrap()
        else {
            panic!("expected OrderCanceled");
        };
        assert_eq!(canceled, order_id);
        assert!(snapshot.reserved_funds.unwrap() < reserved_before);
        let entry = svc
            .financial_history(50, now)
            .entries
            .into_iter()
            .find(|e| e.order_id == order_id)
            .unwrap();
        assert_eq!(entry.state, "Canceled");
        assert_eq!(entry.reserved_capital, Money::ZERO);
        // Repeat cancellation is rejected as terminal, never reported as success.
        assert!(matches!(
            svc.handle_command(ControlCommand::CancelOrder { order_id }, now),
            Err(AppError::Oms(oms::OmsError::TerminalOrder(id))) if id == order_id
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    // M05.1: unknown identities are rejected by the OMS, not the UI.
    #[test]
    fn cancel_order_command_rejects_unknown_order() {
        let dir = test_dir("cancel-unknown");
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        let now = current_timestamp_ms();
        assert!(matches!(
            svc.handle_command(ControlCommand::CancelOrder { order_id: 999_999 }, now),
            Err(AppError::Oms(oms::OmsError::OrderNotFound(999_999)))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    // M05.1: a filled order is terminal and cannot be canceled.
    #[test]
    fn cancel_order_command_rejects_terminal_order() {
        let dir = test_dir("cancel-terminal");
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now).unwrap();
        let ControlResponse::DemoScenario(demo) =
            svc.handle_command(ControlCommand::RunDemoScenario, now).unwrap()
        else {
            panic!("expected DemoScenario");
        };
        let filled = demo.valid_order_id.expect("demo valid order");
        assert!(matches!(
            svc.handle_command(ControlCommand::CancelOrder { order_id: filled }, now),
            Err(AppError::Oms(oms::OmsError::TerminalOrder(id))) if id == filled
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    // M05.1: cancelling a partially filled order preserves the fill and
    // releases only the remainder.
    #[test]
    fn cancel_order_command_partial_fill_preserves_fill() {
        let dir = test_dir("cancel-partial");
        let mut svc = ControlService::open(test_config(&dir)).unwrap();
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now).unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now).unwrap();
        let order_id = svc
            .oms
            .submit_order_validated(
                "cancel-partial-1",
                DEMO_SYMBOL.to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(10),
                svc.oms.simulator_clock(),
                &svc.normalizer,
                &svc.mark_bindings,
                now,
            )
            .unwrap();
        let fixture = FillFixture {
            order_id,
            symbol: DEMO_SYMBOL.to_string(),
            side: Side::Buy,
            price: Price(2500_00),
            qty: Qty(10),
            fill_ratio: 0.5,
            should_fill: true,
            should_reject: false,
        };
        svc.oms.tick_simulator(100_000_000, &[fixture]).unwrap();
        let partial = svc.oms.get_order(order_id).unwrap().clone();
        assert_eq!(partial.state, OrderState::PartiallyFilled);
        assert_eq!(partial.filled_qty, Qty(5));
        svc.handle_command(ControlCommand::CancelOrder { order_id }, now)
            .unwrap();
        let after = svc.oms.get_order(order_id).unwrap();
        assert_eq!(after.state, OrderState::Canceled);
        assert_eq!(after.filled_qty, Qty(5), "confirmed fill is preserved");
        assert_eq!(after.reserved_capital, Money::ZERO, "remainder released");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtual_capital_persists_across_control_service_reopen() {
        let dir = test_dir("vc-persist");
        let mut config = test_config(&dir);
        config.demo_capital = Money(120_005);
        let path = dir.join("tide-desktop.json");
        save_config(&config, &path).unwrap();
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.demo_capital, Money(120_005));
        let svc = ControlService::open(loaded.clone()).unwrap();
        let now = current_timestamp_ms();
        let snap = svc.account_snapshot(now);
        assert_eq!(snap.trading_classification, "SIMULATION_ONLY");
        assert_eq!(snap.cash_balance, Some(Money(120_005)));
        assert_eq!(snap.available_funds, Some(Money(120_005)));
        assert_eq!(snap.reserved_funds, Some(Money::ZERO));
        assert_eq!(snap.account_equity, Some(Money(120_005)));
        drop(svc);
        let reloaded = load_config(&path).unwrap();
        let svc = ControlService::open(reloaded).unwrap();
        let snap = svc.account_snapshot(now);
        assert_eq!(snap.cash_balance, Some(Money(120_005)));
        assert_eq!(snap.available_funds, Some(Money(120_005)));
        assert_eq!(snap.reserved_funds, Some(Money::ZERO));
        assert_eq!(snap.account_equity, Some(Money(120_005)));
        assert_eq!(snap.trading_classification, "SIMULATION_ONLY");
        drop(svc);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_and_negative_virtual_capital_rejected_fail_closed() {
        for capital in [Money(0), Money(-1), Money(-250_000_00)] {
            let dir = test_dir("vc-reject");
            let mut config = test_config(&dir);
            config.demo_capital = capital;
            let path = dir.join("config.json");
            save_config(&config, &path).unwrap();
            assert!(load_config(&path).is_err(), "capital {capital:?} must be rejected");
            assert!(ControlService::open(config.clone()).is_err(), "capital {capital:?} must fail closed");
            let journal = Path::new(&config.journal_path).with_extension("sqlite");
            assert!(!journal.exists(), "no journal may be created for rejected capital");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn virtual_capital_parser_rejects_signs_trailing_dot_and_overflow() {
        assert_eq!(parse_virtual_capital("1200.05").unwrap(), Money(120_005));
        assert_eq!(parse_virtual_capital("1.2").unwrap(), Money(120));
        assert_eq!(parse_virtual_capital("0.01").unwrap(), Money(1));
        assert_eq!(parse_virtual_capital("92233720368547758.07").unwrap(), Money(i64::MAX));
        for bad in ["", " ", " 100.00", "100.00 ", "0", "-1", "-100", "+0", "+100", "1.", ".1", "1e3", "1.001", "1,000", "abc", "92233720368547758.08", "9223372036854775808"] {
            assert!(parse_virtual_capital(bad).is_err(), "expected Err for {bad:?}");
        }
    }

    #[test]
    fn legacy_5000600_oracle_remains_untouched() {
        assert_eq!(validate_virtual_capital(Money(5_000_600), false).unwrap(), Money(5_000_600));
        let dir = test_dir("vc-oracle");
        let mut config = test_config(&dir);
        config.demo_capital = Money(5_000_600);
        let path = dir.join("tide-desktop.json");
        save_config(&config, &path).unwrap();
        let svc = ControlService::open(load_config(&path).unwrap()).unwrap();
        let now = current_timestamp_ms();
        assert_eq!(svc.account_snapshot(now).cash_balance, Some(Money(5_000_600)));
        assert_eq!(svc.account_snapshot(now).account_equity, Some(Money(5_000_600)));
        drop(svc);
        let reloaded = load_config(&path).unwrap();
        let svc = ControlService::open(reloaded).unwrap();
        assert_eq!(svc.account_snapshot(now).cash_balance, Some(Money(5_000_600)));
        drop(svc);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pt15_account_snapshot_gross_pnl_and_unavailable_on_missing_mark() {
        let dir = test_dir("pt15-pnl");
        let config = test_config(&dir);
        let mut svc = ControlService::open(config).unwrap();
        let now = current_timestamp_ms();
        // Flat account: equity == starting_capital, fees == 0 -> gross == net == 0.
        let flat = svc.account_snapshot(now);
        assert_eq!(flat.realized_pnl, Some(Money::ZERO));
        assert_eq!(flat.unrealized_pnl, Some(Money::ZERO));
        assert_eq!(flat.fees, Some(Money::ZERO));
        assert_eq!(flat.net_pnl, Some(Money::ZERO));
        assert_eq!(flat.gross_pnl, Some(Money::ZERO));

        // Execute demo scenario (opens position with fees and marks).
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap();
        let marked = svc.account_snapshot(now);
        let net = marked.net_pnl.expect("demo mark should yield Some(net_pnl)");
        let fees = marked.fees.expect("demo scenario should yield Some(fees)");
        assert_eq!(marked.gross_pnl, net.checked_add(fees));

        // Far-future timestamp makes the mark stale -> unrealized, net, and gross must be None.
        let stale = svc.account_snapshot(now.saturating_add(3_600_000));
        assert_eq!(stale.unrealized_pnl, None);
        assert_eq!(stale.net_pnl, None);
        assert_eq!(stale.gross_pnl, None);
        drop(svc);
        let _ = fs::remove_dir_all(&dir);
    }
}
