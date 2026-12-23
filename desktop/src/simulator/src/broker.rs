//! Provider-neutral broker port abstraction and deterministic offline
//! [`MockBrokerServer`] (V6-36).
//!
//! Safety invariants:
//! - `#![forbid(unsafe_code)]` (crate root).
//! - Default builds permanently lock live execution:
//!   [`BrokerCapabilities::live_execution_locked`] is hardcoded `const true`
//!   with no mutable field and no `Deserialize` impl.
//! - [`BrokerAuthContract`] holds metadata flags only (no secret/token fields).
//! - [`BrokerPort::submit_order`] requires [`PaperOnlyProof`] and rejects
//!   non-paper [`TradingMode`] values fail closed.
//! - Zero external dependencies beyond `core-types` and `serde` (`BrokerError`
//!   implements `Display` and `std::error::Error` manually).
//! - Every simulated order snapshot, fill, and reconciliation report is tagged
//!   [`EventClassification::SIMULATION_ONLY`].

use crate::EventClassification;
use core_types::{ExecutionId, OrderId, PaperOnlyProof, Price, Qty, Side, TradingMode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

/// Hard upper bound on orders retained inside one `MockBrokerServer`.
pub const MAX_BROKER_ORDERS: usize = 4096;

/// Read-only authentication metadata contract (zero raw secret/token fields).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerAuthContract {
    pub provider_id: String,
    pub session_expiry_ms: u64,
    pub static_ip_verified: bool,
    pub two_factor_verified: bool,
}

impl BrokerAuthContract {
    pub fn is_valid_at(&self, now_ms: u64) -> bool {
        !self.provider_id.is_empty()
            && self.static_ip_verified
            && self.two_factor_verified
            && now_ms < self.session_expiry_ms
    }
}

/// Immutable broker capability declaration.
///
/// No `Deserialize` implementation and no mutable live-unlock flag exist in
/// default builds: `live_execution_locked()` is always `true`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BrokerCapabilities {
    read_only_market_data: bool,
    mock_execution: bool,
    sandbox_execution: bool,
}

impl BrokerCapabilities {
    pub const fn paper_mock(read_only_market_data: bool, sandbox_execution: bool) -> Self {
        Self {
            read_only_market_data,
            mock_execution: true,
            sandbox_execution,
        }
    }

    pub const fn read_only_market_data(self) -> bool {
        self.read_only_market_data
    }

    pub const fn mock_execution(self) -> bool {
        self.mock_execution
    }

    pub const fn sandbox_execution(self) -> bool {
        self.sandbox_execution
    }

    /// Permanently `true` in default simulation-only builds.
    pub const fn live_execution_locked(self) -> bool {
        true
    }

