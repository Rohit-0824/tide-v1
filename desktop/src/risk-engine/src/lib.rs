#![forbid(unsafe_code)]

use core_types::{average_price, simulated_fee_for_qty, Money, Price, Qty, CoreTypeError, CoreTypeResult};
use core_types::fees::FeePolicyVersion;
use thiserror::Error;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectionReason {
    ExceedsMaxCapital { current: Money, order: Money, max: Money },
    ExceedsMaxOrderSize { order: Money, max: Money },
    ExceedsMaxExposure { current: Money, order: Money, max: Money },
    InsufficientFunds { required: Money, available: Money },
    InsufficientHoldings { required: Qty, available: Qty },
    FeeModelUnverified,
    ExceedsDailyLossLimit { current_loss: Money, limit: Money },
    ExceedsMaxDrawdown { current_drawdown: Money, limit: Money },
    StaleMarketData { age_ms: u64, threshold_ms: u64 },
    DuplicateOrder { key: String },
    EmergencyLock,
    InvalidSession { session_id: u128 },
    OrderRateLimitExceeded { current_ops: u32, max_ops: u32 },
    InvalidMarketData { detail: String },
    LiveTradingDisabled,
    UnknownOrderStatus,
}

impl fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RejectionReason::ExceedsMaxCapital { current, order, max } => {
                write!(f, "ExceedsMaxCapital: current={}, order={}, max={}", current.0, order.0, max.0)
            }
            RejectionReason::ExceedsMaxOrderSize { order, max } => {
                write!(f, "ExceedsMaxOrderSize: order={}, max={}", order.0, max.0)
            }
            RejectionReason::ExceedsMaxExposure { current, order, max } => {
                write!(f, "ExceedsMaxExposure: current={}, order={}, max={}", current.0, order.0, max.0)
            }
            RejectionReason::InsufficientFunds { required, available } => {
                write!(f, "InsufficientFunds: required={}, available={}", required.0, available.0)
            }
            RejectionReason::InsufficientHoldings { required, available } => {
                write!(f, "InsufficientHoldings: required={}, available={}", required.0, available.0)
            }
            RejectionReason::FeeModelUnverified => write!(f, "FeeModelUnverified"),
            RejectionReason::ExceedsDailyLossLimit { current_loss, limit } => {
                write!(f, "ExceedsDailyLossLimit: current_loss={}, limit={}", current_loss.0, limit.0)
            }
            RejectionReason::ExceedsMaxDrawdown { current_drawdown, limit } => {
                write!(f, "ExceedsMaxDrawdown: current_drawdown={}, limit={}", current_drawdown.0, limit.0)
            }
            RejectionReason::StaleMarketData { age_ms, threshold_ms } => {
                write!(f, "StaleMarketData: age_ms={}, threshold_ms={}", age_ms, threshold_ms)
            }
            RejectionReason::DuplicateOrder { key } => {
                write!(f, "DuplicateOrder: key={}", key)
            }
            RejectionReason::EmergencyLock => write!(f, "EmergencyLock"),
            RejectionReason::InvalidSession { session_id } => {
                write!(f, "InvalidSession: session_id={}", session_id)
            }
            RejectionReason::OrderRateLimitExceeded { current_ops, max_ops } => {
                write!(f, "OrderRateLimitExceeded: current_ops={}, max_ops={}", current_ops, max_ops)
            }
            RejectionReason::InvalidMarketData { detail } => {
                write!(f, "InvalidMarketData: {}", detail)
            }
            RejectionReason::LiveTradingDisabled => write!(f, "LiveTradingDisabled"),
            RejectionReason::UnknownOrderStatus => write!(f, "UnknownOrderStatus"),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq, Clone, Serialize, Deserialize)]
pub enum RiskError {
    #[error("order rejected: {reason}")]
    Rejected { reason: RejectionReason },
    #[error("configuration error: {0}")]
    ConfigError(String),
    #[error("arithmetic overflow")]
    Overflow,
    #[error("invalid session: {0}")]
    InvalidSession(String),
    #[error("emergency lock engaged")]
    EmergencyLock,
    #[error("stale market data: quote age {age_ms}ms exceeds threshold {threshold_ms}ms")]
    StaleMarketData { age_ms: u64, threshold_ms: u64 },
    #[error("duplicate order: idempotency key {0} already processed")]
    DuplicateOrder(String),
    #[error("order rate limit exceeded: {current_ops} ops/sec > {max_ops} ops/sec")]
    OrderRateLimitExceeded { current_ops: u32, max_ops: u32 },
    #[error("invalid market data: {0}")]
    InvalidMarketData(String),
    #[error("insufficient available funds: required {required}, available {available}")]
    InsufficientFunds { required: Money, available: Money },
    #[error("exceeds maximum capital: {current} + {order} > {max}")]
    ExceedsMaxCapital { current: Money, order: Money, max: Money },
    #[error("exceeds maximum order size: {order} > {max}")]
    ExceedsMaxOrderSize { order: Money, max: Money },
    #[error("exceeds maximum position exposure: {current} + {order} > {max}")]
    ExceedsMaxExposure { current: Money, order: Money, max: Money },
    #[error("exceeds daily loss limit: {current_loss} > {limit}")]
    ExceedsDailyLossLimit { current_loss: Money, limit: Money },
    #[error("exceeds maximum drawdown: {current_drawdown} > {limit}")]
    ExceedsMaxDrawdown { current_drawdown: Money, limit: Money },
    #[error("live trading disabled")]
    LiveTradingDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskDecision {
    Approved,
    Rejected { reason: RejectionReason },
}

impl RiskDecision {
    pub fn is_approved(&self) -> bool {
        matches!(self, RiskDecision::Approved)
    }

