#![forbid(unsafe_code)]

pub mod ledger;
mod replay_match_plan;

use core_types::{average_price, Money, Price, Qty, Side};
use core_types::fees::{FeeBreakdown, FeePolicyVersion, FeeProgress};
use event_journal::{
    AccountRecord, AccountSnapshot, CohortFillBundle, EventJournal, FillRecord, IdempotencyRecord,
    LedgerEntry, LotRecord, MatcherCohortRecord, OrderRecord, OrderStateUpdate,
    PersistentEventIdentity, RiskStateRecord, SessionRecord,
};
use ledger::{LedgerAccount, LedgerError, PositionSnapshot, PositionValuationState, ValuedFinancialSummary};
#[cfg(test)]
use ledger::{FinancialSummary, MarkSnapshot};
use risk_engine::{
    MarketDataSnapshot, OrderIntent, OrderSide, PendingBuyExposure, RejectionReason,
    RiskDecision, RiskEngine, SessionStatus, ValidatedMtmEvidence,
};
use serde::{Deserialize, Serialize};
use simulator::{ExecutionEvent, FillFixture, Simulator};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

static ACCOUNT_COUNTER: AtomicU64 = AtomicU64::new(1);

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E3779B97F4A7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
    x ^ (x >> 31)
}

pub fn derive_account_id(session_id: u64) -> u64 {
    let v = splitmix64(session_id ^ 0xA0761D6478BD642F);
    if v == 0 {
        1
    } else {
        v
    }
}

const OMS_ID_CLAMP_COLLISION_SESSIONS: [u64; 2] =
    [6_359_183_157_047_340_434, 13_960_766_469_387_642_820];

pub fn check_identity_boundaries(session_id: u64, account_id: u64) -> Result<(), OmsError> {
    if session_id == 0 {
        return Err(OmsError::IdentityRejected(
            "session_id must be non-zero".to_string(),
        ));
    }
    if session_id > i64::MAX as u64 {
        return Err(OmsError::IdentityRejected(format!(
            "session_id {} exceeds i64 INTEGER storage domain",
            session_id
        )));
    }
    if OMS_ID_CLAMP_COLLISION_SESSIONS.contains(&session_id) {
        return Err(OmsError::IdentityRejected(format!(
            "session_id {} maps to the OMS derive clamp-collision account; choose a different session_id",
            session_id
        )));
    }
    if account_id == 0 {
        return Err(OmsError::IdentityRejected(
            "account_id must be non-zero".to_string(),
        ));
    }
    if account_id > i64::MAX as u64 {
        return Err(OmsError::IdentityRejected(format!(
            "account_id {} exceeds i64 INTEGER storage domain",
            account_id
        )));
    }
    Ok(())
}

fn generate_account_id() -> Result<u64, OmsError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    loop {
        let counter = ACCOUNT_COUNTER.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| OmsError::Overflow)?;
        let candidate = splitmix64(nanos ^ (pid << 32) ^ counter.wrapping_mul(0x9E3779B97F4A7C15));
        if check_identity_boundaries(candidate, candidate).is_ok() {
            return Ok(candidate);
        }
    }
}

fn i64_ns(v: u64) -> i64 {
    v.min(i64::MAX as u64) as i64
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderState {
    New,
    Accepted,
    PartiallyFilled,
    Filled,
    Rejected,
    Canceled,
    Expired,
    Unknown,
}

impl OrderState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderState::Filled | OrderState::Rejected | OrderState::Canceled | OrderState::Expired
        )
    }
    pub fn is_active(self) -> bool {
        matches!(
            self,
            OrderState::New | OrderState::Accepted | OrderState::PartiallyFilled
        )
    }
    pub fn as_str(self) -> &'static str {
        match self {
            OrderState::New => "New",
            OrderState::Accepted => "Accepted",
            OrderState::PartiallyFilled => "PartiallyFilled",
            OrderState::Filled => "Filled",
            OrderState::Rejected => "Rejected",
            OrderState::Canceled => "Canceled",
            OrderState::Expired => "Expired",
            OrderState::Unknown => "Unknown",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "New" => Some(OrderState::New),
            "Accepted" => Some(OrderState::Accepted),
            "PartiallyFilled" => Some(OrderState::PartiallyFilled),
            "Filled" => Some(OrderState::Filled),
            "Rejected" => Some(OrderState::Rejected),
            "Canceled" => Some(OrderState::Canceled),
            "Expired" => Some(OrderState::Expired),
            "Unknown" => Some(OrderState::Unknown),
            _ => None,
        }
    }
}