    /// Permanently `false` in default simulation-only builds.
    pub const fn allows_live_order_submission(self) -> bool {
        false
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrokerConnectionState {
    Disconnected,
    Connected,
    Faulted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerHealth {
    pub state: BrokerConnectionState,
    pub order_count: usize,
    pub fill_count: usize,
    pub rate_limit_rejections: u64,
    pub last_now_ms: u64,
    pub last_error: Option<String>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrokerOrderType {
    Limit,
    Market,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrokerOrderState {
    Accepted,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerOrderRequest {
    pub client_order_id: String,
    pub symbol: String,
    pub side: Side,
    pub order_type: BrokerOrderType,
    pub limit_price: Option<Price>,
    pub qty: Qty,
    pub mode: TradingMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerFill {
    pub execution_id: ExecutionId,
    pub order_id: OrderId,
    pub client_order_id: String,
    pub price: Price,
    pub qty: Qty,
    pub timestamp_ms: u64,
    pub classification: EventClassification,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerOrderSnapshot {
    pub order_id: OrderId,
    pub client_order_id: String,
    pub symbol: String,
    pub side: Side,
    pub order_type: BrokerOrderType,
    pub limit_price: Option<Price>,
    pub qty: Qty,
    pub filled_qty: Qty,
    pub state: BrokerOrderState,
    pub reason: Option<String>,
    pub updated_at_ms: u64,
    pub classification: EventClassification,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerReconciliationReport {
    pub orders: Vec<BrokerOrderSnapshot>,
    pub fills: Vec<BrokerFill>,
    pub reconciled_at_ms: u64,
    pub classification: EventClassification,
}

/// Serializable recovery snapshot for crash-recovery testing and seeding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockBrokerSnapshot {
    pub next_order_id: u64,
    pub next_exec_id: u64,
    pub last_now_ms: u64,
    pub orders: BTreeMap<String, (BrokerOrderRequest, BrokerOrderSnapshot)>,
    pub fills: Vec<BrokerFill>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokerError {
    LiveExecutionLocked,
    InvalidOrder(String),
    AuthExpired,
    Disconnected,
    RateLimitExceeded,
    OrderCapacityExceeded,
    IdempotencyConflict(String),
    OrderNotFound(String),
    AlreadyFilled(String),
    AlreadyCanceled(String),
    Rejected(String),
    Timeout(String),
    AmbiguousResponse(String),
    ClockRegression,
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LiveExecutionLocked => f.write_str("live execution is permanently locked"),
            Self::InvalidOrder(msg) => write!(f, "invalid broker order: {msg}"),
            Self::AuthExpired => f.write_str("broker authentication contract expired or incomplete"),
            Self::Disconnected => f.write_str("broker port is disconnected"),
            Self::RateLimitExceeded => f.write_str("broker rate limit exceeded"),
            Self::OrderCapacityExceeded => f.write_str("broker order capacity exceeded"),
            Self::IdempotencyConflict(id) => {
                write!(f, "idempotency conflict for client_order_id={id}")
            }
            Self::OrderNotFound(id) => write!(f, "order not found: client_order_id={id}"),
            Self::AlreadyFilled(id) => write!(f, "order already filled: client_order_id={id}"),
            Self::AlreadyCanceled(id) => write!(f, "order already canceled: client_order_id={id}"),
            Self::Rejected(msg) => write!(f, "order rejected: {msg}"),
            Self::Timeout(id) => write!(f, "transport timeout for client_order_id={id}"),
            Self::AmbiguousResponse(id) => {
                write!(f, "ambiguous transport response for client_order_id={id}")
            }
            Self::ClockRegression => f.write_str("non-monotonic broker clock timestamp"),
        }
    }
}

impl std::error::Error for BrokerError {}

/// Provider-neutral broker port contract strictly isolated to simulation/paper
/// execution in default builds.
pub trait BrokerPort {
    fn capabilities(&self) -> BrokerCapabilities;
    fn auth_contract(&self) -> &BrokerAuthContract;
    fn connection_state(&self) -> BrokerConnectionState;
    fn health(&self) -> BrokerHealth;
    fn connect(&mut self, now_ms: u64) -> Result<(), BrokerError>;
    fn disconnect(&mut self, reason: &str);
    fn submit_order(
        &mut self,
        req: BrokerOrderRequest,
        proof: PaperOnlyProof,
        now_ms: u64,
    ) -> Result<BrokerOrderSnapshot, BrokerError>;
    fn cancel_order(
        &mut self,
        client_order_id: &str,
        now_ms: u64,
    ) -> Result<BrokerOrderSnapshot, BrokerError>;
    fn query_order(
        &mut self,
        client_order_id: &str,
        now_ms: u64,
    ) -> Result<BrokerOrderSnapshot, BrokerError>;
    fn reconcile(&mut self, now_ms: u64) -> Result<BrokerReconciliationReport, BrokerError>;
}

/// Scripted deterministic behavior assigned per `client_order_id` on
/// [`MockBrokerServer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MockOrderBehavior {
    AckOnly,
    Reject(String),
    PartialFill { fill_price: Price, fill_qty: Qty },
    FullFill { fill_price: Price },
    TimeoutAfterAccept,
    AmbiguousAfterPartialFill { fill_price: Price, fill_qty: Qty },
    AmbiguousAfterFullFill { fill_price: Price },
}

/// Deterministic offline mock broker implementing [`BrokerPort`] with separate
/// read/write sliding-window rate limiters, canonical idempotency verification,
/// atomic pre-response commit on timeout/ambiguous faults, and snapshot seeding.
#[derive(Clone, Debug)]
pub struct MockBrokerServer {
    capabilities: BrokerCapabilities,
    auth: BrokerAuthContract,
    state: BrokerConnectionState,
    max_write_ops_per_sec: usize,
    max_read_ops_per_sec: usize,
    write_window_ms: VecDeque<u64>,
    read_window_ms: VecDeque<u64>,
    rate_limit_rejections: u64,
    last_now_ms: u64,
    last_error: Option<String>,
    next_order_id: u64,
    next_exec_id: u64,
    orders: BTreeMap<String, (BrokerOrderRequest, BrokerOrderSnapshot)>,
    fills: Vec<BrokerFill>,
    scripts: BTreeMap<String, MockOrderBehavior>,
}

impl MockBrokerServer {
    pub fn new(
        auth: BrokerAuthContract,
        max_write_ops_per_sec: usize,
        max_read_ops_per_sec: usize,
    ) -> Self {
        Self {
            capabilities: BrokerCapabilities::paper_mock(true, true),
            auth,
            state: BrokerConnectionState::Disconnected,
            max_write_ops_per_sec: max_write_ops_per_sec.max(1),
            max_read_ops_per_sec: max_read_ops_per_sec.max(1),
            write_window_ms: VecDeque::new(),
            read_window_ms: VecDeque::new(),
            rate_limit_rejections: 0,
            last_now_ms: 0,
            last_error: None,
            next_order_id: 1,
            next_exec_id: 1,
            orders: BTreeMap::new(),
            fills: Vec::new(),
            scripts: BTreeMap::new(),
        }
    }

    pub fn script_order(&mut self, client_order_id: &str, behavior: MockOrderBehavior) {
        self.scripts.insert(client_order_id.to_owned(), behavior);
    }

    pub fn set_auth_contract(&mut self, auth: BrokerAuthContract) {
        self.auth = auth;
    }

    pub fn export_snapshot(&self) -> MockBrokerSnapshot {
        MockBrokerSnapshot {
            next_order_id: self.next_order_id,
            next_exec_id: self.next_exec_id,
            last_now_ms: self.last_now_ms,
            orders: self.orders.clone(),
            fills: self.fills.clone(),
        }
    }

    pub fn seed_snapshot(&mut self, snapshot: MockBrokerSnapshot) -> Result<(), BrokerError> {
        if snapshot.orders.len() > MAX_BROKER_ORDERS {
            return Err(BrokerError::OrderCapacityExceeded);
        }
        self.next_order_id = snapshot.next_order_id.max(1);
        self.next_exec_id = snapshot.next_exec_id.max(1);
        self.last_now_ms = snapshot.last_now_ms;
        self.orders = snapshot.orders;
        self.fills = snapshot.fills;
        Ok(())
    }

    fn advance_clock(&mut self, now_ms: u64) -> Result<(), BrokerError> {
        if now_ms < self.last_now_ms {
            return Err(BrokerError::ClockRegression);
        }
        self.last_now_ms = now_ms;
        Ok(())
    }

    fn ensure_connected_and_authed(&self, now_ms: u64) -> Result<(), BrokerError> {
        if self.state != BrokerConnectionState::Connected {
            return Err(BrokerError::Disconnected);
        }
        if !self.auth.is_valid_at(now_ms) {
            return Err(BrokerError::AuthExpired);
        }
        Ok(())
    }

    fn consume_rate_slot(
        window: &mut VecDeque<u64>,
        limit: usize,
        now_ms: u64,
        rejections: &mut u64,
    ) -> Result<(), BrokerError> {
        let cutoff = now_ms.saturating_sub(1_000);
        while let Some(&ts) = window.front() {
            if ts <= cutoff {
                window.pop_front();
            } else {
                break;
            }
        }
        if window.len() >= limit {
            *rejections = rejections.saturating_add(1);
            return Err(BrokerError::RateLimitExceeded);
        }
        window.push_back(now_ms);
        Ok(())
    }

    fn allocate_order_id(&mut self) -> Result<OrderId, BrokerError> {
        let raw = self.next_order_id;
        let id = OrderId::new(raw).map_err(|_| BrokerError::OrderCapacityExceeded)?;
        self.next_order_id = raw
            .checked_add(1)
            .ok_or(BrokerError::OrderCapacityExceeded)?;
        Ok(id)
    }

    fn allocate_exec_id(&mut self) -> Result<ExecutionId, BrokerError> {
        let raw = self.next_exec_id;
        let id = ExecutionId::new(raw).map_err(|_| BrokerError::OrderCapacityExceeded)?;
        self.next_exec_id = raw
            .checked_add(1)
            .ok_or(BrokerError::OrderCapacityExceeded)?;
        Ok(id)
    }

    fn validate_request(req: &BrokerOrderRequest) -> Result<(), BrokerError> {
        if req.mode.allows_live_order_submission() || !req.mode.allows_paper_simulation() {
            return Err(BrokerError::LiveExecutionLocked);
        }
        if req.client_order_id.is_empty() || req.client_order_id.len() > 64 {
            return Err(BrokerError::InvalidOrder("client_order_id".to_owned()));
        }
        if req.symbol.is_empty() || req.symbol.len() > 64 {
            return Err(BrokerError::InvalidOrder("symbol".to_owned()));
        }
        if req.qty.0 <= 0 {
            return Err(BrokerError::InvalidOrder("qty must be positive".to_owned()));
        }
        if req.order_type == BrokerOrderType::Limit {
            match req.limit_price {
                Some(p) if p.0 > 0 => {}
                _ => {
                    return Err(BrokerError::InvalidOrder(
                        "limit_price must be positive".to_owned(),
                    ))
                }
            }
        }
        Ok(())
    }
}

impl BrokerPort for MockBrokerServer {
    fn capabilities(&self) -> BrokerCapabilities {
        self.capabilities
    }

    fn auth_contract(&self) -> &BrokerAuthContract {
        &self.auth
    }

    fn connection_state(&self) -> BrokerConnectionState {
        self.state
    }

    fn health(&self) -> BrokerHealth {
        BrokerHealth {
            state: self.state,
            order_count: self.orders.len(),
            fill_count: self.fills.len(),
            rate_limit_rejections: self.rate_limit_rejections,
            last_now_ms: self.last_now_ms,
            last_error: self.last_error.clone(),
        }
    }

    fn connect(&mut self, now_ms: u64) -> Result<(), BrokerError> {
        self.advance_clock(now_ms)?;
        if !self.auth.is_valid_at(now_ms) {
            self.state = BrokerConnectionState::Disconnected;
            self.last_error = Some(BrokerError::AuthExpired.to_string());
            return Err(BrokerError::AuthExpired);
        }
        self.state = BrokerConnectionState::Connected;
        Ok(())
    }

    fn disconnect(&mut self, reason: &str) {
        self.state = BrokerConnectionState::Disconnected;
        self.last_error = Some(reason.to_owned());
    }

    fn submit_order(
        &mut self,
        req: BrokerOrderRequest,
        proof: PaperOnlyProof,
        now_ms: u64,
    ) -> Result<BrokerOrderSnapshot, BrokerError> {
        if proof.classification() != "SIMULATION_ONLY"
            || self.capabilities.allows_live_order_submission()
            || !self.capabilities.live_execution_locked()
        {
            return Err(BrokerError::LiveExecutionLocked);
        }
        self.advance_clock(now_ms)?;
        self.ensure_connected_and_authed(now_ms)?;
        Self::validate_request(&req)?;

        // Idempotency check BEFORE rate limiting or fault scripts:
        // matching retries return authoritative state without double execution;
        // mutated retries fail closed with IdempotencyConflict.
        if let Some((original_req, snap)) = self.orders.get(&req.client_order_id) {
            if original_req == &req {
                return Ok(snap.clone());
            }
            return Err(BrokerError::IdempotencyConflict(req.client_order_id));
        }

        Self::consume_rate_slot(
            &mut self.write_window_ms,
            self.max_write_ops_per_sec,
            now_ms,
            &mut self.rate_limit_rejections,
        )?;
        if self.orders.len() >= MAX_BROKER_ORDERS {
            return Err(BrokerError::OrderCapacityExceeded);
        }

        let order_id = self.allocate_order_id()?;
        let behavior = self
            .scripts
            .remove(&req.client_order_id)
            .unwrap_or(MockOrderBehavior::AckOnly);

        let mut snap = BrokerOrderSnapshot {
            order_id,
            client_order_id: req.client_order_id.clone(),
            symbol: req.symbol.clone(),
            side: req.side,
            order_type: req.order_type,
            limit_price: req.limit_price,
            qty: req.qty,
            filled_qty: Qty::ZERO,
            state: BrokerOrderState::Accepted,
            reason: None,
            updated_at_ms: now_ms,
            classification: EventClassification::SIMULATION_ONLY,
        };

        let mut post_commit_err: Option<BrokerError> = None;

        match behavior {
            MockOrderBehavior::AckOnly => {}
            MockOrderBehavior::Reject(reason) => {
                snap.state = BrokerOrderState::Rejected;
                snap.reason = Some(reason);
            }
            MockOrderBehavior::PartialFill {
                fill_price,
                fill_qty,
            } => {
                if fill_price.0 <= 0 || fill_qty.0 <= 0 || fill_qty.0 >= req.qty.0 {
                    return Err(BrokerError::InvalidOrder(
                        "partial fill requires 0 < fill_qty < qty and positive price".to_owned(),
                    ));
                }
                let exec_id = self.allocate_exec_id()?;
                self.fills.push(BrokerFill {
                    execution_id: exec_id,
                    order_id,
                    client_order_id: req.client_order_id.clone(),
                    price: fill_price,
                    qty: fill_qty,
                    timestamp_ms: now_ms,
                    classification: EventClassification::SIMULATION_ONLY,
                });
                snap.filled_qty = fill_qty;
                snap.state = BrokerOrderState::PartiallyFilled;
            }
            MockOrderBehavior::FullFill { fill_price } => {
                if fill_price.0 <= 0 {
                    return Err(BrokerError::InvalidOrder(
                        "fill price must be positive".to_owned(),
                    ));
                }
                let exec_id = self.allocate_exec_id()?;
                self.fills.push(BrokerFill {
                    execution_id: exec_id,
                    order_id,
                    client_order_id: req.client_order_id.clone(),
                    price: fill_price,
                    qty: req.qty,
                    timestamp_ms: now_ms,
                    classification: EventClassification::SIMULATION_ONLY,
                });
                snap.filled_qty = req.qty;
                snap.state = BrokerOrderState::Filled;
            }
            MockOrderBehavior::TimeoutAfterAccept => {
                post_commit_err = Some(BrokerError::Timeout(req.client_order_id.clone()));
            }
            MockOrderBehavior::AmbiguousAfterPartialFill {
                fill_price,
                fill_qty,
            } => {
                if fill_price.0 <= 0 || fill_qty.0 <= 0 || fill_qty.0 >= req.qty.0 {
                    return Err(BrokerError::InvalidOrder(
                        "ambiguous partial fill requires 0 < fill_qty < qty".to_owned(),
                    ));
                }
                let exec_id = self.allocate_exec_id()?;
                self.fills.push(BrokerFill {
                    execution_id: exec_id,
                    order_id,
                    client_order_id: req.client_order_id.clone(),
                    price: fill_price,
                    qty: fill_qty,
                    timestamp_ms: now_ms,
                    classification: EventClassification::SIMULATION_ONLY,
                });
                snap.filled_qty = fill_qty;
                snap.state = BrokerOrderState::PartiallyFilled;
                post_commit_err = Some(BrokerError::AmbiguousResponse(req.client_order_id.clone()));
            }
            MockOrderBehavior::AmbiguousAfterFullFill { fill_price } => {
                if fill_price.0 <= 0 {
                    return Err(BrokerError::InvalidOrder(
                        "fill price must be positive".to_owned(),
                    ));
                }
                let exec_id = self.allocate_exec_id()?;
                self.fills.push(BrokerFill {
                    execution_id: exec_id,
                    order_id,
                    client_order_id: req.client_order_id.clone(),
                    price: fill_price,
                    qty: req.qty,
                    timestamp_ms: now_ms,
                    classification: EventClassification::SIMULATION_ONLY,
                });
                snap.filled_qty = req.qty;
                snap.state = BrokerOrderState::Filled;
                post_commit_err = Some(BrokerError::AmbiguousResponse(req.client_order_id.clone()));
            }
        }

        // Authoritative state is committed BEFORE returning any Timeout/AmbiguousResponse.
        self.orders
            .insert(req.client_order_id.clone(), (req, snap.clone()));

        if let Some(err) = post_commit_err {
            self.last_error = Some(err.to_string());
            return Err(err);
        }
        Ok(snap)
    }

    /// Never throttled by read/write rate-limit buckets so emergency cancels
    /// cannot be starved.
    fn cancel_order(
        &mut self,
        client_order_id: &str,
        now_ms: u64,
    ) -> Result<BrokerOrderSnapshot, BrokerError> {
        self.advance_clock(now_ms)?;
        self.ensure_connected_and_authed(now_ms)?;
        let Some((_, snap)) = self.orders.get_mut(client_order_id) else {
            return Err(BrokerError::OrderNotFound(client_order_id.to_owned()));
        };
        match snap.state {
            BrokerOrderState::Accepted | BrokerOrderState::PartiallyFilled => {
                snap.state = BrokerOrderState::Canceled;
                snap.updated_at_ms = now_ms;
                Ok(snap.clone())
            }
            BrokerOrderState::Filled => Err(BrokerError::AlreadyFilled(client_order_id.to_owned())),
            BrokerOrderState::Canceled => {
                Err(BrokerError::AlreadyCanceled(client_order_id.to_owned()))
            }
            BrokerOrderState::Rejected => Err(BrokerError::Rejected(
                snap.reason.clone().unwrap_or_default(),
            )),
        }
    }

    fn query_order(
        &mut self,
        client_order_id: &str,
        now_ms: u64,
    ) -> Result<BrokerOrderSnapshot, BrokerError> {
        self.advance_clock(now_ms)?;
        self.ensure_connected_and_authed(now_ms)?;
        Self::consume_rate_slot(
            &mut self.read_window_ms,
            self.max_read_ops_per_sec,
            now_ms,
            &mut self.rate_limit_rejections,
        )?;
        self.orders
            .get(client_order_id)
            .map(|(_, s)| s.clone())
            .ok_or_else(|| BrokerError::OrderNotFound(client_order_id.to_owned()))
    }

    /// Never throttled by read/write rate-limit buckets so post-disconnect
    /// reconciliation always succeeds once connected and authenticated.
    fn reconcile(&mut self, now_ms: u64) -> Result<BrokerReconciliationReport, BrokerError> {
        self.advance_clock(now_ms)?;
        self.ensure_connected_and_authed(now_ms)?;
        let orders = self.orders.values().map(|(_, s)| s.clone()).collect();
        Ok(BrokerReconciliationReport {
            orders,
            fills: self.fills.clone(),
            reconciled_at_ms: now_ms,
            classification: EventClassification::SIMULATION_ONLY,
        })
    }
}