    pub fn rejection_reason(&self) -> Option<RejectionReason> {
        match self {
            RiskDecision::Rejected { reason } => Some(reason.clone()),
            RiskDecision::Approved => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskConfig {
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
    pub session_id: u128,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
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
            session_id: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketDataSnapshot {
    pub instrument_id: String,
    pub bid: Price,
    pub ask: Price,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MarkSnapshot {
    pub instrument_id: String,
    pub price: Price,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ValidatedMtmEvidence {
    Complete { equity: Money },
    Unknown { has_stale: bool },
}

/// Fee-inclusive exposure reserved by the OMS for unfilled buys.
#[derive(Debug, Clone, Copy)]
pub struct PendingBuyExposure {
    pub for_instrument: Money,
    pub total: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MtmObservation {
    /// Complete validated MTM observation.
    /// `peak` is the monotonic peak after ratcheting with `equity`
    /// (peak semantics unchanged: `peak = max(previous_peak, equity)`).
    /// `drawdown` is `peak - equity` after ratcheting; `None` means the
    /// subtraction overflowed (fail-closed unknown, treated as a breach).
    /// `breaker_tripped` is true only when this observation newly engaged
    /// the emergency lock because `drawdown > max_mtm_drawdown` (or overflow).
    Complete {
        equity: Money,
        peak: Money,
        drawdown: Option<Money>,
        breaker_tripped: bool,
    },
    /// No complete valuation. Never ratchets the peak and never trips the
    /// breaker, so risk-reducing (SELL) admission remains available.
    Unknown { has_stale: bool },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderIntent {
    pub idempotency_key: String,
    pub instrument_id: String,
    pub side: OrderSide,
    pub quantity: Qty,
    pub price: Price,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderSide {
    Buy,
    Sell,
}

/// Authoritative trading-session status supplied by the application's
/// market-session service. The risk engine does not know exchange
/// holidays, halts or auction rules; it can only fail closed on missing
/// or closed evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Open,
    Closed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    pub instrument_id: String,
    pub quantity: Qty,
    pub avg_price: Price,
    pub cost_basis: Money,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionState {
    pub session_id: u128,
    pub starting_capital: Money,
    pub cash_balance: Money,
    pub reserved_capital: Money,
    pub realized_pnl: Money,
    pub cumulative_fees: Money,
    pub max_peak_equity: Money,
    pub max_cost_basis_equity: Money,
    pub current_capital: Money,
    pub daily_pnl: Money,
    pub max_peak_capital: Money,
    pub positions: HashMap<String, Position>,
    pub processed_idempotency_keys: HashMap<String, RiskDecision>,
    pub order_timestamps: Vec<u64>,
    pub emergency_locked: bool,
    pub last_update_ms: u64,
}

impl SessionState {
    pub fn available_funds(&self) -> Option<Money> {
        self.cash_balance.checked_sub(self.reserved_capital)
    }

    pub fn equity_at_cost_basis(&self) -> Option<Money> {
        let positions_cost: i128 = self.positions.values().map(|p| p.cost_basis.0 as i128).sum();
        let equity = self.cash_balance.0 as i128 + positions_cost;
        if equity > i64::MAX as i128 || equity < i64::MIN as i128 { None } else { Some(Money(equity as i64)) }
    }
}

/// Bounded one-second order-rate window.
///
/// Arrival order is preserved so the retained contents always equal the
/// historical `Vec::retain(|&ts| ts >= cutoff)` oracle. While timestamps are
/// non-decreasing the expired entries are exactly a front prefix, so pruning
/// is an amortized O(1) `pop_front`; any out-of-order push clears that fast
/// path and pruning falls back to an exact retain-equivalent scan. Future
/// timestamps (e.g. `u64::MAX`) are never evicted by a lower `now_ms` because
/// eviction is strictly `ts < cutoff` with `cutoff = now_ms.saturating_sub(1_000)`.
#[derive(Debug)]
struct OrderRateWindow {
    timestamps: VecDeque<u64>,
    non_decreasing: bool,
}

impl OrderRateWindow {
    fn new() -> Self {
        Self {
            timestamps: VecDeque::new(),
            non_decreasing: true,
        }
    }

    fn push(&mut self, ts: u64) {
        if let Some(&last) = self.timestamps.back() {
            if ts < last {
                self.non_decreasing = false;
            }
        }
        self.timestamps.push_back(ts);
    }

    /// Mutating oracle-equivalent check: drops every entry `< cutoff` and
    /// returns the number of retained entries. `cutoff` is
    /// `now_ms.saturating_sub(1_000)`, computed by the caller.
    fn retain_recent_and_count(&mut self, cutoff: u64) -> u32 {
        if self.non_decreasing {
            while matches!(self.timestamps.front(), Some(&ts) if ts < cutoff) {
                self.timestamps.pop_front();
            }
        } else {
            // Exact fallback for out-of-order windows: same predicate and
            // relative order as the retain oracle.
            self.timestamps.retain(|&ts| ts >= cutoff);
            self.non_decreasing = Self::is_non_decreasing(&self.timestamps);
        }
        self.len() as u32
    }

    /// Read-only equivalent of `retain_recent_and_count`: identical count,
    /// zero mutation (`&self`).
    fn recent_count(&self, cutoff: u64) -> u32 {
        if self.non_decreasing {
            let expired = self
                .timestamps
                .iter()
                .take_while(|&&ts| ts < cutoff)
                .count();
            (self.len() - expired) as u32
        } else {
            self.timestamps.iter().filter(|&&ts| ts >= cutoff).count() as u32
        }
    }

    fn is_non_decreasing(timestamps: &VecDeque<u64>) -> bool {
        timestamps
            .iter()
            .zip(timestamps.iter().skip(1))
            .all(|(a, b)| a <= b)
    }

    fn len(&self) -> usize {
        self.timestamps.len()
    }

    fn as_vec(&self) -> Vec<u64> {
        self.timestamps.iter().copied().collect()
    }
}

/// Authoritative mutable session state guarded by `RiskEngine::state`.
///
/// The public `SessionState` returned by `get_session_state` is a snapshot:
/// it keeps `order_timestamps: Vec<u64>` so the public field type and JSON
/// array shape stay identical, while this inner state owns the bounded
/// `OrderRateWindow` shared by every admission path.
#[derive(Debug)]
struct SessionStateInner {
    session_id: u128,
    starting_capital: Money,
    cash_balance: Money,
    reserved_capital: Money,
    realized_pnl: Money,
    cumulative_fees: Money,
    max_peak_equity: Money,
    max_cost_basis_equity: Money,
    current_capital: Money,
    daily_pnl: Money,
    max_peak_capital: Money,
    positions: HashMap<String, Position>,
    processed_idempotency_keys: HashMap<String, RiskDecision>,
    order_timestamps: OrderRateWindow,
    emergency_locked: bool,
    last_update_ms: u64,
}

impl SessionStateInner {
    fn new(config: &RiskConfig) -> Self {
        Self::with_starting_capital(config, config.max_capital)
    }

    fn with_starting_capital(config: &RiskConfig, starting_capital: Money) -> Self {
        let now = current_timestamp_ms();
        Self {
            session_id: config.session_id,
            starting_capital,
            cash_balance: starting_capital,
            reserved_capital: Money::ZERO,
            realized_pnl: Money::ZERO,
            cumulative_fees: Money::ZERO,
            max_peak_equity: starting_capital,
            max_cost_basis_equity: starting_capital,
            current_capital: starting_capital,
            daily_pnl: Money::ZERO,
            max_peak_capital: starting_capital,
            positions: HashMap::new(),
            processed_idempotency_keys: HashMap::new(),
            order_timestamps: OrderRateWindow::new(),
            emergency_locked: false,
            last_update_ms: now,
        }
    }

    fn sync_mirrors(&mut self) {
        self.current_capital = self.cash_balance;
        self.max_peak_capital = self.max_cost_basis_equity;
    }

    fn available_funds(&self) -> Option<Money> {
        self.cash_balance.checked_sub(self.reserved_capital)
    }

    fn equity_at_cost_basis(&self) -> Option<Money> {
        let positions_cost: i128 = self.positions.values().map(|p| p.cost_basis.0 as i128).sum();
        let equity = self.cash_balance.0 as i128 + positions_cost;
        if equity > i64::MAX as i128 || equity < i64::MIN as i128 { None } else { Some(Money(equity as i64)) }
    }

    fn snapshot(&self) -> SessionState {
        SessionState {
            session_id: self.session_id,
            starting_capital: self.starting_capital,
            cash_balance: self.cash_balance,
            reserved_capital: self.reserved_capital,
            realized_pnl: self.realized_pnl,
            cumulative_fees: self.cumulative_fees,
            max_peak_equity: self.max_peak_equity,
            max_cost_basis_equity: self.max_cost_basis_equity,
            current_capital: self.current_capital,
            daily_pnl: self.daily_pnl,
            max_peak_capital: self.max_peak_capital,
            positions: self.positions.clone(),
            processed_idempotency_keys: self.processed_idempotency_keys.clone(),
            order_timestamps: self.order_timestamps.as_vec(),
            emergency_locked: self.emergency_locked,
            last_update_ms: self.last_update_ms,
        }
    }
}

fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis() as u64
}

fn checked_money_add(a: Money, b: Money) -> Option<Money> {
    a.checked_add(b)
}

fn checked_money_sub(a: Money, b: Money) -> Option<Money> {
    a.checked_sub(b)
}

/// Negation that never panics: `i64::MIN` maps to `i64::MAX`, which is
/// fail-closed for loss comparisons and rejection reporting.
fn negate_or_max(v: i64) -> i64 {
    v.checked_neg().unwrap_or(i64::MAX)
}

fn order_value(price: Price, quantity: Qty) -> Option<Money> {
    let val = (price.0 as i128).checked_mul(quantity.0 as i128)?;
    if val > i64::MAX as i128 || val < i64::MIN as i128 {
        return None;
    }
    Some(Money(val as i64))
}

fn generate_session_id() -> u128 {
    let now = current_timestamp_ms() as u128;
    let pid = std::process::id() as u128;
    let counter = SESSION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u128;
    (now << 64) | (pid << 32) | counter
}

use std::sync::atomic::AtomicU64;
static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Bit carried in `RiskEngine::session_gate` when the session gate is required.
const SESSION_GATE_REQUIRED: u8 = 0x80;

pub struct RiskEngine {
    config: RiskConfig,
    policy_version: RiskPolicyVersion,
    state: Arc<RwLock<SessionStateInner>>,
    /// Encoded session gate: low bits = SessionStatus, high bit = required.
    /// One atomic so required/status can never be read half-updated.
    session_gate: AtomicU8,
}

impl RiskEngine {
    pub fn new(config: RiskConfig) -> CoreTypeResult<Self> {
        if config.max_capital.0 <= 0 {
            return Err(CoreTypeError::Overflow);
        }
        if config.max_order_size.0 <= 0 {
            return Err(CoreTypeError::Overflow);
        }
        if config.max_position_exposure.0 <= 0 {
            return Err(CoreTypeError::Overflow);
        }
        if config.max_order_rate_per_sec == 0 {
            return Err(CoreTypeError::Overflow);
        }
        if config.session_id == 0 {
            return Err(CoreTypeError::Overflow);
        }
        let policy_version = RiskPolicyVersion::default_simulation();
        if policy_version.validate().is_err() {
            return Err(CoreTypeError::Overflow);
        }

        let state = SessionStateInner::new(&config);
        Ok(Self {
            config,
            policy_version,
            state: Arc::new(RwLock::new(state)),
            session_gate: AtomicU8::new(SessionStatus::Unknown as u8),
        })
    }

    pub fn policy_version(&self) -> &RiskPolicyVersion {
        &self.policy_version
    }

    pub fn compliance_gate_report(
        &self,
        data_fresh: bool,
        exposure_ok: bool,
        loss_and_dd_ok: bool,
        rate_and_idem_ok: bool,
    ) -> ComplianceGateReport {
        let emergency_locked = self.state.read().unwrap().emergency_locked;
        let session_valid = self.session_rejection(OrderSide::Buy).is_none();
        evaluate_compliance_gates(
            &self.policy_version,
            emergency_locked,
            session_valid,
            data_fresh,
            exposure_ok,
            loss_and_dd_ok,
            rate_and_idem_ok,
        )
    }

    pub fn new_with_starting_capital(config: RiskConfig, starting_capital: Money) -> CoreTypeResult<Self> {
        if starting_capital.0 <= 0 {
            return Err(CoreTypeError::Overflow);
        }
        let engine = Self::new(config.clone())?;
        let mut state = engine.state.write().unwrap();
        *state = SessionStateInner::with_starting_capital(&config, starting_capital);
        drop(state);
        Ok(engine)
    }

    pub fn available_funds(&self) -> Option<Money> {
        self.state.read().unwrap().available_funds()
    }

    pub fn cash_balance(&self) -> Money {
        self.state.read().unwrap().cash_balance
    }

    pub fn reserve_funds(&self, amount: Money) -> Result<(), RiskError> {
        let mut state = self.state.write().unwrap();
        if amount.0 < 0 {
            return Err(RiskError::InsufficientFunds { required: amount, available: Money::ZERO });
        }
        let available = state.available_funds().unwrap_or(Money::ZERO);
        if amount.0 > available.0 {
            return Err(RiskError::InsufficientFunds { required: amount, available });
        }
        state.reserved_capital = checked_money_add(state.reserved_capital, amount).ok_or(RiskError::Overflow)?;
        state.last_update_ms = current_timestamp_ms();
        Ok(())
    }

    pub fn release_reservation(&self, amount: Money) -> Result<(), RiskError> {
        let mut state = self.state.write().unwrap();
        // Validate before mutating: a failed release must not corrupt the mirror.
        let released = checked_money_sub(state.reserved_capital, amount).ok_or(RiskError::Overflow)?;
        if released.0 < 0 { return Err(RiskError::Overflow); }
        state.reserved_capital = released;
        state.last_update_ms = current_timestamp_ms();
        Ok(())
    }

    pub fn apply_ledger_fill(&self, instrument_id: &str, fee: Money, cash_delta: Money, realized_delta: Money, position: Option<Position>) -> Result<(), RiskError> {
        let mut state = self.state.write().unwrap();
        state.cash_balance = checked_money_add(state.cash_balance, cash_delta).ok_or(RiskError::Overflow)?;
        state.cumulative_fees = checked_money_add(state.cumulative_fees, fee).ok_or(RiskError::Overflow)?;
        state.realized_pnl = checked_money_add(state.realized_pnl, realized_delta).ok_or(RiskError::Overflow)?;
        state.daily_pnl = checked_money_add(state.daily_pnl, realized_delta).ok_or(RiskError::Overflow)?;
        match position {
            Some(p) if p.quantity.0 > 0 => { state.positions.insert(instrument_id.to_string(), p); }
            _ => { state.positions.remove(instrument_id); }
        }
        if let Some(equity) = state.equity_at_cost_basis() {
            state.max_cost_basis_equity = state.max_cost_basis_equity.max(equity);
        }
        state.sync_mirrors();
        state.last_update_ms = current_timestamp_ms();
        Ok(())
    }

    /// Restore persisted financial state after recovery.
    ///
    /// Every safety-critical invariant is validated before anything is
    /// replaced: reservations within cash, non-negative and non-zero
    /// position quantities, non-negative cost basis, positive average
    /// prices, matching instrument keys, aggregate cost/equity
    /// representable in i64, and cost-basis peak not below current
    /// equity. The emergency lock is only ever ratcheted on: a restore can
    /// never clear it. A rejected restore leaves the current state
    /// unchanged. Negative realized/daily P&L is legitimate and accepted.
    pub fn restore_state(&self, cash_balance: Money, reserved_capital: Money, realized_pnl: Money, daily_pnl: Money, cumulative_fees: Money, positions: HashMap<String, Position>, emergency_locked: bool, max_peak_equity: Money, max_cost_basis_equity: Money, processed_idempotency_keys: HashMap<String, RiskDecision>) -> Result<(), RiskError> {
        let mut state = self.state.write().unwrap();
        if reserved_capital.0 < 0 || reserved_capital.0 > cash_balance.0 {
            return Err(RiskError::ConfigError("reserved funds exceed cash balance on restore".to_string()));
        }
        let mut aggregate_cost: i128 = 0;
        for (key, p) in &positions {
            if p.instrument_id != *key {
                return Err(RiskError::ConfigError(format!("restored position key {key} does not match instrument_id {}", p.instrument_id)));
            }
            if p.quantity.0 < 0 {
                return Err(RiskError::ConfigError(format!("restored position {key} has negative quantity")));
            }
            if p.quantity.0 == 0 {
                return Err(RiskError::ConfigError(format!("restored position {key} has zero quantity")));
            }
            if p.cost_basis.0 < 0 {
                return Err(RiskError::ConfigError(format!("restored position {key} has negative cost basis")));
            }
            if p.avg_price.0 <= 0 {
                return Err(RiskError::ConfigError(format!("restored position {key} has non-positive average price")));
            }
            aggregate_cost += p.cost_basis.0 as i128;
        }
        let equity_in = cash_balance.0 as i128 + aggregate_cost;
        if equity_in > i64::MAX as i128 || equity_in < i64::MIN as i128 {
            return Err(RiskError::ConfigError("restored aggregate exposure overflows i64".to_string()));
        }
        if max_cost_basis_equity.0 < equity_in as i64 {
            return Err(RiskError::ConfigError("restored cost-basis peak is below current equity".to_string()));
        }
        state.cash_balance = cash_balance;
        state.reserved_capital = reserved_capital;
        state.realized_pnl = realized_pnl;
        state.daily_pnl = daily_pnl;
        state.cumulative_fees = cumulative_fees;
        state.positions = positions;
        state.emergency_locked = state.emergency_locked || emergency_locked;
        if max_peak_equity.0 > state.max_peak_equity.0 {
            state.max_peak_equity = max_peak_equity;
        }
        state.max_cost_basis_equity = state.max_cost_basis_equity.max(max_cost_basis_equity);
        state.processed_idempotency_keys = processed_idempotency_keys;
        state.sync_mirrors();
        state.last_update_ms = current_timestamp_ms();
        Ok(())
    }

    pub fn config(&self) -> &RiskConfig {
        &self.config
    }

    /// Opt-in authoritative session gate. When required, risk-increasing
    /// (BUY) admission is rejected unless the status is `Open`.
    /// The application's market-session service owns the status; this
    /// engine does not know exchange holidays, halts or auction rules,
    /// and provider-specific instrument/venue/expiry checks remain a
    /// future integration requirement.
    pub fn set_session_gate(&self, required: bool, status: SessionStatus) {
        let bits = (status as u8) | if required { SESSION_GATE_REQUIRED } else { 0 };
        self.session_gate.store(bits, Ordering::Relaxed);
    }

    pub fn session_gate(&self) -> (bool, SessionStatus) {
        let bits = self.session_gate.load(Ordering::Relaxed);
        let required = bits & SESSION_GATE_REQUIRED != 0;
        let status = match bits & !SESSION_GATE_REQUIRED {
            0 => SessionStatus::Open,
            1 => SessionStatus::Closed,
            _ => SessionStatus::Unknown,
        };
        (required, status)
    }

    fn session_rejection(&self, side: OrderSide) -> Option<RejectionReason> {
        if side != OrderSide::Buy {
            return None;
        }
        let (required, status) = self.session_gate();
        if required && status != SessionStatus::Open {
            Some(RejectionReason::InvalidSession {
                session_id: self.config.session_id,
            })
        } else {
            None
        }
    }

    /// Shared order-rate window used by every admission path, so
    /// alternating methods cannot bypass the limit.
    fn rate_limit_reason(&self, state: &mut SessionStateInner, now_ms: u64) -> Option<RejectionReason> {
        let cutoff = now_ms.saturating_sub(1_000);
        let recent = state.order_timestamps.retain_recent_and_count(cutoff);
        self.rate_limit_reason_from_count(recent)
    }

    fn rate_limit_reason_readonly(&self, state: &SessionStateInner, now_ms: u64) -> Option<RejectionReason> {
        let cutoff = now_ms.saturating_sub(1_000);
        let recent = state.order_timestamps.recent_count(cutoff);
        self.rate_limit_reason_from_count(recent)
    }

    fn rate_limit_reason_from_count(&self, recent: u32) -> Option<RejectionReason> {
        if recent >= self.config.max_order_rate_per_sec {
            Some(RejectionReason::OrderRateLimitExceeded {
                current_ops: recent,
                max_ops: self.config.max_order_rate_per_sec,
            })
        } else {
            None
        }
    }

    fn cache_decision_if_unmanaged(
        state: &mut SessionStateInner,
        cache_allowed: bool,
        key: &str,
        decision: &RiskDecision,
    ) {
        if cache_allowed {
            state
                .processed_idempotency_keys
                .insert(key.to_string(), decision.clone());
        }
    }

    pub fn evaluate_order(
        &self,
        intent: &OrderIntent,
        market_data: Option<&MarketDataSnapshot>,
    ) -> RiskDecision {
        let mut state = self.state.write().unwrap();

        if state.emergency_locked {
            return RiskDecision::Rejected {
                reason: RejectionReason::EmergencyLock,
            };
        }

        if intent.idempotency_key.is_empty() {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "empty idempotency key".to_string() },
            };
        }

        if let Some(existing) = state.processed_idempotency_keys.get(&intent.idempotency_key) {
            return existing.clone();
        }

        if self.config.live_trading_enabled {
            return RiskDecision::Rejected {
                reason: RejectionReason::LiveTradingDisabled,
            };
        }

        // Transient evidence: deliberately not cached, so an opened session
        // can be re-evaluated under the same idempotency key.
        if let Some(reason) = self.session_rejection(intent.side) {
            return RiskDecision::Rejected { reason };
        }

        if intent.quantity.0 <= 0 || intent.price.0 <= 0 {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "non-positive quantity or price".to_string() },
            };
        }

        let order_val = match order_value(intent.price, intent.quantity) {
            Some(v) => v,
            None => {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "order value overflow".to_string() },
                };
            }
        };

        if order_val.0 > self.config.max_order_size.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxOrderSize { order: order_val, max: self.config.max_order_size },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        if let Some(md) = market_data {
            if md.instrument_id != intent.instrument_id {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "instrument mismatch".to_string() },
                };
            }
            let now = current_timestamp_ms();
            let age = now.saturating_sub(md.timestamp_ms);
            if age > self.config.stale_data_threshold_ms {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::StaleMarketData { age_ms: age, threshold_ms: self.config.stale_data_threshold_ms },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
            if md.bid.0 <= 0 || md.ask.0 <= 0 || md.ask.0 < md.bid.0 {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "invalid bid/ask".to_string() },
                };
            }
        } else {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "missing market data".to_string() },
            };
        }

        let now_ms = current_timestamp_ms();
        if let Some(reason) = self.rate_limit_reason(&mut state, now_ms) {
            let decision = RiskDecision::Rejected { reason };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        if intent.side == OrderSide::Sell {
            let available_qty = state.positions.get(&intent.instrument_id).map(|p| p.quantity).unwrap_or(Qty::ZERO);
            if intent.quantity.0 > available_qty.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientHoldings { required: intent.quantity, available: available_qty },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        } else {
            let fee = match simulated_fee_for_qty(intent.quantity) {
                Some(f) => f,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "fee overflow".to_string() },
                    };
                }
            };
            let required = match checked_money_add(order_val, fee) {
                Some(v) => v,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::InsufficientFunds { required: order_val, available: state.available_funds().unwrap_or(Money::ZERO) },
                    };
                }
            };
            let available = state.available_funds().unwrap_or(Money::ZERO);
            if required.0 > available.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientFunds { required, available },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }

            let position = state.positions.get(&intent.instrument_id);
            let current_exposure = position.map(|p| p.cost_basis).unwrap_or(Money::ZERO);
            let new_exposure = match checked_money_add(current_exposure, order_val) {
                Some(v) => v,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::ExceedsMaxExposure { current: current_exposure, order: order_val, max: self.config.max_position_exposure },
                    };
                }
            };

            if new_exposure.0 > self.config.max_position_exposure.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxExposure { current: current_exposure, order: order_val, max: self.config.max_position_exposure },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        }

        if state.daily_pnl.0 < negate_or_max(self.config.max_daily_loss.0) {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsDailyLossLimit { current_loss: Money(negate_or_max(state.daily_pnl.0)), limit: self.config.max_daily_loss },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        let equity_now = match state.equity_at_cost_basis() {
            Some(e) => e,
            None => {
                if intent.side == OrderSide::Buy {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "cost equity unavailable; risk-increasing action blocked".to_string() },
                    };
                    state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                    return decision;
                }
                state.cash_balance
            }
        };
        let drawdown = match checked_money_sub(state.max_cost_basis_equity, equity_now) {
            Some(d) => d,
            None => {
                if intent.side == OrderSide::Buy {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "cost drawdown overflow; risk-increasing action blocked".to_string() },
                    };
                    state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                    return decision;
                }
                Money::ZERO
            }
        };
        if drawdown.0 > self.config.max_drawdown.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxDrawdown { current_drawdown: drawdown, limit: self.config.max_drawdown },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        if intent.side == OrderSide::Buy {
            let total_exposure: i128 = state.positions.values().map(|p| p.cost_basis.0 as i128).sum();
            let new_total = total_exposure + order_val.0 as i128;
            if new_total > self.config.max_capital.0 as i128 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxCapital { current: Money(total_exposure as i64), order: order_val, max: self.config.max_capital },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        }

        let decision = RiskDecision::Approved;
        state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
        state.order_timestamps.push(now_ms);
        decision
    }

    /// Evaluate order with mark-to-market drawdown protection.
    /// 
    /// Uses provided marks to compute MTM equity and check MTM drawdown limit.
    /// Missing or stale marks for any held position will cause rejection of 
    /// risk-increasing actions (BUY orders). This prevents treating unknown
    /// valuations as zero exposure.
    pub fn evaluate_order_with_mtm(
        &self,
        intent: &OrderIntent,
        market_data: Option<&MarketDataSnapshot>,
        marks: &[MarkSnapshot],
    ) -> RiskDecision {
        let mut state = self.state.write().unwrap();

        if state.emergency_locked {
            return RiskDecision::Rejected {
                reason: RejectionReason::EmergencyLock,
            };
        }

        if intent.idempotency_key.is_empty() {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "empty idempotency key".to_string() },
            };
        }

        if let Some(existing) = state.processed_idempotency_keys.get(&intent.idempotency_key) {
            return existing.clone();
        }

        if self.config.live_trading_enabled {
            return RiskDecision::Rejected {
                reason: RejectionReason::LiveTradingDisabled,
            };
        }

        // Transient evidence: deliberately not cached, so an opened session
        // can be re-evaluated under the same idempotency key.
        if let Some(reason) = self.session_rejection(intent.side) {
            return RiskDecision::Rejected { reason };
        }

        if intent.quantity.0 <= 0 || intent.price.0 <= 0 {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "non-positive quantity or price".to_string() },
            };
        }

        let order_val = match order_value(intent.price, intent.quantity) {
            Some(v) => v,
            None => {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "order value overflow".to_string() },
                };
            }
        };

        if order_val.0 > self.config.max_order_size.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxOrderSize { order: order_val, max: self.config.max_order_size },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        if let Some(md) = market_data {
            if md.instrument_id != intent.instrument_id {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "instrument mismatch".to_string() },
                };
            }
            let now = current_timestamp_ms();
            let age = now.saturating_sub(md.timestamp_ms);
            if age > self.config.stale_data_threshold_ms {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::StaleMarketData { age_ms: age, threshold_ms: self.config.stale_data_threshold_ms },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
            if md.bid.0 <= 0 || md.ask.0 <= 0 || md.ask.0 < md.bid.0 {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "invalid bid/ask".to_string() },
                };
            }
        } else {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "missing market data".to_string() },
            };
        }

        if intent.side == OrderSide::Sell {
            let available_qty = state.positions.get(&intent.instrument_id).map(|p| p.quantity).unwrap_or(Qty::ZERO);
            if intent.quantity.0 > available_qty.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientHoldings { required: intent.quantity, available: available_qty },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        } else {
            let fee = match simulated_fee_for_qty(intent.quantity) {
                Some(f) => f,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "fee overflow".to_string() },
                    };
                }
            };
            let required = match checked_money_add(order_val, fee) {
                Some(v) => v,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::InsufficientFunds { required: order_val, available: state.available_funds().unwrap_or(Money::ZERO) },
                    };
                }
            };
            let available = state.available_funds().unwrap_or(Money::ZERO);
            if required.0 > available.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientFunds { required, available },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }

            let position = state.positions.get(&intent.instrument_id);
            let current_exposure = position.map(|p| p.cost_basis).unwrap_or(Money::ZERO);
            let new_exposure = match checked_money_add(current_exposure, order_val) {
                Some(v) => v,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::ExceedsMaxExposure { current: current_exposure, order: order_val, max: self.config.max_position_exposure },
                    };
                }
            };

            if new_exposure.0 > self.config.max_position_exposure.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxExposure { current: current_exposure, order: order_val, max: self.config.max_position_exposure },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        }

        if state.daily_pnl.0 < negate_or_max(self.config.max_daily_loss.0) {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsDailyLossLimit { current_loss: Money(negate_or_max(state.daily_pnl.0)), limit: self.config.max_daily_loss },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        // Cost-basis drawdown check (fail-closed for BUY on unknown/overflow,
        // consistent with the validated-MTM path)
        let equity_now = match state.equity_at_cost_basis() {
            Some(e) => e,
            None => {
                if intent.side == OrderSide::Buy {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "cost equity unavailable; risk-increasing action blocked".to_string() },
                    };
                    state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                    return decision;
                }
                state.cash_balance
            }
        };
        let drawdown = match checked_money_sub(state.max_cost_basis_equity, equity_now) {
            Some(d) => d,
            None => {
                if intent.side == OrderSide::Buy {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "cost drawdown overflow; risk-increasing action blocked".to_string() },
                    };
                    state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                    return decision;
                }
                Money::ZERO
            }
        };
        if drawdown.0 > self.config.max_drawdown.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxDrawdown { current_drawdown: drawdown, limit: self.config.max_drawdown },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        let now_ms = current_timestamp_ms();
        if let Some(reason) = self.rate_limit_reason(&mut state, now_ms) {
            let decision = RiskDecision::Rejected { reason };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        // MTM drawdown check using provided marks
        if intent.side == OrderSide::Buy {
            // For BUY orders (risk-increasing), require valid marks for all positions
            let now = current_timestamp_ms();
            let mut all_marks_valid = true;
            let mut mtm_equity: i128 = state.cash_balance.0 as i128;
            
            for pos in state.positions.values() {
                if let Some(mark) = marks.iter().find(|m| m.instrument_id == pos.instrument_id) {
                    // Check mark staleness
                    if mark.price.0 <= 0 || now < mark.timestamp_ms || now.saturating_sub(mark.timestamp_ms) > self.config.max_mark_age_ms {
                        all_marks_valid = false;
                        break;
                    }
                    // Add mark-to-market value
                    let mv = pos.quantity.0 as i128 * mark.price.0 as i128;
                    mtm_equity += mv;
                } else {
                    // Missing mark for a held position
                    all_marks_valid = false;
                    break;
                }
            }

            if !all_marks_valid {
                // Missing or stale marks: reject risk-increasing action
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData {
                        detail: "missing or stale marks for MTM valuation; risk-increasing action blocked".to_string() 
                    },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }

            // Compute MTM drawdown (fail-closed: an overflowing MTM valuation
            // is unknown, never coerced to zero equity).
            let mtm_equity_money = if mtm_equity > i64::MAX as i128 || mtm_equity < i64::MIN as i128 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData {
                        detail: "MTM equity overflow; risk-increasing action blocked".to_string(),
                    },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            } else {
                Money(mtm_equity as i64)
            };
            let mtm_drawdown = match checked_money_sub(state.max_peak_equity, mtm_equity_money) {
                Some(d) => d,
                None => {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData {
                            detail: "MTM drawdown overflow; risk-increasing action blocked".to_string(),
                        },
                    };
                    state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                    return decision;
                }
            };
            if mtm_drawdown.0 > self.config.max_mtm_drawdown.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxDrawdown { current_drawdown: mtm_drawdown, limit: self.config.max_mtm_drawdown },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        }

        if intent.side == OrderSide::Buy {
            let total_exposure: i128 = state.positions.values().map(|p| p.cost_basis.0 as i128).sum();
            let new_total = total_exposure + order_val.0 as i128;
            if new_total > self.config.max_capital.0 as i128 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxCapital { current: Money(total_exposure as i64), order: order_val, max: self.config.max_capital },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        }

        let decision = RiskDecision::Approved;
        state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
        state.order_timestamps.push(current_timestamp_ms());
        decision
    }

    /// Evaluate order with validated mark-to-market drawdown protection.
    ///
    /// This method uses pre-validated MTM evidence from the OMS/ledger path.
    /// The `risk_now_ms` parameter provides a single deterministic clock for all
    /// freshness checks (market data age, MTM evidence age, rate window).
    /// Peak ratcheting is NOT done here; OMS must call `observe_validated_equity`
    /// and persist the peak BEFORE admission.
    ///
    /// BUY (risk-increasing): requires Complete evidence; Unknown rejects.
    /// SELL (risk-reducing): legacy checks only; MTM gate not applied.
    pub fn evaluate_order_with_validated_mtm(
        &self,
        intent: &OrderIntent,
        market_data: Option<&MarketDataSnapshot>,
        evidence: &ValidatedMtmEvidence,
        risk_now_ms: u64,
    ) -> RiskDecision {
        self.evaluate_order_with_validated_mtm_and_fees(
            intent, market_data, evidence, risk_now_ms, FeePolicyVersion::LegacyShare20V1,
        )
    }

    pub fn evaluate_order_with_validated_mtm_and_fees(
        &self,
        intent: &OrderIntent,
        market_data: Option<&MarketDataSnapshot>,
        evidence: &ValidatedMtmEvidence,
        risk_now_ms: u64,
        fee_policy: FeePolicyVersion,
    ) -> RiskDecision {
        self.evaluate_order_with_pending_buys(
            intent, market_data, evidence, risk_now_ms, fee_policy, None,
        )
    }

    /// Validated OMS admission includes the risks already reserved in open orders.
    pub fn evaluate_order_with_pending_buys(
        &self,
        intent: &OrderIntent,
        market_data: Option<&MarketDataSnapshot>,
        evidence: &ValidatedMtmEvidence,
        risk_now_ms: u64,
        fee_policy: FeePolicyVersion,
        pending: Option<PendingBuyExposure>,
    ) -> RiskDecision {
        let mut state = self.state.write().unwrap();

        if state.emergency_locked {
            return RiskDecision::Rejected {
                reason: RejectionReason::EmergencyLock,
            };
        }

        if intent.idempotency_key.is_empty() {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "empty idempotency key".to_string() },
            };
        }

        // The OMS resolves durable duplicates before calling this path. A
        // decision cached before a failed journal write cannot authorize a retry.
        if pending.is_none() {
            if let Some(existing) = state.processed_idempotency_keys.get(&intent.idempotency_key) {
                return existing.clone();
            }
        }
        if pending.is_some_and(|value| {
            value.for_instrument.0 < 0 || value.total < value.for_instrument
        }) {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData {
                    detail: "invalid pending buy exposure".to_string(),
                },
            };
        }

        if self.config.live_trading_enabled {
            return RiskDecision::Rejected {
                reason: RejectionReason::LiveTradingDisabled,
            };
        }

        // Transient evidence: deliberately not cached, so an opened session
        // can be re-evaluated under the same idempotency key.
        if let Some(reason) = self.session_rejection(intent.side) {
            return RiskDecision::Rejected { reason };
        }

        if intent.quantity.0 <= 0 || intent.price.0 <= 0 {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "non-positive quantity or price".to_string() },
            };
        }

        let order_val = match order_value(intent.price, intent.quantity) {
            Some(v) => v,
            None => {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "order value overflow".to_string() },
                };
            }
        };

        let cache_allowed = pending.is_none();

        if order_val.0 > self.config.max_order_size.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxOrderSize { order: order_val, max: self.config.max_order_size },
            };
            Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
            return decision;
        }

        if let Some(md) = market_data {
            if md.instrument_id != intent.instrument_id {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "instrument mismatch".to_string() },
                };
            }
            let age = risk_now_ms.saturating_sub(md.timestamp_ms);
            if age > self.config.stale_data_threshold_ms {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::StaleMarketData { age_ms: age, threshold_ms: self.config.stale_data_threshold_ms },
                };
                Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                return decision;
            }
            if md.bid.0 <= 0 || md.ask.0 <= 0 || md.ask.0 < md.bid.0 {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "invalid bid/ask".to_string() },
                };
            }
        } else {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "missing market data".to_string() },
            };
        }

        let mut order_exposure = order_val;
        if intent.side == OrderSide::Sell {
            let available_qty = state.positions.get(&intent.instrument_id).map(|p| p.quantity).unwrap_or(Qty::ZERO);
            if intent.quantity.0 > available_qty.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientHoldings { required: intent.quantity, available: available_qty },
                };
                Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                return decision;
            }
        } else {
            let required = match fee_policy.buy_reservation(intent.price, intent.quantity) {
                Some(v) => v,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::InsufficientFunds { required: order_val, available: state.available_funds().unwrap_or(Money::ZERO) },
                    };
                }
            };
            let available = state.available_funds().unwrap_or(Money::ZERO);
            if required.0 > available.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientFunds { required, available },
                };
                Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                return decision;
            }

            let position = state.positions.get(&intent.instrument_id);
            let filled_exposure = position.map(|p| p.cost_basis).unwrap_or(Money::ZERO);
            let pending_for_symbol = pending.map_or(Money::ZERO, |value| value.for_instrument);
            let current_exposure = filled_exposure.checked_add(pending_for_symbol).unwrap_or(Money(i64::MAX));
            if pending.is_some() {
                order_exposure = required;
            }
            let new_exposure = match checked_money_add(current_exposure, order_exposure) {
                Some(v) => v,
                None => {
                    return RiskDecision::Rejected {
                        reason: RejectionReason::ExceedsMaxExposure { current: current_exposure, order: order_exposure, max: self.config.max_position_exposure },
                    };
                }
            };

            if new_exposure.0 > self.config.max_position_exposure.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxExposure { current: current_exposure, order: order_exposure, max: self.config.max_position_exposure },
                };
                Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                return decision;
            }
        }

        if state.daily_pnl.0 < negate_or_max(self.config.max_daily_loss.0) {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsDailyLossLimit { current_loss: Money(negate_or_max(state.daily_pnl.0)), limit: self.config.max_daily_loss },
            };
            Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
            return decision;
        }

        // Cost-basis drawdown check (fail-closed for BUY on unknown/overflow)
        let equity_now = match state.equity_at_cost_basis() {
            Some(e) => e,
            None => {
                if intent.side == OrderSide::Buy {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "cost equity unavailable; risk-increasing action blocked".to_string() },
                    };
                    Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                    return decision;
                }
                state.cash_balance
            }
        };
        let drawdown = match checked_money_sub(state.max_cost_basis_equity, equity_now) {
            Some(d) => d,
            None => {
                if intent.side == OrderSide::Buy {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail: "cost drawdown overflow; risk-increasing action blocked".to_string() },
                    };
                    Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                    return decision;
                }
                Money::ZERO
            }
        };
        if drawdown.0 > self.config.max_drawdown.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxDrawdown { current_drawdown: drawdown, limit: self.config.max_drawdown },
            };
            Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
            return decision;
        }

        let rate_reason = if cache_allowed {
            self.rate_limit_reason(&mut state, risk_now_ms)
        } else {
            self.rate_limit_reason_readonly(&state, risk_now_ms)
        };
        if let Some(reason) = rate_reason {
            let decision = RiskDecision::Rejected { reason };
            Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
            return decision;
        }

        // MTM drawdown check using validated evidence (BUY only)
        if intent.side == OrderSide::Buy {
            match evidence {
                ValidatedMtmEvidence::Unknown { has_stale } => {
                    let detail = if *has_stale {
                        "validated MTM unknown (stale marks present); risk-increasing action blocked".to_string()
                    } else {
                        "validated MTM unknown (missing/incomplete marks); risk-increasing action blocked".to_string()
                    };
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InvalidMarketData { detail },
                    };
                    Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                    return decision;
                }
                ValidatedMtmEvidence::Complete { equity } => {
                    // Peak ratchet is NOT done here; OMS did it via observe_validated_equity + persist
                    let mtm_drawdown = match checked_money_sub(state.max_peak_equity, *equity) {
                        Some(d) => d,
                        None => {
                            let decision = RiskDecision::Rejected {
                                reason: RejectionReason::InvalidMarketData {
                                    detail: "MTM drawdown overflow; risk-increasing action blocked".to_string(),
                                },
                            };
                            Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                            return decision;
                        }
                    };
                    if mtm_drawdown.0 > self.config.max_mtm_drawdown.0 {
                        let decision = RiskDecision::Rejected {
                            reason: RejectionReason::ExceedsMaxDrawdown { current_drawdown: mtm_drawdown, limit: self.config.max_mtm_drawdown },
                        };
                        Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                        return decision;
                    }
                }
            }
        }

        if intent.side == OrderSide::Buy {
            let filled_exposure: i128 = state.positions.values().map(|p| p.cost_basis.0 as i128).sum();
            let total_exposure = filled_exposure + i128::from(pending.map_or(0, |value| value.total.0));
            let new_total = total_exposure + i128::from(order_exposure.0);
            if new_total > self.config.max_capital.0 as i128 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::ExceedsMaxCapital {
                        current: Money(i64::try_from(total_exposure).unwrap_or(i64::MAX)),
                        order: order_exposure,
                        max: self.config.max_capital,
                    },
                };
                Self::cache_decision_if_unmanaged(&mut state, cache_allowed, &intent.idempotency_key, &decision);
                return decision;
            }
        }

        if pending.is_none() {
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), RiskDecision::Approved);
            state.order_timestamps.push(risk_now_ms);
        }
        RiskDecision::Approved
    }

    /// The serial OMS publishes the validated approval after admission commits.
    pub fn record_validated_admission(&self, idempotency_key: &str, risk_now_ms: u64) {
        let mut state = self.state.write().unwrap();
        state.processed_idempotency_keys.insert(idempotency_key.to_string(), RiskDecision::Approved);
        state.order_timestamps.push(risk_now_ms);
    }

    /// Risk-reducing exit admission.
    ///
    /// Emergency-safe by construction: only SELL intents can pass, quantity
    /// is bounded by confirmed inventory in the authoritative risk state
    /// (never a short), and market data, the session gate, the order-size
    /// limit and the shared rate window still apply. Approving an exit never
    /// clears the emergency lock. Outstanding exit reservations and caller
    /// authentication are OMS-owned: the OMS must reserve exit shares and
    /// authenticate the operator before dispatching here, and must treat one
    /// approval as one dispatch.
    pub fn evaluate_reduce_only_exit(
        &self,
        intent: &OrderIntent,
        market_data: Option<&MarketDataSnapshot>,
        risk_now_ms: u64,
    ) -> RiskDecision {
        let mut state = self.state.write().unwrap();

        if intent.side != OrderSide::Sell {
            let reason = if state.emergency_locked {
                RejectionReason::EmergencyLock
            } else {
                RejectionReason::InvalidMarketData { detail: "reduce-only exit requires SELL side".to_string() }
            };
            return RiskDecision::Rejected { reason };
        }

        if intent.idempotency_key.is_empty() {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "empty idempotency key".to_string() },
            };
        }

        if let Some(existing) = state.processed_idempotency_keys.get(&intent.idempotency_key) {
            return existing.clone();
        }

        if self.config.live_trading_enabled {
            return RiskDecision::Rejected { reason: RejectionReason::LiveTradingDisabled };
        }

        if let Some(reason) = self.session_rejection(intent.side) {
            return RiskDecision::Rejected { reason };
        }

        if intent.quantity.0 <= 0 || intent.price.0 <= 0 {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "non-positive quantity or price".to_string() },
            };
        }

        let order_val = match order_value(intent.price, intent.quantity) {
            Some(v) => v,
            None => {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "order value overflow".to_string() },
                };
            }
        };
        if order_val.0 > self.config.max_order_size.0 {
            let decision = RiskDecision::Rejected {
                reason: RejectionReason::ExceedsMaxOrderSize { order: order_val, max: self.config.max_order_size },
            };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        if let Some(md) = market_data {
            if md.instrument_id != intent.instrument_id {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "instrument mismatch".to_string() },
                };
            }
            let age = risk_now_ms.saturating_sub(md.timestamp_ms);
            if age > self.config.stale_data_threshold_ms {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::StaleMarketData { age_ms: age, threshold_ms: self.config.stale_data_threshold_ms },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
            if md.bid.0 <= 0 || md.ask.0 <= 0 || md.ask.0 < md.bid.0 {
                return RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData { detail: "invalid bid/ask".to_string() },
                };
            }
        } else {
            return RiskDecision::Rejected {
                reason: RejectionReason::InvalidMarketData { detail: "missing market data".to_string() },
            };
        }

        if let Some(reason) = self.rate_limit_reason(&mut state, risk_now_ms) {
            let decision = RiskDecision::Rejected { reason };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        // Confirmed reducible inventory only: an unknown position is never
        // inventory, and the quantity can never create a short or flip exposure.
        let available_qty = state.positions.get(&intent.instrument_id).map(|p| p.quantity).unwrap_or(Qty::ZERO);
        let delta = match intent.quantity.0.checked_neg() {
            Some(d) => d,
            None => {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InvalidMarketData {
                        detail: "reduce-only quantity overflow".to_string(),
                    },
                };
                state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
                return decision;
            }
        };
        if let Err(reason) = ExposureReductionGuard::validate_reduce_only(available_qty.0, delta) {
            let decision = RiskDecision::Rejected { reason };
            state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
            return decision;
        }

        let decision = RiskDecision::Approved;
        state.processed_idempotency_keys.insert(intent.idempotency_key.clone(), decision.clone());
        state.order_timestamps.push(risk_now_ms);
        decision
    }

    pub fn apply_fill(&self, instrument_id: &str, side: OrderSide, quantity: Qty, price: Price) -> Result<(), RiskError> {
        let mut state = self.state.write().unwrap();
        let fill_value = order_value(price, quantity).ok_or(RiskError::Overflow)?;

        let old_qty = state.positions.get(instrument_id).map(|p| p.quantity.0).unwrap_or(0);
        let old_cost = state.positions.get(instrument_id).map(|p| p.cost_basis).unwrap_or(Money::ZERO);
        let old_avg = state.positions.get(instrument_id).map(|p| p.avg_price).unwrap_or(Price::ZERO);

        let (new_qty, new_cost, realized_delta) = match side {
            OrderSide::Buy => {
                let new_cost = checked_money_add(old_cost, fill_value).ok_or(RiskError::Overflow)?;
                (Qty(old_qty + quantity.0), new_cost, Money::ZERO)
            }
            OrderSide::Sell => {
                if old_qty < quantity.0 {
                    return Err(RiskError::Rejected {
                        reason: RejectionReason::UnknownOrderStatus,
                    });
                }
                let removed = if quantity.0 == old_qty {
                    old_cost
                } else {
                    let per_unit = old_cost.0 as i128 * quantity.0 as i128 / old_qty as i128;
                    if per_unit > i64::MAX as i128 || per_unit < i64::MIN as i128 { return Err(RiskError::Overflow); }
                    Money(per_unit as i64)
                };
                let realized = checked_money_sub(fill_value, removed).ok_or(RiskError::Overflow)?;
                (Qty(old_qty - quantity.0), checked_money_sub(old_cost, removed).ok_or(RiskError::Overflow)?, realized)
            }
        };
        let new_avg = average_price(new_cost, new_qty).ok_or(RiskError::Overflow)?;

        if new_qty.0 == 0 {
            state.positions.remove(instrument_id);
        } else {
            state.positions.insert(instrument_id.to_string(), Position {
                instrument_id: instrument_id.to_string(),
                quantity: new_qty,
                avg_price: new_avg,
                cost_basis: new_cost,
            });
        }
        let _ = old_avg;

        if side == OrderSide::Buy {
            state.cash_balance = checked_money_sub(state.cash_balance, fill_value).ok_or(RiskError::Overflow)?;
        } else {
            state.cash_balance = checked_money_add(state.cash_balance, fill_value).ok_or(RiskError::Overflow)?;
        }
        state.realized_pnl = checked_money_add(state.realized_pnl, realized_delta).ok_or(RiskError::Overflow)?;
        state.daily_pnl = checked_money_add(state.daily_pnl, realized_delta).ok_or(RiskError::Overflow)?;

        if let Some(equity) = state.equity_at_cost_basis() {
            state.max_cost_basis_equity = state.max_cost_basis_equity.max(equity);
        }
        state.sync_mirrors();
        state.last_update_ms = current_timestamp_ms();
        Ok(())
    }

    pub fn engage_emergency_lock(&self) {
        let mut state = self.state.write().unwrap();
        state.emergency_locked = true;
    }

    pub fn disengage_emergency_lock(&self) {
        let mut state = self.state.write().unwrap();
        state.emergency_locked = false;
    }

    pub fn is_emergency_locked(&self) -> bool {
        self.state.read().unwrap().emergency_locked
    }

    pub fn get_session_state(&self) -> SessionState {
        self.state.read().unwrap().snapshot()
    }

    /// Ratchet the peak with a complete MTM equity (caller must hold the
    /// state write lock) and, in the same critical section, latch the
    /// emergency lock if the resulting MTM drawdown exceeds
    /// `max_mtm_drawdown`. Drawdown overflow is fail-closed: it latches
    /// with `drawdown = None`, never coerced to zero. Returns
    /// `(peak, drawdown, breaker_tripped)`; `breaker_tripped` is true only
    /// when this call newly engaged the lock.
    fn observe_complete_mtm_locked(
        state: &mut SessionStateInner,
        equity: Money,
        max_mtm_drawdown: Money,
    ) -> (Money, Option<Money>, bool) {
        if equity.0 > state.max_peak_equity.0 {
            state.max_peak_equity = equity;
        }
        let drawdown = checked_money_sub(state.max_peak_equity, equity);
        let breached = match drawdown {
            Some(d) => d.0 > max_mtm_drawdown.0,
            None => true,
        };
        let breaker_tripped = breached && !state.emergency_locked;
        if breached {
            state.emergency_locked = true;
        }
        (state.max_peak_equity, drawdown, breaker_tripped)
    }

    /// Observe validated MTM equity and ratchet the peak monotonically.
    /// Returns the new peak equity after ratcheting. If the MTM drawdown
    /// from that peak exceeds `max_mtm_drawdown` (or overflows), the
    /// emergency lock is latched in the same critical section; callers
    /// must durably persist the resulting session state (peak + lock).
    pub fn observe_validated_equity(&self, equity: Money) -> Money {
        let max_mtm_drawdown = self.config.max_mtm_drawdown;
        let mut state = self.state.write().unwrap();
        let (peak, _, _) = Self::observe_complete_mtm_locked(&mut state, equity, max_mtm_drawdown);
        state.sync_mirrors();
        state.last_update_ms = current_timestamp_ms();
        peak
    }

    /// Observe validated MTM evidence.
    ///
    /// `Complete`: ratchets the peak monotonically (unchanged semantics),
    /// computes post-ratchet drawdown, and latches `emergency_locked` in
    /// the same critical section when drawdown exceeds
    /// `max_mtm_drawdown` or overflows (fail-closed, `drawdown = None`).
    /// The caller (OMS/journal) must atomically persist the resulting
    /// session state (`max_peak_equity` + `emergency_locked`, e.g. via
    /// `get_session_state()`) before relying on durability or admitting.
    /// `Unknown`: no ratchet, no latch; SELL admission is preserved.
    pub fn observe_validated_mtm(&self, evidence: &ValidatedMtmEvidence) -> MtmObservation {
        match evidence {
            ValidatedMtmEvidence::Unknown { has_stale } => MtmObservation::Unknown { has_stale: *has_stale },
            ValidatedMtmEvidence::Complete { equity } => {
                let max_mtm_drawdown = self.config.max_mtm_drawdown;
                let mut state = self.state.write().unwrap();
                let (peak, drawdown, breaker_tripped) =
                    Self::observe_complete_mtm_locked(&mut state, *equity, max_mtm_drawdown);
                state.sync_mirrors();
                state.last_update_ms = current_timestamp_ms();
                MtmObservation::Complete {
                    equity: *equity,
                    peak,
                    drawdown,
                    breaker_tripped,
                }
            }
        }
    }

    pub fn validate_session(&self, session_id: u128) -> bool {
        self.config.session_id == session_id
    }

    pub fn reset_daily_metrics(&self) {
        let mut state = self.state.write().unwrap();
        state.daily_pnl = Money::ZERO;
        if let Some(equity) = state.equity_at_cost_basis() {
            state.max_cost_basis_equity = state.max_cost_basis_equity.max(equity);
        }
        state.sync_mirrors();
        state.last_update_ms = current_timestamp_ms();
    }

    pub fn generate_session_id() -> u128 {
        generate_session_id()
    }
}