fn allowed_transitions(from: OrderState, event: &str) -> Option<Vec<OrderState>> {
    match (from, event) {
        (OrderState::New, "risk_approved") => Some(vec![OrderState::Accepted]),
        (OrderState::New, "risk_rejected") => Some(vec![OrderState::Rejected]),
        (OrderState::Accepted, "fill") => {
            Some(vec![OrderState::PartiallyFilled, OrderState::Filled])
        }
        (OrderState::PartiallyFilled, "fill") => {
            Some(vec![OrderState::PartiallyFilled, OrderState::Filled])
        }
        (OrderState::Accepted, "cancel") => Some(vec![OrderState::Canceled]),
        (OrderState::PartiallyFilled, "cancel") => Some(vec![OrderState::Canceled]),
        (OrderState::Accepted, "expire") => Some(vec![OrderState::Expired]),
        (OrderState::PartiallyFilled, "expire") => Some(vec![OrderState::Expired]),
        _ => None,
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OmsError {
    #[error("order not found: {0}")]
    OrderNotFound(u64),
    #[error("duplicate idempotency key: {0}")]
    DuplicateIdempotencyKey(String),
    #[error("illegal state transition: order {0} is {1:?}, event {2}")]
    IllegalStateTransition(u64, OrderState, String),
    #[error("risk rejected order {0}: {1}")]
    RiskRejected(u64, String),
    #[error("terminal order cannot transition: {0}")]
    TerminalOrder(u64),
    #[error("insufficient reservation for order {0}")]
    InsufficientReservation(u64),
    #[error("journal error: {0}")]
    JournalError(String),
    #[error("journal ownership error: {0}")]
    JournalOwnership(String),
    #[error("risk engine error: {0}")]
    RiskEngine(#[from] risk_engine::RiskError),
    #[error("arithmetic overflow")]
    Overflow,
    #[error("fee model unverified")]
    FeeModelUnverified,
    #[error("insufficient available funds for order {0}: required {1}, available {2}")]
    InsufficientAvailableFunds(u64, Money, Money),
    #[error("insufficient holdings for order {0} ({1}): required {2}, available {3}")]
    InsufficientHoldings(u64, String, Qty, Qty),
    #[error("ledger error: {0}")]
    Ledger(#[from] LedgerError),
    #[error("recovery blocked: {0}")]
    RecoveryBlocked(String),
    #[error("recovery inconsistent state: {0}")]
    RecoveryInconsistent(String),
    #[error("identity boundary rejected: {0}")]
    IdentityRejected(String),
    #[error("authoritative session state is not configured; risk-increasing admission blocked")]
    SessionNotConfigured,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub order_id: u64,
    pub idempotency_key: String,
    pub symbol: String,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub filled_qty: Qty,
    #[serde(default)]
    pub fee_policy: FeePolicyVersion,
    #[serde(default)]
    pub bound_fee_model: Option<core_types::fees::BoundFeeModel>,
    #[serde(skip)]
    executed_turnover: Money,
    pub state: OrderState,
    pub reserved_capital: Money,
    pub created_at_ns: u64,
    pub updated_at_ns: u64,
    /// True only for orders admitted through the controlled reduce-only exit path.
    pub reduce_only: bool,
}

impl Order {
    pub fn remaining_qty(&self) -> Qty {
        Qty(self.qty.0.saturating_sub(self.filled_qty.0))
    }

    fn reserves_inventory(&self) -> bool {
        // An unresolved order cannot be assumed canceled. Retain its reservation
        // just as recovery retains cash reservations for unresolved buys.
        self.side == Side::Sell && !self.state.is_terminal()
    }

    fn deduct_sell_reservation(&self, available: i64) -> Result<i64, OmsError> {
        if self.qty.0 <= 0 || self.filled_qty.0 < 0 || self.filled_qty.0 > self.qty.0 {
            return inconsistent(format!("sell order {} has invalid quantities", self.order_id));
        }
        let remaining = self.remaining_qty().0;
        available.checked_sub(remaining).filter(|qty| *qty >= 0).ok_or_else(|| {
            OmsError::RecoveryInconsistent(format!(
                "sell reservations exceed confirmed holdings for {}", self.symbol
            ))
        })
    }

    fn preview_fee(&self, prior: FeeProgress, price: Price, qty: Qty) -> Result<(FeeProgress, FeeBreakdown), OmsError> {
        if self.fee_policy == FeePolicyVersion::LegacyShare20V1 {
            let executed_qty = Qty(prior.executed_qty.0.checked_add(qty.0).ok_or(OmsError::Overflow)?);
            let compatibility = ledger::fee_for_qty(qty).ok_or(OmsError::Overflow)?;
            return Ok((FeeProgress { executed_qty, turnover: Money::ZERO }, FeeBreakdown {
                compatibility, ..FeeBreakdown::default()
            }));
        }
        if (self.side == Side::Buy && price > self.price) || (self.side == Side::Sell && price < self.price) {
            return Err(OmsError::IllegalStateTransition(self.order_id, self.state, "fill outside order limit".into()));
        }
        if self.fee_policy == FeePolicyVersion::BoundRulesV1 {
            let model = self.bound_fee_model.as_ref().ok_or(OmsError::FeeModelUnverified)?;
            return model.preview_fill(self.side, prior, price, qty).ok_or(OmsError::Overflow);
        }
        self.fee_policy.preview_fill(self.side, prior, price, qty).ok_or(OmsError::Overflow)
    }

    fn reservation_after_fill(&self, progress: FeeProgress) -> Result<Money, OmsError> {
        if self.side == Side::Sell {
            return Ok(Money::ZERO);
        }
        let remaining_qty = Qty(self.qty.0.checked_sub(progress.executed_qty.0).ok_or(OmsError::Overflow)?);
        if remaining_qty == Qty::ZERO {
            return Ok(Money::ZERO);
        }
        if self.fee_policy == FeePolicyVersion::BoundRulesV1 {
            let model = self.bound_fee_model.as_ref().ok_or(OmsError::FeeModelUnverified)?;
            return model.remaining_buy_reservation(progress, self.price, remaining_qty).ok_or(OmsError::Overflow);
        }
        if self.fee_policy != FeePolicyVersion::LegacyShare20V1 {
            return self.fee_policy.remaining_buy_reservation(progress, self.price, remaining_qty).ok_or(OmsError::Overflow);
        }
        let filled = Qty(progress.executed_qty.0 - self.filled_qty.0);
        let release = self.fee_policy.buy_reservation(self.price, filled).ok_or(OmsError::Overflow)?;
        self.reserved_capital.checked_sub(release.min(self.reserved_capital)).ok_or(OmsError::Overflow)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub instrument_id: String,
    pub quantity: Qty,
    /// Confirmed holdings currently reserved by active sell orders.
    pub reserved_qty: Qty,
    /// Confirmed holdings available for new sell orders (`quantity - reserved_qty`).
    pub available_qty: Qty,
    pub cost_basis: Money,
    pub avg_price: Price,
}

fn position_from_snapshot(snap: &PositionSnapshot, available_qty: Qty) -> Position {
    let available = Qty(available_qty.0.clamp(0, snap.quantity.0.max(0)));
    let reserved = Qty(snap.quantity.0.checked_sub(available.0).unwrap_or(0).max(0));
    Position {
        instrument_id: snap.instrument_id.clone(),
        quantity: snap.quantity,
        reserved_qty: reserved,
        available_qty: available,
        cost_basis: snap.cost_basis,
        avg_price: snap.avg_cost_price,
    }
}

fn risk_position_from_snapshot(snap: &PositionSnapshot) -> risk_engine::Position {
    risk_engine::Position {
        instrument_id: snap.instrument_id.clone(),
        quantity: snap.quantity,
        avg_price: snap.avg_cost_price,
        cost_basis: snap.cost_basis,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmergencyStopReport {
    pub canceled_order_ids: Vec<u64>,
    pub unknown_order_ids: Vec<u64>,
    pub emergency_locked: bool,
    pub preserved_positions: Vec<Position>,
}

/// Explicit authorization evidence for clearing the emergency latch.
/// The operator boundary is local/offline for now; application
/// authentication integrates here in a later mission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlockAuthorization {
    pub operator_authorized: bool,
    pub financial_state_reconciled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObservationOutcome {
    Complete {
        equity: Money,
        peak_before: Money,
        peak_after: Money,
        /// `peak_after - equity`; `None` means the subtraction overflowed
        /// (fail-closed unknown, treated as breached, never zero).
        mtm_drawdown: Option<Money>,
        /// cost-basis peak - cost-basis equity; `None` means cost equity was
        /// unknown/overflowing or the subtraction overflowed (breached).
        cost_drawdown: Option<Money>,
        breached: bool,
        /// True only when this call's MTM observation newly latched the
        /// risk breaker. A cost-only breach engages the lock via OMS and
        /// leaves this false; key off `breached` for the overall trip.
        breaker_tripped: bool,
    },
    Unknown {
        has_stale: bool,
    },
}

#[derive(Clone, Debug)]
pub struct ReplayCohortInput<'a> {
    pub run_id: u64,
    pub cohort_seq: u64,
    pub dataset_sha256: &'a str,
    pub receive_ms: u64,
    pub now_ns: u64,
    pub symbol: &'a str,
    pub best_bid: Option<market_data::DepthLevel>,
    pub best_ask: Option<market_data::DepthLevel>,
    pub allow_entries: bool,
    pub allow_exits: bool,
    pub market_invalid: bool,
    pub max_eligible_order_id: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayCohortMatchOutcome {
    pub run_id: u64,
    pub cohort_seq: u64,
    pub already_committed: bool,
    pub fills_committed: usize,
    pub filled_order_ids: Vec<u64>,
}

pub const MAX_INTENT_AUDITS: usize = 512;

pub struct OrderManager {
    orders: HashMap<u64, Order>,
    idempotency_map: HashMap<String, u64>,
    next_order_id: u64,
    risk_engine: RiskEngine,
    simulator: Simulator,
    journal: Option<EventJournal>,
    session_id: u64,
    account_id: u64,
    ledger: LedgerAccount,
    total_reserved: Money,
    validated_fee_policy: FeePolicyVersion,
    charge_rule_registry: Option<core_types::fees::ChargeRuleRegistry>,
    fee_resolution_context: Option<core_types::fees::FeeResolutionContext>,
    committed_cohorts: HashMap<(u64, u64), MatcherCohortRecord>,
    max_matcher_run_id: u64,
    recovery_blocked: bool,
    recovery_error: Option<String>,
    paper_capability: PaperExecutionCapability,
    intent_audits: VecDeque<OrderIntentAudit>,
}

pub struct ResolvedOrderFee {
    pub fee_policy: FeePolicyVersion,
    pub bound_fee_model: Option<core_types::fees::BoundFeeModel>,
    pub required_buy_debit: Money,
}

fn inconsistent<T>(msg: String) -> Result<T, OmsError> {
    Err(OmsError::RecoveryInconsistent(msg))
}

fn journal_open_error(error: event_journal::JournalError) -> OmsError {
    match error {
        event_journal::JournalError::Ownership(error) => OmsError::JournalOwnership(error.to_string()),
        error => OmsError::JournalError(error.to_string()),
    }
}

fn side_str(side: Side) -> &'static str {
    match side {
        Side::Buy => "Buy",
        Side::Sell => "Sell",
    }
}
fn parse_side(s: &str) -> Option<Side> {
    match s {
        "Buy" => Some(Side::Buy),
        "Sell" => Some(Side::Sell),
        _ => None,
    }
}

impl OrderManager {
    pub fn new(
        risk_config: risk_engine::RiskConfig,
        journal_path: Option<std::path::PathBuf>,
        session_id: u64,
        sim_start_ns: u64,
    ) -> Result<Self, OmsError> {
        let starting = risk_config.max_capital;
        let account_id = derive_account_id(session_id);
        check_identity_boundaries(session_id, account_id)?;
        Self::new_with_account(
            risk_config,
            journal_path,
            session_id,
            account_id,
            starting,
            sim_start_ns,
        )
    }

    pub fn new_with_account(
        risk_config: risk_engine::RiskConfig,
        journal_path: Option<std::path::PathBuf>,
        session_id: u64,
        account_id: u64,
        starting_capital: Money,
        sim_start_ns: u64,
    ) -> Result<Self, OmsError> {
        check_identity_boundaries(session_id, account_id)?;
        let risk_engine =
            RiskEngine::new_with_starting_capital(risk_config.clone(), starting_capital)
                .map_err(|_| OmsError::Overflow)?;
        let ledger = LedgerAccount::new(account_id, starting_capital);
        match journal_path {
            None => Ok(Self {
                orders: HashMap::new(),
                idempotency_map: HashMap::new(),
                next_order_id: 1,
                risk_engine,
                simulator: Simulator::new(sim_start_ns),
                journal: None,
                session_id,
                account_id,
                ledger,
                total_reserved: Money::ZERO,
                validated_fee_policy: FeePolicyVersion::default(),
                committed_cohorts: HashMap::new(),
                max_matcher_run_id: 0,
                recovery_blocked: false,
                recovery_error: None,
                paper_capability: PaperExecutionCapability::simulation_only(),
                intent_audits: VecDeque::new(),
                charge_rule_registry: None,
                fee_resolution_context: None,
            }),
            Some(p) => {
                let mut journal =
                    EventJournal::open(p).map_err(journal_open_error)?;
                match journal.load_account() {
                    Ok(Some(acct)) => {
                        if acct.id != account_id {
                            return Err(OmsError::RecoveryInconsistent(format!("database bound to account {}, requested {}; sessions must not reuse financial identities", acct.id, account_id)));
                        }
                        if Money(acct.starting_capital) != starting_capital {
                            return Err(OmsError::RecoveryInconsistent(format!("starting capital mismatch: persisted {}, requested {}; create an explicit new simulation account instead", acct.starting_capital, starting_capital.0)));
                        }
                        Self::recover_from_journal(journal, risk_config, session_id, sim_start_ns)
                    },
                    Ok(None) => {
                        journal
                            .record_account(&AccountRecord {
                                id: account_id,
                                name: format!("account-{account_id}"),
                                starting_capital: starting_capital.0,
                                cash_balance: starting_capital.0,
                                realized_pnl: 0,
                                cumulative_fees: 0,
                                reserved_funds: 0,
                            })
                            .map_err(|e| OmsError::JournalError(e.to_string()))?;
                        journal
                            .record_session(SessionRecord {
                                id: session_id,
                                name: format!("session-{session_id}"),
                                account_id: Some(account_id),
                            })
                            .map_err(|e| OmsError::JournalError(e.to_string()))?;
                        let mut oms = Self {
                            orders: HashMap::new(),
                            idempotency_map: HashMap::new(),
                            next_order_id: 1,
                            risk_engine,
                            simulator: Simulator::new(sim_start_ns),
                            journal: Some(journal),
                            session_id,
                            account_id,
                            ledger,
                            total_reserved: Money::ZERO,
                            validated_fee_policy: FeePolicyVersion::default(),
                            committed_cohorts: HashMap::new(),
                            max_matcher_run_id: 0,
                            recovery_blocked: false,
                            recovery_error: None,
                            paper_capability: PaperExecutionCapability::simulation_only(),
                            intent_audits: VecDeque::new(),
                charge_rule_registry: None,
                fee_resolution_context: None,
                        };
                        if oms.journal.as_ref().expect("persistent account journal")
                            .load_emergency_lock().map_err(|error| OmsError::JournalError(error.to_string()))?
                        {
                            oms.risk_engine.engage_emergency_lock();
                        }
                        oms.persist_risk_state()?;
                        Ok(oms)
                    },
                    Err(e) => Err(OmsError::RecoveryInconsistent(e.to_string())),
                }
            }
        }
    }

    pub fn create_new_simulation_account(
        risk_config: risk_engine::RiskConfig,
        journal_path: std::path::PathBuf,
        starting_capital: Money,
        sim_start_ns: u64,
    ) -> Result<Self, OmsError> {
        let account_id = generate_account_id()?;
        let session_id = account_id;
        Self::new_with_account(
            risk_config,
            Some(journal_path),
            session_id,
            account_id,
            starting_capital,
            sim_start_ns,
        )
    }

    pub fn recover(
        risk_config: risk_engine::RiskConfig,
        journal_path: std::path::PathBuf,
        session_id: u64,
        account_id: u64,
        sim_start_ns: u64,
    ) -> Result<Self, OmsError> {
        check_identity_boundaries(session_id, account_id)?;
        let starting = {
            let j = EventJournal::open(&journal_path).map_err(journal_open_error)?;
            match j.load_account() {
                Ok(Some(acct)) => {
                    if acct.id != account_id {
                        return Err(OmsError::RecoveryInconsistent(format!(
                            "database bound to account {}, requested {}",
                            acct.id, account_id
                        )));
                    }
                    Money(acct.starting_capital)
                }
                Ok(None) => {
                    return Err(OmsError::RecoveryInconsistent(
                        "no persisted simulation account to recover".to_string(),
                    ))
                }
                Err(e) => return Err(OmsError::RecoveryInconsistent(e.to_string())),
            }
        };
        Self::new_with_account(
            risk_config,
            Some(journal_path),
            session_id,
            account_id,
            starting,
            sim_start_ns,
        )
    }

    pub fn open_blocked_on_error(
        risk_config: risk_engine::RiskConfig,
        journal_path: Option<std::path::PathBuf>,
        session_id: u64,
        account_id: u64,
        starting_capital: Money,
        sim_start_ns: u64,
    ) -> Result<Self, OmsError> {
        match Self::new_with_account(
            risk_config.clone(),
            journal_path,
            session_id,
            account_id,
            starting_capital,
            sim_start_ns,
        ) {
            Ok(s) => Ok(s),
            Err(error @ OmsError::JournalOwnership(_)) => Err(error),
            Err(e) => {
                let risk_engine =
                    match RiskEngine::new_with_starting_capital(risk_config, starting_capital) {
                        Ok(r) => r,
                        Err(_) => return Err(e),
                    };
                let ledger_start = if starting_capital.0 > 0 {
                    starting_capital
                } else {
                    Money::ZERO
                };
                Ok(Self {
                    orders: HashMap::new(),
                    idempotency_map: HashMap::new(),
                    next_order_id: 1,
                    risk_engine,
                    simulator: Simulator::new(sim_start_ns),
                    journal: None,
                    session_id,
                    account_id,
                    ledger: LedgerAccount::new(account_id, ledger_start),
                    total_reserved: Money::ZERO,
                    validated_fee_policy: FeePolicyVersion::default(),
                    committed_cohorts: HashMap::new(),
                    max_matcher_run_id: 0,
                    recovery_blocked: true,
                    recovery_error: Some(e.to_string()),
                    paper_capability: PaperExecutionCapability::simulation_only(),
                    intent_audits: VecDeque::new(),
                    charge_rule_registry: None,
                    fee_resolution_context: None,
                })
            }
        }
    }

    fn recover_from_journal(
        mut journal: EventJournal,
        risk_config: risk_engine::RiskConfig,
        session_id: u64,
        sim_start_ns: u64,
    ) -> Result<Self, OmsError> {
        let acct = match journal
            .load_account()
            .map_err(|e| OmsError::JournalError(e.to_string()))?
        {
            Some(a) => a,
            None => return inconsistent("no persisted account".to_string()),
        };
        let sessions = journal
            .load_sessions()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        for s in &sessions {
            if s.account_id != Some(acct.id) {
                return inconsistent(format!(
                    "session {} bound to different account {:?}",
                    s.id, s.account_id
                ));
            }
        }
        let order_recs = journal
            .load_orders()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        let fill_recs = journal
            .load_fills()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        let ledger_recs = journal
            .load_ledger()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        let idem_recs = journal
            .load_idempotency()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        let lot_recs = journal
            .load_lots()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        let risk_rec = journal
            .load_risk_state(session_id)
            .map_err(|e| OmsError::JournalError(e.to_string()))?;

        let fee_per = core_types::SIMULATED_FEE_PER_SHARE;
        let mut orders: HashMap<u64, Order> = HashMap::new();
        let mut idem_map: HashMap<String, u64> = HashMap::new();
        let mut expected_reserved_total: i128 = 0;
        for rec in &order_recs {
            let side_s = match &rec.side {
                Some(s) => s.clone(),
                None => {
                    return inconsistent(format!(
                        "order {} missing side (incomplete record)",
                        rec.id
                    ))
                }
            };
            let side = match parse_side(&side_s) {
                Some(s) => s,
                None => return inconsistent(format!("order {} invalid side {:?}", rec.id, side_s)),
            };
            match (rec.fee_policy, rec.bound_fee_model.as_ref()) {
                (FeePolicyVersion::BoundRulesV1, Some(model)) if model.side == side => {}
                (FeePolicyVersion::BoundRulesV1, _) | (_, Some(_)) => {
                    return inconsistent(format!("order {} fee model does not match policy or side", rec.id));
                }
                (_, None) => {}
            }
            let state = match OrderState::parse(&rec.status) {
                Some(s) => s,
                None => {
                    return inconsistent(format!(
                        "order {} unrecognized status {:?}",
                        rec.id, rec.status
                    ))
                }
            };
            let key = match &rec.idempotency_key {
                Some(k) if !k.is_empty() => k.clone(),
                _ => return inconsistent(format!("order {} missing idempotency key", rec.id)),
            };
            if rec.qty <= 0 || rec.price <= 0 {
                return inconsistent(format!("order {} non-positive qty/price", rec.id));
            }
            if rec.filled_qty < 0 || rec.filled_qty > rec.qty {
                return inconsistent(format!("order {} filled_qty out of range", rec.id));
            }
            if rec.reserved_amount < 0 {
                return inconsistent(format!("order {} negative reservation", rec.id));
            }
            let consistent_filled = match state {
                OrderState::Filled => rec.filled_qty == rec.qty,
                OrderState::Accepted => rec.filled_qty == 0,
                OrderState::PartiallyFilled => rec.filled_qty > 0 && rec.filled_qty < rec.qty,
                OrderState::Rejected => rec.filled_qty == 0,
                OrderState::Canceled | OrderState::Expired => rec.filled_qty < rec.qty,
                OrderState::New => rec.filled_qty == 0,
                OrderState::Unknown => rec.filled_qty <= rec.qty,
            };
            if !consistent_filled {
                return inconsistent(format!(
                    "order {} status {:?} inconsistent with filled {}/{}",
                    rec.id, state, rec.filled_qty, rec.qty
                ));
            }
            if state.is_terminal() && rec.reserved_amount != 0 {
                return inconsistent(format!("terminal order {} retains reservation", rec.id));
            }
            let unit = rec.price as i128 + fee_per.0 as i128;
            let full_reserved = unit * rec.qty as i128;
            match (side, state) {
                (Side::Buy, OrderState::Accepted) | (Side::Buy, OrderState::PartiallyFilled) => {
                    let expected = full_reserved - unit * rec.filled_qty as i128;
                    if rec.fee_policy == FeePolicyVersion::LegacyShare20V1 && rec.reserved_amount as i128 != expected {
                        return inconsistent(format!(
                            "order {} reservation {} != expected {}",
                            rec.id, rec.reserved_amount, expected
                        ));
                    }
                }
                (Side::Buy, OrderState::New) => {
                    if rec.reserved_amount != 0 {
                        return inconsistent(format!("order {} New with reservation", rec.id));
                    }
                }
                (Side::Buy, OrderState::Unknown) => {
                    let max_reservation = match (&rec.bound_fee_model, rec.fee_policy) {
                        (Some(model), _) => i128::from(model
                            .buy_reservation(Price(rec.price), Qty(rec.qty))
                            .ok_or(OmsError::Overflow)?.0),
                        (None, FeePolicyVersion::LegacyShare20V1) => full_reserved,
                        (None, policy) => i128::from(policy
                            .buy_reservation(Price(rec.price), Qty(rec.qty))
                            .ok_or(OmsError::Overflow)?.0),
                    };
                    if rec.reserved_amount as i128 > max_reservation {
                        return inconsistent(format!(
                            "order {} Unknown reservation exceeds full",
                            rec.id
                        ));
                    }
                }
                (Side::Sell, _) => {
                    if rec.reserved_amount != 0 && state != OrderState::Unknown {
                        return inconsistent(format!(
                            "sell order {} carries cash reservation",
                            rec.id
                        ));
                    }
                }
                _ => {}
            }
            if side == Side::Buy
                && matches!(
                    state,
                    OrderState::Accepted | OrderState::PartiallyFilled | OrderState::Unknown
                )
            {
                expected_reserved_total += rec.reserved_amount as i128;
            }
            if idem_map.insert(key.clone(), rec.id).is_some() {
                return inconsistent(format!("duplicate idempotency key {}", key));
            }
            orders.insert(
                rec.id,
                Order {
                    order_id: rec.id,
                    idempotency_key: key,
                    symbol: rec.symbol.clone(),
                    side,
                    price: Price(rec.price),
                    qty: Qty(rec.qty),
                    filled_qty: Qty(rec.filled_qty),
                    fee_policy: rec.fee_policy,
                    bound_fee_model: rec.bound_fee_model.clone(),
                    executed_turnover: Money::ZERO,
                    state,
                    reserved_capital: Money(rec.reserved_amount),
                    created_at_ns: rec.created_at_ns.max(0) as u64,
                    updated_at_ns: rec.updated_at_ns.max(0) as u64,
                    reduce_only: rec.reduce_only.unwrap_or(false),
                },
            );
        }

        let mut ledger_by_fill: HashMap<u64, &LedgerEntry> = HashMap::new();
        for e in &ledger_recs {
            if ledger_by_fill.insert(e.fill_id, e).is_some() {
                return inconsistent(format!("duplicate ledger entry for fill {}", e.fill_id));
            }
        }
        if ledger_by_fill.len() != fill_recs.len() {
            return inconsistent(format!(
                "ledger entries {} != fills {}",
                ledger_by_fill.len(),
                fill_recs.len()
            ));
        }

        let mut ledger = LedgerAccount::new(acct.id, Money(acct.starting_capital));
        let mut progress_by_order: HashMap<u64, FeeProgress> = HashMap::new();
        let mut fills_by_order: HashMap<u64, Vec<&FillRecord>> = HashMap::new();
        for fill in &fill_recs {
            let ord = match orders.get(&fill.order_id) {
                Some(o) => o,
                None => {
                    return inconsistent(format!(
                        "fill {} references missing order {}",
                        fill.id.0, fill.order_id
                    ))
                }
            };
            let side_s = match &fill.side {
                Some(s) => s.clone(),
                None => return inconsistent(format!("fill {} missing side", fill.id.0)),
            };
            let side = match parse_side(&side_s) {
                Some(s) => s,
                None => return inconsistent(format!("fill {} invalid side", fill.id.0)),
            };
            if side != ord.side {
                return inconsistent(format!(
                    "fill {} side mismatch with order {}",
                    fill.id.0, fill.order_id
                ));
            }
            if fill.qty <= 0 || fill.price <= 0 {
                return inconsistent(format!("fill {} non-positive qty/price", fill.id.0));
            }
            let cumulative = match fill.cumulative_qty {
                Some(c) => c,
                None => return inconsistent(format!("fill {} missing cumulative_qty", fill.id.0)),
            };
            let fee = match fill.fee_amount {
                Some(f) => f,
                None => return inconsistent(format!("fill {} missing fee_amount", fill.id.0)),
            };
            let prev = progress_by_order.get(&fill.order_id).copied().unwrap_or_default();
            let (progress, components) = ord.preview_fee(prev, Price(fill.price), Qty(fill.qty))
                .map_err(|error| OmsError::RecoveryInconsistent(format!("fill {} fee preview: {error}", fill.id.0)))?;
            let expected_fee = components.total().ok_or_else(|| {
                OmsError::RecoveryInconsistent(format!("fill {} fee overflow", fill.id.0))
            })?;
            if Money(fee) != expected_fee {
                return inconsistent(format!(
                    "fill {} fee {} != expected {}",
                    fill.id.0, fee, expected_fee.0
                ));
            }
            let legacy_missing_components = ord.fee_policy == FeePolicyVersion::LegacyShare20V1
                && fill.fee_components.is_none();
            if !legacy_missing_components && fill.fee_components != Some(components) {
                return inconsistent(format!("fill {} fee components mismatch", fill.id.0));
            }
            if cumulative != progress.executed_qty.0 {
                return inconsistent(format!("fill {} cumulative delta mismatch", fill.id.0));
            }
            if cumulative > ord.qty.0 {
                return inconsistent(format!("fill {} cumulative exceeds order qty", fill.id.0));
            }
            progress_by_order.insert(fill.order_id, progress);
            fills_by_order.entry(fill.order_id).or_default().push(fill);
            let entry = match ledger_by_fill.get(&fill.id.0) {
                Some(e) => *e,
                None => return inconsistent(format!("fill {} missing ledger entry", fill.id.0)),
            };
            let gross = Money(fill.price).checked_mul_i64(fill.qty).ok_or_else(|| {
                OmsError::RecoveryInconsistent(format!("fill {} gross overflow", fill.id.0))
            })?;
            if entry.amount != gross.0 {
                return inconsistent(format!("fill {} ledger amount mismatch", fill.id.0));
            }
            if entry.fee_amount != Some(fee) {
                return inconsistent(format!("fill {} ledger fee mismatch", fill.id.0));
            }
            let effects = ledger
                .apply_charged_fill(
                    fill.id.0,
                    &ord.symbol,
                    side,
                    Qty(fill.qty),
                    Price(fill.price),
                    Money(fee),
                )
                .map_err(|e| {
                    OmsError::RecoveryInconsistent(format!(
                        "replay fill {} failed: {}",
                        fill.id.0, e
                    ))
                })?;
            if entry.cash_delta != Some(effects.cash_delta.0) {
                return inconsistent(format!("fill {} cash_delta mismatch", fill.id.0));
            }
            if entry.realized_pnl_delta != Some(effects.realized_pnl_delta.0) {
                return inconsistent(format!("fill {} realized delta mismatch", fill.id.0));
            }
        }
        for ord in orders.values_mut() {
            let progress = progress_by_order.get(&ord.order_id).copied().unwrap_or_default();
            let cum = progress.executed_qty.0;
            if cum != ord.filled_qty.0 {
                return inconsistent(format!(
                    "order {} filled_qty {} != persisted fills cumulative {}",
                    ord.order_id, ord.filled_qty.0, cum
                ));
            }
            if ord.fee_policy != FeePolicyVersion::LegacyShare20V1 && ord.side == Side::Buy
                && matches!(ord.state, OrderState::Accepted | OrderState::PartiallyFilled)
                && ord.reservation_after_fill(progress)? != ord.reserved_capital
            {
                return inconsistent(format!("order {} versioned reservation mismatch", ord.order_id));
            }
            ord.executed_turnover = progress.turnover;
        }
        if ledger.cash_balance.0 != acct.cash_balance {
            return inconsistent(format!(
                "cash snapshot mismatch: persisted {}, replayed {}",
                acct.cash_balance, ledger.cash_balance.0
            ));
        }
        if ledger.realized_pnl.0 != acct.realized_pnl {
            return inconsistent(format!("realized snapshot mismatch"));
        }
        if ledger.cumulative_fees.0 != acct.cumulative_fees {
            return inconsistent(format!("fees snapshot mismatch"));
        }
        if expected_reserved_total != acct.reserved_funds as i128 {
            return inconsistent(format!(
                "reserved snapshot mismatch: persisted {}, recomputed {}",
                acct.reserved_funds, expected_reserved_total
            ));
        }

        let mut seen_symbols: HashSet<String> = HashSet::new();
        for ord in orders.values() {
            seen_symbols.insert(ord.symbol.clone());
        }
        let mut expected_lots_cmp = Vec::new();
        for symbol in &seen_symbols {
            for lot in ledger.lots_for(symbol) {
                expected_lots_cmp.push((
                    lot.fill_id,
                    symbol.clone(),
                    lot.quantity.0,
                    lot.unit_cost.0,
                    lot.sequence as i64,
                    lot.extra_cost_qty.0,
                ));
            }
        }
        expected_lots_cmp.sort_by_key(|x| x.0);
        let fill_session: HashMap<u64, u64> = {
            let mut m = HashMap::new();
            for f in &fill_recs {
                if let Some(o) = orders.get(&f.order_id) {
                    m.insert(
                        f.id.0,
                        order_recs
                            .iter()
                            .find(|r| r.id == o.order_id)
                            .map(|r| r.session_id)
                            .unwrap_or(session_id),
                    );
                }
            }
            m
        };
        let mut actual_cmp: Vec<_> = lot_recs
            .iter()
            .map(|l| {
                (
                    l.fill_id,
                    l.symbol.clone(),
                    l.qty_remaining,
                    l.unit_cost,
                    l.sequence,
                    l.extra_cost_qty,
                )
            })
            .collect();
        actual_cmp.sort_by_key(|x| x.0);
        if expected_lots_cmp != actual_cmp {
            return inconsistent(format!(
                "position lots mismatch: persisted {:?} replayed {:?}",
                actual_cmp, expected_lots_cmp
            ));
        }
        for l in &lot_recs {
            if l.account_id != acct.id {
                return inconsistent(format!("lot fill {} account mismatch", l.fill_id));
            }
            if let Some(&s) = fill_session.get(&l.fill_id) {
                if l.session_id != s {
                    return inconsistent(format!("lot fill {} session mismatch", l.fill_id));
                }
            }
        }

        let scope = format!("account-{}", acct.id);
        let mut decisions: HashMap<String, RiskDecision> = HashMap::new();
        for rec in &idem_recs {
            if rec.scope != scope {
                return inconsistent(format!("idempotency scope mismatch {:?}", rec.scope));
            }
            let oid = match rec.order_id {
                Some(v) => v,
                None => {
                    return inconsistent(format!("idempotency record {} missing order", rec.key))
                }
            };
            let ord = match orders.get(&oid) {
                Some(o) => o,
                None => {
                    return inconsistent(format!(
                        "idempotency key {} references missing order",
                        rec.key
                    ))
                }
            };
            if ord.idempotency_key != rec.key {
                return inconsistent(format!("idempotency key {} mismatch", rec.key));
            }
            let decision = match serde_json::from_str::<RiskDecision>(&rec.decision) {
                Ok(d) => d,
                Err(_) => {
                    if ord.state == OrderState::Rejected {
                        RiskDecision::Rejected {
                            reason: RejectionReason::InvalidMarketData {
                                detail: rec.decision.clone(),
                            },
                        }
                    } else {
                        RiskDecision::Approved
                    }
                }
            };
            decisions.insert(rec.key.clone(), decision);
        }
        for ord in orders.values() {
            if (!decisions.contains_key(&ord.idempotency_key)) && !idem_recs.is_empty() {
                return inconsistent(format!("order {} missing idempotency record", ord.order_id));
            }
        }

        let mut available_by_symbol: HashMap<&str, i64> = HashMap::new();
        for order in orders.values().filter(|order| order.reserves_inventory()) {
            let symbol = order.symbol.as_str();
            let available = match available_by_symbol.get(symbol) {
                Some(&available) => available,
                None => ledger.checked_held_quantity(symbol).ok_or_else(|| {
                    OmsError::RecoveryInconsistent(format!("invalid confirmed holdings for {symbol}"))
                })?,
            };
            available_by_symbol.insert(symbol, order.deduct_sell_reservation(available)?);
        }
        let positions_snap = ledger.positions();
        let positions_map: HashMap<String, risk_engine::Position> = positions_snap
            .iter()
            .map(|p| (p.instrument_id.clone(), risk_position_from_snapshot(p)))
            .collect();
        let equity_cost: i128 = ledger.cash_balance.0 as i128
            + positions_snap
                .iter()
                .map(|p| p.cost_basis.0 as i128)
                .sum::<i128>();
        let cost_equity = money_from_i128(equity_cost).ok_or(OmsError::Overflow)?;
        let opening_equity = Money(acct.starting_capital);
        let durable_lock = journal.load_emergency_lock()
            .map_err(|error| OmsError::JournalError(error.to_string()))?;
        let (locked, mtm_peak, cost_peak, daily_pnl) = match &risk_rec {
            Some(r) => {
                if r.cash_balance != ledger.cash_balance.0
                    || r.reserved_funds as i128 != expected_reserved_total
                    || r.realized_pnl != ledger.realized_pnl.0
                    || r.cumulative_fees != ledger.cumulative_fees.0
                {
                    return inconsistent(
                        "risk state snapshot mismatch with replayed ledger".to_string(),
                    );
                }
                (
                    durable_lock || r.emergency_locked,
                    opening_equity.max(Money(r.max_peak_equity)),
                    opening_equity.max(cost_equity).max(Money(r.max_cost_basis_equity)),
                    Money(r.daily_realized_pnl),
                )
            }
            None => {
                if !orders.is_empty() {
                    return inconsistent("risk state missing for persisted session".to_string());
                }
                (
                    durable_lock,
                    opening_equity,
                    opening_equity.max(cost_equity),
                    Money::ZERO,
                )
            }
        };

        let risk_engine =
            RiskEngine::new_with_starting_capital(risk_config, Money(acct.starting_capital))
                .map_err(|_| OmsError::Overflow)?;
        risk_engine
            .restore_state(
                ledger.cash_balance,
                Money(expected_reserved_total as i64),
                ledger.realized_pnl,
                daily_pnl,
                ledger.cumulative_fees,
                positions_map,
                locked,
                mtm_peak,
                cost_peak,
                decisions,
            )
            .map_err(|e| OmsError::RecoveryInconsistent(e.to_string()))?;

        let mut simulator = Simulator::new(sim_start_ns);
        for ord in orders.values() {
            if ord.filled_qty.0 > 0 {
                simulator.seed_cumulative_fill(ord.order_id, ord.filled_qty);
            }
        }
        let next_order_id = orders.keys().max().map(|m| m + 1).unwrap_or(1);

        journal
            .record_session(SessionRecord {
                id: session_id,
                name: format!("session-{session_id}"),
                account_id: Some(acct.id),
            })
            .map_err(|e| OmsError::JournalError(e.to_string()))?;

        let cohort_recs = journal
            .load_matcher_cohorts()
            .map_err(|e| OmsError::JournalError(e.to_string()))?;
        let mut committed_cohorts: HashMap<(u64, u64), MatcherCohortRecord> = HashMap::new();
        let mut max_seq_by_run: HashMap<u64, u64> = HashMap::new();
        let mut max_matcher_run_id: u64 = 0;
        let mut total_cohort_fills: u64 = 0;
        for rec in cohort_recs {
            if rec.run_id == 0
                || rec.cohort_seq == 0
                || rec.dataset_sha256.len() != 64
                || !rec.dataset_sha256.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return inconsistent(format!(
                    "invalid matcher cohort record ({}, {})",
                    rec.run_id, rec.cohort_seq
                ));
            }
            if let Some(&prev) = max_seq_by_run.get(&rec.run_id) {
                if rec.cohort_seq <= prev {
                    return inconsistent(format!(
                        "non-monotonic matcher cohort_seq {} for run {}",
                        rec.cohort_seq, rec.run_id
                    ));
                }
            }
            total_cohort_fills = total_cohort_fills
                .checked_add(rec.fills_committed)
                .ok_or(OmsError::Overflow)?;
            if total_cohort_fills > fill_recs.len() as u64 {
                return inconsistent(format!(
                    "matcher cohort fills {} exceed persisted fills {}",
                    total_cohort_fills,
                    fill_recs.len()
                ));
            }
            max_seq_by_run.insert(rec.run_id, rec.cohort_seq);
            max_matcher_run_id = max_matcher_run_id.max(rec.run_id);
            committed_cohorts.insert((rec.run_id, rec.cohort_seq), rec);
        }

        Ok(Self {
            orders,
            idempotency_map: idem_map,
            next_order_id,
            risk_engine,
            simulator,
            journal: Some(journal),
            session_id,
            account_id: acct.id,
            ledger,
            total_reserved: Money(expected_reserved_total as i64),
            validated_fee_policy: FeePolicyVersion::default(),
            committed_cohorts,
            max_matcher_run_id,
            recovery_blocked: false,
            recovery_error: None,
            paper_capability: PaperExecutionCapability::simulation_only(),
            intent_audits: VecDeque::new(),
            charge_rule_registry: None,
            fee_resolution_context: None,
        })
    }

    pub fn paper_capability(&self) -> PaperExecutionCapability {
        self.paper_capability
    }

    pub fn intent_audits(&self) -> &VecDeque<OrderIntentAudit> {
        &self.intent_audits
    }

    #[allow(clippy::too_many_arguments)]
    fn record_intent_audit(
        &mut self,
        idempotency_key: &str,
        symbol: &str,
        side: Side,
        qty: Qty,
        price: Price,
        now_ns: u64,
        outcome: OrderIntentOutcome,
    ) {
        if self.intent_audits.len() >= MAX_INTENT_AUDITS {
            self.intent_audits.pop_front();
        }
        self.intent_audits.push_back(OrderIntentAudit::new(
            self.paper_capability,
            idempotency_key.to_string(),
            symbol.to_string(),
            side,
            qty,
            price,
            now_ns,
            outcome,
        ));
    }

    fn persist_risk_state(&mut self) -> Result<(), OmsError> {
        if self.journal.is_none() {
            return Ok(());
        }
        let st = self.risk_engine.get_session_state();
        let rec = RiskStateRecord {
            session_id: self.session_id,
            emergency_locked: st.emergency_locked,
            daily_realized_pnl: st.daily_pnl.0,
            realized_pnl: st.realized_pnl.0,
            max_peak_equity: st.max_peak_equity.0,
            max_cost_basis_equity: st.max_cost_basis_equity.0,
            cash_balance: st.cash_balance.0,
            reserved_funds: st.reserved_capital.0,
            cumulative_fees: st.cumulative_fees.0,
        };
        if let Some(j) = &mut self.journal {
            if let Err(error) = j.save_risk_state(&rec) {
                let message = error.to_string();
                self.recovery_blocked = true;
                self.recovery_error = Some(message.clone());
                return Err(OmsError::JournalError(message));
            }
        }
        Ok(())
    }

    fn account_snapshot(&self, reserved_total: Money, ledger: &LedgerAccount) -> AccountSnapshot {
        AccountSnapshot {
            account_id: self.account_id,
            cash_balance: ledger.cash_balance.0,
            realized_pnl: ledger.realized_pnl.0,
            cumulative_fees: ledger.cumulative_fees.0,
            reserved_funds: reserved_total.0,
        }
    }

    fn check_not_blocked(&self) -> Result<(), OmsError> {
        if self.recovery_blocked {
            return Err(OmsError::RecoveryBlocked(
                self.recovery_error
                    .clone()
                    .unwrap_or_else(|| "recovery failed".to_string()),
            ));
        }
        Ok(())
    }

    pub fn is_recovery_blocked(&self) -> bool {
        self.recovery_blocked
    }
    pub fn recovery_error(&self) -> Option<&str> {
        self.recovery_error.as_deref()
    }
    pub fn account_id(&self) -> u64 {
        self.account_id
    }
    pub fn session_id(&self) -> u64 {
        self.session_id
    }
    pub fn ledger(&self) -> &LedgerAccount {
        &self.ledger
    }
    pub fn order_count(&self) -> usize {
        self.orders.len()
    }

    /// Confirmed long inventory less outstanding sell reservations.
    /// Invalid inventory is displayed as zero; admission reports the integrity error.
    pub fn sellable_quantity(&self, symbol: &str) -> Qty {
        self.checked_sellable_quantity(symbol).unwrap_or(Qty::ZERO)
    }

    fn checked_sellable_quantity(&self, symbol: &str) -> Result<Qty, OmsError> {
        let held = self.ledger.checked_held_quantity(symbol).ok_or_else(|| {
            OmsError::RecoveryInconsistent(format!("invalid confirmed holdings for {symbol}"))
        })?;
        self.orders.values()
            .filter(|order| order.symbol == symbol && order.reserves_inventory())
            .try_fold(held, |available, order| order.deduct_sell_reservation(available))
            .map(Qty)
    }

    pub fn get_order(&self, order_id: u64) -> Option<&Order> {
        self.orders.get(&order_id)
    }
    pub fn total_reserved(&self) -> Money {
        self.total_reserved
    }

    pub fn max_matcher_run_id(&self) -> u64 {
        self.max_matcher_run_id
    }

    /// Match resting eligible orders for one validated replay cohort against
    /// top-of-book depth using deterministic price-time priority and single-use
    /// liquidity per side. All proposed fills and the durable `matcher_cohorts`
    /// cursor commit atomically in one SQLite transaction before any in-memory
    /// or risk-mirror state changes.
    pub fn match_replay_cohort(
        &mut self,
        input: &ReplayCohortInput<'_>,
    ) -> Result<ReplayCohortMatchOutcome, OmsError> {
        self.check_not_blocked()?;
        if input.run_id == 0 || input.cohort_seq == 0 {
            return Err(OmsError::RecoveryInconsistent(
                "matcher cohort run_id and cohort_seq must be > 0".into(),
            ));
        }
        let digest = input.dataset_sha256.to_ascii_lowercase();
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(OmsError::RecoveryInconsistent(
                "matcher cohort dataset_sha256 must be 64 hex characters".into(),
            ));
        }

        if let Some(existing) = self.committed_cohorts.get(&(input.run_id, input.cohort_seq)) {
            if existing.dataset_sha256.eq_ignore_ascii_case(&digest)
                && existing.receive_ms == input.receive_ms
                && existing.symbol == input.symbol
            {
                return Ok(ReplayCohortMatchOutcome {
                    run_id: input.run_id,
                    cohort_seq: input.cohort_seq,
                    already_committed: true,
                    fills_committed: 0,
                    filled_order_ids: Vec::new(),
                });
            }
            return Err(OmsError::RecoveryInconsistent(
                "matcher cohort identity mismatch".into(),
            ));
        }
        if self
            .committed_cohorts
            .keys()
            .any(|&(r, s)| r == input.run_id && s >= input.cohort_seq)
        {
            return Err(OmsError::RecoveryInconsistent(
                "non-monotonic matcher cohort_seq".into(),
            ));
        }

        // Fail closed on gaps, stale marks, or faulted replay state without
        // consuming liquidity or mutating orders.
        if input.market_invalid {
            return Ok(ReplayCohortMatchOutcome {
                run_id: input.run_id,
                cohort_seq: input.cohort_seq,
                already_committed: false,
                fills_committed: 0,
                filled_order_ids: Vec::new(),
            });
        }

        let durable_lock = match &self.journal {
            Some(j) => j
                .load_emergency_lock()
                .map_err(|e| OmsError::JournalError(e.to_string()))?,
            None => false,
        };
        let locked = self.risk_engine.get_session_state().emergency_locked || durable_lock;

        let pre_cohort_orders: Vec<&Order> = self
            .orders
            .values()
            .filter(|o| {
                o.symbol == input.symbol
                    && matches!(o.state, OrderState::Accepted | OrderState::PartiallyFilled)
                    && input
                        .max_eligible_order_id
                        .map_or(true, |max_id| o.order_id <= max_id)
            })
            .collect();

        let mut planned: Vec<(Side, replay_match_plan::ProposedFill)> = Vec::new();
        if !locked && input.allow_entries {
            if let Some(ask) = input.best_ask {
                for fill in replay_match_plan::plan_level(
                    pre_cohort_orders.iter().copied(),
                    input.symbol,
                    Side::Buy,
                    ask,
                ) {
                    planned.push((Side::Buy, fill));
                }
            }
        }
        if input.allow_exits {
            if let Some(bid) = input.best_bid {
                let sell_orders = pre_cohort_orders
                    .iter()
                    .copied()
                    .filter(|o| !locked || o.reduce_only);
                for fill in replay_match_plan::plan_level(
                    sell_orders,
                    input.symbol,
                    Side::Sell,
                    bid,
                ) {
                    planned.push((Side::Sell, fill));
                }
            }
        }

        struct StagedCohortFill {
            order_id: u64,
            side: Side,
            release: Money,
            fee: Money,
            cash_delta: Money,
            realized_pnl_delta: Money,
            risk_position: Option<risk_engine::Position>,
            fill: FillRecord,
            ledger: LedgerEntry,
            order_update: OrderStateUpdate,
            account: AccountSnapshot,
            lots: Vec<LotRecord>,
            risk: RiskStateRecord,
        }

        let mut preview_ledger = self.ledger.clone();
        let mut preview_reserved = self.total_reserved;
        let mut preview_orders = self.orders.clone();
        let st = self.risk_engine.get_session_state();
        let mut running_daily = st.daily_pnl;
        let mut running_realized = st.realized_pnl;
        let mut running_cash = st.cash_balance;
        let mut running_fees = st.cumulative_fees;
        let running_mtm_peak = st.max_peak_equity;
        let mut running_cost_peak = st.max_cost_basis_equity;
        let mut staged: Vec<StagedCohortFill> = Vec::with_capacity(planned.len());

        for (side, prop) in planned {
            let ord = preview_orders
                .get(&prop.order_id)
                .cloned()
                .ok_or(OmsError::OrderNotFound(prop.order_id))?;
            if prop.cumulative_qty.0 <= ord.filled_qty.0 || prop.cumulative_qty.0 > ord.qty.0 {
                return Err(OmsError::IllegalStateTransition(
                    prop.order_id,
                    ord.state,
                    format!(
                        "invalid cohort fill cumulative {} for order qty {}",
                        prop.cumulative_qty.0, ord.qty.0
                    ),
                ));
            }
            let delta = Qty(prop.cumulative_qty.0 - ord.filled_qty.0);
            let new_state = if prop.cumulative_qty.0 >= ord.qty.0 {
                OrderState::Filled
            } else {
                OrderState::PartiallyFilled
            };
            let fill_id = PersistentEventIdentity::try_new()
                .map_err(|error| OmsError::JournalError(error.to_string()))?;
            let prior = FeeProgress {
                executed_qty: ord.filled_qty,
                turnover: ord.executed_turnover,
            };
            let (fee_progress, components) = ord.preview_fee(prior, prop.price, delta)?;
            let fee = components.total().ok_or(OmsError::Overflow)?;
            let effects = preview_ledger
                .apply_charged_fill(fill_id.0, input.symbol, side, delta, prop.price, fee)
                .map_err(|e| match e {
                    LedgerError::InsufficientHoldings {
                        symbol: s,
                        required,
                        available,
                    } => OmsError::InsufficientHoldings(prop.order_id, s, required, available),
                    other => OmsError::Ledger(other),
                })?;

            let new_reserved_this = ord.reservation_after_fill(fee_progress)?;
            let release = ord
                .reserved_capital
                .checked_sub(new_reserved_this)
                .filter(|amount| amount.0 >= 0)
                .ok_or(OmsError::Overflow)?;
            preview_reserved = preview_reserved
                .checked_sub(release)
                .ok_or(OmsError::Overflow)?;
            if preview_ledger.cash_balance < preview_reserved {
                return Err(OmsError::InsufficientAvailableFunds(
                    prop.order_id,
                    preview_reserved,
                    preview_ledger.cash_balance,
                ));
            }

            let snap = self.account_snapshot(preview_reserved, &preview_ledger);
            let upd = OrderStateUpdate {
                order_id: prop.order_id,
                status: new_state.as_str().to_string(),
                filled_qty: prop.cumulative_qty.0,
                reserved_amount: new_reserved_this.0,
                updated_at_ns: i64_ns(input.now_ns),
            };
            let fill_rec = FillRecord {
                id: fill_id,
                order_id: prop.order_id,
                qty: delta.0,
                price: prop.price.0,
                classification: "SIMULATION_ONLY".to_string(),
                side: Some(side_str(side).to_string()),
                fee_amount: Some(effects.fee.0),
                cumulative_qty: Some(prop.cumulative_qty.0),
                fee_components: Some(components),
            };
            let ledger_rec = LedgerEntry {
                id: fill_id.0,
                fill_id: fill_id.0,
                amount: effects.gross.0,
                classification: "SIMULATION_ONLY".to_string(),
                fee_amount: Some(effects.fee.0),
                cash_delta: Some(effects.cash_delta.0),
                realized_pnl_delta: Some(effects.realized_pnl_delta.0),
                entry_kind: if side == Side::Buy {
                    "BuyFill".to_string()
                } else {
                    "SellFill".to_string()
                },
            };
            let lots: Vec<LotRecord> = preview_ledger
                .lots_for(input.symbol)
                .iter()
                .map(|l| LotRecord {
                    fill_id: l.fill_id,
                    session_id: self.session_id,
                    account_id: self.account_id,
                    symbol: input.symbol.to_string(),
                    qty_remaining: l.quantity.0,
                    unit_cost: l.unit_cost.0,
                    sequence: l.sequence as i64,
                    extra_cost_qty: l.extra_cost_qty.0,
                })
                .collect();

            running_daily = running_daily
                .checked_add(effects.realized_pnl_delta)
                .ok_or(OmsError::Overflow)?;
            running_realized = running_realized
                .checked_add(effects.realized_pnl_delta)
                .ok_or(OmsError::Overflow)?;
            running_cash = running_cash
                .checked_add(effects.cash_delta)
                .ok_or(OmsError::Overflow)?;
            running_fees = running_fees
                .checked_add(effects.fee)
                .ok_or(OmsError::Overflow)?;
            let next_cost_peak = Self::projected_cost_peak(&preview_ledger, running_cost_peak)?;
            running_cost_peak = Money(next_cost_peak);

            let risk_rec = RiskStateRecord {
                session_id: self.session_id,
                emergency_locked: locked,
                daily_realized_pnl: running_daily.0,
                realized_pnl: running_realized.0,
                max_peak_equity: running_mtm_peak.0,
                max_cost_basis_equity: next_cost_peak,
                cash_balance: running_cash.0,
                reserved_funds: preview_reserved.0,
                cumulative_fees: running_fees.0,
            };

            if let Some(o) = preview_orders.get_mut(&prop.order_id) {
                o.filled_qty = prop.cumulative_qty;
                o.executed_turnover = fee_progress.turnover;
                o.reserved_capital = new_reserved_this;
                o.state = new_state;
                o.updated_at_ns = input.now_ns;
            }
            staged.push(StagedCohortFill {
                order_id: prop.order_id,
                side,
                release,
                fee: effects.fee,
                cash_delta: effects.cash_delta,
                realized_pnl_delta: effects.realized_pnl_delta,
                risk_position: preview_ledger
                    .position(input.symbol)
                    .map(|position| risk_position_from_snapshot(&position)),
                fill: fill_rec,
                ledger: ledger_rec,
                order_update: upd,
                account: snap,
                lots,
                risk: risk_rec,
            });
        }

        let cohort_record = MatcherCohortRecord {
            run_id: input.run_id,
            cohort_seq: input.cohort_seq,
            dataset_sha256: digest,
            receive_ms: input.receive_ms,
            symbol: input.symbol.to_string(),
            fills_committed: staged.len() as u64,
        };

        let newly_committed = if let Some(j) = &mut self.journal {
            let bundles: Vec<CohortFillBundle<'_>> = staged
                .iter()
                .map(|s| CohortFillBundle {
                    fill: &s.fill,
                    ledger: &s.ledger,
                    order_update: &s.order_update,
                    account: &s.account,
                    lots_symbol: input.symbol,
                    lots_for_symbol: &s.lots,
                    risk: Some(&s.risk),
                })
                .collect();
            j.record_matcher_cohort_and_fills(&cohort_record, &bundles)
                .map_err(|e| OmsError::JournalError(e.to_string()))?
        } else {
            true
        };

        if !newly_committed {
            return Ok(ReplayCohortMatchOutcome {
                run_id: input.run_id,
                cohort_seq: input.cohort_seq,
                already_committed: true,
                fills_committed: 0,
                filled_order_ids: Vec::new(),
            });
        }

        self.ledger = preview_ledger;
        self.total_reserved = preview_reserved;
        self.orders = preview_orders;
        self.max_matcher_run_id = self.max_matcher_run_id.max(input.run_id);
        self.committed_cohorts
            .insert((input.run_id, input.cohort_seq), cohort_record);

        let mut filled_order_ids = Vec::with_capacity(staged.len());
        let fills_committed = staged.len();
        for s in staged {
            filled_order_ids.push(s.order_id);
            if s.side == Side::Buy && s.release.0 > 0 {
                if let Err(error) = self.risk_engine.release_reservation(s.release) {
                    self.recovery_blocked = true;
                    self.recovery_error =
                        Some(format!("post-commit reservation release failed: {error}"));
                    return Err(OmsError::RiskEngine(error));
                }
            }
            // Cash and position must describe the same committed fill prefix.
            if let Err(error) = self.risk_engine.apply_ledger_fill(
                input.symbol,
                s.fee,
                s.cash_delta,
                s.realized_pnl_delta,
                s.risk_position,
            ) {
                self.recovery_blocked = true;
                self.recovery_error =
                    Some(format!("post-commit risk mirror update failed: {error}"));
                return Err(OmsError::RiskEngine(error));
            }
        }

        Ok(ReplayCohortMatchOutcome {
            run_id: input.run_id,
            cohort_seq: input.cohort_seq,
            already_committed: false,
            fills_committed,
            filled_order_ids,
        })
    }

    /// Applies to future validated paper orders; an accepted order retains its version.
    pub fn set_validated_fee_policy(&mut self, policy: FeePolicyVersion) {
        self.validated_fee_policy = policy;
    }
    pub fn set_charge_rule_registry(&mut self, r: core_types::fees::ChargeRuleRegistry) {
        self.charge_rule_registry = Some(r);
    }
    pub fn set_fee_resolution_context(&mut self, c: core_types::fees::FeeResolutionContext) {
        self.fee_resolution_context = Some(c);
    }

    pub fn resolve_and_bind_order_fee(
        &self,
        requested_policy: FeePolicyVersion,
        side: Side,
        price: Price,
        qty: Qty,
    ) -> Result<ResolvedOrderFee, OmsError> {
        if requested_policy != FeePolicyVersion::BoundRulesV1 {
            let required_buy_debit = if side == Side::Buy && qty.0 > 0 && price.0 > 0 {
                requested_policy.buy_reservation(price, qty).ok_or(OmsError::Overflow)?
            } else {
                Money::ZERO
            };
            return Ok(ResolvedOrderFee { fee_policy: requested_policy, bound_fee_model: None, required_buy_debit });
        }
        if qty.0 <= 0 || price.0 <= 0 {
            return Err(OmsError::FeeModelUnverified);
        }
        let registry = self.charge_rule_registry.as_ref().ok_or(OmsError::FeeModelUnverified)?;
        let mut context = self.fee_resolution_context.clone().ok_or(OmsError::FeeModelUnverified)?;
        context.side = side;
        let model = registry.resolve_bound_fee_model(&context).map_err(|_| OmsError::FeeModelUnverified)?;
        if model.to_bounded_json().is_none() {
            return Err(OmsError::FeeModelUnverified);
        }
        let required_buy_debit = if side == Side::Buy {
            model.buy_reservation(price, qty).ok_or(OmsError::Overflow)?
        } else {
            let turnover = price.checked_mul_qty_money(qty).ok_or(OmsError::Overflow)?;
            model.cumulative_fee(side, FeeProgress { executed_qty: qty, turnover })
                .and_then(|fee| fee.total()).ok_or(OmsError::Overflow)?;
            Money::ZERO
        };
        Ok(ResolvedOrderFee {
            fee_policy: requested_policy,
            bound_fee_model: Some(model),
            required_buy_debit,
        })
    }

    /// Installs authoritative session evidence. Once set, the risk engine's
    /// session gate stays required for every admission path: risk-increasing
    /// orders are rejected unless the status is `Open`.
    pub fn set_session_status(&mut self, status: SessionStatus) {
        self.risk_engine.set_session_gate(true, status);
    }

    pub fn session_status(&self) -> (bool, SessionStatus) {
        self.risk_engine.session_gate()
    }

    /// Shared duplicate-submission check used by every submission path.
    /// Returns `None` for a new key; otherwise the outcome for an existing one:
    /// a conflicting payload is rejected, a latched emergency lock refuses to
    /// re-authorize a cached approval, a previously rejected order is never
    /// re-dispatched, and a live order is returned idempotently.
    fn existing_submission(
        &self,
        idempotency_key: &str,
        symbol: &str,
        side: Side,
        price: Price,
        qty: Qty,
    ) -> Option<Result<u64, OmsError>> {
        let existing_id = *self.idempotency_map.get(idempotency_key)?;
        let existing = match self.orders.get(&existing_id) {
            Some(o) => o,
            None => return Some(Err(OmsError::OrderNotFound(existing_id))),
        };
        if existing.symbol != symbol || existing.side != side || existing.qty != qty || existing.price != price {
            return Some(Err(OmsError::DuplicateIdempotencyKey(idempotency_key.to_string())));
        }
        if self.risk_engine.is_emergency_locked() && !existing.reduce_only {
            return Some(Err(OmsError::RiskRejected(existing_id, "emergency lock engaged; cached approval is not re-authorized".to_string())));
        }
        if existing.state == OrderState::Rejected {
            return Some(Err(OmsError::RiskRejected(existing_id, "previously rejected order is not re-dispatched".to_string())));
        }
        Some(Ok(existing.order_id))
    }
    pub fn simulator_clock(&self) -> u64 {
        self.simulator.clock().now_ns
    }
    pub fn available_funds(&self) -> Option<Money> {
        self.ledger.cash_balance.checked_sub(self.total_reserved)
    }

    pub fn get_position(&self, instrument_id: &str) -> Option<Position> {
        self.ledger.position(instrument_id).map(|s| {
            let available = self.checked_sellable_quantity(&s.instrument_id).unwrap_or(Qty::ZERO);
            position_from_snapshot(&s, available)
        })
    }

    pub fn positions(&self) -> Vec<Position> {
        self.ledger
            .positions()
            .iter()
            .map(|s| {
                let available = self.checked_sellable_quantity(&s.instrument_id).unwrap_or(Qty::ZERO);
                position_from_snapshot(s, available)
            })
            .collect()
    }

    #[cfg(test)]
    pub fn financial_summary(
        &self,
        marks: &[MarkSnapshot],
        now_ms: u64,
        max_mark_age_ms: u64,
    ) -> FinancialSummary {
        self.ledger
            .summary(self.total_reserved, marks, now_ms, max_mark_age_ms)
    }

    /// Fail-closed valuation over W14 checked, normalization-produced marks.
    /// Requires `&UsableMark` values constructible only inside `market-data`;
    /// freshness is re-checked here at `risk_now_ms`. Returns `ValuedFinancialSummary`
    /// whose `complete` flag is `true` only when every held FIFO position has
    /// exactly one fresh valid mark; aggregate MTM fields stay `None` (unknown)
    /// under incomplete coverage. Legacy `financial_summary` remains for explicit
    /// demo use only.
    pub fn valued_financial_summary(
        &self,
        marks: &[&market_data::UsableMark],
        risk_now_ms: u64,
    ) -> ValuedFinancialSummary {
        self.ledger
            .summary_with_usable_marks(self.total_reserved, marks, risk_now_ms)
    }

    /// Valuation from risk-boundary `RiskMarkSnapshot` copies. The embedded
    /// `quality()` is not trusted: this path re-requires `Fresh`, a yielding
    /// source class, a positive price, and
    /// `risk_now_ms - source_time_ms <= min(caller_max_age_ms, mark.max_mark_age_ms())`
    /// with `1 <= effective_max <= HARD_MAX_MARK_AGE_MS`. Any failure yields an
    /// unknown (incomplete) summary rather than a fabricated price.
    pub fn valued_financial_summary_with_risk_marks(
        &self,
        marks: &[&market_data::RiskMarkSnapshot],
        risk_now_ms: u64,
        caller_max_age_ms: u64,
    ) -> ValuedFinancialSummary {
        self.ledger.summary_with_risk_marks(
            self.total_reserved, marks, risk_now_ms, caller_max_age_ms,
        )
    }

    /// Valuation resolving marks through explicit `(stream_id, instrument_id)`
    /// bindings. Each held instrument must be bound to exactly one stream; zero
    /// bindings is `Missing`, two or more is `DuplicateMarks`. The stored mark
    /// is taken via `Normalizer::mark` and freshness-checked, so stale/future
    /// marks stay unknown.
    pub fn valued_financial_summary_with_normalizer(
        &self,
        normalizer: &market_data::Normalizer,
        bindings: &[(String, String)],
        risk_now_ms: u64,
    ) -> ValuedFinancialSummary {
        self.ledger.summary_with_normalizer(
            self.total_reserved, normalizer, bindings, risk_now_ms,
        )
    }

    /// Observe validated marks from a `ValuedFinancialSummary` through the
    /// risk engine's validated-MTM observer (`observe_validated_mtm`).
    /// Only a `Complete` summary with a present aggregate equity is
    /// observed; incomplete/stale/missing/duplicate/invalid/overflowing
    /// coverage is `Unknown` here and never ratchets the peak or latches.
    ///
    /// Drawdowns are strict: observer overflow is `None` (never coerced
    /// to zero) and counts as breached; the cost-basis leg is likewise
    /// `None` (unknown/overflow) = breached.
    ///
    /// Durability ordering on breach: peak+lock are persisted atomically
    /// (`persist_risk_state`, one upsert from a session-state snapshot)
    /// BEFORE any cancellation; a cost-only breach first engages the
    /// lock durably via `engage_emergency_lock`. If persistence fails,
    /// the error propagates, nothing is canceled, and validated submit
    /// does not admit. The in-memory peak/latch are retained on failure
    /// (the monotonic peak is never rolled back). With no journal
    /// configured, persistence remains a no-op (pre-existing mode).
    fn observe_validated_marks(
        &mut self,
        summary: &ValuedFinancialSummary,
        risk_now_ms: u64,
    ) -> Result<ObservationOutcome, OmsError> {
        self.check_not_blocked()?;

        if !summary.complete || summary.financial.equity.is_none() {
            let has_stale = summary.position_valuations.iter().any(|pv| {
                matches!(
                    pv.state,
                    PositionValuationState::Stale { .. }
                        | PositionValuationState::FutureSourceTime { .. }
                        | PositionValuationState::DuplicateMarks
                )
            });
            return Ok(ObservationOutcome::Unknown { has_stale });
        }

        let equity = summary.financial.equity.unwrap();
        // Checked cancellation timestamp before any mutation: an
        // overflowing clock blocks the observation fail-closed.
        let stop_ns = risk_now_ms
            .checked_mul(1_000_000)
            .ok_or(OmsError::Overflow)?;

        let peak_before = self.risk_engine.get_session_state().max_peak_equity;
        let observation = self
            .risk_engine
            .observe_validated_mtm(&ValidatedMtmEvidence::Complete { equity });
        let (peak_after, mtm_drawdown, breaker_tripped) = match observation {
            risk_engine::MtmObservation::Complete {
                peak,
                drawdown,
                breaker_tripped,
                ..
            } => (peak, drawdown, breaker_tripped),
            risk_engine::MtmObservation::Unknown { has_stale } => {
                return Ok(ObservationOutcome::Unknown { has_stale });
            }
        };

        let config = self.risk_engine.config();
        let mtm_breached = match mtm_drawdown {
            Some(d) => d.0 > config.max_mtm_drawdown.0,
            None => true,
        };
        let state_after = self.risk_engine.get_session_state();
        let cost_drawdown = state_after
            .equity_at_cost_basis()
            .and_then(|cost_equity| state_after.max_cost_basis_equity.checked_sub(cost_equity));
        let cost_breached = match cost_drawdown {
            Some(d) => d.0 > config.max_drawdown.0,
            None => true,
        };
        let breached = mtm_breached || cost_breached;

        if breached {
            self.emergency_stop(stop_ns)?;
        } else if peak_after.0 > peak_before.0 {
            self.persist_risk_state()?;
        }

        Ok(ObservationOutcome::Complete {
            equity,
            peak_before,
            peak_after,
            mtm_drawdown,
            cost_drawdown,
            breached,
            breaker_tripped,
        })
    }

    pub fn observe_normalized_market(
        &mut self,
        normalizer: &market_data::Normalizer,
        bindings: &[(String, String)],
        now_ms: u64,
    ) -> Result<ObservationOutcome, OmsError> {
        let summary = self.valued_financial_summary_with_normalizer(normalizer, bindings, now_ms);
        self.observe_validated_marks(&summary, now_ms)
    }

    /// Submit an order using the validated MTM path. This method:
    /// 1. Checks recovery blocked state
    /// 2. Observes validated marks (may latch on breach)
    /// 3. Evaluates the order with validated MTM evidence
    /// 4. Proceeds with the standard submission flow
    ///
    /// The `normalizer` and `bindings` are used to construct the validated
    /// `ValuedFinancialSummary` via `valued_financial_summary_with_normalizer`.
    /// All timestamps use the provided `risk_now_ms` for deterministic evaluation.
    pub fn submit_order_validated(
        &mut self,
        idempotency_key: &str,
        symbol: String,
        side: Side,
        price: Price,
        qty: Qty,
        now_ns: u64,
        normalizer: &market_data::Normalizer,
        bindings: &[(String, String)],
        risk_now_ms: u64,
    ) -> Result<u64, OmsError> {
        self.check_not_blocked()?;

        if side == Side::Buy && !self.risk_engine.session_gate().0 {
            return Err(OmsError::SessionNotConfigured);
        }

        // Reject new, unresolvable bound policies before changing marked risk
        // state. A retry uses its durable order even after registry replacement.
        let bound_fee = if self.validated_fee_policy == FeePolicyVersion::BoundRulesV1
            && !self.idempotency_map.contains_key(idempotency_key)
        {
            Some(self.resolve_and_bind_order_fee(self.validated_fee_policy, side, price, qty)?)
        } else {
            None
        };
        let outcome = self.observe_normalized_market(normalizer, bindings, risk_now_ms)?;

        let mut streams = bindings.iter().filter(|(_, instrument)| instrument == &symbol);
        let quote = streams.next().and_then(|(stream, _)| {
            if streams.next().is_some() {
                return None;
            }
            let mark = normalizer.usable_mark_at(stream, &symbol, risk_now_ms)?;
            Some(MarketDataSnapshot {
                instrument_id: symbol.clone(),
                bid: mark.bid()?,
                ask: mark.ask()?,
                timestamp_ms: mark.source_time_ms(),
            })
        });

        let evidence = match outcome {
            ObservationOutcome::Complete { equity, .. } => ValidatedMtmEvidence::Complete { equity },
            ObservationOutcome::Unknown { has_stale } => ValidatedMtmEvidence::Unknown { has_stale },
        };

        if let Some(result) = self.existing_submission(idempotency_key, &symbol, side, price, qty) {
            if let Ok(existing_id) = result {
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    Some(existing_id),
                    None,
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
            }
            return result;
        }

        let order_value = order_value(price, qty).ok_or(OmsError::Overflow)?;
        if order_value.0 < 0 {
            return Err(OmsError::Overflow);
        }
        let fee = match bound_fee {
            Some(fee) => fee,
            None => self.resolve_and_bind_order_fee(self.validated_fee_policy, side, price, qty)?,
        };
        let required_buy = fee.required_buy_debit;
        let order_id = self.allocate_order_id()?;
        let available = self.available_funds().ok_or(OmsError::Overflow)?;

        if qty.0 > 0 && price.0 > 0 {
            if side == Side::Buy && required_buy.0 > available.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientFunds {
                        required: required_buy,
                        available,
                    },
                };
                return Err(self.finish_rejected_precheck(
                    order_id,
                    idempotency_key,
                    symbol,
                    side,
                    price,
                    qty,
                    now_ns,
                    Some(&fee),
                    decision,
                    OmsError::InsufficientAvailableFunds(order_id, required_buy, available),
                ));
            }
            if side == Side::Sell {
                let sellable = self.checked_sellable_quantity(&symbol)?;
                if qty.0 > sellable.0 {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InsufficientHoldings {
                            required: qty,
                            available: sellable,
                        },
                    };
                    return Err(self.finish_rejected_precheck(
                        order_id,
                        idempotency_key,
                        symbol.clone(),
                        side,
                        price,
                        qty,
                        now_ns,
                        Some(&fee),
                        decision,
                        OmsError::InsufficientHoldings(order_id, symbol.clone(), qty, sellable),
                    ));
                }
            }
        }

        let pending_for_instrument = if side == Side::Buy {
            self.orders
                .values()
                .filter(|order| {
                    order.side == Side::Buy
                        && order.symbol == symbol
                        && matches!(
                            order.state,
                            OrderState::Accepted | OrderState::PartiallyFilled | OrderState::Unknown
                        )
                })
                .try_fold(Money::ZERO, |total, order| total.checked_add(order.reserved_capital))
                .ok_or(OmsError::Overflow)?
        } else {
            Money::ZERO
        };
        let mut order = Order {
            order_id,
            idempotency_key: idempotency_key.to_string(),
            symbol: symbol.clone(),
            side,
            price,
            qty,
            filled_qty: Qty::ZERO,
            fee_policy: fee.fee_policy,
            bound_fee_model: fee.bound_fee_model,
            executed_turnover: Money::ZERO,
            state: OrderState::New,
            reserved_capital: Money::ZERO,
            created_at_ns: now_ns,
            updated_at_ns: now_ns,
            reduce_only: false,
        };
        self.orders.insert(order_id, order.clone());

        let intent = OrderIntent {
            idempotency_key: idempotency_key.to_string(),
            instrument_id: symbol.clone(),
            side: order_side_from_core(side),
            quantity: qty,
            price,
            timestamp_ms: now_ns / 1_000_000,
        };
        let decision = self.risk_engine.evaluate_order_with_pending_buys_and_debit(
            &intent,
            quote.as_ref(),
            &evidence,
            risk_now_ms,
            order.fee_policy,
            Some(PendingBuyExposure {
                for_instrument: pending_for_instrument,
                total: self.total_reserved,
            }),
            order.bound_fee_model.is_some().then_some(required_buy),
        );

        match decision {
            RiskDecision::Approved => {
                self.idempotency_map
                    .insert(idempotency_key.to_string(), order_id);
                let reserved_this = if side == Side::Buy {
                    required_buy
                } else {
                    Money::ZERO
                };
                if side == Side::Buy {
                    self.risk_engine.reserve_funds(reserved_this)?;
                    self.total_reserved = self
                        .total_reserved
                        .checked_add(reserved_this)
                        .ok_or(OmsError::Overflow)?;
                }
                order.state = OrderState::Accepted;
                order.reserved_capital = reserved_this;
                order.updated_at_ns = now_ns;
                let reserved_total = self.total_reserved;
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&RiskDecision::Approved)
                        .unwrap_or_else(|_| "Approved".to_string()),
                };
                let snap = self.account_snapshot(reserved_total, &self.ledger.clone());
                let journal_result = self.write_order_record(&rec, Some(&idem), Some(&snap));
                if let Err(e) = journal_result {
                    if side == Side::Buy {
                        let _ = self.risk_engine.release_reservation(reserved_this);
                        self.total_reserved = self
                            .total_reserved
                            .checked_sub(reserved_this)
                            .unwrap_or(Money::ZERO);
                    }
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    let audit_outcome = reconcile_intent_outcome(
                        false,
                        None,
                        None,
                        idempotency_key,
                        "journal persistence failed",
                    );
                    self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
                    return Err(e);
                }
                self.risk_engine.record_validated_admission(idempotency_key, risk_now_ms);
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Accepted;
                    o.reserved_capital = reserved_this;
                    o.updated_at_ns = now_ns;
                }
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    None,
                    Some(order_id),
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
                Ok(order_id)
            }
            RiskDecision::Rejected { reason } => {
                self.idempotency_map
                    .insert(idempotency_key.to_string(), order_id);
                order.state = OrderState::Rejected;
                order.updated_at_ns = now_ns;
                let decision_clone = RiskDecision::Rejected {
                    reason: reason.clone(),
                };
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&decision_clone)
                        .unwrap_or_else(|_| format!("{:?}", decision_clone)),
                };
                let snap = self.account_snapshot(self.total_reserved, &self.ledger.clone());
                if let Err(e) = self.write_order_record(&rec, Some(&idem), Some(&snap)) {
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Rejected;
                    o.updated_at_ns = now_ns;
                }
                Err(OmsError::RiskRejected(order_id, reason.to_string()))
            }
        }
    }

    /// Controlled reduce-only exit: the only path that may reduce confirmed
    /// long inventory while the emergency lock is engaged. It never creates a
    /// short, never clears the lock, and shares idempotency and inventory
    /// reservation accounting with ordinary sells. Outstanding sell orders
    /// reserve inventory through `sellable_quantity`.
    pub fn submit_reduce_only_exit(
        &mut self,
        idempotency_key: &str,
        symbol: String,
        price: Price,
        qty: Qty,
        market_data: Option<&MarketDataSnapshot>,
        now_ns: u64,
        risk_now_ms: u64,
    ) -> Result<u64, OmsError> {
        self.check_not_blocked()?;
        let side = Side::Sell;
        if let Some(result) = self.existing_submission(idempotency_key, &symbol, side, price, qty) {
            if let Ok(existing_id) = result {
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    Some(existing_id),
                    None,
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
            }
            return result;
        }
        if qty.0 <= 0 || price.0 <= 0 {
            return Err(OmsError::Overflow);
        }
        let sellable = self.checked_sellable_quantity(&symbol)?;
        if qty.0 > sellable.0 {
            return Err(OmsError::InsufficientHoldings(0, symbol.clone(), qty, sellable));
        }
        let fee = self.resolve_and_bind_order_fee(self.validated_fee_policy, side, price, qty)?;
        let order_id = self.allocate_order_id()?;
        let mut order = Order {
            order_id,
            idempotency_key: idempotency_key.to_string(),
            symbol: symbol.clone(),
            side,
            price,
            qty,
            filled_qty: Qty::ZERO,
            fee_policy: fee.fee_policy,
            bound_fee_model: fee.bound_fee_model,
            executed_turnover: Money::ZERO,
            state: OrderState::New,
            reserved_capital: Money::ZERO,
            created_at_ns: now_ns,
            updated_at_ns: now_ns,
            reduce_only: true,
        };
        self.orders.insert(order_id, order.clone());
        let intent = OrderIntent {
            idempotency_key: idempotency_key.to_string(),
            instrument_id: symbol.clone(),
            side: order_side_from_core(side),
            quantity: qty,
            price,
            timestamp_ms: now_ns / 1_000_000,
        };
        let decision = self.risk_engine.evaluate_reduce_only_exit_for_admission(&intent, market_data, risk_now_ms);
        match decision {
            RiskDecision::Approved => {
                self.idempotency_map.insert(idempotency_key.to_string(), order_id);
                order.state = OrderState::Accepted;
                order.updated_at_ns = now_ns;
                let mut rec = self.order_record(&order);
                rec.reduce_only = Some(true);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&RiskDecision::Approved).unwrap_or_else(|_| "Approved".to_string()),
                };
                let snap = self.account_snapshot(self.total_reserved, &self.ledger.clone());
                if let Err(e) = self.write_order_record(&rec, Some(&idem), Some(&snap)) {
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    let audit_outcome = reconcile_intent_outcome(
                        false,
                        None,
                        None,
                        idempotency_key,
                        "journal persistence failed",
                    );
                    self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Accepted;
                    o.updated_at_ns = now_ns;
                }
                self.risk_engine.record_validated_admission(idempotency_key, risk_now_ms);
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    None,
                    Some(order_id),
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
                Ok(order_id)
            }
            RiskDecision::Rejected { reason } => {
                self.idempotency_map.insert(idempotency_key.to_string(), order_id);
                order.state = OrderState::Rejected;
                order.updated_at_ns = now_ns;
                let decision_clone = RiskDecision::Rejected { reason: reason.clone() };
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&decision_clone).unwrap_or_else(|_| format!("{:?}", decision_clone)),
                };
                let snap = self.account_snapshot(self.total_reserved, &self.ledger.clone());
                if let Err(e) = self.write_order_record(&rec, Some(&idem), Some(&snap)) {
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Rejected;
                    o.updated_at_ns = now_ns;
                }
                self.risk_engine.record_validated_decision(idempotency_key, decision_clone, risk_now_ms);
                Err(OmsError::RiskRejected(order_id, reason.to_string()))
            }
        }
    }

    pub fn orders_sorted(&self) -> Vec<Order> {
        let mut out: Vec<Order> = self.orders.values().cloned().collect();
        out.sort_by_key(|o| o.order_id);
        out
    }

    /// Latest orders ordered oldest first, allocating only up to the requested limit.
    pub fn recent_orders(&self, limit: usize) -> Vec<&Order> {
        let limit = limit.min(self.orders.len());
        let mut latest = BinaryHeap::with_capacity(limit);
        for &id in self.orders.keys() {
            if latest.len() < limit {
                latest.push(Reverse(id));
            } else if let Some(mut smallest) = latest.peek_mut() {
                if id > smallest.0 {
                    *smallest = Reverse(id);
                }
            }
        }
        latest.into_sorted_vec().into_iter().map(|Reverse(id)| &self.orders[&id]).collect()
    }

    pub fn audit_events(
        &self,
        limit: usize,
    ) -> Result<Vec<event_journal::AuditEventRecord>, OmsError> {
        match &self.journal {
            Some(j) => j
                .load_audit_events(limit)
                .map_err(|e| OmsError::JournalError(e.to_string())),
            None => Ok(Vec::new()),
        }
    }

    #[cfg(any(test, feature = "test-barrier"))]
    pub fn submit_order(
        &mut self,
        idempotency_key: &str,
        symbol: String,
        side: Side,
        price: Price,
        qty: Qty,
        market_data: Option<&MarketDataSnapshot>,
        now_ns: u64,
    ) -> Result<u64, OmsError> {
        self.check_not_blocked()?;
        if let Some(result) = self.existing_submission(idempotency_key, &symbol, side, price, qty) {
            if let Ok(existing_id) = result {
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    Some(existing_id),
                    None,
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
            }
            return result;
        }
        let order_value = order_value(price, qty).ok_or(OmsError::Overflow)?;
        if order_value.0 < 0 {
            return Err(OmsError::Overflow);
        }
        let order_id = self.allocate_order_id()?;

        let fee_full = ledger::fee_for_qty(qty).ok_or(OmsError::Overflow)?;
        let required_buy = if side == Side::Buy {
            order_value
                .checked_add(fee_full)
                .ok_or(OmsError::Overflow)?
        } else {
            Money::ZERO
        };
        let available = self.available_funds().ok_or(OmsError::Overflow)?;

        if qty.0 > 0 && price.0 > 0 {
            if side == Side::Buy && required_buy.0 > available.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientFunds {
                        required: required_buy,
                        available,
                    },
                };
                return Err(self.finish_rejected_precheck(
                    order_id,
                    idempotency_key,
                    symbol,
                    side,
                    price,
                    qty,
                    now_ns,
                    None,
                    decision,
                    OmsError::InsufficientAvailableFunds(order_id, required_buy, available),
                ));
            }
            if side == Side::Sell {
                let sellable = self.checked_sellable_quantity(&symbol)?;
                if qty.0 > sellable.0 {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InsufficientHoldings {
                            required: qty,
                            available: sellable,
                        },
                    };
                    return Err(self.finish_rejected_precheck(
                        order_id,
                        idempotency_key,
                        symbol.clone(),
                        side,
                        price,
                        qty,
                        now_ns,
                        None,
                        decision,
                        OmsError::InsufficientHoldings(order_id, symbol.clone(), qty, sellable),
                    ));
                }
            }
        }

        let mut order = Order {
            order_id,
            idempotency_key: idempotency_key.to_string(),
            symbol: symbol.clone(),
            side,
            price,
            qty,
            filled_qty: Qty::ZERO,
            fee_policy: FeePolicyVersion::LegacyShare20V1,
            bound_fee_model: None,
            executed_turnover: Money::ZERO,
            state: OrderState::New,
            reserved_capital: Money::ZERO,
            created_at_ns: now_ns,
            updated_at_ns: now_ns,
            reduce_only: false,
        };
        self.orders.insert(order_id, order.clone());

        let intent = OrderIntent {
            idempotency_key: idempotency_key.to_string(),
            instrument_id: symbol.clone(),
            side: order_side_from_core(side),
            quantity: qty,
            price,
            timestamp_ms: now_ns / 1_000_000,
        };
        let decision = self.risk_engine.evaluate_order(&intent, market_data);

        match decision {
            RiskDecision::Approved => {
                self.idempotency_map
                    .insert(idempotency_key.to_string(), order_id);
                let reserved_this = if side == Side::Buy {
                    required_buy
                } else {
                    Money::ZERO
                };
                if side == Side::Buy {
                    self.risk_engine.reserve_funds(reserved_this)?;
                    self.total_reserved = self
                        .total_reserved
                        .checked_add(reserved_this)
                        .ok_or(OmsError::Overflow)?;
                }
                order.state = OrderState::Accepted;
                order.reserved_capital = reserved_this;
                order.updated_at_ns = now_ns;
                let reserved_total = self.total_reserved;
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&RiskDecision::Approved)
                        .unwrap_or_else(|_| "Approved".to_string()),
                };
                let snap = self.account_snapshot(reserved_total, &self.ledger.clone());
                let journal_result = self.write_order_record(&rec, Some(&idem), Some(&snap));
                if let Err(e) = journal_result {
                    if side == Side::Buy {
                        let _ = self.risk_engine.release_reservation(reserved_this);
                        self.total_reserved = self
                            .total_reserved
                            .checked_sub(reserved_this)
                            .unwrap_or(Money::ZERO);
                    }
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    let audit_outcome = reconcile_intent_outcome(
                        false,
                        None,
                        None,
                        idempotency_key,
                        "journal persistence failed",
                    );
                    self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Accepted;
                    o.reserved_capital = reserved_this;
                    o.updated_at_ns = now_ns;
                }
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    None,
                    Some(order_id),
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
                Ok(order_id)
            }
            RiskDecision::Rejected { reason } => {
                self.idempotency_map
                    .insert(idempotency_key.to_string(), order_id);
                order.state = OrderState::Rejected;
                order.updated_at_ns = now_ns;
                let decision_clone = RiskDecision::Rejected {
                    reason: reason.clone(),
                };
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&decision_clone)
                        .unwrap_or_else(|_| format!("{:?}", decision_clone)),
                };
                let snap = self.account_snapshot(self.total_reserved, &self.ledger.clone());
                if let Err(e) = self.write_order_record(&rec, Some(&idem), Some(&snap)) {
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Rejected;
                    o.updated_at_ns = now_ns;
                }
                Err(OmsError::RiskRejected(order_id, reason.to_string()))
            }
        }
    }

    #[cfg(test)]
    fn submit_order_internal(
        &mut self,
        idempotency_key: &str,
        symbol: String,
        side: Side,
        price: Price,
        qty: Qty,
        market_data: Option<&MarketDataSnapshot>,
        now_ns: u64,
        use_fail_journal: bool,
    ) -> Result<u64, OmsError> {
        self.check_not_blocked()?;
        if let Some(result) = self.existing_submission(idempotency_key, &symbol, side, price, qty) {
            if let Ok(existing_id) = result {
                let audit_outcome = reconcile_intent_outcome(
                    true,
                    Some(existing_id),
                    None,
                    idempotency_key,
                    "",
                );
                self.record_intent_audit(idempotency_key, &symbol, side, qty, price, now_ns, audit_outcome);
            }
            return result;
        }
        let order_value = order_value(price, qty).ok_or(OmsError::Overflow)?;
        if order_value.0 < 0 {
            return Err(OmsError::Overflow);
        }
        let order_id = self.allocate_order_id()?;

        let fee_full = ledger::fee_for_qty(qty).ok_or(OmsError::Overflow)?;
        let required_buy = if side == Side::Buy {
            order_value
                .checked_add(fee_full)
                .ok_or(OmsError::Overflow)?
        } else {
            Money::ZERO
        };
        let available = self.available_funds().ok_or(OmsError::Overflow)?;

        if qty.0 > 0 && price.0 > 0 {
            if side == Side::Buy && required_buy.0 > available.0 {
                let decision = RiskDecision::Rejected {
                    reason: RejectionReason::InsufficientFunds {
                        required: required_buy,
                        available,
                    },
                };
                return Err(self.finish_rejected_precheck(
                    order_id,
                    idempotency_key,
                    symbol,
                    side,
                    price,
                    qty,
                    now_ns,
                    None,
                    decision,
                    OmsError::InsufficientAvailableFunds(order_id, required_buy, available),
                ));
            }
            if side == Side::Sell {
                let sellable = self.checked_sellable_quantity(&symbol)?;
                if qty.0 > sellable.0 {
                    let decision = RiskDecision::Rejected {
                        reason: RejectionReason::InsufficientHoldings {
                            required: qty,
                            available: sellable,
                        },
                    };
                    return Err(self.finish_rejected_precheck(
                        order_id,
                        idempotency_key,
                        symbol.clone(),
                        side,
                        price,
                        qty,
                        now_ns,
                        None,
                        decision,
                        OmsError::InsufficientHoldings(order_id, symbol.clone(), qty, sellable),
                    ));
                }
            }
        }

        let mut order = Order {
            order_id,
            idempotency_key: idempotency_key.to_string(),
            symbol: symbol.clone(),
            side,
            price,
            qty,
            filled_qty: Qty::ZERO,
            fee_policy: FeePolicyVersion::LegacyShare20V1,
            bound_fee_model: None,
            executed_turnover: Money::ZERO,
            state: OrderState::New,
            reserved_capital: Money::ZERO,
            created_at_ns: now_ns,
            updated_at_ns: now_ns,
            reduce_only: false,
        };
        self.orders.insert(order_id, order.clone());

        let intent = OrderIntent {
            idempotency_key: idempotency_key.to_string(),
            instrument_id: symbol.clone(),
            side: order_side_from_core(side),
            quantity: qty,
            price,
            timestamp_ms: now_ns / 1_000_000,
        };
        let decision = self.risk_engine.evaluate_order(&intent, market_data);

        match decision {
            RiskDecision::Approved => {
                self.idempotency_map
                    .insert(idempotency_key.to_string(), order_id);
                let reserved_this = if side == Side::Buy {
                    required_buy
                } else {
                    Money::ZERO
                };
                if side == Side::Buy {
                    self.risk_engine.reserve_funds(reserved_this)?;
                    self.total_reserved = self
                        .total_reserved
                        .checked_add(reserved_this)
                        .ok_or(OmsError::Overflow)?;
                }
                order.state = OrderState::Accepted;
                order.reserved_capital = reserved_this;
                order.updated_at_ns = now_ns;
                let reserved_total = self.total_reserved;
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&RiskDecision::Approved)
                        .unwrap_or_else(|_| "Approved".to_string()),
                };
                let snap = self.account_snapshot(reserved_total, &self.ledger.clone());
                let journal_result = self.write_order_record_with_fail(
                    &rec,
                    Some(&idem),
                    Some(&snap),
                    use_fail_journal,
                );
                if let Err(e) = journal_result {
                    if side == Side::Buy {
                        let _ = self.risk_engine.release_reservation(reserved_this);
                        self.total_reserved = self
                            .total_reserved
                            .checked_sub(reserved_this)
                            .unwrap_or(Money::ZERO);
                    }
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Accepted;
                    o.reserved_capital = reserved_this;
                    o.updated_at_ns = now_ns;
                }
                Ok(order_id)
            }
            RiskDecision::Rejected { reason } => {
                self.idempotency_map
                    .insert(idempotency_key.to_string(), order_id);
                order.state = OrderState::Rejected;
                order.updated_at_ns = now_ns;
                let decision_clone = RiskDecision::Rejected {
                    reason: reason.clone(),
                };
                let rec = self.order_record(&order);
                let idem = IdempotencyRecord {
                    scope: format!("account-{}", self.account_id),
                    key: idempotency_key.to_string(),
                    order_id: Some(order_id),
                    decision: serde_json::to_string(&decision_clone)
                        .unwrap_or_else(|_| format!("{:?}", decision_clone)),
                };
                let snap = self.account_snapshot(self.total_reserved, &self.ledger.clone());
                if let Err(e) = self.write_order_record_with_fail(
                    &rec,
                    Some(&idem),
                    Some(&snap),
                    use_fail_journal,
                ) {
                    self.orders.remove(&order_id);
                    self.idempotency_map.remove(idempotency_key);
                    self.next_order_id = order_id;
                    return Err(e);
                }
                if let Some(o) = self.orders.get_mut(&order_id) {
                    o.state = OrderState::Rejected;
                    o.updated_at_ns = now_ns;
                }
                Err(OmsError::RiskRejected(order_id, reason.to_string()))
            }
        }
    }

    fn finish_rejected_precheck(
        &mut self,
        order_id: u64,
        idempotency_key: &str,
        symbol: String,
        side: Side,
        price: Price,
        qty: Qty,
        now_ns: u64,
        fee: Option<&ResolvedOrderFee>,
        decision: RiskDecision,
        err: OmsError,
    ) -> OmsError {
        let order = Order {
            order_id,
            idempotency_key: idempotency_key.to_string(),
            symbol,
            side,
            price,
            qty,
            filled_qty: Qty::ZERO,
            fee_policy: fee.map_or(FeePolicyVersion::LegacyShare20V1, |fee| fee.fee_policy),
            bound_fee_model: fee.and_then(|fee| fee.bound_fee_model.clone()),
            executed_turnover: Money::ZERO,
            state: OrderState::Rejected,
            reserved_capital: Money::ZERO,
            created_at_ns: now_ns,
            updated_at_ns: now_ns,
            reduce_only: false,
        };
        self.orders.insert(order_id, order.clone());
        self.idempotency_map
            .insert(idempotency_key.to_string(), order_id);
        let rec = self.order_record(&order);
        let idem = IdempotencyRecord {
            scope: format!("account-{}", self.account_id),
            key: idempotency_key.to_string(),
            order_id: Some(order_id),
            decision: serde_json::to_string(&decision).unwrap_or_else(|_| "Rejected".to_string()),
        };
        let snap = self.account_snapshot(self.total_reserved, &self.ledger.clone());
        if let Err(e) = self.write_order_record(&rec, Some(&idem), Some(&snap)) {
            self.orders.remove(&order_id);
            self.idempotency_map.remove(idempotency_key);
            self.next_order_id = order_id;
            return e;
        }
        err
    }

    fn order_record(&self, o: &Order) -> OrderRecord {
        OrderRecord {
            id: o.order_id,
            session_id: self.session_id,
            symbol: o.symbol.clone(),
            qty: o.qty.0,
            price: o.price.0,
            status: o.state.as_str().to_string(),
            side: Some(side_str(o.side).to_string()),
            idempotency_key: Some(o.idempotency_key.clone()),
            filled_qty: o.filled_qty.0,
            fee_policy: o.fee_policy,
            reserved_amount: o.reserved_capital.0,
            created_at_ns: i64_ns(o.created_at_ns),
            updated_at_ns: i64_ns(o.updated_at_ns),
            reduce_only: Some(o.reduce_only),
            bound_fee_model: o.bound_fee_model.clone(),
        }
    }

    fn allocate_order_id(&mut self) -> Result<u64, OmsError> {
        let id = self.next_order_id;
        if id == 0 || i64::try_from(id).is_err() {
            return Err(OmsError::Overflow);
        }
        self.next_order_id = id.checked_add(1).ok_or(OmsError::Overflow)?;
        Ok(id)
    }

    fn projected_cost_peak(ledger: &LedgerAccount, previous_peak: Money) -> Result<i64, OmsError> {
        let equity = ledger.positions().iter().try_fold(i128::from(ledger.cash_balance.0), |total, pos| {
            total.checked_add(i128::from(pos.cost_basis.0))
        }).and_then(money_from_i128).ok_or(OmsError::Overflow)?;
        Ok(previous_peak.max(equity).0)
    }

    fn write_order_record(
        &mut self,
        rec: &OrderRecord,
        idem: Option<&IdempotencyRecord>,
        snap: Option<&AccountSnapshot>,
    ) -> Result<(), OmsError> {
        if let Some(j) = &mut self.journal {
            // In test builds the injectable variant is used; with the journal
            // failure flags off it is behaviourally identical to the plain call.
            #[cfg(test)]
            let result = {
                use event_journal::test_failure_injection::EventJournalExt;
                j.record_order_and_idempotency_with_fail(rec, idem, snap)
            };
            #[cfg(not(test))]
            let result = j.record_order_and_idempotency(rec, idem, snap);
            result.map_err(|e| OmsError::JournalError(e.to_string()))?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn write_order_record_with_fail(
        &mut self,
        rec: &OrderRecord,
        idem: Option<&IdempotencyRecord>,
        snap: Option<&AccountSnapshot>,
        use_fail: bool,
    ) -> Result<(), OmsError> {
        if let Some(j) = &mut self.journal {
            if use_fail {
                use event_journal::test_failure_injection::EventJournalExt;
                j.record_order_and_idempotency_with_fail(rec, idem, snap)
                    .map_err(|e| OmsError::JournalError(e.to_string()))?;
            } else {
                j.record_order_and_idempotency(rec, idem, snap)
                    .map_err(|e| OmsError::JournalError(e.to_string()))?;
            }
        }
        Ok(())
    }

    fn write_order_update_and_account(
        &mut self,
        upd: &OrderStateUpdate,
        snap: &AccountSnapshot,
    ) -> Result<(), OmsError> {
        if let Some(j) = &mut self.journal {
            #[cfg(test)]
            let result = {
                use event_journal::test_failure_injection::EventJournalExt;
                j.update_order_state_and_account_with_fail(upd, snap)
            };
            #[cfg(not(test))]
            let result = j.update_order_state_and_account(upd, snap);
            result.map_err(|e| OmsError::JournalError(e.to_string()))?;
        }
        Ok(())
    }

    pub fn process_simulation_events(
        &mut self,
        events: &[ExecutionEvent],
        now_ns: u64,
    ) -> Result<(), OmsError> {
        self.check_not_blocked()?;
        for ev in events {
            match ev {
                ExecutionEvent::Fill {
                    order_id,
                    symbol,
                    side,
                    price,
                    cumulative_qty,
                    ..
                } => {
                    self.process_fill(*order_id, symbol, *side, *price, *cumulative_qty, now_ns)?;
                }
                ExecutionEvent::Rejection { order_id, .. } => {
                    self.transition_to_terminal_release(
                        *order_id,
                        "risk_rejected",
                        OrderState::Rejected,
                        now_ns,
                    )?;
                }
                ExecutionEvent::CancelAck { order_id, .. } => {
                    self.transition_to_terminal_release(
                        *order_id,
                        "cancel",
                        OrderState::Canceled,
                        now_ns,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn process_fill(
        &mut self,
        order_id: u64,
        symbol: &str,
        side: Side,
        price: Price,
        cumulative_qty: Qty,
        now_ns: u64,
    ) -> Result<(), OmsError> {
        let ord = self
            .orders
            .get(&order_id)
            .cloned()
            .ok_or(OmsError::OrderNotFound(order_id))?;
        if cumulative_qty.0 <= ord.filled_qty.0 {
            return Ok(());
        }
        if ord.state.is_terminal() {
            return Err(OmsError::TerminalOrder(order_id));
        }
        let transition = allowed_transitions(ord.state, "fill").ok_or_else(|| {
            OmsError::IllegalStateTransition(order_id, ord.state, "fill".to_string())
        })?;
        if cumulative_qty.0 > ord.qty.0 {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                format!(
                    "fill cumulative {} exceeds order qty {}",
                    cumulative_qty.0, ord.qty.0
                ),
            ));
        }
        let delta = Qty(cumulative_qty.0 - ord.filled_qty.0);
        if symbol != ord.symbol || side != ord.side {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                "fill symbol/side mismatch".to_string(),
            ));
        }
        let new_state = if cumulative_qty.0 >= ord.qty.0 {
            OrderState::Filled
        } else {
            OrderState::PartiallyFilled
        };
        if !transition.contains(&new_state) {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                format!("fill -> {:?}", new_state),
            ));
        }

        let fill_id = PersistentEventIdentity::try_new()
            .map_err(|error| OmsError::JournalError(error.to_string()))?;
        let prior = FeeProgress { executed_qty: ord.filled_qty, turnover: ord.executed_turnover };
        let (fee_progress, components) = ord.preview_fee(prior, price, delta)?;
        let fee = components.total().ok_or(OmsError::Overflow)?;
        let mut preview = self.ledger.clone();
        let effects = preview
            .apply_charged_fill(fill_id.0, symbol, side, delta, price, fee)
            .map_err(|e| match e {
                LedgerError::InsufficientHoldings {
                    symbol: s,
                    required,
                    available,
                } => OmsError::InsufficientHoldings(order_id, s, required, available),
                other => OmsError::Ledger(other),
            })?;

        let new_reserved_this = ord.reservation_after_fill(fee_progress)?;
        let release = ord.reserved_capital.checked_sub(new_reserved_this)
            .filter(|amount| amount.0 >= 0).ok_or(OmsError::Overflow)?;
        let new_total_reserved = self
            .total_reserved
            .checked_sub(release)
            .ok_or(OmsError::Overflow)?;
        if preview.cash_balance < new_total_reserved {
            return Err(OmsError::InsufficientAvailableFunds(order_id, new_total_reserved, preview.cash_balance));
        }

        let snap = self.account_snapshot(new_total_reserved, &preview);
        let upd = OrderStateUpdate {
            order_id,
            status: new_state.as_str().to_string(),
            filled_qty: cumulative_qty.0,
            reserved_amount: new_reserved_this.0,
            updated_at_ns: i64_ns(now_ns),
        };
        let fill_rec = FillRecord {
            id: fill_id,
            order_id,
            qty: delta.0,
            price: price.0,
            classification: "SIMULATION_ONLY".to_string(),
            side: Some(side_str(side).to_string()),
            fee_amount: Some(effects.fee.0),
            cumulative_qty: Some(cumulative_qty.0),
            fee_components: Some(components),
        };
        let ledger_rec = LedgerEntry {
            id: fill_id.0,
            fill_id: fill_id.0,
            amount: effects.gross.0,
            classification: "SIMULATION_ONLY".to_string(),
            fee_amount: Some(effects.fee.0),
            cash_delta: Some(effects.cash_delta.0),
            realized_pnl_delta: Some(effects.realized_pnl_delta.0),
            entry_kind: if side == Side::Buy {
                "BuyFill".to_string()
            } else {
                "SellFill".to_string()
            },
        };
        let lots: Vec<LotRecord> = preview
            .lots_for(symbol)
            .iter()
            .map(|l| LotRecord {
                fill_id: l.fill_id,
                session_id: self.session_id,
                account_id: self.account_id,
                symbol: symbol.to_string(),
                qty_remaining: l.quantity.0,
                unit_cost: l.unit_cost.0,
                sequence: l.sequence as i64,
                extra_cost_qty: l.extra_cost_qty.0,
            })
            .collect();

        // Projected risk state staged before commit and written atomically
        // with the fill transaction; in-memory risk mutates only after success.
        let risk_rec = {
            let st = self.risk_engine.get_session_state();
            let daily = st
                .daily_pnl
                .checked_add(effects.realized_pnl_delta)
                .ok_or(OmsError::Overflow)?;
            let realized = st
                .realized_pnl
                .checked_add(effects.realized_pnl_delta)
                .ok_or(OmsError::Overflow)?;
            let cash = st
                .cash_balance
                .checked_add(effects.cash_delta)
                .ok_or(OmsError::Overflow)?;
            let fees = st
                .cumulative_fees
                .checked_add(effects.fee)
                .ok_or(OmsError::Overflow)?;
            RiskStateRecord {
                session_id: self.session_id,
                emergency_locked: st.emergency_locked,
                daily_realized_pnl: daily.0,
                realized_pnl: realized.0,
                max_peak_equity: st.max_peak_equity.0,
                max_cost_basis_equity: Self::projected_cost_peak(&preview, st.max_cost_basis_equity)?,
                cash_balance: cash.0,
                reserved_funds: new_total_reserved.0,
                cumulative_fees: fees.0,
            }
        };

        if let Some(j) = &mut self.journal {
            #[cfg(feature = "test-barrier")]
            {
                use event_journal::test_barrier::execute_fill_txn_with_barrier;
                execute_fill_txn_with_barrier(
                    j,
                    &fill_rec,
                    &ledger_rec,
                    &upd,
                    &snap,
                    symbol,
                    &lots,
                    Some(&risk_rec),
                )
                .map_err(|e| OmsError::JournalError(e.to_string()))?;
            }
            #[cfg(not(feature = "test-barrier"))]
            {
                j.record_fill_and_ledger_and_update_order(
                    &fill_rec,
                    &ledger_rec,
                    &upd,
                    &snap,
                    symbol,
                    &lots,
                    Some(&risk_rec),
                )
                .map_err(|e| OmsError::JournalError(e.to_string()))?;
            }
        }

        self.ledger = preview;
        self.total_reserved = new_total_reserved;
        if let Some(o) = self.orders.get_mut(&order_id) {
            o.filled_qty = cumulative_qty;
            o.executed_turnover = fee_progress.turnover;
            o.reserved_capital = new_reserved_this;
            o.state = new_state;
            o.updated_at_ns = now_ns;
        }
        if side == Side::Buy && release.0 > 0 {
            if let Err(error) = self.risk_engine.release_reservation(release) {
                self.recovery_blocked = true;
                self.recovery_error = Some(format!("post-commit reservation release failed: {error}"));
                return Err(OmsError::RiskEngine(error));
            }
        }
        let risk_pos = self
            .ledger
            .position(symbol)
            .map(|s| risk_position_from_snapshot(&s));
        if let Err(error) = self.risk_engine.apply_ledger_fill(
            symbol,
            effects.fee,
            effects.cash_delta,
            effects.realized_pnl_delta,
            risk_pos,
        ) {
            // The journal transaction is already committed: the financial effect
            // exists durably. Block further admission instead of pretending the
            // mirror failure undid it.
            self.recovery_blocked = true;
            self.recovery_error = Some(format!("post-commit risk mirror update failed: {error}"));
            return Err(OmsError::RiskEngine(error));
        }
        Ok(())
    }

    fn transition_to_terminal_release(
        &mut self,
        order_id: u64,
        event: &str,
        new_state: OrderState,
        now_ns: u64,
    ) -> Result<(), OmsError> {
        let ord = self
            .orders
            .get(&order_id)
            .cloned()
            .ok_or(OmsError::OrderNotFound(order_id))?;
        if ord.state.is_terminal() {
            return Err(OmsError::TerminalOrder(order_id));
        }
        let transition = allowed_transitions(ord.state, event).ok_or_else(|| {
            OmsError::IllegalStateTransition(order_id, ord.state, event.to_string())
        })?;
        if !transition.contains(&new_state) {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                format!("{} -> {:?}", event, new_state),
            ));
        }
        let release = ord.reserved_capital;
        let new_total = self
            .total_reserved
            .checked_sub(release)
            .ok_or(OmsError::Overflow)?;
        let snap = self.account_snapshot(new_total, &self.ledger.clone());
        let upd = OrderStateUpdate {
            order_id,
            status: new_state.as_str().to_string(),
            filled_qty: ord.filled_qty.0,
            reserved_amount: 0,
            updated_at_ns: i64_ns(now_ns),
        };
        self.write_order_update_and_account(&upd, &snap)?;
        self.total_reserved = new_total;
        if let Some(o) = self.orders.get_mut(&order_id) {
            o.reserved_capital = Money::ZERO;
            o.state = new_state;
            o.updated_at_ns = now_ns;
        }
        if release.0 > 0 {
            self.risk_engine.release_reservation(release)?;
        }
        Ok(())
    }

    pub fn cancel_order(&mut self, order_id: u64, now_ns: u64) -> Result<(), OmsError> {
        self.check_not_blocked()?;
        let ord = self
            .orders
            .get(&order_id)
            .ok_or(OmsError::OrderNotFound(order_id))?;
        if ord.state.is_terminal() {
            return Err(OmsError::TerminalOrder(order_id));
        }
        if !ord.state.is_active() {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                "cancel on non-active order".to_string(),
            ));
        }
        let symbol = ord.symbol.clone();
        let cancel_event = self.simulator.cancel_order(order_id, symbol);
        self.process_simulation_events(&[cancel_event], now_ns)?;
        Ok(())
    }

    pub fn expire_order(&mut self, order_id: u64, now_ns: u64) -> Result<(), OmsError> {
        self.check_not_blocked()?;
        self.transition_to_terminal_release(order_id, "expire", OrderState::Expired, now_ns)
    }

    pub fn tick_simulator(
        &mut self,
        delta_ns: u64,
        fixtures: &[FillFixture],
    ) -> Result<(), OmsError> {
        self.check_not_blocked()?;
        self.simulator.tick(delta_ns);
        let events = self.simulator.process_fixtures(fixtures);
        self.process_simulation_events(&events, self.simulator.clock().now_ns)
    }

    pub fn engage_emergency_lock(&mut self) -> Result<(), OmsError> {
        self.check_not_blocked()?;
        self.risk_engine.engage_emergency_lock();
        self.persist_risk_state()?;
        if let Some(j) = &mut self.journal {
            j.record_audit(
                "emergency_lock_engaged",
                &format!("session={}", self.session_id),
            ).map_err(|e| OmsError::JournalError(e.to_string()))?;
        }
        Ok(())
    }

    /// Clears the emergency latch only with explicit authorization, a
    /// reconciled financial state and no unresolved active orders. The
    /// durable latch is cleared transactionally (with an audit event) before
    /// the in-memory risk latch is released; a failure at any step leaves the
    /// latch engaged.
    pub fn unlock_emergency(&mut self, auth: &UnlockAuthorization, reason: &str) -> Result<(), OmsError> {
        self.unlock_emergency_if(auth, reason, || true)
    }

    pub fn unlock_emergency_if(
        &mut self,
        auth: &UnlockAuthorization,
        reason: &str,
        still_authorized: impl Fn() -> bool,
    ) -> Result<(), OmsError> {
        self.check_not_blocked()?;
        if !auth.operator_authorized || !auth.financial_state_reconciled {
            return Err(OmsError::RecoveryBlocked(
                "unlock requires explicit operator authorization and financial reconciliation".to_string(),
            ));
        }
        if reason.trim().is_empty() || reason.chars().take(513).count() > 512 {
            return Err(OmsError::RecoveryBlocked(
                "unlock requires a recorded reason of at most 512 characters".to_string(),
            ));
        }
        if self.orders.values().any(|o| !o.state.is_terminal()) {
            return Err(OmsError::RecoveryBlocked(
                "unlock refused: active or unresolved orders exist".to_string(),
            ));
        }
        let st = self.risk_engine.get_session_state();
        if st.cash_balance != self.ledger.cash_balance
            || st.reserved_capital != self.total_reserved
            || st.realized_pnl != self.ledger.realized_pnl
            || st.cumulative_fees != self.ledger.cumulative_fees
        {
            return Err(OmsError::RecoveryInconsistent(
                "unlock refused: risk mirror does not reconcile with the authoritative ledger".to_string(),
            ));
        }
        if let Some(j) = &mut self.journal {
            let unresolved_persisted = j
                .load_orders()
                .map_err(|e| OmsError::JournalError(e.to_string()))?
                .iter()
                .any(|o| !matches!(OrderState::parse(&o.status), Some(s) if s.is_terminal()));
            if unresolved_persisted {
                return Err(OmsError::RecoveryBlocked(
                    "unlock refused: durable active or unresolved orders exist".to_string(),
                ));
            }
            if j.load_emergency_lock().map_err(|e| OmsError::JournalError(e.to_string()))? {
                j.release_emergency_lock_if(reason, &still_authorized)
                    .map_err(|e| OmsError::JournalError(e.to_string()))?;
            } else if !still_authorized() {
                return Err(OmsError::RecoveryBlocked("unlock authorization expired".to_string()));
            }
        } else if !still_authorized() {
            return Err(OmsError::RecoveryBlocked("unlock authorization expired".to_string()));
        }
        self.risk_engine.disengage_emergency_lock();
        Ok(())
    }

    pub fn emergency_stop(&mut self, now_ns: u64) -> Result<EmergencyStopReport, OmsError> {
        self.engage_emergency_lock()?;
        let active_ids: Vec<u64> = self
            .orders
            .values()
            .filter(|o| o.state.is_active())
            .map(|o| o.order_id)
            .collect();
        let mut canceled = Vec::new();
        let mut failure = None;
        for id in active_ids {
            match self.cancel_order(id, now_ns) {
                Ok(()) => canceled.push(id),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        let unknown_ids: Vec<u64> = self
            .orders
            .values()
            .filter(|o| o.state == OrderState::Unknown)
            .map(|o| o.order_id)
            .collect();
        if let Some(j) = &mut self.journal {
            j.record_audit(
                "emergency_stop",
                &format!("canceled={:?} unknown={:?}", canceled, unknown_ids),
            )
                .map_err(|e| OmsError::JournalError(e.to_string()))?;
        }
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(EmergencyStopReport {
            canceled_order_ids: canceled,
            unknown_order_ids: unknown_ids,
            emergency_locked: true,
            preserved_positions: self.positions(),
        })
    }

    #[cfg(feature = "test-barrier")]
    pub fn process_fill_for_crash_test(
        &mut self,
        order_id: u64,
        symbol: &str,
        side: Side,
        price: Price,
        cumulative_qty: Qty,
        now_ns: u64,
    ) -> Result<(), OmsError> {
        self.process_fill(order_id, symbol, side, price, cumulative_qty, now_ns)
    }

    #[cfg(test)]
    fn process_fill_internal(
        &mut self,
        order_id: u64,
        symbol: &str,
        side: Side,
        price: Price,
        cumulative_qty: Qty,
        now_ns: u64,
        use_fail_journal: bool,
    ) -> Result<(), OmsError> {
        let ord = self
            .orders
            .get(&order_id)
            .cloned()
            .ok_or(OmsError::OrderNotFound(order_id))?;
        if cumulative_qty.0 <= ord.filled_qty.0 {
            return Ok(());
        }
        if ord.state.is_terminal() {
            return Err(OmsError::TerminalOrder(order_id));
        }
        let transition = allowed_transitions(ord.state, "fill").ok_or_else(|| {
            OmsError::IllegalStateTransition(order_id, ord.state, "fill".to_string())
        })?;
        if cumulative_qty.0 > ord.qty.0 {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                format!(
                    "fill cumulative {} exceeds order qty {}",
                    cumulative_qty.0, ord.qty.0
                ),
            ));
        }
        let delta = Qty(cumulative_qty.0 - ord.filled_qty.0);
        if symbol != ord.symbol || side != ord.side {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                "fill symbol/side mismatch".to_string(),
            ));
        }
        let new_state = if cumulative_qty.0 >= ord.qty.0 {
            OrderState::Filled
        } else {
            OrderState::PartiallyFilled
        };
        if !transition.contains(&new_state) {
            return Err(OmsError::IllegalStateTransition(
                order_id,
                ord.state,
                format!("fill -> {:?}", new_state),
            ));
        }

        let fill_id = PersistentEventIdentity::try_new()
            .map_err(|error| OmsError::JournalError(error.to_string()))?;
        let prior = FeeProgress { executed_qty: ord.filled_qty, turnover: ord.executed_turnover };
        let (fee_progress, components) = ord.preview_fee(prior, price, delta)?;
        let fee = components.total().ok_or(OmsError::Overflow)?;
        let mut preview = self.ledger.clone();
        let effects = preview
            .apply_charged_fill(fill_id.0, symbol, side, delta, price, fee)
            .map_err(|e| match e {
                LedgerError::InsufficientHoldings {
                    symbol: s,
                    required,
                    available,
                } => OmsError::InsufficientHoldings(order_id, s, required, available),
                other => OmsError::Ledger(other),
            })?;

        let new_reserved_this = ord.reservation_after_fill(fee_progress)?;
        let release = ord.reserved_capital.checked_sub(new_reserved_this)
            .filter(|amount| amount.0 >= 0).ok_or(OmsError::Overflow)?;
        let new_total_reserved = self
            .total_reserved
            .checked_sub(release)
            .ok_or(OmsError::Overflow)?;
        if preview.cash_balance < new_total_reserved {
            return Err(OmsError::InsufficientAvailableFunds(order_id, new_total_reserved, preview.cash_balance));
        }

        let snap = self.account_snapshot(new_total_reserved, &preview);
        let upd = OrderStateUpdate {
            order_id,
            status: new_state.as_str().to_string(),
            filled_qty: cumulative_qty.0,
            reserved_amount: new_reserved_this.0,
            updated_at_ns: i64_ns(now_ns),
        };
        let fill_rec = FillRecord {
            id: fill_id,
            order_id,
            qty: delta.0,
            price: price.0,
            classification: "SIMULATION_ONLY".to_string(),
            side: Some(side_str(side).to_string()),
            fee_amount: Some(effects.fee.0),
            cumulative_qty: Some(cumulative_qty.0),
            fee_components: Some(components),
        };
        let ledger_rec = LedgerEntry {
            id: fill_id.0,
            fill_id: fill_id.0,
            amount: effects.gross.0,
            classification: "SIMULATION_ONLY".to_string(),
            fee_amount: Some(effects.fee.0),
            cash_delta: Some(effects.cash_delta.0),
            realized_pnl_delta: Some(effects.realized_pnl_delta.0),
            entry_kind: if side == Side::Buy {
                "BuyFill".to_string()
            } else {
                "SellFill".to_string()
            },
        };
        let lots: Vec<LotRecord> = preview
            .lots_for(symbol)
            .iter()
            .map(|l| LotRecord {
                fill_id: l.fill_id,
                session_id: self.session_id,
                account_id: self.account_id,
                symbol: symbol.to_string(),
                qty_remaining: l.quantity.0,
                unit_cost: l.unit_cost.0,
                sequence: l.sequence as i64,
                extra_cost_qty: l.extra_cost_qty.0,
            })
            .collect();

        // Projected risk state staged before commit and written atomically
        // with the fill transaction; in-memory risk mutates only after success.
        let risk_rec = {
            let st = self.risk_engine.get_session_state();
            let daily = st
                .daily_pnl
                .checked_add(effects.realized_pnl_delta)
                .ok_or(OmsError::Overflow)?;
            let realized = st
                .realized_pnl
                .checked_add(effects.realized_pnl_delta)
                .ok_or(OmsError::Overflow)?;
            let cash = st
                .cash_balance
                .checked_add(effects.cash_delta)
                .ok_or(OmsError::Overflow)?;
            let fees = st
                .cumulative_fees
                .checked_add(effects.fee)
                .ok_or(OmsError::Overflow)?;
            RiskStateRecord {
                session_id: self.session_id,
                emergency_locked: st.emergency_locked,
                daily_realized_pnl: daily.0,
                realized_pnl: realized.0,
                max_peak_equity: st.max_peak_equity.0,
                max_cost_basis_equity: Self::projected_cost_peak(&preview, st.max_cost_basis_equity)?,
                cash_balance: cash.0,
                reserved_funds: new_total_reserved.0,
                cumulative_fees: fees.0,
            }
        };

        if let Some(j) = &mut self.journal {
            if use_fail_journal {
                use event_journal::test_failure_injection::EventJournalExt;
                j.record_fill_and_ledger_and_update_order_with_fail(
                    &fill_rec,
                    &ledger_rec,
                    &upd,
                    &snap,
                    symbol,
                    &lots,
                    Some(&risk_rec),
                )
                .map_err(|e| OmsError::JournalError(e.to_string()))?;
            } else {
                j.record_fill_and_ledger_and_update_order(
                    &fill_rec,
                    &ledger_rec,
                    &upd,
                    &snap,
                    symbol,
                    &lots,
                    Some(&risk_rec),
                )
                .map_err(|e| OmsError::JournalError(e.to_string()))?;
            }
        }

        self.ledger = preview;
        self.total_reserved = new_total_reserved;
        if let Some(o) = self.orders.get_mut(&order_id) {
            o.filled_qty = cumulative_qty;
            o.executed_turnover = fee_progress.turnover;
            o.reserved_capital = new_reserved_this;
            o.state = new_state;
            o.updated_at_ns = now_ns;
        }
        if side == Side::Buy && release.0 > 0 {
            if let Err(error) = self.risk_engine.release_reservation(release) {
                self.recovery_blocked = true;
                self.recovery_error = Some(format!("post-commit reservation release failed: {error}"));
                return Err(OmsError::RiskEngine(error));
            }
        }
        let risk_pos = self
            .ledger
            .position(symbol)
            .map(|s| risk_position_from_snapshot(&s));
        if let Err(error) = self.risk_engine.apply_ledger_fill(
            symbol,
            effects.fee,
            effects.cash_delta,
            effects.realized_pnl_delta,
            risk_pos,
        ) {
            // The journal transaction is already committed: the financial effect
            // exists durably. Block further admission instead of pretending the
            // mirror failure undid it.
            self.recovery_blocked = true;
            self.recovery_error = Some(format!("post-commit risk mirror update failed: {error}"));
            return Err(OmsError::RiskEngine(error));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn process_fill_with_failure_injection(
        &mut self,
        order_id: u64,
        symbol: &str,
        side: Side,
        price: Price,
        cumulative_qty: Qty,
        now_ns: u64,
        fail_at_journal: bool,
    ) -> Result<(), OmsError> {
        self.process_fill_internal(
            order_id,
            symbol,
            side,
            price,
            cumulative_qty,
            now_ns,
            fail_at_journal,
        )
    }

    #[cfg(test)]
    pub fn submit_order_with_failure_injection(
        &mut self,
        idempotency_key: &str,
        symbol: String,
        side: Side,
        price: Price,
        qty: Qty,
        market_data: Option<&MarketDataSnapshot>,
        now_ns: u64,
        fail_at_journal: bool,
    ) -> Result<u64, OmsError> {
        self.submit_order_internal(
            idempotency_key,
            symbol,
            side,
            price,
            qty,
            market_data,
            now_ns,
            fail_at_journal,
        )
    }

    pub fn risk_engine(&self) -> &RiskEngine {
        &self.risk_engine
    }
    /// Read-only journal view for owners that must read durable lock
    /// state (e.g. hft-app emergency checks). The journal remains
    /// exclusively owned by this OMS; no mutation is exposed.
    pub fn journal(&self) -> Option<&EventJournal> {
        self.journal.as_ref()
    }
    pub fn simulator_mut(&mut self) -> &mut Simulator {
        &mut self.simulator
    }
}