/// Versioned risk policy metadata (`V6-38`). Always rejects live activation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskPolicyVersion {
    pub policy_id: String,
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub simulation_only: bool,
}

impl RiskPolicyVersion {
    pub fn default_simulation() -> Self {
        Self {
            policy_id: "tide-paper-risk-policy".to_string(),
            major: 1,
            minor: 0,
            patch: 0,
            simulation_only: true,
        }
    }

    pub fn validate(&self) -> Result<(), RiskError> {
        if self.policy_id.trim().is_empty() {
            return Err(RiskError::ConfigError("risk policy_id must not be empty".to_string()));
        }
        if !self.simulation_only {
            return Err(RiskError::LiveTradingDisabled);
        }
        Ok(())
    }
}

/// Structured compliance gates C1..C7 (`V6-38`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComplianceGate {
    C1SimulationOnly,
    C2EmergencyClear,
    C3ValidSession,
    C4FreshMarketData,
    C5ExposureWithinLimits,
    C6DailyLossAndDrawdown,
    C7RateAndIdempotency,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComplianceGateResult {
    pub gate: ComplianceGate,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComplianceGateReport {
    pub policy: RiskPolicyVersion,
    pub gates: Vec<ComplianceGateResult>,
    pub all_passed: bool,
    /// True even under emergency lock so read-only reconciliation stays allowed.
    pub allows_reconciliation_only: bool,
}

/// Evaluates all seven compliance gates C1..C7 without short-circuiting.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_compliance_gates(
    policy: &RiskPolicyVersion,
    emergency_locked: bool,
    session_valid: bool,
    data_fresh: bool,
    exposure_ok: bool,
    loss_and_dd_ok: bool,
    rate_and_idem_ok: bool,
) -> ComplianceGateReport {
    let c1_ok = policy.validate().is_ok();
    let gates = vec![
        ComplianceGateResult {
            gate: ComplianceGate::C1SimulationOnly,
            passed: c1_ok,
            detail: if c1_ok {
                "SIMULATION_ONLY policy valid".to_string()
            } else {
                "Policy invalid or live trading forbidden".to_string()
            },
        },
        ComplianceGateResult {
            gate: ComplianceGate::C2EmergencyClear,
            passed: !emergency_locked,
            detail: if !emergency_locked {
                "Emergency latch clear".to_string()
            } else {
                "Emergency latch engaged; new risk-increasing intent blocked, reconciliation permitted".to_string()
            },
        },
        ComplianceGateResult {
            gate: ComplianceGate::C3ValidSession,
            passed: session_valid,
            detail: if session_valid { "Session valid" } else { "Session invalid or expired" }.to_string(),
        },
        ComplianceGateResult {
            gate: ComplianceGate::C4FreshMarketData,
            passed: data_fresh,
            detail: if data_fresh { "Market data fresh" } else { "Market data stale or missing" }.to_string(),
        },
        ComplianceGateResult {
            gate: ComplianceGate::C5ExposureWithinLimits,
            passed: exposure_ok,
            detail: if exposure_ok { "Exposure within limits" } else { "Exposure/capital limit exceeded" }.to_string(),
        },
        ComplianceGateResult {
            gate: ComplianceGate::C6DailyLossAndDrawdown,
            passed: loss_and_dd_ok,
            detail: if loss_and_dd_ok { "Daily loss and drawdown within limits" } else { "Daily loss or drawdown breached" }.to_string(),
        },
        ComplianceGateResult {
            gate: ComplianceGate::C7RateAndIdempotency,
            passed: rate_and_idem_ok,
            detail: if rate_and_idem_ok { "Rate limit and idempotency clear" } else { "Rate limit or duplicate idempotency key" }.to_string(),
        },
    ];
    let all_passed = gates.iter().all(|g| g.passed);
    ComplianceGateReport {
        policy: policy.clone(),
        gates,
        all_passed,
        allows_reconciliation_only: true,
    }
}

/// Guarantees reduce-only exits strictly shrink position magnitude and never flip sign (`V6-38`).
pub struct ExposureReductionGuard;

impl ExposureReductionGuard {
    pub fn validate_reduce_only(
        current_signed_qty: i64,
        order_signed_delta: i64,
    ) -> Result<i64, RejectionReason> {
        if current_signed_qty == 0 || order_signed_delta == 0 {
            return Err(RejectionReason::InsufficientHoldings {
                required: Qty(order_signed_delta.unsigned_abs().min(i64::MAX as u64) as i64),
                available: Qty(current_signed_qty.unsigned_abs().min(i64::MAX as u64) as i64),
            });
        }
        let after = current_signed_qty
            .checked_add(order_signed_delta)
            .ok_or_else(|| RejectionReason::InvalidMarketData {
                detail: "reduce-only quantity overflow".to_string(),
            })?;
        let flips_sign = (current_signed_qty > 0 && after < 0)
            || (current_signed_qty < 0 && after > 0);
        if flips_sign || after.unsigned_abs() >= current_signed_qty.unsigned_abs() {
            return Err(RejectionReason::InsufficientHoldings {
                required: Qty(order_signed_delta.unsigned_abs().min(i64::MAX as u64) as i64),
                available: Qty(current_signed_qty.unsigned_abs().min(i64::MAX as u64) as i64),
            });
        }
        Ok(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::{fees::FeePolicyVersion, Money, Price, Qty};

    fn create_test_config() -> RiskConfig {
        RiskConfig {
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
            session_id: RiskEngine::generate_session_id(),
        }
    }

    fn create_test_intent(key: &str, side: OrderSide, qty: i64, price: i64) -> OrderIntent {
        OrderIntent {
            idempotency_key: key.to_string(),
            instrument_id: "RELIANCE".to_string(),
            side,
            quantity: Qty(qty),
            price: Price(price),
            timestamp_ms: current_timestamp_ms(),
        }
    }

    fn create_test_market_data() -> MarketDataSnapshot {
        MarketDataSnapshot {
            instrument_id: "RELIANCE".to_string(),
            bid: Price(2500_00),
            ask: Price(2501_00),
            timestamp_ms: current_timestamp_ms(),
        }
    }

    #[test]
    fn test_valid_simulation_intent() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        let intent = create_test_intent("key1", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(decision.is_approved());
    }

    #[test]
    fn test_over_cap_rejection() {
        let mut config = create_test_config();
        config.max_capital = Money(1_000_000_00); // 10M
        config.max_order_size = Money(1_000_000_00);
        config.max_position_exposure = Money(1_000_000_00);
        let engine = RiskEngine::new(config).unwrap();
        
        // First, add position using 6M capital
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(240), Price(2500_00)).unwrap();
        
        // Now try to add more that would exceed max_capital using a different instrument (5M more = 11M total > 10M)
        // This triggers InsufficientFunds first (current_capital=4M < order_val=5M)
        let intent = OrderIntent {
            idempotency_key: "key2".to_string(),
            instrument_id: "TCS".to_string(),
            side: OrderSide::Buy,
            quantity: Qty(200),
            price: Price(2500_00),
            timestamp_ms: current_timestamp_ms(),
        };
        let mut md = create_test_market_data();
        md.instrument_id = "TCS".to_string();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        // InsufficientFunds is triggered first since current_capital < order_val
        match decision.rejection_reason() {
            Some(RejectionReason::InsufficientFunds { .. }) => {},
            _ => panic!("expected InsufficientFunds (capital exhausted), got {:?}", decision.rejection_reason()),
        }
    }

    #[test]
    fn test_insufficient_funds() {
        let mut config = create_test_config();
        config.max_capital = Money(100_000);
        config.max_order_size = Money(10_000_000_00); // Large enough to not trigger max_order_size
        let engine = RiskEngine::new(config).unwrap();
        let intent = create_test_intent("key3", OrderSide::Buy, 10, 2500_00); // Small order: 25,000
        let md = create_test_market_data();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::InsufficientFunds { .. }) => {},
            _ => panic!("expected InsufficientFunds, got {:?}", decision.rejection_reason()),
        }
    }

    #[test]
    fn test_invalid_quantity() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        let intent = create_test_intent("key4", OrderSide::Buy, -100, 2500_00);
        let md = create_test_market_data();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::InvalidMarketData { .. }) => {},
            _ => panic!("expected InvalidMarketData"),
        }
    }

    #[test]
    fn test_stale_data_rejection() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        let intent = create_test_intent("key5", OrderSide::Buy, 100, 2500_00);
        let mut md = create_test_market_data();
        md.timestamp_ms = current_timestamp_ms() - 10000;

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::StaleMarketData { .. }) => {},
            _ => panic!("expected StaleMarketData"),
        }
    }

    #[test]
    fn test_emergency_lock_rejection() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        engine.engage_emergency_lock();
        let intent = create_test_intent("key6", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::EmergencyLock) => {},
            _ => panic!("expected EmergencyLock"),
        }
    }

    #[test]
    fn test_combined_exposure_exceeding_limits() {
        let mut config = create_test_config();
        config.max_position_exposure = Money(500_000_00);
        let engine = RiskEngine::new(config).unwrap();

        let intent1 = create_test_intent("key7a", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let decision1 = engine.evaluate_order(&intent1, Some(&md));
        assert!(decision1.is_approved());

        let intent2 = create_test_intent("key7b", OrderSide::Buy, 300, 2500_00);
        let decision2 = engine.evaluate_order(&intent2, Some(&md));
        assert!(!decision2.is_approved());
        match decision2.rejection_reason() {
            Some(RejectionReason::ExceedsMaxExposure { .. }) => {},
            _ => panic!("expected ExceedsMaxExposure"),
        }
    }

    #[test]
    fn test_duplicate_order_protection() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        let intent = create_test_intent("key8", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();

        let decision1 = engine.evaluate_order(&intent, Some(&md));
        assert!(decision1.is_approved());

        let decision2 = engine.evaluate_order(&intent, Some(&md));
        assert!(decision2.is_approved());
        assert_eq!(decision1, decision2);
    }

    #[test]
    fn test_daily_loss_limit() {
        let mut config = create_test_config();
        config.max_daily_loss = Money(100_000);
        let engine = RiskEngine::new(config).unwrap();

        let mut state = engine.state.write().unwrap();
        state.daily_pnl = Money(-200_000);
        state.realized_pnl = Money(-200_000);
        state.cash_balance = Money(9_800_000_00);
        state.current_capital = Money(9_800_000_00);
        drop(state);

        let intent = create_test_intent("key9", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::ExceedsDailyLossLimit { .. }) => {},
            _ => panic!("expected ExceedsDailyLossLimit"),
        }
    }

    #[test]
    fn test_max_drawdown() {
        let mut config = create_test_config();
        config.max_drawdown = Money(100_000);
        let engine = RiskEngine::new(config).unwrap();

        let mut state = engine.state.write().unwrap();
        state.max_peak_capital = Money(10_000_000_00);
        state.max_cost_basis_equity = Money(10_000_000_00);
        state.cash_balance = Money(9_800_000_00);
        state.current_capital = Money(9_800_000_00);
        drop(state);

        let intent = create_test_intent("key10", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();

        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::ExceedsMaxDrawdown { .. }) => {},
            _ => panic!("expected ExceedsMaxDrawdown"),
        }
    }

    #[test]
    fn test_order_rate_limit() {
        let mut config = create_test_config();
        config.max_order_rate_per_sec = 2;
        let engine = RiskEngine::new(config).unwrap();

        let md = create_test_market_data();
        let intent1 = create_test_intent("rate1", OrderSide::Buy, 10, 2500_00);
        let intent2 = create_test_intent("rate2", OrderSide::Buy, 10, 2500_00);
        let intent3 = create_test_intent("rate3", OrderSide::Buy, 10, 2500_00);

        assert!(engine.evaluate_order(&intent1, Some(&md)).is_approved());
        assert!(engine.evaluate_order(&intent2, Some(&md)).is_approved());
        let decision3 = engine.evaluate_order(&intent3, Some(&md));
        assert!(!decision3.is_approved());
        match decision3.rejection_reason() {
            Some(RejectionReason::OrderRateLimitExceeded { .. }) => {},
            _ => panic!("expected OrderRateLimitExceeded"),
        }
    }

    #[test]
    fn test_invalid_session_rejection() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        assert!(!engine.validate_session(0));
        assert!(engine.validate_session(engine.config.session_id));
    }

    #[test]
    fn test_apply_fill_updates_position() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        let intent = create_test_intent("fill1", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();

        assert!(engine.evaluate_order(&intent, Some(&md)).is_approved());
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        let state = engine.get_session_state();
        let pos = state.positions.get("RELIANCE").unwrap();
        assert_eq!(pos.quantity.0, 100);
        assert_eq!(pos.avg_price.0, 2500_00);
    }

    #[test]
    fn test_sell_does_not_close_position_below_zero() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();

        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        let result = engine.apply_fill("RELIANCE", OrderSide::Sell, Qty(150), Price(2600_00));
        assert!(result.is_err());
    }

    #[test]
    fn test_live_trading_disabled_by_default() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        assert!(!engine.config.live_trading_enabled);
    }

    #[test]
    fn test_checked_arithmetic_overflow() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        
        let intent = create_test_intent("overflow1", OrderSide::Buy, i64::MAX, 2500_00);
        let md = create_test_market_data();
        
        let decision = engine.evaluate_order(&intent, Some(&md));
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::InvalidMarketData { .. }) => {},
            _ => panic!("expected InvalidMarketData for overflow"),
        }
    }

    #[test]
    fn test_cancel_pending_does_not_close_positions() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();

        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();
        
        let intent = create_test_intent("cancel1", OrderSide::Sell, 50, 2600_00);
        let md = create_test_market_data();
        let decision = engine.evaluate_order(&intent, Some(&md));
        
        assert!(decision.is_approved());
        
        let state_before = engine.get_session_state();
        let pos_before = state_before.positions.get("RELIANCE").unwrap().quantity.0;
        
        engine.apply_fill("RELIANCE", OrderSide::Sell, Qty(50), Price(2600_00)).unwrap();
        
        let state_after = engine.get_session_state();
        let pos_after = state_after.positions.get("RELIANCE").unwrap().quantity.0;
        
        assert_eq!(pos_after, 50);
        assert_eq!(pos_before, 100);
    }

    #[test]
    fn test_mtm_drawdown_blocks_buy_when_marks_missing() {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(500_000_00);
        config.max_mark_age_ms = 10000;
        let engine = RiskEngine::new(config).unwrap();

        // Add a position
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        // Try to BUY with missing marks - should be rejected
        let intent = create_test_intent("mtm1", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let marks: Vec<MarkSnapshot> = vec![]; // No marks provided

        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::InvalidMarketData { detail }) => {
                assert!(detail.contains("missing or stale marks"));
            }
            _ => panic!("expected InvalidMarketData for missing marks, got {:?}", decision.rejection_reason()),
        }
    }

    #[test]
    fn test_mtm_drawdown_blocks_buy_when_marks_stale() {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(500_000_00);
        config.max_mark_age_ms = 1000; // 1 second staleness threshold
        let engine = RiskEngine::new(config).unwrap();

        // Add a position
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        // Try to BUY with stale marks - should be rejected
        let intent = create_test_intent("mtm2", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let now = current_timestamp_ms();
        let marks = vec![MarkSnapshot {
            instrument_id: "RELIANCE".to_string(),
            price: Price(2500_00),
            timestamp_ms: now - 2000, // Stale: 2 seconds old, threshold is 1 second
        }];

        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::InvalidMarketData { detail }) => {
                assert!(detail.contains("missing or stale marks"));
            }
            _ => panic!("expected InvalidMarketData for stale marks, got {:?}", decision.rejection_reason()),
        }
    }

    #[test]
    fn test_mtm_drawdown_allows_buy_when_marks_valid() {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(5_000_000_00); // Large limit
        config.max_mark_age_ms = 10000;
        let engine = RiskEngine::new(config).unwrap();

        // Add a position
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        // BUY with valid fresh marks - should be approved
        let intent = create_test_intent("mtm3", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let marks = vec![MarkSnapshot {
            instrument_id: "RELIANCE".to_string(),
            price: Price(2500_00),
            timestamp_ms: current_timestamp_ms(),
        }];

        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(decision.is_approved());
    }

    #[test]
    fn test_mtm_drawdown_rejects_when_exceeded() {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(100_000); // Very tight MTM drawdown limit
        config.max_mark_age_ms = 10000;
        let engine = RiskEngine::new(config).unwrap();

        // Add a position at high price
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2600_00)).unwrap();

        // Now mark drops significantly - MTM drawdown exceeded
        let intent = create_test_intent("mtm4", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let marks = vec![MarkSnapshot {
            instrument_id: "RELIANCE".to_string(),
            price: Price(2400_00), // Mark dropped 200 per share, 100 shares = 20,000 drawdown
            timestamp_ms: current_timestamp_ms(),
        }];

        // Peak equity was ~2,600,000 (100 * 2600), now MTM is ~2,400,000 (100 * 2400)
        // Drawdown = 200,000 > 100,000 limit
        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::ExceedsMaxDrawdown { .. }) => {},
            _ => panic!("expected ExceedsMaxDrawdown for MTM, got {:?}", decision.rejection_reason()),
        }
    }

    #[test]
    fn test_mtm_drawdown_sell_allowed_without_marks() {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(500_000_00);
        config.max_mark_age_ms = 10000;
        let engine = RiskEngine::new(config).unwrap();

        // Add a position
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        // SELL (risk-reducing) should be allowed even without marks
        let intent = create_test_intent("mtm5", OrderSide::Sell, 50, 2500_00);
        let md = create_test_market_data();
        let marks: Vec<MarkSnapshot> = vec![]; // No marks

        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(decision.is_approved());
    }

    #[test]
    fn test_mtm_drawdown_zero_price_mark_rejected() {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(5_000_000_00);
        config.max_mark_age_ms = 10000;
        let engine = RiskEngine::new(config).unwrap();

        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();

        // Mark with zero price - should be treated as invalid
        let intent = create_test_intent("mtm6", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let marks = vec![MarkSnapshot {
            instrument_id: "RELIANCE".to_string(),
            price: Price(0), // Zero price
            timestamp_ms: current_timestamp_ms(),
        }];

        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::InvalidMarketData { detail }) => {
                assert!(detail.contains("missing or stale marks"));
            }
            _ => panic!("expected InvalidMarketData for zero price mark, got {:?}", decision.rejection_reason()),
        }
    }

    #[test]
    fn test_cost_basis_drawdown_still_works() {
        let mut config = create_test_config();
        config.max_drawdown = Money(100_000);
        config.max_mtm_drawdown = Money(5_000_000_00); // Very high MTM limit
        config.max_mark_age_ms = 10000;
        let engine = RiskEngine::new(config).unwrap();

        // Set up state with cost-basis drawdown
        let mut state = engine.state.write().unwrap();
        state.max_cost_basis_equity = Money(10_000_000_00);
        state.cash_balance = Money(9_800_000_00);
        state.current_capital = Money(9_800_000_00);
        drop(state);

        // BUY with valid marks - should be rejected by cost-basis drawdown
        let intent = create_test_intent("mtm7", OrderSide::Buy, 100, 2500_00);
        let md = create_test_market_data();
        let marks = vec![MarkSnapshot {
            instrument_id: "RELIANCE".to_string(),
            price: Price(2500_00),
            timestamp_ms: current_timestamp_ms(),
        }];

        let decision = engine.evaluate_order_with_mtm(&intent, Some(&md), &marks);
        assert!(!decision.is_approved());
        match decision.rejection_reason() {
            Some(RejectionReason::ExceedsMaxDrawdown { current_drawdown: _, limit }) => {
                assert_eq!(limit.0, 100_000); // Cost-basis limit
            }
            _ => panic!("expected ExceedsMaxDrawdown for cost-basis, got {:?}", decision.rejection_reason()),
        }
    }

    fn mtm_engine(max_mtm_drawdown: i64) -> RiskEngine {
        let mut config = create_test_config();
        config.max_mtm_drawdown = Money(max_mtm_drawdown);
        RiskEngine::new(config).unwrap()
    }

    #[test]
    fn test_observe_mtm_ratchets_peak_without_trip_at_limit() {
        let engine = mtm_engine(100_000);
        let peak0 = engine.get_session_state().max_peak_equity;

        let obs = engine.observe_validated_mtm(&ValidatedMtmEvidence::Complete {
            equity: Money(peak0.0 + 50_000),
        });
        match obs {
            MtmObservation::Complete { equity, peak, drawdown, breaker_tripped } => {
                assert_eq!(equity, Money(peak0.0 + 50_000));
                assert_eq!(peak, Money(peak0.0 + 50_000));
                assert_eq!(drawdown, Some(Money(0)));
                assert!(!breaker_tripped);
            }
            other => panic!("expected Complete, got {:?}", other),
        }
        assert!(!engine.is_emergency_locked());

        // Exactly at the limit is not a breach (strict `>`), peak unchanged.
        let obs = engine.observe_validated_mtm(&ValidatedMtmEvidence::Complete {
            equity: Money(peak0.0 + 50_000 - 100_000),
        });
        match obs {
            MtmObservation::Complete { peak, drawdown, breaker_tripped, .. } => {
                assert_eq!(peak, Money(peak0.0 + 50_000));
                assert_eq!(drawdown, Some(Money(100_000)));
                assert!(!breaker_tripped);
            }
            other => panic!("expected Complete, got {:?}", other),
        }
        assert!(!engine.is_emergency_locked());
    }

    #[test]
    fn test_observe_mtm_breach_trips_breaker_and_blocks_admit() {
        let engine = mtm_engine(100_000);
        let peak0 = engine.get_session_state().max_peak_equity;
        let equity = Money(peak0.0 - 100_001);

        let obs = engine.observe_validated_mtm(&ValidatedMtmEvidence::Complete { equity });
        match obs {
            MtmObservation::Complete { peak, drawdown, breaker_tripped, .. } => {
                assert_eq!(peak, peak0); // peak never lowered by a low observation
                assert_eq!(drawdown, Some(Money(100_001)));
                assert!(breaker_tripped);
            }
            other => panic!("expected Complete, got {:?}", other),
        }
        assert!(engine.is_emergency_locked());
        assert!(engine.get_session_state().emergency_locked);

        // Admit path unchanged but now sees the latched lock.
        let intent = create_test_intent("mtm-breaker1", OrderSide::Buy, 10, 2500_00);
        let md = create_test_market_data();
        let decision = engine.evaluate_order_with_validated_mtm(
            &intent,
            Some(&md),
            &ValidatedMtmEvidence::Complete { equity },
            current_timestamp_ms(),
        );
        assert_eq!(decision.rejection_reason(), Some(RejectionReason::EmergencyLock));
    }

    #[test]
    fn test_observe_mtm_unknown_never_trips_or_ratchets() {
        let engine = mtm_engine(100_000);
        let peak0 = engine.get_session_state().max_peak_equity;

        let obs = engine.observe_validated_mtm(&ValidatedMtmEvidence::Unknown { has_stale: true });
        assert_eq!(obs, MtmObservation::Unknown { has_stale: true });
        assert!(!engine.is_emergency_locked());
        assert_eq!(engine.get_session_state().max_peak_equity, peak0);
    }

    #[test]
    fn test_observe_mtm_drawdown_overflow_trips_fail_closed() {
        let engine = mtm_engine(100_000);
        let peak0 = engine.get_session_state().max_peak_equity;

        let obs = engine.observe_validated_mtm(&ValidatedMtmEvidence::Complete {
            equity: Money(i64::MIN),
        });
        match obs {
            MtmObservation::Complete { peak, drawdown, breaker_tripped, .. } => {
                assert_eq!(peak, peak0);
                assert_eq!(drawdown, None); // overflow is unknown, never zero
                assert!(breaker_tripped);
            }
            other => panic!("expected Complete, got {:?}", other),
        }
        assert!(engine.is_emergency_locked());
    }

    #[test]
    fn test_observe_mtm_already_locked_is_not_newly_tripped() {
        let engine = mtm_engine(100_000);
        let peak0 = engine.get_session_state().max_peak_equity;
        engine.engage_emergency_lock();

        let obs = engine.observe_validated_mtm(&ValidatedMtmEvidence::Complete {
            equity: Money(peak0.0 - 200_000),
        });
        match obs {
            MtmObservation::Complete { drawdown, breaker_tripped, .. } => {
                assert_eq!(drawdown, Some(Money(200_000)));
                assert!(!breaker_tripped); // lock pre-existed; this call did not trip it
            }
            other => panic!("expected Complete, got {:?}", other),
        }
        assert!(engine.is_emergency_locked());
    }

    #[test]
    fn test_observe_validated_equity_ratchets_and_latches_same_rule() {
        let engine = mtm_engine(100_000);
        let peak0 = engine.get_session_state().max_peak_equity;

        assert_eq!(
            engine.observe_validated_equity(Money(peak0.0 + 50_000)),
            Money(peak0.0 + 50_000)
        );
        assert!(!engine.is_emergency_locked());

        assert_eq!(
            engine.observe_validated_equity(Money(peak0.0 + 50_000 - 100_001)),
            Money(peak0.0 + 50_000)
        );
        assert!(engine.is_emergency_locked());
    }

    // M04B: a full sell closes the position; the zero-quantity average price must
    // never be stored as position state (M04A average_price contract review).
    #[test]
    fn test_full_sell_closes_position_and_discards_zero_avg() {
        let config = create_test_config();
        let engine = RiskEngine::new(config).unwrap();
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();
        let cash_after_buy = engine.cash_balance();
        engine.apply_fill("RELIANCE", OrderSide::Sell, Qty(100), Price(2600_00)).unwrap();
        let state = engine.get_session_state();
        assert!(state.positions.get("RELIANCE").is_none());
        assert_eq!(state.positions.len(), 0);
        assert!(engine.cash_balance().0 > cash_after_buy.0);
        assert_eq!(state.realized_pnl, Money(1_000_000));
    }

    // M04B: the validated-MTM evidence gate is fail-closed: Unknown blocks BUY
    // (risk-increasing) but never blocks SELL (risk-reducing).
    #[test]
    fn test_validated_mtm_unknown_blocks_buy_allows_sell() {
        let engine = mtm_engine(100_000);
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();
        let md = create_test_market_data();
        let now = current_timestamp_ms();

        let buy = create_test_intent("vm-buy", OrderSide::Buy, 10, 2500_00);
        let decision = engine.evaluate_order_with_validated_mtm(&buy, Some(&md), &ValidatedMtmEvidence::Unknown { has_stale: false }, now);
        assert!(!decision.is_approved());

        let sell = create_test_intent("vm-sell", OrderSide::Sell, 10, 2500_00);
        let decision = engine.evaluate_order_with_validated_mtm(&sell, Some(&md), &ValidatedMtmEvidence::Unknown { has_stale: true }, now);
        assert!(decision.is_approved());
    }

    // M04B: recovery restriction - reservations above cash are refused on restore.
    #[test]
    fn test_restore_rejects_reserved_above_cash() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        let result = engine.restore_state(
            Money(1_000), Money(2_000), Money::ZERO, Money::ZERO, Money::ZERO,
            std::collections::HashMap::new(), false, Money(1_000), Money(1_000),
            std::collections::HashMap::new(),
        );
        assert!(result.is_err());
    }

    // ---- M04R hardening regressions ----

    #[test]
    fn reduce_only_exit_is_bounded_and_lock_survives() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();
        engine.engage_emergency_lock();
        let md = create_test_market_data();

        // Ordinary SELL remains restricted by the lock on the existing path.
        let plain = create_test_intent("plain-sell", OrderSide::Sell, 10, 2500_00);
        assert_eq!(engine.evaluate_order(&plain, Some(&md)).rejection_reason(), Some(RejectionReason::EmergencyLock));

        // BUY can never pass the reduce-only method.
        let buy = create_test_intent("ro-buy", OrderSide::Buy, 10, 2500_00);
        assert_eq!(engine.evaluate_reduce_only_exit(&buy, Some(&md), current_timestamp_ms()).rejection_reason(), Some(RejectionReason::EmergencyLock));

        // A valid reducing exit is approved; the lock stays engaged.
        let ok = create_test_intent("ro-ok", OrderSide::Sell, 100, 2500_00);
        assert!(engine.evaluate_reduce_only_exit(&ok, Some(&md), current_timestamp_ms()).is_approved());
        assert!(engine.is_emergency_locked());
        // Duplicate request returns the cached decision (no second authorization effect).
        assert_eq!(engine.evaluate_reduce_only_exit(&ok, Some(&md), current_timestamp_ms()), RiskDecision::Approved);

        // Excessive quantity is rejected (cannot create a short).
        let too_much = create_test_intent("ro-too-much", OrderSide::Sell, 101, 2500_00);
        assert!(matches!(engine.evaluate_reduce_only_exit(&too_much, Some(&md), current_timestamp_ms()).rejection_reason(), Some(RejectionReason::InsufficientHoldings { .. })));

        // Unknown/empty inventory is never treated as confirmed inventory.
        let other = RiskEngine::new(create_test_config()).unwrap();
        let no_inventory = create_test_intent("ro-none", OrderSide::Sell, 1, 2500_00);
        assert!(matches!(other.evaluate_reduce_only_exit(&no_inventory, Some(&md), current_timestamp_ms()).rejection_reason(), Some(RejectionReason::InsufficientHoldings { .. })));
    }

    #[test]
    fn rate_limit_is_shared_across_admission_paths() {
        let mut config = create_test_config();
        config.max_order_rate_per_sec = 2;
        let engine = RiskEngine::new(config).unwrap();
        let md = create_test_market_data();
        let now = current_timestamp_ms();
        let complete = ValidatedMtmEvidence::Complete { equity: Money(10_000_000_00) };

        assert!(engine.evaluate_order(&create_test_intent("rl1", OrderSide::Buy, 10, 2500_00), Some(&md)).is_approved());
        assert!(engine.evaluate_order_with_validated_mtm(&create_test_intent("rl2", OrderSide::Buy, 10, 2500_00), Some(&md), &complete, now).is_approved());
        // A third request on a different path cannot bypass the shared window.
        assert!(matches!(
            engine.evaluate_order_with_mtm(&create_test_intent("rl3", OrderSide::Buy, 10, 2500_00), Some(&md), &[]).rejection_reason(),
            Some(RejectionReason::OrderRateLimitExceeded { .. })
        ));
        // Reduce-only exit shares the same window (rate check precedes inventory).
        assert!(matches!(
            engine.evaluate_reduce_only_exit(&create_test_intent("rl3-ro", OrderSide::Sell, 10, 2500_00), Some(&md), now).rejection_reason(),
            Some(RejectionReason::OrderRateLimitExceeded { .. })
        ));

        // Old timestamps expire from the window.
        let engine2 = RiskEngine::new(create_test_config()).unwrap();
        {
            let mut st = engine2.state.write().unwrap();
            st.order_timestamps = OrderRateWindow::new();
            st.order_timestamps.push(current_timestamp_ms().saturating_sub(2_000));
        }
        assert!(engine2.evaluate_order(&create_test_intent("rl4", OrderSide::Buy, 10, 2500_00), Some(&md)).is_approved());

        // Future timestamps stay in the window and cannot reset protection.
        let mut config3 = create_test_config();
        config3.max_order_rate_per_sec = 2;
        let engine3 = RiskEngine::new(config3).unwrap();
        {
            let mut st = engine3.state.write().unwrap();
            st.order_timestamps = OrderRateWindow::new();
            st.order_timestamps.push(u64::MAX);
            st.order_timestamps.push(u64::MAX);
        }
        assert!(matches!(
            engine3.evaluate_order(&create_test_intent("rl5", OrderSide::Buy, 10, 2500_00), Some(&md)).rejection_reason(),
            Some(RejectionReason::OrderRateLimitExceeded { .. })
        ));
    }

    #[test]
    fn session_gate_fails_closed_for_buys_only() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        let md = create_test_market_data();

        // Gate disabled (default): existing behaviour.
        assert!(engine.evaluate_order(&create_test_intent("sg0", OrderSide::Buy, 10, 2500_00), Some(&md)).is_approved());

        // Required + Unknown: BUY blocked.
        engine.set_session_gate(true, SessionStatus::Unknown);
        assert!(matches!(
            engine.evaluate_order(&create_test_intent("sg1", OrderSide::Buy, 10, 2500_00), Some(&md)).rejection_reason(),
            Some(RejectionReason::InvalidSession { .. })
        ));
        // SELL (risk-reducing) is unaffected by the session gate.
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(10), Price(2500_00)).unwrap();
        assert!(engine.evaluate_order(&create_test_intent("sg2", OrderSide::Sell, 5, 2500_00), Some(&md)).is_approved());

        // Required + Closed: BUY blocked.
        engine.set_session_gate(true, SessionStatus::Closed);
        assert!(matches!(
            engine.evaluate_order(&create_test_intent("sg3", OrderSide::Buy, 10, 2500_00), Some(&md)).rejection_reason(),
            Some(RejectionReason::InvalidSession { .. })
        ));

        // Required + Open: otherwise valid BUY admitted.
        engine.set_session_gate(true, SessionStatus::Open);
        assert!(engine.evaluate_order(&create_test_intent("sg4", OrderSide::Buy, 10, 2500_00), Some(&md)).is_approved());

        // Transient: a session rejection is not cached under its key.
        engine.set_session_gate(true, SessionStatus::Closed);
        let key = create_test_intent("sg5", OrderSide::Buy, 10, 2500_00);
        assert!(!engine.evaluate_order(&key, Some(&md)).is_approved());
        engine.set_session_gate(true, SessionStatus::Open);
        assert!(engine.evaluate_order(&key, Some(&md)).is_approved());
    }

    #[test]
    fn restore_rejects_invalid_positions_atomically() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        engine.apply_fill("RELIANCE", OrderSide::Buy, Qty(100), Price(2500_00)).unwrap();
        let before = engine.get_session_state();
        let mut bad = std::collections::HashMap::new();
        bad.insert("TCS".to_string(), Position { instrument_id: "TCS".to_string(), quantity: Qty(-5), avg_price: Price(100), cost_basis: Money(500) });
        let res = engine.restore_state(Money(1_000_000), Money::ZERO, Money::ZERO, Money::ZERO, Money::ZERO, bad, false, Money(1_000_000), Money(1_000_000), std::collections::HashMap::new());
        assert!(res.is_err());
        let after = engine.get_session_state();
        assert_eq!(after.cash_balance, before.cash_balance);
        assert_eq!(after.positions.len(), before.positions.len());
    }

    #[test]
    fn restore_rejects_zero_qty_negative_cost_and_bad_avg() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        for (qty, cost, avg) in [(Qty(0), Money(100), Price(100)), (Qty(1), Money(-1), Price(100)), (Qty(1), Money(100), Price(0))] {
            let mut p = std::collections::HashMap::new();
            p.insert("X".to_string(), Position { instrument_id: "X".to_string(), quantity: qty, avg_price: avg, cost_basis: cost });
            assert!(engine.restore_state(Money(1_000), Money::ZERO, Money::ZERO, Money::ZERO, Money::ZERO, p, false, Money(1_000), Money(1_000), std::collections::HashMap::new()).is_err(), "qty={qty:?} cost={cost:?} avg={avg:?}");
        }
    }

    #[test]
    fn restore_rejects_aggregate_exposure_overflow() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        let mut p = std::collections::HashMap::new();
        p.insert("A".to_string(), Position { instrument_id: "A".to_string(), quantity: Qty(1), avg_price: Price(1), cost_basis: Money(i64::MAX) });
        p.insert("B".to_string(), Position { instrument_id: "B".to_string(), quantity: Qty(1), avg_price: Price(1), cost_basis: Money(i64::MAX) });
        assert!(engine.restore_state(Money(i64::MAX), Money::ZERO, Money::ZERO, Money::ZERO, Money::ZERO, p, false, Money(i64::MAX), Money(i64::MAX), std::collections::HashMap::new()).is_err());
    }

    #[test]
    fn restore_cannot_clear_emergency_lock() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        engine.engage_emergency_lock();
        engine.restore_state(Money(1_000_000), Money::ZERO, Money::ZERO, Money::ZERO, Money::ZERO, std::collections::HashMap::new(), false, Money(1_000_000), Money(1_000_000), std::collections::HashMap::new()).unwrap();
        assert!(engine.is_emergency_locked());
    }

    #[test]
    fn i64_min_loss_does_not_panic() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        engine.apply_ledger_fill("RELIANCE", Money::ZERO, Money::ZERO, Money(i64::MIN), None).unwrap();
        let md = create_test_market_data();
        let d = engine.evaluate_order(&create_test_intent("neg1", OrderSide::Buy, 10, 2500_00), Some(&md));
        assert!(matches!(d.rejection_reason(), Some(RejectionReason::ExceedsDailyLossLimit { current_loss, .. }) if current_loss.0 == i64::MAX));
    }

    #[test]
    fn i64_min_configured_loss_limit_does_not_panic() {
        let mut config = create_test_config();
        config.max_daily_loss = Money(i64::MIN);
        let engine = RiskEngine::new(config).unwrap();
        let md = create_test_market_data();
        // Degenerate limit: fail closed instead of panicking on negation.
        assert!(!engine.evaluate_order(&create_test_intent("neg2", OrderSide::Buy, 10, 2500_00), Some(&md)).is_approved());
    }

    #[test]
    fn shared_guards_agree_across_admission_paths() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        let intent = |k: &str| create_test_intent(k, OrderSide::Buy, 10, 2500_00);
        let fresh = create_test_market_data();
        let mut stale = create_test_market_data();
        stale.timestamp_ms = current_timestamp_ms().saturating_sub(10_000);
        let now = current_timestamp_ms();
        let complete = ValidatedMtmEvidence::Complete { equity: Money(10_000_000_00) };

        // Stale market data: rejected by every path.
        assert!(matches!(engine.evaluate_order(&intent("m1"), Some(&stale)).rejection_reason(), Some(RejectionReason::StaleMarketData { .. })));
        assert!(matches!(engine.evaluate_order_with_mtm(&intent("m2"), Some(&stale), &[]).rejection_reason(), Some(RejectionReason::StaleMarketData { .. })));
        assert!(matches!(engine.evaluate_order_with_validated_mtm(&intent("m3"), Some(&stale), &complete, now).rejection_reason(), Some(RejectionReason::StaleMarketData { .. })));

        // Missing market data: rejected by every path.
        assert!(matches!(engine.evaluate_order(&intent("m4"), None).rejection_reason(), Some(RejectionReason::InvalidMarketData { .. })));
        assert!(matches!(engine.evaluate_order_with_mtm(&intent("m5"), None, &[]).rejection_reason(), Some(RejectionReason::InvalidMarketData { .. })));
        assert!(matches!(engine.evaluate_order_with_validated_mtm(&intent("m6"), None, &complete, now).rejection_reason(), Some(RejectionReason::InvalidMarketData { .. })));

        // Oversized order: rejected by every path.
        let mut cfg = create_test_config();
        cfg.max_order_size = Money(1_000);
        let big_engine = RiskEngine::new(cfg).unwrap();
        assert!(matches!(big_engine.evaluate_order(&intent("m7"), Some(&fresh)).rejection_reason(), Some(RejectionReason::ExceedsMaxOrderSize { .. })));
        assert!(matches!(big_engine.evaluate_order_with_mtm(&intent("m8"), Some(&fresh), &[]).rejection_reason(), Some(RejectionReason::ExceedsMaxOrderSize { .. })));
        assert!(matches!(big_engine.evaluate_order_with_validated_mtm(&intent("m9"), Some(&fresh), &complete, now).rejection_reason(), Some(RejectionReason::ExceedsMaxOrderSize { .. })));
    }

    // M04F2: reservations are checked and rejection is atomic (no corrupt mirror).
    #[test]
    fn reserve_and_release_are_checked_and_atomic() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        let cap = engine.config().max_capital;
        assert!(engine.reserve_funds(Money(cap.0 + 1)).is_err());
        assert_eq!(engine.available_funds(), Some(cap));
        assert!(engine.reserve_funds(Money(-1)).is_err());
        engine.reserve_funds(Money(100)).unwrap();
        assert_eq!(engine.available_funds(), Some(Money(cap.0 - 100)));
        assert!(engine.release_reservation(Money(101)).is_err());
        assert_eq!(engine.get_session_state().reserved_capital, Money(100));
        engine.release_reservation(Money(100)).unwrap();
        assert_eq!(engine.available_funds(), Some(cap));
    }

    #[test]
    fn policy_version_compliance_gates_and_reduce_only_guard_enforce_bounds() {
        let engine = RiskEngine::new(create_test_config()).unwrap();
        assert!(engine.policy_version().simulation_only);
        assert!(engine.policy_version().validate().is_ok());

        engine.engage_emergency_lock();
        let report = engine.compliance_gate_report(true, true, true, true);
        assert_eq!(report.gates.len(), 7);
        assert!(!report.all_passed);
        assert!(report.allows_reconciliation_only);
        assert!(!report.gates[1].passed);

        assert_eq!(ExposureReductionGuard::validate_reduce_only(10, -4), Ok(6));
        assert_eq!(ExposureReductionGuard::validate_reduce_only(10, -10), Ok(0));
        assert!(ExposureReductionGuard::validate_reduce_only(10, -11).is_err());
        assert!(ExposureReductionGuard::validate_reduce_only(10, 2).is_err());
        assert!(ExposureReductionGuard::validate_reduce_only(0, -1).is_err());
    }

    // ---- OPT-P0-03A: bounded VecDeque rate-limit window ----

    /// Naive reference oracle mirroring the previous `Vec::retain` implementation.
    struct RetainOracle {
        timestamps: Vec<u64>,
    }

    impl RetainOracle {
        fn new() -> Self {
            Self { timestamps: Vec::new() }
        }

        fn push(&mut self, ts: u64) {
            self.timestamps.push(ts);
        }

        fn check_and_prune(&mut self, now_ms: u64) -> u32 {
            let cutoff = now_ms.saturating_sub(1_000);
            self.timestamps.retain(|&ts| ts >= cutoff);
            self.timestamps.len() as u32
        }

        fn readonly_count(&self, now_ms: u64) -> u32 {
            let cutoff = now_ms.saturating_sub(1_000);
            self.timestamps.iter().filter(|&&ts| ts >= cutoff).count() as u32
        }
    }

    fn lcg_next(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state
    }

    #[test]
    fn rate_limit_window_matches_retain_oracle_for_out_of_order_and_boundaries() {
        let mut window = OrderRateWindow::new();
        let mut oracle = RetainOracle::new();
        let max_ops = 5u32;

        // Explicit boundary states: 0, exact cutoff, cutoff +/- 1, future and u64::MAX.
        let explicit_nows: [u64; 14] = [
            0,
            1,
            500,
            1_000,
            1_001,
            2_000,
            10_000,
            11_000,
            11_001,
            10_500,
            15_000,
            14_000,
            u64::MAX - 1,
            u64::MAX,
        ];
        for &now_ms in &explicit_nows {
            let cutoff = now_ms.saturating_sub(1_000);
            let boundary_ts = [
                0u64,
                cutoff.saturating_sub(1),
                cutoff,
                cutoff.saturating_add(1),
                now_ms,
                u64::MAX,
            ];
            for ts in boundary_ts {
                window.push(ts);
                oracle.push(ts);
            }
            assert_eq!(
                window.recent_count(cutoff),
                oracle.readonly_count(now_ms),
                "readonly parity before prune at now_ms={now_ms}"
            );
            let readonly = oracle.readonly_count(now_ms);
            let oracle_pruned = oracle.check_and_prune(now_ms);
            assert_eq!(readonly, oracle_pruned, "oracle readonly/mutating count at now_ms={now_ms}");
            let window_count = window.retain_recent_and_count(cutoff);
            assert_eq!(window_count, oracle_pruned, "mutating parity at now_ms={now_ms}");
            assert_eq!(
                window_count < max_ops,
                oracle_pruned < max_ops,
                "decision parity at now_ms={now_ms}"
            );
            assert_eq!(
                window.recent_count(cutoff),
                oracle.readonly_count(now_ms),
                "readonly parity after prune at now_ms={now_ms}"
            );
            assert_eq!(window.as_vec(), oracle.timestamps, "retained contents at now_ms={now_ms}");
        }

        // Deterministic seeded sequence: monotonic ticks, clock reversals,
        // out-of-order pushes, exact boundaries and future/u64::MAX timestamps.
        let mut seed: u64 = 0x0DDB_1A5E_5BAD_5EED;
        let mut clock: u64 = 5_000;
        for step in 0..4_000usize {
            let r = lcg_next(&mut seed);
            clock = match r % 10 {
                0 => clock.saturating_add(1),
                1 => clock.saturating_sub((r >> 8) % 2_500),
                2 => clock.saturating_add((r >> 8) % 250),
                3 => 0,
                4 => u64::MAX,
                5 => clock.saturating_sub(1),
                _ => clock.saturating_add((r >> 8) % 1_500),
            };
            let cutoff = clock.saturating_sub(1_000);
            let ts = match (r >> 32) % 6 {
                0 => u64::MAX,
                1 => cutoff.saturating_sub(1),
                2 => cutoff,
                3 => cutoff.saturating_add(1),
                4 => clock,
                _ => (r >> 40) % clock.max(1),
            };
            window.push(ts);
            oracle.push(ts);

            if step % 2 == 0 {
                assert_eq!(
                    window.recent_count(cutoff),
                    oracle.readonly_count(clock),
                    "step {step}: readonly parity"
                );
            }
            let window_count = window.retain_recent_and_count(cutoff);
            let oracle_count = oracle.check_and_prune(clock);
            assert_eq!(window_count, oracle_count, "step {step}: mutating count parity");
            assert_eq!(
                window_count < max_ops,
                oracle_count < max_ops,
                "step {step}: decision parity"
            );
            assert_eq!(
                window.recent_count(cutoff),
                oracle_count,
                "step {step}: readonly parity after prune"
            );
            assert_eq!(window.as_vec(), oracle.timestamps, "step {step}: retained contents parity");
        }
    }

    #[test]
    fn rate_limit_window_stays_bounded_across_100k_monotonic_ticks() {
        let max_order_rate_per_sec = 3u32;
        let mut window = OrderRateWindow::new();
        let mut oracle = RetainOracle::new();
        let mut approved_ops = 0usize;
        let mut rejected_ops = 0usize;

        for tick in 0..100_000u64 {
            let now_ms = 1_000 + tick * 17;
            let cutoff = now_ms.saturating_sub(1_000);
            let window_recent = window.retain_recent_and_count(cutoff);
            let oracle_recent = oracle.check_and_prune(now_ms);
            assert_eq!(window_recent, oracle_recent, "tick {tick}: recent count");
            assert_eq!(
                window.recent_count(cutoff),
                oracle.readonly_count(now_ms),
                "tick {tick}: readonly count"
            );
            let window_allows = window_recent < max_order_rate_per_sec;
            let oracle_allows = oracle_recent < max_order_rate_per_sec;
            assert_eq!(window_allows, oracle_allows, "tick {tick}: decision");
            if window_allows {
                window.push(now_ms);
                oracle.push(now_ms);
                approved_ops += 1;
            } else {
                rejected_ops += 1;
            }
            assert!(
                window.len() <= max_order_rate_per_sec as usize,
                "tick {tick}: window length {} exceeds configured rate {}",
                window.len(),
                max_order_rate_per_sec
            );
            assert_eq!(window.as_vec(), oracle.timestamps, "tick {tick}: contents");
        }
        assert!(approved_ops > 0, "simulation must admit some orders");
        assert!(rejected_ops > 0, "simulation must exercise rate rejections");
    }

    #[test]
    fn future_timestamp_survives_lower_now_ms_fail_closed() {
        let mut window = OrderRateWindow::new();
        let mut oracle = RetainOracle::new();
        for _ in 0..2 {
            window.push(u64::MAX);
            oracle.push(u64::MAX);
        }
        let mut now_ms = 2_000u64;
        for step in 0..5 {
            let cutoff = now_ms.saturating_sub(1_000);
            assert_eq!(window.recent_count(cutoff), 2, "step {step}: readonly keeps future");
            assert_eq!(window.retain_recent_and_count(cutoff), 2, "step {step}: prune keeps future");
            assert_eq!(
                window.recent_count(cutoff),
                oracle.readonly_count(now_ms),
                "step {step}: oracle parity"
            );
            assert_eq!(window.as_vec(), oracle.timestamps, "step {step}: future contents");
            now_ms = now_ms.saturating_sub(250);
        }

        // Same fail-closed behavior through both admission paths on the engine.
        let mut config = create_test_config();
        config.max_order_rate_per_sec = 2;
        let engine = RiskEngine::new(config).unwrap();
        {
            let mut st = engine.state.write().unwrap();
            st.order_timestamps = OrderRateWindow::new();
            st.order_timestamps.push(u64::MAX);
            st.order_timestamps.push(u64::MAX);
        }
        let md = create_test_market_data();
        let now = current_timestamp_ms();
        let mutating = engine.evaluate_order(
            &create_test_intent("future-mutating", OrderSide::Buy, 10, 2500_00),
            Some(&md),
        );
        assert!(matches!(
            mutating.rejection_reason(),
            Some(RejectionReason::OrderRateLimitExceeded { .. })
        ));
        let readonly = engine.evaluate_order_with_pending_buys(
            &create_test_intent("future-readonly", OrderSide::Buy, 10, 2500_00),
            Some(&md),
            &ValidatedMtmEvidence::Complete { equity: Money(10_000_000_00) },
            now,
            FeePolicyVersion::LegacyShare20V1,
            Some(PendingBuyExposure { for_instrument: Money::ZERO, total: Money::ZERO }),
        );
        assert!(matches!(
            readonly.rejection_reason(),
            Some(RejectionReason::OrderRateLimitExceeded { .. })
        ));
        assert_eq!(
            engine.get_session_state().order_timestamps,
            vec![u64::MAX, u64::MAX]
        );
    }

    #[test]
    fn readonly_rate_check_matches_mutating_check_and_never_mutates() {
        let mut config = create_test_config();
        config.max_order_rate_per_sec = 3;
        let engine = RiskEngine::new(config).unwrap();
        let now_ms = 100_000u64;
        {
            let mut st = engine.state.write().unwrap();
            st.order_timestamps = OrderRateWindow::new();
            for ts in [
                now_ms.saturating_sub(1_500),
                now_ms.saturating_sub(1_000),
                now_ms.saturating_sub(999),
                now_ms,
                u64::MAX,
            ] {
                st.order_timestamps.push(ts);
            }
        }
        let readonly = {
            let st = engine.state.read().unwrap();
            engine.rate_limit_reason_readonly(&st, now_ms)
        };
        assert_eq!(
            readonly,
            Some(RejectionReason::OrderRateLimitExceeded { current_ops: 4, max_ops: 3 })
        );
        // Read-only path left every entry untouched.
        {
            let st = engine.state.read().unwrap();
            assert_eq!(st.order_timestamps.len(), 5);
        }
        let mutating = {
            let mut st = engine.state.write().unwrap();
            engine.rate_limit_reason(&mut st, now_ms)
        };
        assert_eq!(readonly, mutating);
        let st = engine.state.read().unwrap();
        assert_eq!(
            st.order_timestamps.as_vec(),
            vec![
                now_ms.saturating_sub(1_000),
                now_ms.saturating_sub(999),
                now_ms,
                u64::MAX,
            ]
        );
    }
}