fn money_from_i128(v: i128) -> Option<Money> {
    if v > i64::MAX as i128 || v < i64::MIN as i128 {
        None
    } else {
        Some(Money(v as i64))
    }
}

fn order_value(price: Price, qty: Qty) -> Option<Money> {
    let val = (price.0 as i128).checked_mul(qty.0 as i128)?;
    if val > i64::MAX as i128 || val < i64::MIN as i128 {
        return None;
    }
    Some(Money(val as i64))
}

fn order_side_from_core(side: Side) -> OrderSide {
    match side {
        Side::Buy => OrderSide::Buy,
        Side::Sell => OrderSide::Sell,
    }
}

#[allow(dead_code)]
fn _avg_check(cost: Money, qty: Qty) -> Option<Price> {
    average_price(cost, qty)
}

/// Zero-cost capability seal certifying strictly paper-only OMS execution (`V6-37`).
/// Cannot be constructed for live routing; delegates proof to `core_types::PaperOnlyProof`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PaperExecutionCapability(());

impl PaperExecutionCapability {
    pub const fn simulation_only() -> Self {
        Self(())
    }

    pub const fn proof(self) -> core_types::PaperOnlyProof {
        core_types::PaperOnlyProof::simulation_only()
    }
}

/// Single-effect or explicit unresolved reconciliation outcome for an order intent (`V6-37`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderIntentOutcome {
    Persisted { order_id: u64 },
    DuplicateIgnored { existing_order_id: u64 },
    UnknownNeedsReconciliation { idempotency_key: String, reason: String },
}

/// Pre-dispatch intent audit record (`V6-37`). Always `SIMULATION_ONLY`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderIntentAudit {
    pub idempotency_key: String,
    pub symbol: String,
    pub side: Side,
    pub qty: Qty,
    pub price: Price,
    pub intent_persisted_ns: u64,
    pub outcome: OrderIntentOutcome,
    pub classification: String,
}

impl OrderIntentAudit {
    pub fn new(
        _cap: PaperExecutionCapability,
        idempotency_key: String,
        symbol: String,
        side: Side,
        qty: Qty,
        price: Price,
        intent_persisted_ns: u64,
        outcome: OrderIntentOutcome,
    ) -> Self {
        Self {
            idempotency_key,
            symbol,
            side,
            qty,
            price,
            intent_persisted_ns,
            outcome,
            classification: "SIMULATION_ONLY".to_string(),
        }
    }
}

/// Fails closed to `UnknownNeedsReconciliation` whenever intent was not persisted
/// before dispatch or when dispatch confirmation is ambiguous.
pub fn reconcile_intent_outcome(
    persisted_before_dispatch: bool,
    existing_order_id: Option<u64>,
    dispatch_confirmed_id: Option<u64>,
    idempotency_key: &str,
    reason: &str,
) -> OrderIntentOutcome {
    if !persisted_before_dispatch {
        return OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: idempotency_key.to_string(),
            reason: if reason.is_empty() {
                "pre-dispatch intent persistence missing".to_string()
            } else {
                reason.to_string()
            },
        };
    }
    if let Some(existing) = existing_order_id {
        return OrderIntentOutcome::DuplicateIgnored {
            existing_order_id: existing,
        };
    }
    match dispatch_confirmed_id {
        Some(order_id) => OrderIntentOutcome::Persisted { order_id },
        None => OrderIntentOutcome::UnknownNeedsReconciliation {
            idempotency_key: idempotency_key.to_string(),
            reason: if reason.is_empty() {
                "ambiguous dispatch outcome; reconciliation required".to_string()
            } else {
                reason.to_string()
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use risk_engine::RiskConfig;
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    fn test_config() -> RiskConfig {
        RiskConfig {
            max_capital: Money(1_000_000_000_00),
            max_order_size: Money(10_000_000_00),
            max_position_exposure: Money(5_000_000_00),
            max_daily_loss: Money(500_000_00),
            max_drawdown: Money(1_000_000_00),
            max_mtm_drawdown: Money(2_000_000_00),
            max_mark_age_ms: 10000,
            stale_data_threshold_ms: 5000,
            max_order_rate_per_sec: 100,
            live_trading_enabled: false,
            session_id: risk_engine::RiskEngine::generate_session_id(),
        }
    }

    fn ledger_config() -> RiskConfig {
        let mut c = test_config();
        c.max_capital = Money(100_000_000_00);
        c.max_order_size = Money(10_000_000_00);
        c.max_position_exposure = Money(5_000_000_00);
        c
    }

    fn test_market_data() -> MarketDataSnapshot {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or(std::time::Duration::ZERO)
            .as_millis() as u64;
        MarketDataSnapshot {
            instrument_id: "RELIANCE".to_string(),
            bid: Price(2500_00),
            ask: Price(2501_00),
            timestamp_ms: now_ms,
        }
    }

    fn md_for(symbol: &str) -> MarketDataSnapshot {
        let mut m = test_market_data();
        m.instrument_id = symbol.to_string();
        m
    }

    const START: Money = Money(100_000_000);

    fn new_oms() -> OrderManager {
        OrderManager::new(test_config(), None, 1, 1_000_000_000).unwrap()
    }

    fn new_ledger_oms() -> OrderManager {
        OrderManager::new_with_account(ledger_config(), None, 11, 777, START, 1_000_000_000)
            .unwrap()
    }

    fn tmp_journal(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "oms-{}-{}-{}.jsonl",
            tag,
            std::process::id(),
            nanos
        ))
    }

    fn cleanup_journal(p: &std::path::Path) {
        let _ = std::fs::remove_file(p);
        let db = p.with_extension("sqlite");
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_file(format!("{}-wal", db.display()));
        let _ = std::fs::remove_file(format!("{}-shm", db.display()));
    }

    fn read_child_signal(rx: &mpsc::Receiver<String>, timeout: Duration, what: &str) -> String {
        match rx.recv_timeout(timeout) {
            Ok(line) => line,
            Err(_) => panic!(
                "crash test timeout: child did not send {} within {:?} (child may have exited early)",
                what, timeout
            ),
        }
    }

    fn buy_fill(oms: &mut OrderManager, key: &str, symbol: &str, price: i64, qty: i64) -> u64 {
        let md = md_for(symbol);
        let id = oms
            .submit_order(
                key,
                symbol.to_string(),
                Side::Buy,
                Price(price),
                Qty(qty),
                Some(&md),
                1_000_000,
            )
            .unwrap();
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id: id,
                symbol: symbol.to_string(),
                side: Side::Buy,
                price: Price(price),
                qty: Qty(qty),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        id
    }

    #[test]
    fn order_accepted_and_filled() {
        let mut oms = new_oms();
        let md = test_market_data();
        let order_id = oms
            .submit_order(
                "key-1",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::Accepted);
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::Filled);
        assert_eq!(ord.filled_qty, Qty(100));
        assert_eq!(oms.total_reserved().0, 0);
    }

    #[test]
    fn rejected_order_does_not_create_fill() {
        let mut config = test_config();
        config.max_order_size = Money(100_000);
        let mut oms = OrderManager::new(config, None, 1, 1_000_000_000).unwrap();
        let md = test_market_data();
        let result = oms.submit_order(
            "key-reject",
            "RELIANCE".to_string(),
            Side::Buy,
            Price(2500_00),
            Qty(1000),
            Some(&md),
            1_000_000_000,
        );
        assert!(result.is_err());
        let order_id = match result {
            Err(OmsError::RiskRejected(id, _)) => id,
            _ => panic!("expected RiskRejected"),
        };
        let fill_events = vec![ExecutionEvent::Fill {
            classification: simulator::EventClassification::SIMULATION_ONLY,
            order_id,
            symbol: "RELIANCE".to_string(),
            side: Side::Buy,
            price: Price(2500_00),
            qty: Qty(10),
            cumulative_qty: Qty(10),
            timestamp_ns: 2_000_000_000,
        }];
        let err = oms
            .process_simulation_events(&fill_events, 2_000_000_000)
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::TerminalOrder(_)));
    }

    #[test]
    fn duplicate_submission_no_duplicate_effect() {
        let mut oms = new_oms();
        let md = test_market_data();
        let id1 = oms
            .submit_order(
                "key-dup",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        let reserved_after_first = oms.total_reserved();
        let id2 = oms
            .submit_order(
                "key-dup",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        assert_eq!(id1, id2);
        assert_eq!(oms.total_reserved(), reserved_after_first);
        assert_eq!(oms.get_order(id1).unwrap().state, OrderState::Accepted);
    }

    #[test]
    fn partial_fill_updates_remaining_quantity() {
        let mut oms = new_oms();
        let md = test_market_data();
        let order_id = oms
            .submit_order(
                "key-partial",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 0.4,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::PartiallyFilled);
        assert_eq!(ord.filled_qty, Qty(40));
        assert_eq!(ord.remaining_qty(), Qty(60));
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 0.3,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::PartiallyFilled);
        assert_eq!(ord.filled_qty, Qty(70));
        assert_eq!(ord.remaining_qty(), Qty(30));
    }

    #[test]
    fn cancellation_releases_reservation() {
        let mut oms = new_oms();
        let md = test_market_data();
        let order_id = oms
            .submit_order(
                "key-cancel",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        let reserved_before = oms.total_reserved();
        assert!(reserved_before.0 > 0);
        oms.cancel_order(order_id, 2_000_000_000).unwrap();
        assert_eq!(oms.get_order(order_id).unwrap().state, OrderState::Canceled);
        assert_eq!(oms.total_reserved().0, 0);
        assert!(oms.total_reserved().0 < reserved_before.0);
    }

    #[test]
    fn invalid_lifecycle_transition_is_rejected() {
        let mut oms = new_oms();
        let md = test_market_data();
        let order_id = oms
            .submit_order(
                "key-invalid",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        oms.cancel_order(order_id, 2_000_000_000).unwrap();
        let err = oms.cancel_order(order_id, 3_000_000_000).err().unwrap();
        assert!(matches!(err, OmsError::TerminalOrder(_)));
    }

    #[test]
    fn terminal_order_cannot_return_to_active() {
        let mut oms = new_oms();
        let md = test_market_data();
        let order_id = oms
            .submit_order(
                "key-terminal",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        oms.cancel_order(order_id, 2_000_000_000).unwrap();
        let err = oms
            .process_simulation_events(
                &[ExecutionEvent::Fill {
                    classification: simulator::EventClassification::SIMULATION_ONLY,
                    order_id,
                    symbol: "RELIANCE".to_string(),
                    side: Side::Buy,
                    price: Price(2500_00),
                    qty: Qty(10),
                    cumulative_qty: Qty(10),
                    timestamp_ns: 3_000_000_000,
                }],
                3_000_000_000,
            )
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::TerminalOrder(_)));
    }

    #[test]
    fn journal_records_fill_and_ledger() {
        let path = tmp_journal("journal");
        let mut oms =
            OrderManager::new(test_config(), Some(path.clone()), 2, 1_000_000_000).unwrap();
        let md = test_market_data();
        let order_id = oms
            .submit_order(
                "key-journal",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000_000,
            )
            .unwrap();
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        let journal = oms.journal.as_ref().unwrap();
        let fills = journal.load_fills().unwrap();
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].order_id, order_id);
        assert_eq!(fills[0].qty, 100);
        assert_eq!(fills[0].fee_amount, Some(2_000));
        let ledger_entries = journal.load_ledger().unwrap();
        assert_eq!(ledger_entries.len(), 1);
        assert_eq!(ledger_entries[0].cash_delta, Some(-25_002_000));
        drop(oms);
        cleanup_journal(&path);
    }

    #[test]
    fn buy_accounting_deducts_cost_and_fee_and_tracks_reservation() {
        let mut oms = new_ledger_oms();
        let md = md_for("RELIANCE");
        let id = oms
            .submit_order(
                "b1",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000,
            )
            .unwrap();
        assert_eq!(oms.total_reserved(), Money(25_002_000));
        assert_eq!(oms.available_funds(), Some(Money(START.0 - 25_002_000)));
        assert_eq!(oms.ledger().cash_balance, START);
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id: id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 25_002_000));
        assert_eq!(oms.ledger().cumulative_fees, Money(2_000));
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert_eq!(oms.available_funds(), Some(Money(START.0 - 25_002_000)));
        let pos = oms.get_position("RELIANCE").unwrap();
        assert_eq!(pos.quantity, Qty(100));
        assert_eq!(pos.cost_basis, Money(25_002_000));
        assert_eq!(pos.avg_price, Price(2500_20));
    }

    #[test]
    fn sell_accounting_realizes_pnl_and_updates_cash() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "bs1", "RELIANCE", 2500_00, 100);
        let md = md_for("RELIANCE");
        let sid = oms
            .submit_order(
                "ss1",
                "RELIANCE".to_string(),
                Side::Sell,
                Price(2600_00),
                Qty(100),
                Some(&md),
                2_000_000,
            )
            .unwrap();
        assert_eq!(oms.total_reserved(), Money::ZERO);
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id: sid,
                symbol: "RELIANCE".to_string(),
                side: Side::Sell,
                price: Price(2600_00),
                qty: Qty(100),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        assert_eq!(oms.ledger().realized_pnl, Money(996_000));
        assert_eq!(oms.ledger().cash_balance, Money(START.0 + 996_000));
        assert_eq!(oms.ledger().cumulative_fees, Money(4_000));
        assert!(oms.get_position("RELIANCE").is_none());
        let summary = oms.financial_summary(&[], 10_000, 5_000);
        assert_eq!(summary.equity, Some(Money(START.0 + 996_000)));
        assert_eq!(summary.net_pnl, Some(Money(996_000)));
        assert_eq!(summary.unrealized_pnl, Some(Money::ZERO));
    }

    #[test]
    fn fifo_cost_basis_multiple_lots() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "f1", "RELIANCE", 100_00, 100);
        buy_fill(&mut oms, "f2", "RELIANCE", 120_00, 100);
        let md = md_for("RELIANCE");
        let sid = oms
            .submit_order(
                "fs1",
                "RELIANCE".to_string(),
                Side::Sell,
                Price(150_00),
                Qty(150),
                Some(&md),
                2_000_000,
            )
            .unwrap();
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id: sid,
                symbol: "RELIANCE".to_string(),
                side: Side::Sell,
                price: Price(150_00),
                qty: Qty(150),
                fill_ratio: 1.0,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        assert_eq!(oms.ledger().realized_pnl, Money(644_000));
        let pos = oms.get_position("RELIANCE").unwrap();
        assert_eq!(pos.quantity, Qty(50));
        assert_eq!(pos.cost_basis, Money(601_000));
        assert_eq!(pos.avg_price, Price(120_20));
    }

    #[test]
    fn partial_fill_accounting_no_double_count_and_fees_once() {
        let mut oms = new_ledger_oms();
        let md = md_for("RELIANCE");
        let id = oms
            .submit_order(
                "p1",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000,
            )
            .unwrap();
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id: id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 0.4,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 40 * 2500_20));
        assert_eq!(oms.ledger().cumulative_fees, Money(800));
        assert_eq!(oms.total_reserved(), Money(60 * 2500_20));
        oms.tick_simulator(
            100_000_000,
            &[FillFixture {
                order_id: id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(100),
                fill_ratio: 0.3,
                should_fill: true,
                should_reject: false,
            }],
        )
        .unwrap();
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 70 * 2500_20));
        assert_eq!(oms.ledger().cumulative_fees, Money(1_400));
        assert_eq!(oms.total_reserved(), Money(30 * 2500_20));
        let cash_before = oms.ledger().cash_balance;
        oms.process_simulation_events(
            &[ExecutionEvent::Fill {
                classification: simulator::EventClassification::SIMULATION_ONLY,
                order_id: id,
                symbol: "RELIANCE".to_string(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(30),
                cumulative_qty: Qty(70),
                timestamp_ns: 9_000_000,
            }],
            9_000_000,
        )
        .unwrap();
        assert_eq!(oms.ledger().cash_balance, cash_before);
        assert_eq!(oms.ledger().cumulative_fees, Money(1_400));
        assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(70));
    }

    #[test]
    fn sell_exceeding_holdings_rejected_no_short_selling() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "sh1", "RELIANCE", 2500_00, 10);
        let md = md_for("RELIANCE");
        let err = oms
            .submit_order(
                "sh2",
                "RELIANCE".to_string(),
                Side::Sell,
                Price(2600_00),
                Qty(20),
                Some(&md),
                2_000_000,
            )
            .err()
            .unwrap();
        assert!(
            matches!(err, OmsError::InsufficientHoldings(_, _, _, _)),
            "{:?}",
            err
        );
        assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(10));
    }

    #[test]
    fn equity_unknown_without_reliable_mark() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "eq1", "RELIANCE", 2500_00, 100);
        let no_mark = oms.financial_summary(&[], 10_000, 5_000);
        assert_eq!(no_mark.equity, None);
        assert_eq!(no_mark.unrealized_pnl, None);
        assert_eq!(no_mark.net_pnl, None);
        assert_eq!(no_mark.outstanding_exposure, None);
        assert_eq!(no_mark.cash_balance, Money(START.0 - 25_002_000));
        let stale = oms.financial_summary(
            &[MarkSnapshot {
                instrument_id: "RELIANCE".to_string(),
                price: Price(2600_00),
                timestamp_ms: 1_000,
            }],
            100_000,
            5_000,
        );
        assert_eq!(stale.equity, None);
        let fresh = oms.financial_summary(
            &[MarkSnapshot {
                instrument_id: "RELIANCE".to_string(),
                price: Price(2600_00),
                timestamp_ms: 99_000,
            }],
            100_000,
            5_000,
        );
        assert_eq!(
            fresh.unrealized_pnl,
            Some(Money(100 * 2600_00 - 25_002_000))
        );
        assert_eq!(
            fresh.equity,
            Some(Money(START.0 - 25_002_000 + 100 * 2600_00))
        );
        assert_eq!(fresh.net_pnl, Some(Money(100 * 2600_00 - 25_002_000)));
        assert_eq!(fresh.outstanding_exposure, Some(Money(100 * 2600_00)));
    }

    #[test]
    fn emergency_stop_cancels_pending_preserves_positions() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "em1", "RELIANCE", 2500_00, 100);
        let md = md_for("RELIANCE");
        let pending = oms
            .submit_order(
                "em2",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(10),
                Some(&md),
                2_000_000,
            )
            .unwrap();
        assert_eq!(oms.total_reserved(), Money(10 * 2500_20));
        let report = oms.emergency_stop(3_000_000).unwrap();
        assert_eq!(report.canceled_order_ids, vec![pending]);
        assert!(report.emergency_locked);
        assert_eq!(oms.get_order(pending).unwrap().state, OrderState::Canceled);
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(100));
        assert_eq!(report.preserved_positions.len(), 1);
        let md2 = md_for("RELIANCE");
        let err = oms
            .submit_order(
                "em3",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(1),
                Some(&md2),
                4_000_000,
            )
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::RiskRejected(_, _)), "{:?}", err);
    }

    fn complete_summary_for_observe(equity: Money) -> ValuedFinancialSummary {
        ValuedFinancialSummary {
            financial: FinancialSummary {
                starting_capital: START,
                cash_balance: START,
                reserved_funds: Money::ZERO,
                available_funds: START,
                realized_pnl: Money::ZERO,
                cumulative_fees: Money::ZERO,
                positions: Vec::new(),
                equity: Some(equity),
                unrealized_pnl: None,
                net_pnl: None,
                outstanding_exposure: None,
            },
            position_valuations: Vec::new(),
            complete: true,
        }
    }

    #[test]
    fn observe_complete_ratchets_peak_with_strict_drawdowns() {
        let mut cfg = test_config();
        cfg.max_mtm_drawdown = Money(1_000_000);
        cfg.max_drawdown = Money(1_000_000);
        let mut oms = OrderManager::new(cfg, None, 1, 1_000_000_000).unwrap();
        let peak0 = oms.risk_engine().get_session_state().max_peak_equity;
        let raised = Money(peak0.0 + 500_000);
        let outcome = oms
            .observe_validated_marks(&complete_summary_for_observe(raised), 10_000)
            .unwrap();
        assert_eq!(
            outcome,
            ObservationOutcome::Complete {
                equity: raised,
                peak_before: peak0,
                peak_after: raised,
                mtm_drawdown: Some(Money::ZERO),
                cost_drawdown: Some(Money(0)), // corrected (M04F1-R): the cost-basis peak is not ratcheted by MTM observations
                breached: false,
                breaker_tripped: false,
            }
        );
        let dipped = Money(raised.0 - 400_000);
        let outcome = oms
            .observe_validated_marks(&complete_summary_for_observe(dipped), 11_000)
            .unwrap();
        assert_eq!(
            outcome,
            ObservationOutcome::Complete {
                equity: dipped,
                peak_before: raised,
                peak_after: raised,
                mtm_drawdown: Some(Money(400_000)),
                cost_drawdown: Some(Money(0)), // corrected (M04F1-R): the cost-basis peak is not ratcheted by MTM observations
                breached: false,
                breaker_tripped: false,
            }
        );
        assert!(!oms.risk_engine().is_emergency_locked());
    }

    #[test]
    fn observe_breach_trips_breaker_and_cancels_pending() {
        let mut cfg = test_config();
        cfg.max_mtm_drawdown = Money(100_000);
        cfg.max_drawdown = Money(10_000_000);
        let mut oms = OrderManager::new(cfg, None, 1, 1_000_000_000).unwrap();
        let md = md_for("RELIANCE");
        let pending = oms
            .submit_order(
                "obs-breach-pending",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(10),
                Some(&md),
                2_000_000,
            )
            .unwrap();
        let peak0 = oms.risk_engine().get_session_state().max_peak_equity;
        let raised = Money(peak0.0 + 500_000);
        oms.observe_validated_marks(&complete_summary_for_observe(raised), 10_000)
            .unwrap();
        let breached_equity = Money(raised.0 - 100_001);
        let outcome = oms
            .observe_validated_marks(&complete_summary_for_observe(breached_equity), 11_000)
            .unwrap();
        assert_eq!(
            outcome,
            ObservationOutcome::Complete {
                equity: breached_equity,
                peak_before: raised,
                peak_after: raised,
                mtm_drawdown: Some(Money(100_001)),
                cost_drawdown: Some(Money(0)), // corrected (M04F1-R): the cost-basis peak is not ratcheted by MTM observations
                breached: true,
                breaker_tripped: true,
            }
        );
        assert!(oms.risk_engine().is_emergency_locked());
        assert_eq!(
            oms.get_order(pending).unwrap().state,
            OrderState::Canceled
        );
    }

    #[test]
    fn observe_unknown_never_ratchets_or_latches() {
        let mut oms = new_oms();
        let peak0 = oms.risk_engine().get_session_state().max_peak_equity;
        let summary = ValuedFinancialSummary {
            financial: FinancialSummary {
                starting_capital: START,
                cash_balance: START,
                reserved_funds: Money::ZERO,
                available_funds: START,
                realized_pnl: Money::ZERO,
                cumulative_fees: Money::ZERO,
                positions: Vec::new(),
                equity: None,
                unrealized_pnl: None,
                net_pnl: None,
                outstanding_exposure: None,
            },
            position_valuations: vec![ledger::PositionValuation {
                instrument_id: "RELIANCE".to_string(),
                quantity: Qty(1),
                cost_basis: Money(1),
                state: PositionValuationState::Stale {
                    source_time_ms: 0,
                },
            }],
            complete: false,
        };
        let outcome = oms.observe_validated_marks(&summary, 10_000).unwrap();
        assert_eq!(
            outcome,
            ObservationOutcome::Unknown { has_stale: true }
        );
        assert_eq!(
            oms.risk_engine().get_session_state().max_peak_equity,
            peak0
        );
        assert!(!oms.risk_engine().is_emergency_locked());
    }

    #[test]
    fn observe_timestamp_overflow_blocks_before_mutation() {
        let mut oms = new_oms();
        let peak0 = oms.risk_engine().get_session_state().max_peak_equity;
        let raised = Money(peak0.0 + 500_000);
        let err = oms
            .observe_validated_marks(
                &complete_summary_for_observe(raised),
                u64::MAX / 2,
            )
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::Overflow), "{:?}", err);
        assert_eq!(
            oms.risk_engine().get_session_state().max_peak_equity,
            peak0
        );
        assert!(!oms.risk_engine().is_emergency_locked());
    }

    #[test]
    fn observe_breach_persists_peak_and_lock_before_cancellation() {
        let path = tmp_journal("observe-durable");
        let mut cfg = ledger_config();
        cfg.max_mtm_drawdown = Money(100_000);
        let raised = Money(START.0 + 500_000);
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                31,
                555,
                START,
                1_000_000_000,
            )
            .unwrap();
            let md = md_for("RELIANCE");
            let pending = oms
                .submit_order(
                    "obs-durable-pending",
                    "RELIANCE".to_string(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(10),
                    Some(&md),
                    2_000_000,
                )
                .unwrap();
            oms.observe_validated_marks(&complete_summary_for_observe(raised), 10_000)
                .unwrap();
            let outcome = oms
                .observe_validated_marks(
                    &complete_summary_for_observe(Money(raised.0 - 100_001)),
                    11_000,
                )
                .unwrap();
            assert!(matches!(
                outcome,
                ObservationOutcome::Complete {
                    breached: true,
                    breaker_tripped: true,
                    ..
                }
            ));
            assert!(oms.risk_engine().is_emergency_locked());
            assert_eq!(
                oms.get_order(pending).unwrap().state,
                OrderState::Canceled
            );
        }
        {
            let oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                31,
                555,
                START,
                1_000_000_000,
            )
            .unwrap();
            assert!(oms.risk_engine().is_emergency_locked());
            assert_eq!(
                oms.risk_engine().get_session_state().max_peak_equity,
                raised
            );
        }
        cleanup_journal(&path);
    }

    #[test]
    fn persisted_recovery_positions_reservations_and_duplicate_fill() {
        let path = tmp_journal("recover");
        let cfg = ledger_config();
        let buy_id: u64;
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                21,
                4242,
                START,
                1_000_000_000,
            )
            .unwrap();
            buy_id = buy_fill(&mut oms, "rec-buy", "RELIANCE", 2500_00, 100);
            let md = md_for("RELIANCE");
            let _pending = oms
                .submit_order(
                    "rec-pending",
                    "RELIANCE".to_string(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(10),
                    Some(&md),
                    2_000_000,
                )
                .unwrap();
        }
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                21,
                4242,
                START,
                1_000_000_000,
            )
            .unwrap();
            assert_eq!(oms.ledger().cash_balance, Money(START.0 - 25_002_000));
            assert_eq!(oms.ledger().starting_capital, START);
            assert_eq!(
                oms.get_position("RELIANCE").unwrap().cost_basis,
                Money(25_002_000)
            );
            assert_eq!(oms.total_reserved(), Money(10 * 2500_20));
            assert_eq!(
                oms.available_funds(),
                Some(Money(START.0 - 25_002_000 - 10 * 2500_20))
            );
            let cash_before = oms.ledger().cash_balance;
            oms.process_simulation_events(
                &[ExecutionEvent::Fill {
                    classification: simulator::EventClassification::SIMULATION_ONLY,
                    order_id: buy_id,
                    symbol: "RELIANCE".to_string(),
                    side: Side::Buy,
                    price: Price(2500_00),
                    qty: Qty(100),
                    cumulative_qty: Qty(100),
                    timestamp_ns: 9_000_000,
                }],
                9_000_000,
            )
            .unwrap();
            assert_eq!(oms.ledger().cash_balance, cash_before);
            assert_eq!(oms.ledger().cumulative_fees, Money(2_000));
            let md = md_for("RELIANCE");
            let dup_id = oms
                .submit_order(
                    "rec-buy",
                    "RELIANCE".to_string(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(100),
                    Some(&md),
                    9_000_000,
                )
                .unwrap();
            assert_eq!(dup_id, buy_id);
            assert_eq!(oms.order_count(), 2);
            assert_eq!(oms.total_reserved(), Money(10 * 2500_20));
        }
        cleanup_journal(&path);
    }

    #[test]
    fn risk_state_recovery_restores_lock_and_realized() {
        let path = tmp_journal("riskrec");
        let cfg = ledger_config();
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                31,
                555,
                START,
                1_000_000_000,
            )
            .unwrap();
            buy_fill(&mut oms, "rr-b", "RELIANCE", 2500_00, 100);
            let md = md_for("RELIANCE");
            let sid = oms
                .submit_order(
                    "rr-s",
                    "RELIANCE".to_string(),
                    Side::Sell,
                    Price(2600_00),
                    Qty(100),
                    Some(&md),
                    2_000_000,
                )
                .unwrap();
            oms.tick_simulator(
                100_000_000,
                &[FillFixture {
                    order_id: sid,
                    symbol: "RELIANCE".to_string(),
                    side: Side::Sell,
                    price: Price(2600_00),
                    qty: Qty(100),
                    fill_ratio: 1.0,
                    should_fill: true,
                    should_reject: false,
                }],
            )
            .unwrap();
            oms.engage_emergency_lock().unwrap();
        }
        {
            let oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                31,
                555,
                START,
                1_000_000_000,
            )
            .unwrap();
            assert!(oms.risk_engine().is_emergency_locked());
            assert_eq!(oms.ledger().realized_pnl, Money(996_000));
            assert_eq!(
                oms.risk_engine().get_session_state().realized_pnl,
                Money(996_000)
            );
        }
        cleanup_journal(&path);
    }

    #[test]
    fn corrupt_state_blocks_execution() {
        let path = tmp_journal("corrupt");
        let cfg = ledger_config();
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                41,
                666,
                START,
                1_000_000_000,
            )
            .unwrap();
            buy_fill(&mut oms, "cor1", "RELIANCE", 2500_00, 100);
        }
        let db = path.with_extension("sqlite");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "UPDATE simulation_accounts SET cash_balance = cash_balance + 1",
                [],
            )
            .unwrap();
        }
        let err = OrderManager::new_with_account(
            cfg.clone(),
            Some(path.clone()),
            41,
            666,
            START,
            1_000_000_000,
        )
        .err()
        .unwrap();
        assert!(
            matches!(err, OmsError::RecoveryInconsistent(_)),
            "{:?}",
            err
        );
        let mut blocked = OrderManager::open_blocked_on_error(
            cfg.clone(),
            Some(path.clone()),
            41,
            666,
            START,
            1_000_000_000,
        )
        .unwrap();
        assert!(blocked.is_recovery_blocked());
        let md = md_for("RELIANCE");
        let submit_err = blocked
            .submit_order(
                "cor2",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(1),
                Some(&md),
                5_000_000,
            )
            .err()
            .unwrap();
        assert!(
            matches!(submit_err, OmsError::RecoveryBlocked(_)),
            "{:?}",
            submit_err
        );
        cleanup_journal(&path);
    }

    #[test]
    fn unknown_status_remains_unknown_after_recovery() {
        let path = tmp_journal("unknown");
        let mut cfg = ledger_config();
        cfg.max_position_exposure = Money(3_000_000);
        let pending_id: u64;
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                51,
                777,
                START,
                1_000_000_000,
            )
            .unwrap();
            let md = md_for("RELIANCE");
            pending_id = oms
                .submit_order(
                    "unk1",
                    "RELIANCE".to_string(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(10),
                    Some(&md),
                    1_000_000,
                )
                .unwrap();
        }
        let db = path.with_extension("sqlite");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "UPDATE orders SET status='Unknown' WHERE id=?1",
                rusqlite::params![pending_id as i64],
            )
            .unwrap();
        }
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                51,
                777,
                START,
                1_000_000_000,
            )
            .unwrap();
            assert_eq!(
                oms.get_order(pending_id).unwrap().state,
                OrderState::Unknown
            );
            assert_eq!(oms.total_reserved(), Money(10 * 2500_20));
            oms.set_session_status(SessionStatus::Open);
            let normalizer = normalizer_with_mark("RELIANCE", 1_000, 2499_00, 2500_00);
            let bindings = [("s1".to_string(), "RELIANCE".to_string())];
            assert!(matches!(
                oms.submit_order_validated(
                    "unk-pending-exposure", "RELIANCE".into(), Side::Buy, Price(2500_00),
                    Qty(3), 1_000_000_000, &normalizer, &bindings, 1_000,
                ),
                Err(OmsError::RiskRejected(_, reason)) if reason.starts_with("ExceedsMaxExposure:")
            ));
            assert_eq!(oms.total_reserved(), Money(10 * 2500_20));
            let fill_err = oms
                .process_simulation_events(
                    &[ExecutionEvent::Fill {
                        classification: simulator::EventClassification::SIMULATION_ONLY,
                        order_id: pending_id,
                        symbol: "RELIANCE".to_string(),
                        side: Side::Buy,
                        price: Price(2500_00),
                        qty: Qty(10),
                        cumulative_qty: Qty(10),
                        timestamp_ns: 9_000_000,
                    }],
                    9_000_000,
                )
                .err()
                .unwrap();
            assert!(
                matches!(
                    fill_err,
                    OmsError::IllegalStateTransition(_, OrderState::Unknown, _)
                ),
                "{:?}",
                fill_err
            );
            let cancel_err = oms.cancel_order(pending_id, 9_000_000).err().unwrap();
            assert!(
                matches!(
                    cancel_err,
                    OmsError::IllegalStateTransition(_, OrderState::Unknown, _)
                ),
                "{:?}",
                cancel_err
            );
            let report = oms.emergency_stop(9_500_000).unwrap();
            assert_eq!(report.unknown_order_ids, vec![pending_id]);
            assert_eq!(
                oms.get_order(pending_id).unwrap().state,
                OrderState::Unknown
            );
            let auth = UnlockAuthorization {
                operator_authorized: true,
                financial_state_reconciled: true,
            };
            assert!(matches!(
                oms.unlock_emergency(&auth, "test unresolved order"),
                Err(OmsError::RecoveryBlocked(reason)) if reason.contains("unresolved orders")
            ));
            assert!(oms.risk_engine().is_emergency_locked());
        }
        cleanup_journal(&path);
    }

    #[test]
    fn different_account_same_database_rejected_and_new_account_distinct() {
        let path = tmp_journal("acctiso");
        let cfg = ledger_config();
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                61,
                1001,
                START,
                1_000_000_000,
            )
            .unwrap();
            let _ = buy_fill(&mut oms, "iso1", "RELIANCE", 2500_00, 10);
        }
        let err = OrderManager::new_with_account(
            cfg.clone(),
            Some(path.clone()),
            62,
            2002,
            START,
            1_000_000_000,
        )
        .err()
        .unwrap();
        assert!(
            matches!(err, OmsError::RecoveryInconsistent(_)),
            "{:?}",
            err
        );
        let path2 = tmp_journal("acctnew");
        let oms2 = OrderManager::create_new_simulation_account(
            cfg.clone(),
            path2.clone(),
            START,
            1_000_000_000,
        )
        .unwrap();
        assert_ne!(oms2.account_id(), 1001);
        assert_eq!(oms2.ledger().cash_balance, START);
        cleanup_journal(&path);
        cleanup_journal(&path2);
    }

    static FAILURE_INJECTION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ClearFailuresOnDrop;
    impl Drop for ClearFailuresOnDrop {
        fn drop(&mut self) {
            event_journal::test_failure_injection::clear_all_failures();
        }
    }

    #[test]
    fn transaction_failure_no_partial_persist_and_retry_safe() {
        use event_journal::test_failure_injection::{clear_all_failures, set_fail_at_fill_tx};
        let _failure_guard = FAILURE_INJECTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _clear_guard = ClearFailuresOnDrop;
        clear_all_failures();

        let path = tmp_journal("txfail");
        let cfg = ledger_config();
        let mut oms = OrderManager::new_with_account(
            cfg.clone(),
            Some(path.clone()),
            71,
            888,
            START,
            1_000_000_000,
        )
        .unwrap();
        let md = md_for("RELIANCE");
        let order_id = oms
            .submit_order(
                "txf1",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                1_000_000,
            )
            .unwrap();
        assert_eq!(oms.get_order(order_id).unwrap().state, OrderState::Accepted);
        assert_eq!(oms.total_reserved(), Money(100 * 2500_20));

        // Inject failure at journal during fill processing
        set_fail_at_fill_tx(true);
        let fill_result = oms.process_fill_with_failure_injection(
            order_id,
            "RELIANCE",
            Side::Buy,
            Price(2500_00),
            Qty(100),
            2_000_000,
            true,
        );
        set_fail_at_fill_tx(false);

        // Fill should fail with journal error
        assert!(
            fill_result.is_err(),
            "fill should fail with injected journal error"
        );
        match fill_result {
            Err(OmsError::JournalError(msg)) => {
                assert!(msg.contains("injected failure at fill transaction"))
            }
            other => panic!("expected JournalError, got {:?}", other),
        }

        // Verify in-memory state unchanged: order still Accepted, reservation intact, ledger unchanged
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(
            ord.state,
            OrderState::Accepted,
            "order state should not change on journal failure"
        );
        assert_eq!(ord.filled_qty, Qty::ZERO, "filled_qty should remain zero");
        assert_eq!(
            ord.reserved_capital,
            Money(100 * 2500_20),
            "reservation should not be released"
        );
        assert_eq!(
            oms.total_reserved(),
            Money(100 * 2500_20),
            "total reserved should be unchanged"
        );
        assert_eq!(
            oms.ledger().cash_balance,
            START,
            "cash balance should be unchanged"
        );
        assert_eq!(
            oms.ledger().cumulative_fees,
            Money::ZERO,
            "fees should be unchanged"
        );
        assert!(
            oms.get_position("RELIANCE").is_none(),
            "position should not exist"
        );

        // Verify nothing persisted to journal
        {
            let journal = oms.journal.as_ref().unwrap();
            let fills = journal.load_fills().unwrap();
            assert_eq!(fills.len(), 0, "no fill should be persisted");
            let ledger_entries = journal.load_ledger().unwrap();
            assert_eq!(
                ledger_entries.len(),
                0,
                "no ledger entry should be persisted"
            );
        }

        // Retry the fill without failure - should succeed and apply exactly once
        let fill_result2 = oms.process_fill_with_failure_injection(
            order_id,
            "RELIANCE",
            Side::Buy,
            Price(2500_00),
            Qty(100),
            3_000_000,
            false,
        );
        assert!(
            fill_result2.is_ok(),
            "retry should succeed: {:?}",
            fill_result2
        );

        // Verify final state: filled, reservation released, ledger updated exactly once
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::Filled);
        assert_eq!(ord.filled_qty, Qty(100));
        assert_eq!(ord.reserved_capital, Money::ZERO);
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 25_002_000));
        assert_eq!(oms.ledger().cumulative_fees, Money(2_000));
        let pos = oms.get_position("RELIANCE").unwrap();
        assert_eq!(pos.quantity, Qty(100));
        assert_eq!(pos.cost_basis, Money(25_002_000));

        // Verify exactly one fill and ledger entry persisted
        {
            let journal = oms.journal.as_ref().unwrap();
            let fills = journal.load_fills().unwrap();
            assert_eq!(fills.len(), 1, "exactly one fill persisted");
            assert_eq!(fills[0].qty, 100);
            let ledger_entries = journal.load_ledger().unwrap();
            assert_eq!(
                ledger_entries.len(),
                1,
                "exactly one ledger entry persisted"
            );
            assert_eq!(ledger_entries[0].cash_delta, Some(-25_002_000));
        }

        // Second retry with same cumulative qty should be idempotent (no double-apply)
        let fill_result3 = oms.process_fill_with_failure_injection(
            order_id,
            "RELIANCE",
            Side::Buy,
            Price(2500_00),
            Qty(100),
            4_000_000,
            false,
        );
        assert!(fill_result3.is_ok());
        assert_eq!(
            oms.ledger().cash_balance,
            Money(START.0 - 25_002_000),
            "cash should not change on idempotent replay"
        );
        assert_eq!(
            oms.ledger().cumulative_fees,
            Money(2_000),
            "fees should not change on idempotent replay"
        );
        {
            let journal = oms.journal.as_ref().unwrap();
            let fills2 = journal.load_fills().unwrap();
            assert_eq!(fills2.len(), 1, "still exactly one fill");
        }

        cleanup_journal(&path);
        clear_all_failures();
    }

    #[test]
    fn transaction_failure_order_submit_no_partial_persist() {
        use event_journal::test_failure_injection::{clear_all_failures, set_fail_at_order_tx};
        let _failure_guard = FAILURE_INJECTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _clear_guard = ClearFailuresOnDrop;
        clear_all_failures();

        let path = tmp_journal("txfail_order");
        let cfg = ledger_config();
        let mut oms = OrderManager::new_with_account(
            cfg.clone(),
            Some(path.clone()),
            72,
            999,
            START,
            1_000_000_000,
        )
        .unwrap();
        let md = md_for("RELIANCE");

        // Inject failure at journal during order submit
        set_fail_at_order_tx(true);
        let submit_result = oms.submit_order_with_failure_injection(
            "txf2",
            "RELIANCE".to_string(),
            Side::Buy,
            Price(2500_00),
            Qty(50),
            Some(&md),
            1_000_000,
            true,
        );
        set_fail_at_order_tx(false);

        // Submit should fail with journal error
        assert!(
            submit_result.is_err(),
            "submit should fail with injected journal error"
        );
        match submit_result {
            Err(OmsError::JournalError(msg)) => {
                assert!(msg.contains("injected failure at order transaction"))
            }
            other => panic!("expected JournalError, got {:?}", other),
        }

        // Verify in-memory state unchanged: no order created, no reservation
        assert_eq!(oms.order_count(), 0, "no order should be created");
        assert_eq!(
            oms.total_reserved(),
            Money::ZERO,
            "no reservation should exist"
        );
        assert_eq!(oms.ledger().cash_balance, START, "cash balance unchanged");

        // Verify nothing persisted to journal
        {
            let journal = oms.journal.as_ref().unwrap();
            let orders = journal.load_orders().unwrap();
            assert_eq!(orders.len(), 0, "no order should be persisted");
            let idem = journal.load_idempotency().unwrap();
            assert_eq!(idem.len(), 0, "no idempotency record should be persisted");
        }

        // Retry without failure - should succeed
        let order_id = oms
            .submit_order_with_failure_injection(
                "txf2",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(50),
                Some(&md),
                2_000_000,
                false,
            )
            .unwrap();
        assert_eq!(oms.order_count(), 1);
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::Accepted);
        assert_eq!(oms.total_reserved(), Money(50 * 2500_20));

        // Verify exactly one order and idempotency record persisted
        {
            let journal = oms.journal.as_ref().unwrap();
            let orders = journal.load_orders().unwrap();
            assert_eq!(orders.len(), 1);
            let idem = journal.load_idempotency().unwrap();
            assert_eq!(idem.len(), 1);
        }

        cleanup_journal(&path);
        clear_all_failures();
    }

    #[test]
    fn crash_recovery_process_termination_no_partial_fill() {
        // Deterministic mid-transaction crash test (repaired, M05 W10).
        //
        // Protocol:
        //  1. The child opens an isolated workspace-local journal, submits one order
        //     (committed baseline), and prints ORDER_SUBMITTED <id>.
        //  2. The child enables the test-barrier feature gate and calls
        //     `process_fill`, which drives the production fill path:
        //     the shared transaction body executes all intermediate writes
        //     (fills, ledger_entries, orders, simulation_accounts, position_lots)
        //     then pauses at the barrier, printing BARRIER_READY and blocking on stdin.
        //  3. The parent reads ORDER_SUBMITTED then BARRIER_READY over the child's
        //     stdout pipe, each with a bounded timeout. Timeout or early child
        //     exit is an explicit failure (no silent skip).
        //  4. On BARRIER_READY the parent kills only the child process and reaps it
        //     with a bounded wait; a leaked child panics (guaranteed cleanup).
        //     Process termination rolls the uncommitted transaction back.
        //  5. The parent reopens the same workspace-local journal and asserts the committed
        //     baseline (order Accepted, reservation intact, cash unchanged) plus
        //     zero partial effects (no fill, no ledger entry, no position).
        //  6. Retry exactly once: idempotent resubmit returns the same order and
        //     the fill applies exactly once (one fill, one ledger entry); an
        //     idempotent re-apply does not double-apply.
        // Production code paths are not modified; production semantics are not weakened.

        fn helper_binary() -> PathBuf {
            let exe = std::env::current_exe().expect("test exe path");
            let mut dir = exe.parent().expect("test exe dir").to_path_buf();
            dir.push("crash_test_helper");
            if cfg!(windows) {
                dir.set_extension("exe");
            }
            let fallback = exe
                .ancestors()
                .filter(|a| a.file_name().and_then(|n| n.to_str()) == Some("debug"))
                .map(|a| {
                    let mut p = a.to_path_buf();
                    p.push("crash_test_helper");
                    if cfg!(windows) {
                        p.set_extension("exe");
                    }
                    p
                })
                .find(|p| p.exists())
                .unwrap_or_else(|| {
                    let mut p = exe.parent().expect("test exe dir").to_path_buf();
                    p.pop();
                    p.push("crash_test_helper");
                    if cfg!(windows) {
                        p.set_extension("exe");
                    }
                    p
                });
            for candidate in [&dir, &fallback] {
                if candidate.exists() {
                    return candidate.clone();
                }
            }
            panic!(
                "crash test helper binary not found (searched {:?} and {:?}); build it first: \
                 cargo build -p oms --bin crash_test_helper --features test-barrier --offline",
                dir, fallback
            );
        }

        let helper = helper_binary();

        let signal_timeout = Duration::from_secs(20);
        let reap_timeout = Duration::from_secs(10);

        // Isolated workspace-local test DB (never the system temp dir or the user account DB).
        let db_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../verify/crash-test-db");
        fs::create_dir_all(&db_root).unwrap_or_else(|e| {
            panic!("failed to create isolated crash test DB dir {:?}: {}", db_root, e)
        });
        // The ownership guard rejects non-canonical paths (including `..`
        // components), so the isolated test directory is canonicalized.
        let db_root = fs::canonicalize(&db_root).expect("canonical crash test DB dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let journal_path = db_root.join(format!(
            "crashrec-{}-{}.jsonl",
            std::process::id(),
            nanos
        ));

        let mut child = match Command::new(&helper)
            .arg(journal_path.to_str().expect("journal path is unicode"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => panic!("failed to spawn crash test helper: {}", e),
        };

        // Retain the child's stdin pipe for the lifetime of the child so the
        // barrier's blocking read_line never observes a spurious EOF before the
        // parent is ready to terminate it. Dropping it (after kill) delivers EOF
        // to the child's stdin reader as belt-and-suspenders termination.
        let child_stdin = child.stdin.take().expect("child stdin captured");

        let stdout = child.stdout.take().expect("child stdout captured");
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let _ = tx.send(line.clone());
                    }
                    Err(_) => break,
                }
            }
        });

        let order_line = read_child_signal(&rx, signal_timeout, "ORDER_SUBMITTED");
        let order_id: u64 = order_line
            .trim_start_matches("ORDER_SUBMITTED")
            .trim()
            .parse()
            .expect("child did not emit a valid ORDER_SUBMITTED line");
        // BARRIER_READY proves the child is alive and parked at the barrier
        // (production txn paused before commit) before the parent kills it.
        let barrier_line = read_child_signal(&rx, signal_timeout, "BARRIER_READY");
        assert_eq!(
            barrier_line.trim(),
            "BARRIER_READY",
            "child did not report barrier ready (production txn paused before commit)"
        );

        // Kill only the child process while its financial transaction is paused
        // at the barrier (after all writes, before commit); process termination
        // rolls the transaction back.
        assert!(child.try_wait().unwrap().is_none(), "crash child left the barrier before termination");
        child.kill().expect("failed to kill crash test child process");

        // Close the retained stdin (EOF) as belt-and-suspenders termination signal.
        drop(child_stdin);

        // Guaranteed child cleanup: bounded reap, panic if the child leaks.
        let mut waited = Duration::ZERO;
        let mut status = None;
        while status.is_none() && waited < reap_timeout {
            status = child.try_wait().unwrap();
            if status.is_none() {
                thread::sleep(Duration::from_millis(50));
                waited += Duration::from_millis(50);
            }
        }
        if status.is_none() {
            let _ = child.kill();
            panic!(
                "crash test child process leaked after kill (not reaped within {:?}); cleanup failed",
                reap_timeout
            );
        }

        let cfg = ledger_config();

        // Reopen the same isolated workspace-local journal after the crash.
        let mut oms = OrderManager::new_with_account(
            cfg.clone(),
            Some(journal_path.clone()),
            999,
            8888,
            START,
            1_000_000_000,
        )
        .unwrap();

        // Committed baseline must survive the crash.
        assert_eq!(oms.order_count(), 1, "baseline: committed order must survive crash");
        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(
            ord.state,
            OrderState::Accepted,
            "baseline order must remain Accepted"
        );
        assert_eq!(
            ord.reserved_capital,
            Money(100 * 2500_20),
            "baseline reservation must be intact"
        );
        assert_eq!(oms.total_reserved(), Money(100 * 2500_20));
        assert_eq!(
            oms.ledger().cash_balance,
            START,
            "cash balance must be unchanged"
        );
        assert_eq!(oms.ledger().cumulative_fees, Money::ZERO);

        // No partial effects from the uncommitted (rolled back) financial txn.
        let journal = oms.journal.as_ref().unwrap();
        let recovered_risk = journal.load_risk_state(999).unwrap().unwrap();
        assert_eq!(recovered_risk.cash_balance, START.0);
        assert_eq!(recovered_risk.reserved_funds, 100 * 2500_20);
        assert_eq!(recovered_risk.max_peak_equity, START.0);
        assert_eq!(recovered_risk.max_cost_basis_equity, START.0);
        assert!(!recovered_risk.emergency_locked);
        assert_eq!(
            journal.load_fills().unwrap().len(),
            0,
            "no fill may persist from an uncommitted txn"
        );
        assert_eq!(
            journal.load_ledger().unwrap().len(),
            0,
            "no ledger entry may persist from an uncommitted txn"
        );
        assert!(
            oms.get_position("RELIANCE").is_none(),
            "no position may exist from an uncommitted txn"
        );
        assert_eq!(
            oms.ledger()
                .cash_balance
                .checked_sub(oms.total_reserved())
                .unwrap(),
            oms.available_funds().unwrap(),
            "cash - reserved = available must hold"
        );

        // Retry exactly once: idempotent resubmit returns the same order, then
        // the fill is applied exactly once through recovery.
        let md = md_for("RELIANCE");
        let dup_id = oms
            .submit_order(
                "crash-test",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(100),
                Some(&md),
                9_000_000,
            )
            .unwrap();
        assert_eq!(dup_id, order_id, "idempotent retry must return the same order");

        oms.process_fill(
            order_id,
            "RELIANCE",
            Side::Buy,
            Price(2500_00),
            Qty(100),
            3_000_000,
        )
        .unwrap();

        let ord = oms.get_order(order_id).unwrap();
        assert_eq!(ord.state, OrderState::Filled);
        assert_eq!(ord.filled_qty, Qty(100));
        assert_eq!(ord.reserved_capital, Money::ZERO);
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 25_002_000));
        assert_eq!(oms.ledger().cumulative_fees, Money(2_000));
        let pos = oms.get_position("RELIANCE").unwrap();
        assert_eq!(pos.quantity, Qty(100));
        assert_eq!(pos.cost_basis, Money(25_002_000));
        assert_eq!(pos.avg_price, Price(2500_20));

        // Exactly once: journal contains exactly one fill and one ledger entry.
        let journal = oms.journal.as_ref().unwrap();
        let fills = journal.load_fills().unwrap();
        assert_eq!(fills.len(), 1, "exactly one fill persisted after retry");
        assert_eq!(fills[0].qty, 100);
        let entries = journal.load_ledger().unwrap();
        assert_eq!(entries.len(), 1, "exactly one ledger entry persisted after retry");
        assert_eq!(entries[0].cash_delta, Some(-25_002_000));

        // Idempotent re-apply must not double-apply the retry.
        oms.process_fill(
            order_id,
            "RELIANCE",
            Side::Buy,
            Price(2500_00),
            Qty(100),
            4_000_000,
        )
        .unwrap();
        assert_eq!(
            oms.ledger().cash_balance,
            Money(START.0 - 25_002_000),
            "cash must not change on idempotent replay"
        );
        assert_eq!(
            oms.ledger().cumulative_fees,
            Money(2_000),
            "fees must not change on idempotent replay"
        );
        assert_eq!(
            oms.journal.as_ref().unwrap().load_fills().unwrap().len(),
            1,
            "still exactly one fill after idempotent replay"
        );

        drop(oms);
        cleanup_journal(&journal_path);
    }

    #[test]
    fn identity_boundaries_valid_derivation_preserved() {
        assert_eq!(derive_account_id(1), 7179163421162001120);
        assert_eq!(derive_account_id(2), 4646201506935093709);
        assert_eq!(derive_account_id(777), 1094414126516838363);
        assert_eq!(derive_account_id(5), 7700560105411520951);
        assert_eq!(check_identity_boundaries(1, 7179163421162001120), Ok(()));
    }

    #[test]
    fn identity_boundaries_reject_zero_session_id() {
        assert!(matches!(
            check_identity_boundaries(0, 1),
            Err(OmsError::IdentityRejected(_))
        ));
    }

    #[test]
    fn identity_boundaries_reject_session_above_i64_domain() {
        assert!(check_identity_boundaries(i64::MAX as u64 + 1, 1).is_err());
    }

    #[test]
    fn identity_boundaries_reject_clamp_collision_sessions() {
        assert!(check_identity_boundaries(6_359_183_157_047_340_434, 1).is_err());
        assert!(check_identity_boundaries(13_960_766_469_387_642_820, 1).is_err());
    }

    #[test]
    fn identity_boundaries_reject_zero_account_id() {
        assert!(check_identity_boundaries(1, 0).is_err());
    }

    #[test]
    fn identity_boundaries_reject_account_above_i64_domain() {
        assert!(check_identity_boundaries(1, i64::MAX as u64 + 1).is_err());
    }

    #[test]
    fn identity_ingress_rejected_before_journal_mutation() {
        let path = tmp_journal("id-ingress");
        let cfg = ledger_config();
        let err = OrderManager::new_with_account(
            cfg.clone(),
            Some(path.clone()),
            6_359_183_157_047_340_434,
            1001,
            START,
            1_000_000_000,
        )
        .err().expect("colliding identity must be rejected");
        assert!(
            matches!(err, OmsError::IdentityRejected(_)),
            "{:?}",
            err
        );
        // Fail closed at ingress: no SQLite journal file created.
        assert!(!path.with_extension("sqlite").exists());
        cleanup_journal(&path);
    }

    #[test]
    fn identity_recover_rejects_before_journal_open() {
        let path = tmp_journal("id-recover");
        let cfg = ledger_config();
        let err = OrderManager::recover(cfg.clone(), path.clone(), 0, 1001, 1_000_000_000)
            .err().expect("invalid identity must be rejected before recovery");
        assert!(matches!(err, OmsError::IdentityRejected(_)));
        assert!(!path.with_extension("sqlite").exists());
        cleanup_journal(&path);
    }

    // M04F1-R: an overfill report must be rejected before any financial posting.
    #[test]
    fn overfill_cannot_post_financial_results() {
        let mut oms = new_ledger_oms();
        let md = md_for("RELIANCE");
        let id = oms
            .submit_order("ov1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000)
            .unwrap();
        let cash = oms.ledger().cash_balance;
        let err = oms
            .process_simulation_events(
                &[ExecutionEvent::Fill {
                    classification: simulator::EventClassification::SIMULATION_ONLY,
                    order_id: id,
                    symbol: "RELIANCE".to_string(),
                    side: Side::Buy,
                    price: Price(2500_00),
                    qty: Qty(20),
                    cumulative_qty: Qty(20),
                    timestamp_ns: 2_000_000,
                }],
                2_000_000,
            )
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::IllegalStateTransition(_, _, _)), "{err:?}");
        assert_eq!(oms.ledger().cash_balance, cash);
        assert!(oms.get_position("RELIANCE").is_none());
    }

    // M04F1-R: an active sell order reserves inventory; a second sell cannot claim it.
    #[test]
    fn second_sell_cannot_claim_reserved_inventory() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "inv1", "RELIANCE", 2500_00, 100);
        let md = md_for("RELIANCE");
        let first = oms
            .submit_order("inv2", "RELIANCE".to_string(), Side::Sell, Price(2600_00), Qty(60), Some(&md), 2_000_000)
            .unwrap();
        let err = oms
            .submit_order("inv3", "RELIANCE".to_string(), Side::Sell, Price(2600_00), Qty(50), Some(&md), 3_000_000)
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::InsufficientHoldings(_, _, _, _)), "{err:?}");
        assert_eq!(oms.get_order(first).unwrap().state, OrderState::Accepted);
        // 40 shares remain sellable.
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));
    }

    // ---- M04F2 integration regressions ----

    fn normalizer_with_mark(symbol: &str, ts_ms: u64, bid: i64, ask: i64) -> market_data::Normalizer {
        let mut n = market_data::Normalizer::new(market_data::MarketDataConfig::default());
        let event = market_data::SourceEvent::Snapshot(market_data::RawSnapshot {
            stream_id: market_data::StreamId::new("s1").unwrap(),
            instrument_id: market_data::InstrumentId::new(symbol).unwrap(),
            source_class: market_data::SourceClass::Synthetic,
            sequence: Some(1),
            source_time_ms: ts_ms,
            bids: vec![market_data::PriceLevelInput { price_paise: bid, qty_shares: 100 }],
            asks: vec![market_data::PriceLevelInput { price_paise: ask, qty_shares: 100 }],
            last_trade: None,
        });
        n.normalize(event, ts_ms).unwrap();
        n
    }

    #[test]
    fn validated_exposure_counts_resting_buys_across_partial_fill_and_reopen() {
        let path = tmp_journal("pending-buy-exposure");
        let mut config = ledger_config();
        config.max_position_exposure = Money(1_000);
        let open = || {
            let mut oms = OrderManager::new_with_account(
                config.clone(), Some(path.clone()), 207, 6107, START, 1_000_000_000,
            )
            .unwrap();
            oms.set_session_status(SessionStatus::Open);
            oms
        };
        let symbol = "RELIANCE";
        let normalizer = normalizer_with_mark(symbol, 1_000, 99, 100);
        let bindings = [("s1".to_string(), symbol.to_string())];
        let submit = |oms: &mut OrderManager, key, qty| {
            oms.submit_order_validated(
                key, symbol.into(), Side::Buy, Price(100), Qty(qty),
                1_000_000_000, &normalizer, &bindings, 1_000,
            )
        };
        let mut oms = open();
        let first = submit(&mut oms, "pending-first", 6).unwrap();
        assert!(matches!(
            submit(&mut oms, "pending-over-cap", 5),
            Err(OmsError::RiskRejected(_, reason)) if reason.starts_with("ExceedsMaxExposure:")
        ));
        assert_eq!(oms.total_reserved(), Money(720));

        oms.process_fill(first, symbol, Side::Buy, Price(100), Qty(2), 1_000_000_001)
            .unwrap();
        assert_eq!(oms.total_reserved(), Money(480));
        drop(oms);

        let mut reopened = open();
        assert!(!reopened.is_recovery_blocked());
        assert_eq!(reopened.ledger().cost_basis(symbol), Some(Money(240)));
        assert_eq!(reopened.total_reserved(), Money(480));
        assert!(matches!(
            submit(&mut reopened, "pending-after-reopen", 3),
            Err(OmsError::RiskRejected(_, reason)) if reason.starts_with("ExceedsMaxExposure:")
        ));
        reopened.cancel_order(first, 1_000_000_002).unwrap();
        submit(&mut reopened, "pending-after-cancel", 5).unwrap();
        assert_eq!(reopened.total_reserved(), Money(600));
        drop(reopened);
        cleanup_journal(&path);
    }

    #[test]
    fn failed_validated_admission_does_not_consume_an_order_rate_slot() {
        let path = tmp_journal("validated-admission-rate");
        let mut config = ledger_config();
        config.max_order_rate_per_sec = 1;
        let mut oms = OrderManager::new_with_account(
            config, Some(path.clone()), 208, 6108, START, 1_000_000_000,
        )
        .unwrap();
        oms.set_session_status(SessionStatus::Open);
        let normalizer = normalizer_with_mark("RELIANCE", 1_000, 99, 100);
        let bindings = [("s1".to_string(), "RELIANCE".to_string())];
        let submit = |oms: &mut OrderManager, key| {
            oms.submit_order_validated(
                key, "RELIANCE".into(), Side::Buy, Price(100), Qty(1),
                1_000_000_000, &normalizer, &bindings, 1_000,
            )
        };
        let conn = rusqlite::Connection::open(path.with_extension("sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_test_admission BEFORE INSERT ON orders \
             BEGIN SELECT RAISE(ABORT, 'test admission write failed'); END;",
        )
        .unwrap();
        assert!(matches!(
            submit(&mut oms, "retry-rate"),
            Err(OmsError::JournalError(message)) if message.contains("test admission write failed")
        ));
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert!(oms.journal().unwrap().load_orders().unwrap().is_empty());
        assert!(!oms.risk_engine().get_session_state().processed_idempotency_keys.contains_key("retry-rate"));

        conn.execute_batch("DROP TRIGGER reject_test_admission;").unwrap();
        let accepted = submit(&mut oms, "retry-rate").unwrap();
        assert_eq!(
            oms.risk_engine().get_session_state().processed_idempotency_keys.get("retry-rate"),
            Some(&RiskDecision::Approved)
        );
        assert_eq!(submit(&mut oms, "retry-rate").unwrap(), accepted);
        assert!(matches!(
            submit(&mut oms, "retry-rate-other"),
            Err(OmsError::RiskRejected(_, reason)) if reason.starts_with("OrderRateLimitExceeded:")
        ));
        assert_eq!(oms.total_reserved(), Money(120));
        drop(conn);
        drop(oms);
        cleanup_journal(&path);
    }

    #[test]
    fn versioned_fee_recovers_partial_buy_and_settles_exactly() {
        let path = tmp_journal("versioned-fee");
        let start = Money(1_505);
        let open = || OrderManager::new_with_account(
            ledger_config(), Some(path.clone()), 21, 4242, start, 1_000_000_000,
        ).unwrap();
        let policy = FeePolicyVersion::NseCashIntradayEstimate2026V1;
        let normalizer = normalizer_with_mark("RELIANCE", 1_000, 499, 501);
        let bindings = vec![("s1".to_string(), "RELIANCE".to_string())];
        let buy;
        {
            let mut oms = open();
            oms.set_validated_fee_policy(policy);
            oms.set_session_status(SessionStatus::Open);
            buy = oms.submit_order_validated(
                "versioned-buy", "RELIANCE".into(), Side::Buy, Price(501), Qty(3),
                1_000_000_000, &normalizer, &bindings, 1_000,
            ).unwrap();
            assert_eq!(oms.total_reserved(), Money(1_505));
            assert!(oms.process_fill(buy, "RELIANCE", Side::Buy, Price(502), Qty(2), 1_000_000_001).is_err());
            assert_eq!(oms.total_reserved(), Money(1_505));
            oms.process_fill(buy, "RELIANCE", Side::Buy, Price(500), Qty(2), 1_000_000_002).unwrap();
            assert_eq!(oms.total_reserved(), Money(502));
            assert_eq!(oms.ledger().cash_balance, Money(start.0 - 1_001));
            assert_eq!(oms.available_funds(), Some(Money(2)));
            assert_eq!(oms.ledger().cost_basis("RELIANCE"), Some(Money(1_001)));
        }
        {
            let mut oms = open();
            assert_eq!(oms.get_order(buy).unwrap().fee_policy, policy);
            assert_eq!(oms.total_reserved(), Money(502));
            oms.process_fill(buy, "RELIANCE", Side::Buy, Price(500), Qty(2), 1_000_000_003).unwrap();
            assert_eq!(oms.journal().unwrap().load_fills().unwrap().len(), 1);
            oms.cancel_order(buy, 1_000_000_004).unwrap();
            assert_eq!(oms.total_reserved(), Money::ZERO);
            oms.set_validated_fee_policy(policy);
            oms.set_session_status(SessionStatus::Open);
            let sell = oms.submit_order_validated(
                "versioned-sell", "RELIANCE".into(), Side::Sell, Price(600), Qty(2),
                1_000_000_005, &normalizer, &bindings, 1_000,
            ).unwrap();
            oms.process_fill(sell, "RELIANCE", Side::Sell, Price(600), Qty(2), 1_000_000_006).unwrap();
            assert_eq!(oms.ledger().cash_balance, Money(start.0 + 198));
            assert_eq!(oms.ledger().cumulative_fees, Money(2));
            assert!(oms.get_position("RELIANCE").is_none());
        }
        let recovered = open();
        assert_eq!(recovered.ledger().realized_pnl, Money(198));
        assert_eq!(recovered.ledger().cash_balance, Money(start.0 + 198));
        drop(recovered);
        let conn = rusqlite::Connection::open(path.with_extension("sqlite")).unwrap();
        conn.execute(
            "UPDATE fills SET fee_components=NULL WHERE order_id=?1",
            [i64::try_from(buy).unwrap()],
        ).unwrap();
        drop(conn);
        assert!(matches!(
            OrderManager::new_with_account(ledger_config(), Some(path.clone()), 21, 4242, start, 1_000_000_000),
            Err(OmsError::RecoveryInconsistent(reason)) if reason.contains("fee components mismatch")
        ));
        cleanup_journal(&path);
    }

    // S01-S05: authoritative session enforcement.
    #[test]
    fn session_gate_enforced_on_production_and_configured_paths() {
        let mut oms = new_ledger_oms();
        let normalizer = normalizer_with_mark("RELIANCE", 1_000, 2500_00, 2501_00);
        let bindings = vec![("s1".to_string(), "RELIANCE".to_string())];
        let md = md_for("RELIANCE");

        // S04: the production path fails closed without authoritative session state.
        let err = oms
            .submit_order_validated("sess-0", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), 1_000_000_000, &normalizer, &bindings, 1_000)
            .err()
            .unwrap();
        assert!(matches!(err, OmsError::SessionNotConfigured), "{err:?}");

        // S01: a verified open session admits.
        oms.set_session_status(SessionStatus::Open);
        oms.submit_order_validated("sess-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), 1_000_000_000, &normalizer, &bindings, 1_000)
            .unwrap();

        // S02: a closed session rejects new exposure.
        oms.set_session_status(SessionStatus::Closed);
        assert!(oms
            .submit_order_validated("sess-2", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), 1_000_000_000, &normalizer, &bindings, 1_000)
            .is_err());

        // S05: once a session is configured, the legacy path is enforced too.
        let err = oms
            .submit_order("sess-3", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 2_000_000)
            .err()
            .unwrap();
        assert!(err.to_string().contains("InvalidSession"), "{err:?}");

        // S03: an unknown session rejects.
        oms.set_session_status(SessionStatus::Unknown);
        assert!(oms
            .submit_order_validated("sess-4", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), 1_000_000_000, &normalizer, &bindings, 1_000)
            .is_err());
    }

    // S06-S13: controlled reduce-only exits under the emergency lock.
    #[test]
    fn reduce_only_exits_are_bounded_by_inventory_and_keep_lock() {
        let mut oms = new_ledger_oms();
        buy_fill(&mut oms, "ro-buy-1", "RELIANCE", 2500_00, 100);
        oms.engage_emergency_lock().unwrap();
        let md = md_for("RELIANCE");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;

        // S06/S07: ordinary BUY and SELL stay blocked under the lock.
        assert!(oms.submit_order("ro-b1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 2_000_000).is_err());
        assert!(oms.submit_order("ro-s1", "RELIANCE".to_string(), Side::Sell, Price(2500_00), Qty(1), Some(&md), 2_000_000).is_err());

        // S08: an authorized valid reduce-only exit is accepted.
        let first = oms
            .submit_reduce_only_exit("ro-e1", "RELIANCE".to_string(), Price(2500_00), Qty(60), Some(&md), 2_000_000, now)
            .unwrap();
        // S13: the lock remains latched.
        assert!(oms.risk_engine().is_emergency_locked());
        // S11: competing exits cannot claim reserved inventory (100 - 60 = 40).
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));
        // S09: excessive exit quantity rejected.
        assert!(matches!(
            oms.submit_reduce_only_exit("ro-e2", "RELIANCE".to_string(), Price(2500_00), Qty(41), Some(&md), 2_000_000, now),
            Err(OmsError::InsufficientHoldings(_, _, _, _))
        ));
        // S12: a partial exit fill updates inventory and reservations.
        oms.tick_simulator(100_000_000, &[FillFixture {
            order_id: first,
            symbol: "RELIANCE".to_string(),
            side: Side::Sell,
            price: Price(2500_00),
            qty: Qty(60),
            fill_ratio: 0.5,
            should_fill: true,
            should_reject: false,
        }])
        .unwrap();
        assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(70));
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(40));
        // S10: no inventory is never authorized.
        let mut empty = new_ledger_oms();
        assert!(matches!(
            empty.submit_reduce_only_exit("ro-e3", "RELIANCE".to_string(), Price(2500_00), Qty(1), Some(&md), 2_000_000, now),
            Err(OmsError::InsufficientHoldings(_, _, _, _))
        ));
    }

    // M06P0: sellable_quantity derives from confirmed long position minus SELL
    // reservations, not from active order remainders. A fully-filled buy leaves
    // confirmed inventory sellable even when no order is active (demo scenario).
    #[test]
    fn sellable_quantity_derives_from_confirmed_position_not_active_orders() {
        let mut oms = new_ledger_oms();
        let md = md_for("RELIANCE");

        // An unfilled buy does not create inventory.
        let buy_id = oms
            .submit_order(
                "sq-buy-2",
                "RELIANCE".to_string(),
                Side::Buy,
                Price(2500_00),
                Qty(10),
                Some(&md),
                1_000_000,
            )
            .unwrap();
        assert_eq!(oms.get_order(buy_id).unwrap().state, OrderState::Accepted);
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(0));
        oms.cancel_order(buy_id, 1_000_001).unwrap();

        // Filled orders remain in the OMS for idempotency and recovery.
        let filled_buy = buy_fill(&mut oms, "sq-buy-1", "RELIANCE", 2500_00, 100);
        assert_eq!(oms.get_order(filled_buy).unwrap().state, OrderState::Filled);
        assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(100));
        assert!(oms.orders.values().all(|order| !order.state.is_active()));
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(100));

        oms.submit_order(
            "sq-buy-3", "RELIANCE".into(), Side::Buy, Price(2500_00), Qty(10),
            Some(&md), 2_000_000,
        ).unwrap();
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(100));

        // Active SELL orders reserve against confirmed inventory.
        let sell1 = oms
            .submit_order(
                "sq-sell-1",
                "RELIANCE".to_string(),
                Side::Sell,
                Price(2600_00),
                Qty(30),
                Some(&md),
                2_000_000,
            )
            .unwrap();
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(70));
        oms.submit_order(
            "sq-sell-2", "RELIANCE".into(), Side::Sell, Price(2600_00), Qty(50),
            Some(&md), 2_000_000,
        ).unwrap();
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(20));

        // Unknown symbol yields no sellable inventory.
        assert_eq!(oms.sellable_quantity("TCS"), Qty(0));

        // Cancelling a sell order releases only its reservation.
        oms.cancel_order(sell1, 2_000_001).unwrap();
        assert_eq!(oms.get_order(sell1).unwrap().state, OrderState::Canceled);
        assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(50));

        // Zero-holdings OMS has no sellable inventory.
        let empty = new_ledger_oms();
        assert_eq!(empty.sellable_quantity("RELIANCE"), Qty(0));
    }

    #[test]
    fn sell_reservations_recover_and_excess_reservations_fail_closed() {
        let path = tmp_journal("sell-reservations");
        let open = || OrderManager::new_with_account(
            ledger_config(), Some(path.clone()), 21, 4242, START, 1_000_000_000,
        );
        let sell;
        {
            let mut oms = open().unwrap();
            buy_fill(&mut oms, "buy", "RELIANCE", 2500_00, 100);
            sell = oms.submit_order(
                "sell", "RELIANCE".into(), Side::Sell, Price(2500_00), Qty(40),
                Some(&md_for("RELIANCE")), 1_100_000_000,
            ).unwrap();
            oms.process_fill(sell, "RELIANCE", Side::Sell, Price(2500_00), Qty(10), 1_100_000_001)
                .unwrap();
        }
        {
            let conn = rusqlite::Connection::open(path.with_extension("sqlite")).unwrap();
            conn.execute("UPDATE orders SET status='Unknown' WHERE id=?1", [sell as i64]).unwrap();
        }
        {
            let mut oms = open().unwrap();
            assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(90));
            assert_eq!(oms.sellable_quantity("RELIANCE"), Qty(60));
            oms.orders.get_mut(&sell).unwrap().qty = Qty(i64::MAX);
            assert_eq!(oms.sellable_quantity("RELIANCE"), Qty::ZERO);
            assert!(matches!(
                oms.checked_sellable_quantity("RELIANCE"),
                Err(OmsError::RecoveryInconsistent(_))
            ));
        }
        {
            let conn = rusqlite::Connection::open(path.with_extension("sqlite")).unwrap();
            conn.execute("UPDATE orders SET qty=101 WHERE id=?1", [sell as i64]).unwrap();
        }
        assert!(matches!(
            open(),
            Err(OmsError::RecoveryInconsistent(reason)) if reason.contains("sell reservations")
        ));
        cleanup_journal(&path);
    }

    // S16/S27/S28/S29/S30: one-shot dispatch and duplicate semantics.
    #[test]
    fn rejected_and_cached_approvals_are_not_redispatched() {
        let mut oms = new_oms();
        let md = test_market_data();
        // S28: a repeated rejected submission is an error, never Ok.
        assert!(oms.submit_order("dup-rej", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(100_000), Some(&md), 1_000_000).is_err());
        assert!(oms.submit_order("dup-rej", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(100_000), Some(&md), 1_000_000).is_err());
        // S27: a conflicting duplicate payload is rejected.
        assert!(matches!(
            oms.submit_order("dup-rej", "RELIANCE".to_string(), Side::Buy, Price(2600_00), Qty(100_000), Some(&md), 1_000_000),
            Err(OmsError::DuplicateIdempotencyKey(_))
        ));
        // S29: an approved order is dispatched once (same id, same reservation).
        let id1 = oms.submit_order("ok-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000).unwrap();
        let reserved = oms.total_reserved();
        let id2 = oms.submit_order("ok-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000).unwrap();
        assert_eq!(id1, id2);
        assert_eq!(oms.total_reserved(), reserved);
        // S30/S16: a cached approval is not re-authorized after the lock latches.
        oms.engage_emergency_lock().unwrap();
        assert!(matches!(
            oms.submit_order("ok-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000),
            Err(OmsError::RiskRejected(_, _))
        ));
    }

    // ---- M04F2-R regressions ----

    // R01/R05/R07: a reduce-only exit is durably recorded while latched,
    // repeated authorization does not dispatch again, and the latch stays.
    #[test]
    fn reduce_only_exit_is_durable_while_locked() {
        let path = tmp_journal("ro-durable");
        let mut oms = OrderManager::new_with_account(ledger_config(), Some(path.clone()), 95, 2468, START, 1_000_000_000).unwrap();
        let md = md_for("RELIANCE");
        buy_fill(&mut oms, "rd1", "RELIANCE", 2500_00, 100);
        oms.engage_emergency_lock().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let id = oms.submit_reduce_only_exit("rd2", "RELIANCE".to_string(), Price(2500_00), Qty(60), Some(&md), 2_000_000, now).unwrap();
        let orders = oms.journal().unwrap().load_orders().unwrap();
        assert!(orders.iter().any(|o| o.id == id && o.reduce_only == Some(true) && o.status == "Accepted"));
        // Latch remains durable after the accepted exit.
        assert!(oms.journal().unwrap().load_emergency_lock().unwrap());
        // Repeated authorization returns the same order and adds nothing.
        let repeat = oms.submit_reduce_only_exit("rd2", "RELIANCE".to_string(), Price(2500_00), Qty(60), Some(&md), 2_000_000, now).unwrap();
        assert_eq!(repeat, id);
        assert_eq!(oms.order_count(), 2);
        // Ordinary order remains durably blocked.
        assert!(oms.submit_order("rd3", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 2_000_000).is_err());
        cleanup_journal(&path);
    }

    // S19: unlock needs explicit authorization, reconciliation and no unresolved orders.
    #[test]
    fn unlock_requires_authorization_reconciliation_and_no_active_orders() {
        let path = tmp_journal("unlock");
        let mut oms = OrderManager::new_with_account(ledger_config(), Some(path.clone()), 91, 4321, START, 1_000_000_000).unwrap();
        let md = md_for("RELIANCE");
        let id = oms.submit_order("u1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000).unwrap();
        oms.engage_emergency_lock().unwrap();
        let auth = UnlockAuthorization { operator_authorized: true, financial_state_reconciled: true };
        // Unauthorized.
        assert!(oms.unlock_emergency(&UnlockAuthorization { operator_authorized: false, financial_state_reconciled: true }, "no auth").is_err());
        assert!(oms.risk_engine().is_emergency_locked());
        assert!(oms.journal().unwrap().load_emergency_lock().unwrap());
        // Unreconciled.
        assert!(oms.unlock_emergency(&UnlockAuthorization { operator_authorized: true, financial_state_reconciled: false }, "no recon").is_err());
        assert!(oms.journal().unwrap().load_emergency_lock().unwrap());
        // Active unresolved order.
        assert!(oms.unlock_emergency(&auth, "attempt with active order").is_err());
        assert!(oms.journal().unwrap().load_emergency_lock().unwrap());
        oms.cancel_order(id, 2_000_000).unwrap();
        // Authorized, reconciled, resolved.
        oms.unlock_emergency(&auth, "operator reconciled and authorized").unwrap();
        assert!(!oms.risk_engine().is_emergency_locked());
        assert!(!oms.journal().unwrap().load_emergency_lock().unwrap());
        cleanup_journal(&path);
    }

    // S21: emergency handling of a partially filled order keeps its fills.
    #[test]
    fn emergency_with_partially_filled_order_preserves_fills() {
        let mut oms = new_ledger_oms();
        let md = md_for("RELIANCE");
        let id = oms.submit_order("pf1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(100), Some(&md), 1_000_000).unwrap();
        oms.tick_simulator(100_000_000, &[FillFixture {
            order_id: id,
            symbol: "RELIANCE".to_string(),
            side: Side::Buy,
            price: Price(2500_00),
            qty: Qty(100),
            fill_ratio: 0.4,
            should_fill: true,
            should_reject: false,
        }]).unwrap();
        assert_eq!(oms.get_order(id).unwrap().state, OrderState::PartiallyFilled);
        let cash = oms.ledger().cash_balance;
        let report = oms.emergency_stop(2_000_000).unwrap();
        assert_eq!(report.canceled_order_ids, vec![id]);
        assert_eq!(oms.get_order(id).unwrap().state, OrderState::Canceled);
        assert_eq!(oms.get_position("RELIANCE").unwrap().quantity, Qty(40));
        assert_eq!(oms.ledger().cash_balance, cash);
        assert_eq!(oms.total_reserved().0, 0);
    }

    // S35: a mirror failure AFTER the durable commit blocks further admission
    // while the committed financial result is preserved.
    #[test]
    fn post_commit_mirror_failure_blocks_further_admission() {
        let path = tmp_journal("mirrorfail");
        let mut oms = OrderManager::new_with_account(ledger_config(), Some(path.clone()), 81, 1234, START, 1_000_000_000).unwrap();
        let md = md_for("RELIANCE");
        let id = oms.submit_order("mf1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(100), Some(&md), 1_000_000).unwrap();
        // Drop the risk reservation externally so the post-commit release fails.
        let reserved = oms.total_reserved();
        oms.risk_engine().release_reservation(reserved).unwrap();
        let err = oms.tick_simulator(100_000_000, &[FillFixture {
            order_id: id,
            symbol: "RELIANCE".to_string(),
            side: Side::Buy,
            price: Price(2500_00),
            qty: Qty(100),
            fill_ratio: 1.0,
            should_fill: true,
            should_reject: false,
        }]).err().unwrap();
        assert!(matches!(err, OmsError::RiskEngine(_)), "{err:?}");
        assert!(oms.is_recovery_blocked());
        // Durable committed result preserved exactly once.
        assert_eq!(oms.journal().unwrap().load_fills().unwrap().len(), 1);
        // Further admission is blocked.
        assert!(matches!(
            oms.submit_order("mf2", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 2_000_000),
            Err(OmsError::RecoveryBlocked(_))
        ));
        cleanup_journal(&path);
    }

    // S43: a mark for another instrument cannot authorize admission.
    #[test]
    fn mismatched_instrument_mark_cannot_authorize_admission() {
        let mut oms = new_ledger_oms();
        oms.set_session_status(SessionStatus::Open);
        let normalizer = normalizer_with_mark("TCS", 1_000, 2500_00, 2501_00);
        let bindings = vec![("s1".to_string(), "RELIANCE".to_string())];
        let cash = oms.ledger().cash_balance;
        let err = oms
            .submit_order_validated("im1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), 1_000_000_000, &normalizer, &bindings, 1_000)
            .err()
            .unwrap();
        assert!(err.to_string().contains("missing market data"), "{err:?}");
        assert_eq!(oms.ledger().cash_balance, cash);
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert_eq!(oms.get_order(1).unwrap().state, OrderState::Rejected);
    }

    // S17: deterministic serialization orders of emergency and admission.
    #[test]
    fn emergency_and_admission_serialization_orders() {
        let mut oms = new_oms();
        let md = test_market_data();
        // Order already admitted before the emergency intent.
        let id = oms.submit_order("race-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000).unwrap();
        oms.engage_emergency_lock().unwrap();
        let report = oms.emergency_stop(2_000_000).unwrap();
        assert_eq!(report.canceled_order_ids, vec![id]);
        assert_eq!(oms.get_order(id).unwrap().state, OrderState::Canceled);
        // Emergency committed before a new admission: rejected.
        assert!(oms.submit_order("race-2", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 2_000_000).is_err());
        // Cached approval for the dispatchable order cannot be re-authorized.
        assert!(matches!(
            oms.submit_order("race-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 2_000_000),
            Err(OmsError::RiskRejected(_, _))
        ));
    }

    // S23: a cancellation failure is visible, does not confirm cancellation and
    // releases nothing; a later confirmed cancellation applies exactly once.
    #[test]
    fn cancellation_failure_is_visible_and_preserves_reservation() {
        let _failure_guard = FAILURE_INJECTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _clear_guard = ClearFailuresOnDrop;
        event_journal::test_failure_injection::clear_all_failures();
        let path = tmp_journal("cancelfail");
        let mut oms = OrderManager::new_with_account(ledger_config(), Some(path.clone()), 101, 1111, START, 1_000_000_000).unwrap();
        let md = md_for("RELIANCE");
        let id = oms.submit_order("cf1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000).unwrap();
        let reserved = oms.total_reserved();
        event_journal::test_failure_injection::set_fail_at_order_update_tx(true);
        let err = oms.cancel_order(id, 2_000_000).err().unwrap();
        event_journal::test_failure_injection::set_fail_at_order_update_tx(false);
        assert!(matches!(err, OmsError::JournalError(_)), "{err:?}");
        // Request is not a confirmed cancellation.
        assert_eq!(oms.get_order(id).unwrap().state, OrderState::Accepted);
        assert_eq!(oms.total_reserved(), reserved);
        assert_eq!(oms.risk_engine().get_session_state().reserved_capital, reserved);
        // Later confirmed cancellation succeeds exactly once.
        oms.cancel_order(id, 3_000_000).unwrap();
        assert_eq!(oms.get_order(id).unwrap().state, OrderState::Canceled);
        assert_eq!(oms.total_reserved().0, 0);
        assert!(matches!(oms.cancel_order(id, 4_000_000).err().unwrap(), OmsError::TerminalOrder(_)));
        cleanup_journal(&path);
    }

    // R06: a durable reduce-only write failure dispatches nothing and keeps
    // the latch; the retry is recorded exactly once.
    #[test]
    fn reduce_only_journal_failure_fails_closed_without_dispatch() {
        let _failure_guard = FAILURE_INJECTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _clear_guard = ClearFailuresOnDrop;
        event_journal::test_failure_injection::clear_all_failures();
        let path = tmp_journal("ro-fail");
        let mut oms = OrderManager::new_with_account(ledger_config(), Some(path.clone()), 102, 2222, START, 1_000_000_000).unwrap();
        let md = md_for("RELIANCE");
        buy_fill(&mut oms, "rof1", "RELIANCE", 2500_00, 100);
        oms.engage_emergency_lock().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let orders_before = oms.journal().unwrap().load_orders().unwrap().len();
        event_journal::test_failure_injection::set_fail_at_order_tx(true);
        let err = oms.submit_reduce_only_exit("rof2", "RELIANCE".to_string(), Price(2500_00), Qty(10), Some(&md), 2_000_000, now).err().unwrap();
        event_journal::test_failure_injection::set_fail_at_order_tx(false);
        assert!(matches!(err, OmsError::JournalError(_)), "{err:?}");
        assert_eq!(oms.order_count(), 1);
        assert_eq!(oms.journal().unwrap().load_orders().unwrap().len(), orders_before);
        assert!(oms.journal().unwrap().load_emergency_lock().unwrap());
        // Retry (same identity) succeeds and is recorded once.
        oms.submit_reduce_only_exit("rof2", "RELIANCE".to_string(), Price(2500_00), Qty(10), Some(&md), 2_000_000, now).unwrap();
        assert_eq!(oms.journal().unwrap().load_orders().unwrap().len(), orders_before + 1);
        cleanup_journal(&path);
    }

    // S33: invalid financial state at recovery blocks admission (fail closed).
    #[test]
    fn invalid_risk_state_at_recovery_blocks_admission() {
        let path = tmp_journal("badrisk");
        let cfg = ledger_config();
        {
            let mut oms = OrderManager::new_with_account(cfg.clone(), Some(path.clone()), 111, 3333, START, 1_000_000_000).unwrap();
            buy_fill(&mut oms, "br1", "RELIANCE", 2500_00, 10);
        }
        let db = path.with_extension("sqlite");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute("UPDATE risk_state SET cash_balance = cash_balance + 1", []).unwrap();
        }
        let err = OrderManager::new_with_account(cfg.clone(), Some(path.clone()), 111, 3333, START, 1_000_000_000).err().unwrap();
        assert!(matches!(err, OmsError::RecoveryInconsistent(_)), "{err:?}");
        let mut blocked = OrderManager::open_blocked_on_error(cfg, Some(path.clone()), 111, 3333, START, 1_000_000_000).unwrap();
        assert!(blocked.is_recovery_blocked());
        let md = md_for("RELIANCE");
        assert!(blocked.submit_order("br2", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 5_000_000).is_err());
        cleanup_journal(&path);
    }

    // C02/C03: termination AFTER the durable commit, before derived mirror
    // synchronization completes. Reopening must reconstruct exactly-once effects.
    #[test]
    fn crash_after_commit_preserves_exactly_once_effects() {
        check_fee_crash_barrier(false, true);
    }

    #[test]
    fn versioned_fee_survives_both_crash_barriers() {
        check_fee_crash_barrier(true, false);
        check_fee_crash_barrier(true, true);
    }

    fn check_fee_crash_barrier(versioned: bool, commit: bool) {
        use std::io::Write as _;
        let helper = {
            let exe = std::env::current_exe().unwrap();
            exe.ancestors()
                .filter(|a| a.file_name().and_then(|n| n.to_str()) == Some("debug"))
                .map(|a| a.join("crash_test_helper.exe"))
                .find(|p| p.exists())
                .expect("crash helper built")
        };
        let db_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../verify/crash-test-db");
        fs::create_dir_all(&db_root).unwrap();
        let db_root = fs::canonicalize(&db_root).unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let journal_path = db_root.join(format!("crashpost-{}-{}.jsonl", std::process::id(), nanos));
        let mut command = Command::new(&helper);
        command.arg(journal_path.to_str().unwrap())
            .env_remove("TIDE_CRASH_AFTER_COMMIT")
            .env_remove("TIDE_CRASH_VERSIONED_FEE");
        if commit {
            command.env("TIDE_CRASH_AFTER_COMMIT", "1");
        }
        if versioned {
            command.env("TIDE_CRASH_VERSIONED_FEE", "1");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut child_stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => { let _ = tx.send(line.clone()); }
                    Err(_) => break,
                }
            }
        });
        let order_line = read_child_signal(&rx, Duration::from_secs(20), "ORDER_SUBMITTED");
        let order_id: u64 = order_line.trim_start_matches("ORDER_SUBMITTED").trim().parse().unwrap();
        let barrier_line = read_child_signal(&rx, Duration::from_secs(20), "BARRIER_READY");
        assert_eq!(barrier_line.trim(), "BARRIER_READY");
        if commit {
            child_stdin.write_all(b"COMMIT\n").unwrap();
            child_stdin.flush().unwrap();
            let post = read_child_signal(&rx, Duration::from_secs(20), "BARRIER_POST_COMMIT");
            assert_eq!(post.trim(), "BARRIER_POST_COMMIT");
        }
        // Terminate the exact test child while it is held at the selected barrier.
        child.kill().unwrap();
        drop(child_stdin);
        let mut waited = Duration::ZERO;
        while child.try_wait().unwrap().is_none() && waited < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(50));
            waited += Duration::from_millis(50);
        }
        assert!(child.try_wait().unwrap().is_some(), "child must be reaped");

        let cfg = ledger_config();
        let mut oms = OrderManager::new_with_account(cfg.clone(), Some(journal_path.clone()), 999, 8888, START, 1_000_000_000).unwrap();
        let ord = oms.get_order(order_id).unwrap();
        if versioned {
            assert_eq!(ord.fee_policy, FeePolicyVersion::NseCashIntradayEstimate2026V1);
            if !commit {
                assert_eq!(ord.state, OrderState::Accepted);
                assert_eq!(ord.filled_qty, Qty::ZERO);
                assert_eq!(oms.total_reserved(), Money(1_505));
                assert_eq!(oms.ledger().cash_balance, START);
                assert!(oms.journal().unwrap().load_fills().unwrap().is_empty());
                assert!(oms.journal().unwrap().load_lots().unwrap().is_empty());
            } else {
                assert_eq!(ord.state, OrderState::PartiallyFilled);
                assert_eq!(ord.filled_qty, Qty(2));
                assert_eq!(oms.total_reserved(), Money(502));
                assert_eq!(oms.ledger().cash_balance, Money(START.0 - 1_001));
                assert_eq!(oms.journal().unwrap().load_lots().unwrap()[0].extra_cost_qty, 1);
                oms.process_fill(order_id, "RELIANCE", Side::Buy, Price(500), Qty(2), 2_000_000_000).unwrap();
                let fills = oms.journal().unwrap().load_fills().unwrap();
                assert_eq!(fills.len(), 1);
                assert_eq!(fills[0].fee_components.as_ref().unwrap().total(), Some(Money(1)));
                assert_eq!(oms.ledger().cash_balance, Money(START.0 - 1_001));
            }
            drop(oms);
            cleanup_journal(&journal_path);
            return;
        }
        assert_eq!(ord.state, OrderState::Filled);
        assert_eq!(ord.filled_qty, Qty(100));
        assert_eq!(oms.total_reserved().0, 0);
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 25_002_000));
        // Duplicate replay after recovery has no second financial effect.
        oms.process_fill(order_id, "RELIANCE", Side::Buy, Price(2500_00), Qty(100), 5_000_000).unwrap();
        assert_eq!(oms.journal().unwrap().load_fills().unwrap().len(), 1);
        assert_eq!(oms.journal().unwrap().load_ledger().unwrap().len(), 1);
        assert_eq!(oms.ledger().cash_balance, Money(START.0 - 25_002_000));
        cleanup_journal(&journal_path);
    }

    // G12: deterministic emergency/admission race. A second connection holds the
    // SQLite write lock with the emergency latch update uncommitted; admission is
    // forced to contend on that lock (barrier), then the latch commits. The
    // serialization outcome is asserted, not timed: whichever side of the commit
    // the admission reaches, it must never persist past the authoritative latch.
    #[test]
    fn emergency_commit_during_admission_blocks_persisted_order() {
        let path = tmp_journal("race-lock");
        let cfg = ledger_config();
        let mut oms = OrderManager::new_with_account(cfg, Some(path.clone()), 121, 5151, START, 1_000_000_000).unwrap();
        let db = path.with_extension("sqlite");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.busy_timeout(Duration::from_secs(15)).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn.execute("UPDATE emergency_lock SET locked=1, reason='race' WHERE id=1", []).unwrap();

        let (attempt_tx, attempt_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<Result<u64, OmsError>>();
        let handle = thread::spawn(move || {
            let md = md_for("RELIANCE");
            attempt_tx.send(()).unwrap();
            let res = oms.submit_order("race-1", "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(10), Some(&md), 1_000_000);
            done_tx.send(res).unwrap();
            oms
        });
        // Admission attempt has begun; it cannot complete while the writer holds the lock.
        attempt_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Still in flight immediately before the latch commits: a completed attempt
        // here would mean it never actually contended on the write lock.
        assert!(matches!(
            done_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        conn.execute_batch("COMMIT").unwrap();

        let result = done_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let mut oms = handle.join().unwrap();
        assert!(result.is_err(), "admission must be rejected after the committed latch: {result:?}");
        assert_eq!(oms.journal().unwrap().load_orders().unwrap().len(), 0);
        assert_eq!(oms.total_reserved(), Money::ZERO);
        // Subsequent submissions also fail closed against the latched state.
        let md = md_for("RELIANCE");
        for key in ["race-2", "race-3"] {
            assert!(oms.submit_order(key, "RELIANCE".to_string(), Side::Buy, Price(2500_00), Qty(1), Some(&md), 2_000_000).is_err());
        }
        assert_eq!(oms.total_reserved(), Money::ZERO);
        drop(conn);
        cleanup_journal(&path);
    }

    #[test]
    fn match_replay_cohort_enforces_price_time_partial_fills_and_single_use_liquidity() {
        let path = tmp_journal("matcher-price-time");
        let cfg = ledger_config();
        let mut oms =
            OrderManager::new_with_account(cfg, Some(path.clone()), 201, 6101, START, 1_000_000)
                .unwrap();
        let md = md_for("RELIANCE");
        // Rest 3 buys: id1 @ 2500 (6), id2 @ 2510 (4), id3 @ 2500 (5) -> priority: id2, id1, id3.
        let id1 = oms
            .submit_order(
                "m-b1",
                "RELIANCE".into(),
                Side::Buy,
                Price(2500_00),
                Qty(6),
                Some(&md),
                1_000,
            )
            .unwrap();
        let id2 = oms
            .submit_order(
                "m-b2",
                "RELIANCE".into(),
                Side::Buy,
                Price(2510_00),
                Qty(4),
                Some(&md),
                2_000,
            )
            .unwrap();
        let id3 = oms
            .submit_order(
                "m-b3",
                "RELIANCE".into(),
                Side::Buy,
                Price(2500_00),
                Qty(5),
                Some(&md),
                3_000,
            )
            .unwrap();

        let digest = "1".repeat(64);
        // Ask liquidity of 7 @ 2499_00 fills id2 completely (4) and id1 partially (3); id3 untouched.
        let out = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 1,
                dataset_sha256: &digest,
                receive_ms: 100,
                now_ns: 100_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2499_00),
                    qty: Qty(7),
                }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: Some(id3),
            })
            .unwrap();
        assert!(!out.already_committed);
        assert_eq!(out.fills_committed, 2);
        assert_eq!(out.filled_order_ids, vec![id2, id1]);
        assert_eq!(oms.get_order(id2).unwrap().state, OrderState::Filled);
        assert_eq!(oms.get_order(id2).unwrap().filled_qty, Qty(4));
        assert_eq!(oms.get_order(id1).unwrap().state, OrderState::PartiallyFilled);
        assert_eq!(oms.get_order(id1).unwrap().filled_qty, Qty(3));
        assert_eq!(oms.get_order(id3).unwrap().state, OrderState::Accepted);
        assert_eq!(oms.get_order(id3).unwrap().filled_qty, Qty(0));
        assert_eq!(oms.ledger().position("RELIANCE").unwrap().quantity, Qty(7));
        assert_eq!(oms.max_matcher_run_id(), 1);
        // Each buy converts cash into cost basis, including its fee.
        assert_eq!(
            oms.risk_engine().get_session_state().max_cost_basis_equity,
            START
        );
        drop(oms);
        let recovered = OrderManager::new_with_account(
            ledger_config(),
            Some(path.clone()),
            201,
            6101,
            START,
            200_000_000,
        )
        .unwrap();
        assert!(!recovered.is_recovery_blocked());
        assert_eq!(
            recovered.risk_engine().get_session_state().max_cost_basis_equity,
            START
        );
        drop(recovered);
        cleanup_journal(&path);
    }

    #[test]
    fn fill_cannot_spend_cash_reserved_for_another_order() {
        let path = tmp_journal("fill-cash-coverage");
        let start = Money(100);
        let mut oms = OrderManager::new_with_account(
            ledger_config(), Some(path.clone()), 205, 6105, start, 1_000_000,
        )
        .unwrap();
        let symbol = "RELIANCE";
        let mut quote = md_for(symbol);
        quote.bid = Price(5);
        quote.ask = Price(6);
        let buy = oms
            .submit_order("cash-seed", symbol.into(), Side::Buy, Price(5), Qty(1), Some(&quote), 1_000_000)
            .unwrap();
        oms.process_fill(buy, symbol, Side::Buy, Price(5), Qty(1), 2_000_000)
            .unwrap();
        let resting = oms
            .submit_order("cash-rest", symbol.into(), Side::Buy, Price(5), Qty(3), Some(&quote), 3_000_000)
            .unwrap();
        let exit = oms
            .submit_order("cash-exit", symbol.into(), Side::Sell, Price(5), Qty(1), Some(&quote), 4_000_000)
            .unwrap();
        assert_eq!(oms.ledger().cash_balance, Money(75));
        assert_eq!(oms.total_reserved(), Money(75));

        let digest = "5".repeat(64);
        let input = ReplayCohortInput {
            run_id: 1,
            cohort_seq: 1,
            dataset_sha256: &digest,
            receive_ms: 5,
            now_ns: 5_000_000,
            symbol,
            best_bid: Some(market_data::DepthLevel { price: Price(5), qty: Qty(1) }),
            best_ask: None,
            allow_entries: false,
            allow_exits: true,
            market_invalid: false,
            max_eligible_order_id: Some(exit),
        };
        assert!(matches!(
            oms.process_fill(exit, symbol, Side::Sell, Price(5), Qty(1), input.now_ns),
            Err(OmsError::InsufficientAvailableFunds(id, Money(75), Money(60))) if id == exit
        ));
        assert!(matches!(
            oms.match_replay_cohort(&input),
            Err(OmsError::InsufficientAvailableFunds(id, Money(75), Money(60))) if id == exit
        ));
        assert_eq!(oms.get_order(exit).unwrap().filled_qty, Qty::ZERO);
        assert_eq!(oms.ledger().position(symbol).unwrap().quantity, Qty(1));
        assert_eq!(oms.ledger().cash_balance, Money(75));
        assert_eq!(oms.total_reserved(), Money(75));
        assert!(oms.journal().unwrap().load_matcher_cohorts().unwrap().is_empty());

        oms.cancel_order(resting, input.now_ns).unwrap();
        assert_eq!(oms.match_replay_cohort(&input).unwrap().filled_order_ids, vec![exit]);
        assert_eq!(oms.ledger().cash_balance, Money(60));
        assert_eq!(oms.total_reserved(), Money::ZERO);
        assert!(oms.ledger().position(symbol).is_none());
        drop(oms);

        let recovered = OrderManager::new_with_account(
            ledger_config(), Some(path.clone()), 205, 6105, start, 6_000_000,
        )
        .unwrap();
        assert!(!recovered.is_recovery_blocked());
        assert_eq!(recovered.ledger().cash_balance, Money(60));
        assert_eq!(recovered.total_reserved(), Money::ZERO);
        assert!(recovered.ledger().position(symbol).is_none());
        drop(recovered);
        cleanup_journal(&path);
    }

    #[test]
    fn match_replay_cohort_prevents_duplicates_and_recovers_committed_prefix() {
        let path = tmp_journal("matcher-recover");
        let cfg = ledger_config();
        let digest = "2".repeat(64);
        let id1;
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                202,
                6102,
                START,
                1_000_000,
            )
            .unwrap();
            let md = md_for("RELIANCE");
            id1 = oms
                .submit_order(
                    "r-b1",
                    "RELIANCE".into(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(10),
                    Some(&md),
                    1_000,
                )
                .unwrap();
            let input = ReplayCohortInput {
                run_id: 3,
                cohort_seq: 1,
                dataset_sha256: &digest,
                receive_ms: 500,
                now_ns: 500_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(4),
                }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: Some(id1),
            };
            let first = oms.match_replay_cohort(&input).unwrap();
            assert_eq!((first.already_committed, first.fills_committed), (false, 1));
            // Same cohort re-submitted: idempotent no-op.
            let dup = oms.match_replay_cohort(&input).unwrap();
            assert_eq!((dup.already_committed, dup.fills_committed), (true, 0));
            assert_eq!(oms.get_order(id1).unwrap().filled_qty, Qty(4));
        }

        // Reopen and verify committed prefix and duplicate protection persist.
        let mut recovered = OrderManager::recover(cfg, path.clone(), 202, 6102, 2_000_000).unwrap();
        assert_eq!(recovered.max_matcher_run_id(), 3);
        assert_eq!(recovered.get_order(id1).unwrap().filled_qty, Qty(4));
        let dup_after_restart = recovered
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 3,
                cohort_seq: 1,
                dataset_sha256: &digest,
                receive_ms: 500,
                now_ns: 500_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(4),
                }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: Some(id1),
            })
            .unwrap();
        assert_eq!(
            (dup_after_restart.already_committed, dup_after_restart.fills_committed),
            (true, 0)
        );
        assert_eq!(recovered.get_order(id1).unwrap().filled_qty, Qty(4));

        // Tampered digest for an already-committed cohort must fail closed.
        let bad_digest = "3".repeat(64);
        assert!(matches!(
            recovered.match_replay_cohort(&ReplayCohortInput {
                run_id: 3,
                cohort_seq: 1,
                dataset_sha256: &bad_digest,
                receive_ms: 500,
                now_ns: 500_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: None,
                allow_entries: false,
                allow_exits: false,
                market_invalid: false,
                max_eligible_order_id: None,
            }),
            Err(OmsError::RecoveryInconsistent(_))
        ));
        drop(recovered);
        cleanup_journal(&path);
    }

    #[test]
    fn match_replay_cohort_respects_gap_stale_session_and_emergency_lock() {
        let path = tmp_journal("matcher-safety");
        let cfg = ledger_config();
        let mut oms =
            OrderManager::new_with_account(cfg, Some(path.clone()), 203, 6103, START, 1_000_000)
                .unwrap();
        let md = md_for("RELIANCE");
        let buy_id = oms
            .submit_order(
                "s-b1",
                "RELIANCE".into(),
                Side::Buy,
                Price(2500_00),
                Qty(10),
                Some(&md),
                1_000,
            )
            .unwrap();
        let digest = "4".repeat(64);

        // Gap/stale invalidates cohort with 0 fills.
        let gap_out = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 1,
                dataset_sha256: &digest,
                receive_ms: 100,
                now_ns: 100_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(10),
                }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: true,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert_eq!(gap_out.fills_committed, 0);
        assert_eq!(oms.get_order(buy_id).unwrap().filled_qty, Qty(0));

        // ExitOnly (allow_entries=false) blocks buy fills.
        let exit_only_out = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 1,
                dataset_sha256: &digest,
                receive_ms: 200,
                now_ns: 200_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(10),
                }),
                allow_entries: false,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert_eq!(exit_only_out.fills_committed, 0);

        // Valid Open cohort fills buy (6 shares).
        let open_out = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 2,
                dataset_sha256: &digest,
                receive_ms: 300,
                now_ns: 300_000_000,
                symbol: "RELIANCE",
                best_bid: None,
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(6),
                }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert_eq!(open_out.fills_committed, 1);
        assert_eq!(oms.ledger().position("RELIANCE").unwrap().quantity, Qty(6));

        // Engage emergency lock and submit a reduce-only exit for 4 shares.
        oms.engage_emergency_lock().unwrap();
        let ro_id = oms
            .submit_reduce_only_exit(
                "s-ro1",
                "RELIANCE".into(),
                Price(2500_00),
                Qty(4),
                Some(&md),
                400_000_000,
                400,
            )
            .unwrap();
        // Under emergency lock, resting buy stays blocked while reduce-only exit fills.
        let locked_out = oms
            .match_replay_cohort(&ReplayCohortInput {
                run_id: 1,
                cohort_seq: 3,
                dataset_sha256: &digest,
                receive_ms: 400,
                now_ns: 400_000_000,
                symbol: "RELIANCE",
                best_bid: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(4),
                }),
                best_ask: Some(market_data::DepthLevel {
                    price: Price(2500_00),
                    qty: Qty(4),
                }),
                allow_entries: true,
                allow_exits: true,
                market_invalid: false,
                max_eligible_order_id: None,
            })
            .unwrap();
        assert_eq!(locked_out.filled_order_ids, vec![ro_id]);
        assert_eq!(oms.get_order(buy_id).unwrap().filled_qty, Qty(6));
        assert_eq!(oms.ledger().position("RELIANCE").unwrap().quantity, Qty(2));
        drop(oms);
        cleanup_journal(&path);
    }

    #[test]
    fn v6_13_failed_journal_persistence_rolls_back_order_and_fill_atomically() {
        use event_journal::test_failure_injection::{
            clear_all_failures, set_fail_at_fill_tx, set_fail_at_order_tx,
        };
        let _failure_guard = FAILURE_INJECTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _clear_guard = ClearFailuresOnDrop;
        clear_all_failures();

        let path = tmp_journal("v6-13-journal-fail");
        let cfg = ledger_config();
        let id1;
        let cash_after_submit;
        let reserved_after_submit;
        {
            let mut oms = OrderManager::new_with_account(
                cfg.clone(),
                Some(path.clone()),
                1309,
                7109,
                START,
                1_000_000,
            )
            .unwrap();
            let md = md_for("RELIANCE");

            // Failed order persistence must leave zero in-memory order or reservation.
            set_fail_at_order_tx(true);
            let sub_err = oms
                .submit_order_with_failure_injection(
                    "jf-fail-sub",
                    "RELIANCE".into(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(4),
                    Some(&md),
                    1_000,
                    true,
                )
                .unwrap_err();
            set_fail_at_order_tx(false);
            assert!(matches!(sub_err, OmsError::JournalError(_)));
            assert_eq!(oms.order_count(), 0);
            assert_eq!(oms.total_reserved(), Money::ZERO);
            assert_eq!(oms.ledger().cash_balance, START);

            // Successful order submit followed by failed fill persistence must roll back cleanly.
            id1 = oms
                .submit_order_with_failure_injection(
                    "jf-ok-sub",
                    "RELIANCE".into(),
                    Side::Buy,
                    Price(2500_00),
                    Qty(4),
                    Some(&md),
                    1_100,
                    false,
                )
                .unwrap();
            cash_after_submit = oms.ledger().cash_balance;
            reserved_after_submit = oms.total_reserved();

            set_fail_at_fill_tx(true);
            let fill_err = oms
                .process_fill_with_failure_injection(
                    id1,
                    "RELIANCE",
                    Side::Buy,
                    Price(2500_00),
                    Qty(2),
                    1_200,
                    true,
                )
                .unwrap_err();
            set_fail_at_fill_tx(false);
            assert!(matches!(fill_err, OmsError::JournalError(_)));
            assert_eq!(oms.get_order(id1).unwrap().filled_qty, Qty::ZERO);
            assert_eq!(oms.get_order(id1).unwrap().state, OrderState::Accepted);
            assert_eq!(oms.ledger().held_quantity("RELIANCE"), Qty::ZERO);
            assert_eq!(oms.ledger().cash_balance, cash_after_submit);
            assert_eq!(oms.total_reserved(), reserved_after_submit);
        }

        // Recovered SQLite state must match pre-failure state with zero divergence.
        let rec = OrderManager::recover(cfg, path.clone(), 1309, 7109, 2_000_000).unwrap();
        assert_eq!(rec.order_count(), 1);
        assert_eq!(rec.get_order(id1).unwrap().filled_qty, Qty::ZERO);
        assert_eq!(rec.get_order(id1).unwrap().state, OrderState::Accepted);
        assert_eq!(rec.ledger().held_quantity("RELIANCE"), Qty::ZERO);
        assert_eq!(rec.ledger().cash_balance, cash_after_submit);
        assert_eq!(rec.total_reserved(), reserved_after_submit);
        drop(rec);
        cleanup_journal(&path);
        clear_all_failures();
    }

    #[test]
    fn position_split_capability_and_intent_audits_stay_authoritative() {
        let mut oms = new_oms();
        let _proof = oms.paper_capability().proof();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let now_ns = now_ms.saturating_mul(1_000_000);
        let md = MarketDataSnapshot {
            instrument_id: "RELIANCE".to_string(),
            bid: Price(1000_00),
            ask: Price(1000_00),
            timestamp_ms: now_ms,
        };
        let buy_id = oms
            .submit_order("pos-buy", "RELIANCE".into(), Side::Buy, Price(1000_00), Qty(10), Some(&md), now_ns)
            .unwrap();
        oms.process_fill(buy_id, "RELIANCE", Side::Buy, Price(1000_00), Qty(10), now_ns + 100)
            .unwrap();
        let dup_id = oms
            .submit_order("pos-buy", "RELIANCE".into(), Side::Buy, Price(1000_00), Qty(10), Some(&md), now_ns + 150)
            .unwrap();
        assert_eq!(dup_id, buy_id);

        let _sell_id = oms
            .submit_order("pos-sell", "RELIANCE".into(), Side::Sell, Price(1000_00), Qty(4), Some(&md), now_ns + 200)
            .unwrap();
        let pos = oms.get_position("RELIANCE").unwrap();
        assert_eq!(pos.quantity, Qty(10));
        assert_eq!(pos.reserved_qty, Qty(4));
        assert_eq!(pos.available_qty, Qty(6));
        assert!(oms.intent_audits().len() >= 3);
        assert!(oms.intent_audits().iter().any(|a| matches!(a.outcome, OrderIntentOutcome::DuplicateIgnored { existing_order_id } if existing_order_id == buy_id)));
    }
}
