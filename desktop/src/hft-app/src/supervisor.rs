//! Autonomous paper-trading supervisor helpers reconciled onto PR #6's single
//! authoritative `ControlService` and `FeedSupervisor` state machine.
//!
//! Strictly single-owner: never creates a second `FeedSupervisor`, financial
//! ledger, or order book. All feed transitions route through `self.feed` and
//! `self.apply_feed_action`; all order/cancel/exit transitions route through
//! `self.oms`.

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorReadiness {
    pub authorized: bool,
    pub emergency_clear: bool,
    pub recovery_clear: bool,
    pub market_ready: bool,
    pub reasons: Vec<String>,
}

impl SupervisorReadiness {
    pub fn is_ready(&self) -> bool {
        self.authorized && self.emergency_clear && self.recovery_clear && self.market_ready
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaperOrderIntent {
    pub idempotency_key: String,
    pub symbol: String,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub reduce_only: bool,
}

/// Authoritative identity linking a strategy signal to a V6-18 qualified
/// experiment record (`PT-11-INTENT-001`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyIdentity {
    pub strategy_id: String,
    pub strategy_version: String,
    pub experiment_id: String,
    pub attempt_id: String,
    pub candidate_sha256: String,
}

/// Metadata attached to a strategy-emitted simulation-only signal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategySignalMetadata {
    pub signal_id: String,
    pub classification: String,
    pub generated_at_ms: u64,
    pub reduce_only: bool,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub feed_generation: u64,
    #[serde(default)]
    pub market_generation: u64,
    #[serde(default)]
    pub tick_sequence: u64,
}

/// Read-only strategy signal input. Carries ZERO execution or broker authority;
/// it must pass qualification and independent `RiskEngine` admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategySignal {
    pub identity: StrategyIdentity,
    pub metadata: StrategySignalMetadata,
    pub symbol: String,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
}

/// Typed `SIMULATION_ONLY` paper order intent constructed exclusively through
/// [`build_qualified_paper_intent`]. Private fields prevent bypassing
/// qualification/identity checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualifiedPaperOrderIntent {
    intent: PaperOrderIntent,
    identity: StrategyIdentity,
    metadata: StrategySignalMetadata,
    simulation_only: bool,
}

impl QualifiedPaperOrderIntent {
    pub fn intent(&self) -> &PaperOrderIntent {
        &self.intent
    }

    pub(crate) fn into_paper_intent(self) -> PaperOrderIntent {
        self.intent
    }

    pub fn identity(&self) -> &StrategyIdentity {
        &self.identity
    }

    pub fn metadata(&self) -> &StrategySignalMetadata {
        &self.metadata
    }

    pub fn simulation_only(&self) -> bool {
        self.simulation_only
    }
}

/// Matches `lab/src/strategy.rs::is_valid_strategy_id`:
/// 1..=64 ASCII chars from `[a-z0-9._-]`, starting and ending with `[a-z0-9]`.
fn is_valid_strategy_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    bytes
        .iter()
        .all(|&b| is_alnum(b) || b == b'.' || b == b'_' || b == b'-')
}

fn is_valid_semver(version: &str) -> bool {
    if version.is_empty() || version.len() > 20 {
        return false;
    }
    let mut parts = version.split('.');
    let mut count = 0usize;
    for part in &mut parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if part.len() > 1 && part.starts_with('0') {
            return false;
        }
        if part.parse::<u16>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 3
}

fn is_valid_token(value: &str, max_len: usize, allow_colon: bool) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > max_len {
        return false;
    }
    bytes.iter().all(|&b| {
        b.is_ascii_alphanumeric()
            || b == b'.'
            || b == b'_'
            || b == b'-'
            || (allow_colon && b == b':')
    })
}

fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_strategy_signal(signal: &StrategySignal) -> Result<(), AppError> {
    if !is_valid_strategy_id(&signal.identity.strategy_id) {
        return Err(AppError::InvalidTransition(
            "invalid strategy_id in signal identity".into(),
        ));
    }
    if !is_valid_semver(&signal.identity.strategy_version) {
        return Err(AppError::InvalidTransition(
            "invalid strategy_version in signal identity (expected major.minor.patch)".into(),
        ));
    }
    if !is_valid_token(&signal.identity.experiment_id, 64, false) {
        return Err(AppError::InvalidTransition(
            "invalid or missing experiment_id in signal identity".into(),
        ));
    }
    if !is_valid_token(&signal.identity.attempt_id, 64, false) {
        return Err(AppError::InvalidTransition(
            "invalid or missing attempt_id in signal identity".into(),
        ));
    }
    if !is_valid_sha256_hex(&signal.identity.candidate_sha256) {
        return Err(AppError::InvalidTransition(
            "invalid candidate_sha256 in signal identity (expected 64 lowercase hex chars)".into(),
        ));
    }
    if signal.metadata.classification != TRADING_CLASSIFICATION_SIMULATION_ONLY {
        return Err(AppError::InvalidTransition(
            "strategy signal classification must be SIMULATION_ONLY".into(),
        ));
    }
    if !is_valid_token(&signal.metadata.signal_id, 64, true) {
        return Err(AppError::InvalidTransition(
            "invalid or missing signal_id in signal metadata".into(),
        ));
    }
    if let Some(rationale) = &signal.metadata.rationale {
        if rationale.len() > 256 || rationale.chars().any(|c| c.is_control()) {
            return Err(AppError::InvalidTransition(
                "signal rationale exceeds 256 bytes or contains control characters".into(),
            ));
        }
    }
    if !is_valid_token(&signal.symbol, 32, true) {
        return Err(AppError::InvalidTransition(
            "invalid or missing symbol in strategy signal".into(),
        ));
    }
    if signal.price.0 <= 0 {
        return Err(AppError::InvalidTransition(
            "strategy signal price must be positive".into(),
        ));
    }
    if signal.qty.0 <= 0 {
        return Err(AppError::InvalidTransition(
            "strategy signal qty must be positive".into(),
        ));
    }
    if signal.metadata.reduce_only && signal.side != Side::Sell {
        return Err(AppError::InvalidTransition(
            "reduce-only strategy signal must be a Sell exit".into(),
        ));
    }
    if signal.metadata.generated_at_ms == 0 {
        return Err(AppError::InvalidTransition(
            "strategy signal generated_at_ms must be non-zero".into(),
        ));
    }
    if signal.metadata.feed_generation == 0 {
        return Err(AppError::InvalidTransition(
            "strategy signal feed_generation must be non-zero".into(),
        ));
    }
    if signal.metadata.market_generation == 0 {
        return Err(AppError::InvalidTransition(
            "strategy signal market_generation must be non-zero".into(),
        ));
    }
    if signal.metadata.tick_sequence == 0 {
        return Err(AppError::InvalidTransition(
            "strategy signal tick_sequence must be non-zero".into(),
        ));
    }
    Ok(())
}

/// Validates a strategy signal against the authoritative `QualificationStatusView`
/// and constructs a typed `SIMULATION_ONLY` [`QualifiedPaperOrderIntent`].
///
/// Fails closed on missing/invalid strategy identity, version mismatch,
/// digest mismatch, non-`SIMULATION_ONLY` classification, or non-`QUALIFIED`
/// aggregate/experiment state. Never authorizes live trading or bypasses `RiskEngine`.
pub(crate) fn build_qualified_paper_intent(
    qualification: &QualificationStatusView,
    signal: &StrategySignal,
) -> Result<QualifiedPaperOrderIntent, AppError> {
    validate_strategy_signal(signal)?;

    if !qualification.simulation_only
        || qualification.authorizes_live_trading
        || qualification.mutates_oms_or_risk
    {
        return Err(AppError::InvalidTransition(
            "qualification projection violates SIMULATION_ONLY isolation boundary".into(),
        ));
    }
    if qualification.state != "QUALIFIED" || qualification.qualification_status != "QUALIFIED" {
        return Err(AppError::InvalidTransition(format!(
            "qualification state is {} (QUALIFIED required to emit paper order intent)",
            qualification.state
        )));
    }
    if !qualification.eligible_dataset_available || !qualification.independent_review_complete {
        return Err(AppError::InvalidTransition(
            "qualification lacks eligible dataset or completed independent review".into(),
        ));
    }

    let matched = qualification.experiments.iter().any(|exp| {
        if exp.outcome != "QUALIFIED"
            || !exp.identity_resolved
            || !exp.simulation_only
            || exp.authorizes_live_trading
            || exp.mutates_oms_or_risk
        {
            return false;
        }
        if exp.experiment_id != signal.identity.experiment_id
            || exp.attempt_id != signal.identity.attempt_id
            || exp.candidate_sha256.as_deref() != Some(signal.identity.candidate_sha256.as_str())
        {
            return false;
        }
        let Some(obj) = exp.strategy_identity.as_object() else {
            return false;
        };
        let id_ok = obj.get("strategy_id").and_then(|v| v.as_str())
            == Some(signal.identity.strategy_id.as_str());
        let version_value = obj
            .get("strategy_version")
            .or_else(|| obj.get("version"))
            .and_then(|v| v.as_str());
        let ver_ok = version_value == Some(signal.identity.strategy_version.as_str());
        id_ok && ver_ok
    });

    if !matched {
        return Err(AppError::InvalidTransition(format!(
            "strategy {}:{} (exp={}, attempt={}) is not matched by a QUALIFIED resolved experiment",
            signal.identity.strategy_id,
            signal.identity.strategy_version,
            signal.identity.experiment_id,
            signal.identity.attempt_id
        )));
    }

    let idempotency_key = format!(
        "strat:{}:{}:{}:{}:{}",
        signal.identity.strategy_id,
        signal.identity.strategy_version,
        signal.identity.experiment_id,
        signal.identity.attempt_id,
        signal.metadata.signal_id
    );
    if idempotency_key.len() > 224 {
        return Err(AppError::InvalidTransition(
            "derived strategy idempotency_key exceeds 224 bytes".into(),
        ));
    }

    Ok(QualifiedPaperOrderIntent {
        intent: PaperOrderIntent {
            idempotency_key,
            symbol: signal.symbol.clone(),
            side: signal.side,
            price: signal.price,
            qty: signal.qty,
            reduce_only: signal.metadata.reduce_only,
        },
        identity: signal.identity.clone(),
        metadata: signal.metadata.clone(),
        simulation_only: true,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorTickOutcome {
    pub session_status: SessionStatus,
    pub feed_status: FeedStatus,
    pub feed_action: FeedAction,
    pub auto_paused: bool,
    pub pause_reason: Option<String>,
    pub orders_submitted: usize,
    pub orders_canceled: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorDrainReport {
    pub canceled_order_ids: Vec<u64>,
    pub remaining_positions: usize,
    pub session_status: SessionStatus,
}

/// Immutable read-only market observation supplied to a [`PaperStrategyEvaluator`].
/// Carries zero OMS, ledger, risk, credential, or broker-order authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaperObservation {
    pub timestamp_ms: u64,
    pub symbol: String,
    pub best_bid: Price,
    pub best_ask: Price,
    pub feed_generation: u64,
    pub market_generation: u64,
    pub market_ready: bool,
    pub tick_sequence: u64,
}

/// Explicit typed abstention reason emitted when a strategy evaluator cannot or
/// may not emit a simulated order intent (`SIMULATION_ONLY`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StrategyAbstentionReason {
    StaleData,
    IncompleteObservation,
    WarmupIncomplete,
    UnqualifiedStrategy,
    IdentityMismatch,
    SymbolMismatch,
    InvalidSignal(String),
    DuplicateSignal,
    FeedNotReady,
    ReauthRequired,
    EmergencyLocked,
    RecoveryBlocked,
    SessionNotRunning,
    Unauthorized,
    InsufficientCapital,
    QueueBoundExceeded,
    StaleCohort,
    Custom(String),
}

/// Distinct source-scoped cohort identity for bounded autonomous scheduler
/// and replay cohorts. One cohort per `(stream_id, instrument_id)` source
/// scope; never reused across disjoint market data sources.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct CohortId(pub String);

/// Injective length-prefixed cohort ID encoding. Strictly injective across
/// `:`, empty strings, and digit-only parts. Zero workstation paths.
pub(crate) fn encode_cohort_id(namespace: &str, parts: &[&str]) -> String {
    let mut result = format!("{}:{}", namespace.len(), namespace);
    for part in parts {
        result.push_str(&format!(":{}:{}", part.len(), part));
    }
    result
}

/// Generate a 128-bit lowercase hex nonce via OsRng.
pub(crate) fn generate_instance_nonce() -> Result<String, AppError> {
    use argon2::password_hash::rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    Ok(bytes.iter().map(|b| format!("{:02x}", b)).collect())
}

/// Typed reason a preflight check stopped an autonomous tick before any
/// evaluator was advanced (CODEX-010). Fail-closed: every preflight stop
/// carries an explicit, typed reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightStopReason {
    Unauthorized,
    EmergencyLocked,
    ReauthRequired,
    RecoveryBlocked,
    SessionNotRunning,
    StaleData,
    FeedNotReady,
    QueueBoundExceeded,
    StaleCohort,
}

/// Actor-owned bounded autonomous scheduler. Enforces `max_queue_depth`
/// upfront, sequences ticks, and binds each execution to a distinct
/// source-scoped cohort identity. Owned by the `ControlService` actor;
/// one scheduler instance per autonomous session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoundedAutonomousScheduler {
    pub(crate) max_queue_depth: usize,
    pub(crate) tick_sequence: u64,
    pub(crate) cohort_id: CohortId,
    pub(crate) last_cohort: Option<CohortStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CohortStamp {
    pub cohort_id: CohortId,
    pub feed_generation: u64,
    pub market_generation: u64,
    pub timestamp_ms: u64,
}

impl BoundedAutonomousScheduler {
    pub fn new(max_queue_depth: usize, cohort_id: CohortId) -> Self {
        Self {
            max_queue_depth,
            tick_sequence: 0,
            cohort_id,
            last_cohort: None,
        }
    }

    /// Returns `QueueBoundExceeded` if the count meets or exceeds the bound.
    pub fn check_bound(&self, count: usize) -> Result<(), PreflightStopReason> {
        if count >= self.max_queue_depth {
            return Err(PreflightStopReason::QueueBoundExceeded);
        }
        Ok(())
    }

    pub fn cohort_id(&self) -> &CohortId {
        &self.cohort_id
    }

    pub fn current_tick(&self) -> u64 {
        self.tick_sequence
    }

    pub fn admit_tick(&mut self, stamp: CohortStamp) -> Result<u64, PreflightStopReason> {
        if stamp.cohort_id != self.cohort_id {
            return Err(PreflightStopReason::StaleCohort);
        }
        if let Some(prev) = &self.last_cohort {
            if stamp.feed_generation < prev.feed_generation
                || stamp.market_generation < prev.market_generation
                || stamp.timestamp_ms < prev.timestamp_ms
                || stamp == *prev
            {
                return Err(PreflightStopReason::StaleCohort);
            }
        }
        self.tick_sequence = self.tick_sequence.checked_add(1).ok_or(PreflightStopReason::QueueBoundExceeded)?;
        self.last_cohort = Some(stamp);
        Ok(self.tick_sequence)
    }
}

/// Maps a [`PreflightStopReason`] to the corresponding [`StrategyAbstentionReason`]
/// used when abstaining all evaluators on a preflight stop.
fn preflight_stop_reason_to_abstention(reason: &PreflightStopReason) -> StrategyAbstentionReason {
    match reason {
        PreflightStopReason::Unauthorized => StrategyAbstentionReason::Unauthorized,
        PreflightStopReason::EmergencyLocked => StrategyAbstentionReason::EmergencyLocked,
        PreflightStopReason::ReauthRequired => StrategyAbstentionReason::ReauthRequired,
        PreflightStopReason::RecoveryBlocked => StrategyAbstentionReason::RecoveryBlocked,
        PreflightStopReason::SessionNotRunning => StrategyAbstentionReason::SessionNotRunning,
        PreflightStopReason::StaleData => StrategyAbstentionReason::StaleData,
        PreflightStopReason::FeedNotReady => StrategyAbstentionReason::FeedNotReady,
        PreflightStopReason::QueueBoundExceeded => StrategyAbstentionReason::QueueBoundExceeded,
        PreflightStopReason::StaleCohort => StrategyAbstentionReason::StaleCohort,
    }
}

/// Output of one read-only strategy evaluation step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaperStrategyDecision {
    Signal(StrategySignal),
    Abstain(StrategyAbstentionReason),
}

/// Read-only autonomous paper strategy interface wired into
/// [`ControlService::autonomous_paper_tick`]. Evaluators have zero mutable
/// access to OMS, `RiskEngine`, journal, credentials, or any broker endpoint.
pub trait PaperStrategyEvaluator {
    fn identity(&self) -> &StrategyIdentity;
    fn evaluate(&mut self, observation: &PaperObservation) -> PaperStrategyDecision;
}

/// Structured outcome of one [`ControlService::autonomous_paper_tick`] cycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomousPaperTickReport {
    pub tick_outcome: SupervisorTickOutcome,
    pub evaluated_count: usize,
    pub signals_emitted: usize,
    pub abstentions: Vec<(String, StrategyAbstentionReason)>,
    pub preflight_stop_reason: Option<PreflightStopReason>,
}

impl ControlService {
    pub fn feed_status(&self) -> FeedStatus {
        self.feed.status()
    }

    pub fn feed_book_ready_at(&self, now_ms: u64) -> bool {
        self.feed.book_ready_at(now_ms)
    }

    pub fn scheduler_cohort_id(&self) -> &str {
        self.bounded_scheduler.cohort_id.0.as_str()
    }

    pub fn scheduler_tick_sequence(&self) -> u64 {
        self.bounded_scheduler.current_tick()
    }

    pub fn signal_max_age_ms(&self) -> u64 {
        self.config
            .risk
            .stale_data_threshold_ms
            .min(self.config.risk.max_mark_age_ms)
    }

    pub fn is_signal_timestamp_fresh(&self, ts: u64, now: u64) -> bool {
        ts != 0 && ts <= now && now.saturating_sub(ts) <= self.signal_max_age_ms()
    }

    pub fn supervisor_pause_reason(&self) -> Option<&str> {
        self.supervisor_pause_reason.as_deref()
    }

    pub fn runtime_health_reauth_required(&self) -> bool {
        self.health_guard.reauth_required()
    }

    /// Evaluates heartbeat loss, clock drift, queue saturation, and suspend/wake gaps
    /// through the single `ControlService`-owned `RuntimeHealthGuard`.
    pub fn evaluate_runtime_health(
        &mut self,
        now_monotonic_ms: u64,
        wall_ms: u64,
        queue_depth: usize,
    ) -> RuntimeHealthState {
        let last_mono = self.last_monotonic_ms.unwrap_or(now_monotonic_ms);
        let last_hb = self.last_heartbeat_ms.unwrap_or(now_monotonic_ms);
        let state = self
            .health_guard
            .evaluate(now_monotonic_ms, wall_ms, last_hb, last_mono, queue_depth);
        self.last_monotonic_ms = Some(now_monotonic_ms);
        state
    }

    /// Explicitly clears the suspend/wake re-authorization latch only when both
    /// operator re-authorization and fresh market state are confirmed.
    pub fn acknowledge_suspend_reauth(
        &mut self,
        operator_reauthorized: bool,
        market_state_fresh: bool,
    ) -> Result<(), AppError> {
        self.health_guard
            .require_fresh_state_and_reauth_after_suspend(operator_reauthorized, market_state_fresh)
            .map_err(|msg| AppError::InvalidTransition(msg.to_string()))
    }

    pub fn check_supervisor_readiness(
        &self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        require_feed_ready: bool,
    ) -> SupervisorReadiness {
        let mut reasons = Vec::new();
        let mut authorized = still_authorized();
        if !authorized {
            reasons.push("operator authorization missing or revoked".into());
        }
        if self.health_guard.reauth_required() {
            authorized = false;
            reasons.push("suspend/wake re-authorization required".into());
        }
        let emergency_clear = !self.emergency_locked();
        if !emergency_clear {
            reasons.push("emergency lock engaged".into());
        }
        let recovery_clear = !self.oms.is_recovery_blocked();
        if !recovery_clear {
            reasons.push(
                self.oms
                    .recovery_error()
                    .unwrap_or("OMS recovery blocked")
                    .to_string(),
            );
        }
        let market_ready = if require_feed_ready {
            self.feed.book_ready_at(now_ms)
        } else {
            true
        };
        if !market_ready {
            reasons.push("market feed not ready or stale".into());
        }
        SupervisorReadiness {
            authorized,
            emergency_clear,
            recovery_clear,
            market_ready,
            reasons,
        }
    }

    fn require_supervisor_readiness(
        &self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        require_feed_ready: bool,
    ) -> Result<(), AppError> {
        let readiness = self.check_supervisor_readiness(now_ms, still_authorized, require_feed_ready);
        if !readiness.authorized {
            return Err(auth::AuthError::Failed.into());
        }
        if !readiness.emergency_clear {
            return Err(AppError::EmergencyLock);
        }
        if !readiness.recovery_clear {
            return Err(AppError::InvalidTransition(readiness.reasons.join("; ")));
        }
        if !readiness.market_ready {
            return Err(AppError::InvalidTransition("market feed not ready or stale".into()));
        }
        Ok(())
    }

    pub fn supervisor_start(
        &mut self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        require_feed_ready: bool,
    ) -> Result<SessionState, AppError> {
        self.require_supervisor_readiness(now_ms, still_authorized, require_feed_ready)?;
        if self.session.status != SessionStatus::Idle {
            return Err(AppError::InvalidTransition(format!(
                "supervisor start requires Idle (state: {:?})",
                self.session.status
            )));
        }
        self.feed_required = require_feed_ready;
        self.start_simulation(now_ms)?;
        self.supervised_session = require_feed_ready;
        self.supervisor_pause_reason = None;
        Ok(self.session.clone())
    }

    pub fn supervisor_pause(
        &mut self,
        now_ms: u64,
        reason: Option<String>,
    ) -> Result<SessionState, AppError> {
        if self.session.status == SessionStatus::Paused {
            if reason.is_some() {
                self.supervisor_pause_reason = reason;
            }
            return Ok(self.session.clone());
        }
        self.pause_simulation(now_ms)?;
        self.supervisor_pause_reason = reason;
        Ok(self.session.clone())
    }

    /// Explicit reauthentication and fresh readiness checks are mandatory
    /// before resuming from `Paused`. There is never an automatic resume.
    pub fn supervisor_resume(
        &mut self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        require_feed_ready: bool,
    ) -> Result<SessionState, AppError> {
        if self.emergency_locked() {
            return Err(AppError::EmergencyLock);
        }
        if self.oms.is_recovery_blocked() {
            return Err(AppError::InvalidTransition(
                self.oms
                    .recovery_error()
                    .unwrap_or("OMS recovery blocked")
                    .to_string(),
            ));
        }
        if self.session.status != SessionStatus::Paused {
            return Err(AppError::InvalidTransition(format!(
                "supervisor resume requires Paused (state: {:?})",
                self.session.status
            )));
        }
        if self.health_guard.reauth_required() {
            let market_ready = if require_feed_ready {
                self.feed.book_ready_at(now_ms)
            } else {
                true
            };
            self.health_guard
                .require_fresh_state_and_reauth_after_suspend(still_authorized(), market_ready)
                .map_err(|msg| AppError::InvalidTransition(msg.to_string()))?;
        }
        self.require_supervisor_readiness(now_ms, still_authorized, require_feed_ready)?;
        self.resume_simulation(now_ms)?;
        self.supervisor_pause_reason = None;
        Ok(self.session.clone())
    }

    /// Controlled stop/drain: cancels all active resting orders through the
    /// authoritative OMS while preserving confirmed positions, stops any active
    /// feed supervision through `self.feed`, and returns the session to `Idle`.
    pub fn supervisor_stop_and_drain(
        &mut self,
        now_ms: u64,
    ) -> Result<SupervisorDrainReport, AppError> {
        match self.session.status {
            SessionStatus::Running | SessionStatus::Paused => {
                self.transition(SessionStatus::Stopping, None)?;
            }
            SessionStatus::Faulted | SessionStatus::Idle => {}
            other => {
                return Err(AppError::InvalidTransition(format!(
                    "cannot stop and drain from {:?}",
                    other
                )));
            }
        }
        let now_ns = now_ms.saturating_mul(1_000_000);
        let active_ids: Vec<u64> = self
            .oms
            .orders_sorted()
            .into_iter()
            .filter(|o| o.state.is_active())
            .map(|o| o.order_id)
            .collect();
        let mut canceled_order_ids = Vec::with_capacity(active_ids.len());
        for order_id in active_ids {
            self.oms.cancel_order(order_id, now_ns)?;
            canceled_order_ids.push(order_id);
        }
        if self.feed.status() != FeedStatus::Stopped {
            let action = self.feed.stop();
            self.apply_feed_action(action, now_ms)?;
        }
        self.feed_binding = None;
        self.feed_required = false;
        self.supervised_session = false;
        if self.session.status != SessionStatus::Idle {
            self.transition(SessionStatus::Idle, None)?;
        }
        self.supervisor_pause_reason = None;
        self.push_activity(
            ControlEventKind::SimulationStopped,
            "Supervisor stopped and drained orders".to_string(),
            Some(format!("canceled={}", canceled_order_ids.len())),
            false,
            now_ms,
        );
        Ok(SupervisorDrainReport {
            canceled_order_ids,
            remaining_positions: self.oms.ledger().positions().len(),
            session_status: self.session.status,
        })
    }

    pub fn supervisor_tick(
        &mut self,
        now_ms: u64,
        jitter_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        intents: &[PaperOrderIntent],
    ) -> Result<SupervisorTickOutcome, AppError> {
        let mut auto_paused = false;
        let mut orders_submitted = 0usize;
        let mut orders_canceled = 0usize;

        if !still_authorized() {
            if self.session.status == SessionStatus::Running {
                let _ = self.supervisor_pause(now_ms, Some("authorization revoked".into()))?;
                auto_paused = true;
            }
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status: self.feed.status(),
                feed_action: FeedAction::None,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted: 0,
                orders_canceled: 0,
            });
        }

        if self.emergency_locked() {
            if self.session.status == SessionStatus::Running {
                let _ = self.supervisor_pause(now_ms, Some("emergency lock engaged".into()))?;
                auto_paused = true;
            }
            if intents.len() >= self.health_guard.config.max_queue_depth {
                return Err(AppError::InvalidTransition(format!(
                    "intent batch size {} meets or exceeds max_queue_depth {}",
                    intents.len(),
                    self.health_guard.config.max_queue_depth
                )));
            }
            // Under emergency lock, ONLY bounded reduce-only sell exits are permitted.
            // Invalid non-sell reduce-only intents are intentionally skipped (not
            // returned as Err) so valid subsequent sell exits in the same batch still execute.
            for intent in intents {
                if intent.reduce_only && intent.side == Side::Sell {
                    self.submit_reduce_only_exit(
                        intent.idempotency_key.clone(),
                        intent.symbol.clone(),
                        intent.price,
                        intent.qty,
                        now_ms,
                    )?;
                    orders_submitted += 1;
                }
            }
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status: self.feed.status(),
                feed_action: FeedAction::None,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted,
                orders_canceled: 0,
            });
        }

        let active_before = self
            .oms
            .orders_sorted()
            .into_iter()
            .filter(|o| o.state.is_active())
            .count();
        let was_running = self.session.status == SessionStatus::Running;
        let feed_action = if self.feed.status() != FeedStatus::Stopped {
            let action = self.feed.poll(now_ms, jitter_ms);
            self.apply_feed_action(action, now_ms)?;
            action
        } else {
            FeedAction::None
        };
        let active_after = self
            .oms
            .orders_sorted()
            .into_iter()
            .filter(|o| o.state.is_active())
            .count();
        orders_canceled += active_before.saturating_sub(active_after);
        if was_running && self.session.status == SessionStatus::Paused {
            auto_paused = true;
            self.supervisor_pause_reason = Some("feed disconnect/reset".into());
        }

        let health = self.evaluate_runtime_health(now_ms, now_ms, intents.len());
        if health != RuntimeHealthState::Healthy {
            let pause_reason = match health {
                RuntimeHealthState::SuspendReauthRequired { .. } => {
                    "suspend/wake re-authorization required"
                }
                RuntimeHealthState::HeartbeatLost { .. } => "runtime heartbeat lost",
                RuntimeHealthState::ClockDriftExceeded { .. } => "runtime clock drift exceeded",
                RuntimeHealthState::QueueSaturated { .. } => "runtime intent queue saturated",
                RuntimeHealthState::Healthy => unreachable!(),
            };
            if self.session.status == SessionStatus::Running {
                let _ = self.supervisor_pause(now_ms, Some(pause_reason.into()))?;
                auto_paused = true;
            } else if !auto_paused {
                self.supervisor_pause_reason = Some(pause_reason.into());
            }
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status: self.feed.status(),
                feed_action,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted: 0,
                orders_canceled,
            });
        }
        self.last_heartbeat_ms = Some(now_ms);

        let feed_status = self.feed.status();
        if feed_status != FeedStatus::Stopped && !self.feed.book_ready_at(now_ms) {
            if self.session.status == SessionStatus::Running {
                let _ = self.supervisor_pause(now_ms, Some("feed stale or disconnected".into()))?;
                auto_paused = true;
            }
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status,
                feed_action,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted: 0,
                orders_canceled,
            });
        }

        if self.session.status != SessionStatus::Running {
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status,
                feed_action,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted: 0,
                orders_canceled,
            });
        }

        let now_ns = now_ms.saturating_mul(1_000_000);
        for intent in intents {
            if !still_authorized() {
                let _ = self.supervisor_pause(now_ms, Some("authorization revoked".into()))?;
                auto_paused = true;
                break;
            }
            if intent.reduce_only && intent.side != Side::Sell {
                return Err(AppError::InvalidTransition(
                    "reduce-only intents must be sell exits".into(),
                ));
            }
            if intent.reduce_only {
                self.submit_reduce_only_exit(
                    intent.idempotency_key.clone(),
                    intent.symbol.clone(),
                    intent.price,
                    intent.qty,
                    now_ms,
                )?;
            } else {
                self.oms.submit_order_validated(
                    &intent.idempotency_key,
                    intent.symbol.clone(),
                    intent.side,
                    intent.price,
                    intent.qty,
                    now_ns,
                    &self.normalizer,
                    &self.mark_bindings,
                    now_ms,
                )?;
            }
            orders_submitted += 1;
        }

        Ok(SupervisorTickOutcome {
            session_status: self.session.status,
            feed_status,
            feed_action,
            auto_paused,
            pause_reason: self.supervisor_pause_reason.clone(),
            orders_submitted,
            orders_canceled,
        })
    }

    /// Evaluates strategy signals against the single authoritative
    /// `QualificationStatusView`, enforces `max_queue_depth` upfront, validates
    /// and constructs typed `SIMULATION_ONLY` [`QualifiedPaperOrderIntent`]
    /// values atomically (fail-closed if ANY signal is invalid or unqualified),
    /// and routes them sequentially through `self.supervisor_tick` -> `self.oms`
    /// (independent `RiskEngine`). Note: `supervisor_tick` itself is the
    /// low-level supervisor/fixture tick; strategy callers must use this method.
    pub fn submit_qualified_strategy_signals(
        &mut self,
        now_ms: u64,
        jitter_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        signals: &[StrategySignal],
    ) -> Result<SupervisorTickOutcome, AppError> {
        if signals.is_empty() {
            return self.supervisor_tick(now_ms, jitter_ms, still_authorized, &[]);
        }
        // Emergency lock has precedence over feed/status and batch validation:
        // fail closed before any signal can be converted or submitted.
        if self.emergency_locked() {
            return self.supervisor_tick(now_ms, jitter_ms, still_authorized, &[]);
        }
        if signals.len() >= self.health_guard.config.max_queue_depth {
            return Err(AppError::InvalidTransition(format!(
                "strategy signal batch size {} meets or exceeds max_queue_depth {}",
                signals.len(),
                self.health_guard.config.max_queue_depth
            )));
        }
        let qualification = self.qualification_status_view();
        // Require BookReady feed.
        let live_feed_generation = match self.feed.status() {
            FeedStatus::BookReady { generation } if self.feed.book_ready_at(now_ms) => generation,
            _ => {
                return Err(AppError::InvalidTransition("feed not ready".into()));
            }
        };
        // Validate every signal before submitting any order.
        for signal in signals {
            if !self.is_signal_timestamp_fresh(signal.metadata.generated_at_ms, now_ms) {
                return Err(AppError::InvalidTransition("stale or future signal timestamp".into()));
            }
            if signal.metadata.feed_generation != live_feed_generation
                || signal.metadata.market_generation != self.market_generation
                || signal.metadata.tick_sequence != self.bounded_scheduler.current_tick()
            {
                return Err(AppError::InvalidTransition("signal generation/tick mismatch".into()));
            }
        }
        let mut qualified_intents = Vec::with_capacity(signals.len());
        for signal in signals {
            match build_qualified_paper_intent(&qualification, signal) {
                Ok(qintent) => qualified_intents.push(qintent),
                Err(err) => {
                    self.push_activity(
                        ControlEventKind::SimulatorTick,
                        "Strategy signal rejected fail-closed (SIMULATION_ONLY)".to_string(),
                        Some(format!(
                            "strategy={}:{} signal={} err={}",
                            signal.identity.strategy_id,
                            signal.identity.strategy_version,
                            signal.metadata.signal_id,
                            err
                        )),
                        true,
                        now_ms,
                    );
                    return Err(err);
                }
            }
        }
        let paper_intents: Vec<PaperOrderIntent> = qualified_intents
            .into_iter()
            .map(QualifiedPaperOrderIntent::into_paper_intent)
            .collect();
        let outcome = self.supervisor_tick(now_ms, jitter_ms, still_authorized, &paper_intents)?;
        self.push_activity(
            ControlEventKind::SimulatorTick,
            "Qualified strategy signals routed to supervisor (SIMULATION_ONLY)".to_string(),
            Some(format!(
                "signals={} submitted={}",
                signals.len(),
                outcome.orders_submitted
            )),
            false,
            now_ms,
        );
        Ok(outcome)
    }

    /// Autonomous supervised paper-session scheduling tick (`SIMULATION_ONLY`).
    ///
    /// Enforces upfront `max_queue_depth`, checks authorization, emergency lock,
    /// OMS recovery block, `Running` session state, fresh quote availability,
    /// and authoritative `QualificationStatusView` matching BEFORE invoking any
    /// [`PaperStrategyEvaluator`]. Never trusts caller-supplied qualification
    /// booleans. Eligible signals are deduplicated and routed strictly through
    /// `submit_qualified_strategy_signals` -> `supervisor_tick` -> `oms`
    /// (independent `RiskEngine`).
    pub fn autonomous_paper_tick(
        &mut self,
        now_ms: u64,
        jitter_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        symbol: &str,
        evaluators: &mut [&mut dyn PaperStrategyEvaluator],
    ) -> Result<AutonomousPaperTickReport, AppError> {
        let mut abstentions: Vec<(String, StrategyAbstentionReason)> = Vec::new();

        if let Err(preflight_reason) = self.bounded_scheduler.check_bound(evaluators.len()) {
            let abst_reason = preflight_stop_reason_to_abstention(&preflight_reason);
            for ev in evaluators.iter() {
                abstentions.push((ev.identity().strategy_id.clone(), abst_reason.clone()));
            }
            return Ok(AutonomousPaperTickReport {
                tick_outcome: SupervisorTickOutcome {
                    session_status: self.session.status,
                    feed_status: self.feed.status(),
                    feed_action: FeedAction::None,
                    auto_paused: false,
                    pause_reason: None,
                    orders_submitted: 0,
                    orders_canceled: 0,
                },
                evaluated_count: 0,
                signals_emitted: 0,
                abstentions,
                preflight_stop_reason: Some(preflight_reason),
            });
        }

        let pre_block = if !still_authorized() {
            Some(PreflightStopReason::Unauthorized)
        } else if self.emergency_locked() {
            Some(PreflightStopReason::EmergencyLocked)
        } else if self.health_guard.reauth_required() {
            Some(PreflightStopReason::ReauthRequired)
        } else if self.oms.is_recovery_blocked() {
            Some(PreflightStopReason::RecoveryBlocked)
        } else if self.session.status != SessionStatus::Running {
            Some(PreflightStopReason::SessionNotRunning)
        } else {
            None
        };

        if let Some(reason) = pre_block {
            for ev in evaluators.iter() {
                abstentions.push((
                    ev.identity().strategy_id.clone(),
                    preflight_stop_reason_to_abstention(&reason),
                ));
            }
            let tick_outcome = self.supervisor_tick(now_ms, jitter_ms, still_authorized, &[])?;
            return Ok(AutonomousPaperTickReport {
                tick_outcome,
                evaluated_count: 0,
                signals_emitted: 0,
                abstentions,
                preflight_stop_reason: Some(reason),
            });
        }

        // A newly detected runtime gap must pause before evaluator state advances,
        // even when the feed produced a fresh book after wake.
        let preflight = self.supervisor_tick(now_ms, jitter_ms, still_authorized, &[])?;
        if preflight.session_status != SessionStatus::Running {
            let reason = if matches!(preflight.feed_action, FeedAction::DisconnectAndReset { .. }) {
                StrategyAbstentionReason::StaleData
            } else if self.health_guard.reauth_required() {
                StrategyAbstentionReason::ReauthRequired
            } else {
                StrategyAbstentionReason::SessionNotRunning
            };
            let preflight_reason = match reason {
                StrategyAbstentionReason::StaleData => PreflightStopReason::StaleData,
                StrategyAbstentionReason::ReauthRequired => PreflightStopReason::ReauthRequired,
                _ => PreflightStopReason::SessionNotRunning,
            };
            for ev in evaluators.iter() {
                abstentions.push((ev.identity().strategy_id.clone(), reason.clone()));
            }
            return Ok(AutonomousPaperTickReport {
                tick_outcome: preflight,
                evaluated_count: 0,
                signals_emitted: 0,
                abstentions,
                preflight_stop_reason: Some(preflight_reason),
            });
        }

        let feed_generation = match self.feed.status() {
            FeedStatus::BookReady { generation } if self.feed.book_ready_at(now_ms) => generation,
            _ => {
                for ev in evaluators.iter() {
                    abstentions.push((
                        ev.identity().strategy_id.clone(),
                        StrategyAbstentionReason::FeedNotReady,
                    ));
                }
                return Ok(AutonomousPaperTickReport {
                    tick_outcome: preflight,
                    evaluated_count: 0,
                    signals_emitted: 0,
                    abstentions,
                    preflight_stop_reason: Some(PreflightStopReason::FeedNotReady),
                });
        }
        };

        let Some(quote) = self.quote_for(symbol, now_ms) else {
            for ev in evaluators.iter() {
                abstentions.push((
                    ev.identity().strategy_id.clone(),
                    StrategyAbstentionReason::StaleData,
                ));
            }
            return Ok(AutonomousPaperTickReport {
                tick_outcome: preflight,
                evaluated_count: 0,
                signals_emitted: 0,
                abstentions,
                preflight_stop_reason: Some(PreflightStopReason::StaleData),
            });
        };

        // Admit the tick to the bounded scheduler (typed rejection).
        let stamp = CohortStamp {
            cohort_id: self.bounded_scheduler.cohort_id().clone(),
            feed_generation,
            market_generation: self.market_generation,
            timestamp_ms: now_ms,
        };
        let tick_sequence = match self.bounded_scheduler.admit_tick(stamp) {
            Ok(ts) => ts,
            Err(reason) => {
                for ev in evaluators.iter() {
                    abstentions.push((
                        ev.identity().strategy_id.clone(),
                        preflight_stop_reason_to_abstention(&reason),
                    ));
                }
                return Ok(AutonomousPaperTickReport {
                    tick_outcome: preflight,
                    evaluated_count: 0,
                    signals_emitted: 0,
                    abstentions,
                    preflight_stop_reason: Some(reason),
                });
            }
        };

        let qualification = self.qualification_status_view();
        let obs = PaperObservation {
            timestamp_ms: now_ms,
            symbol: symbol.to_string(),
            best_bid: quote.bid,
            best_ask: quote.ask,
            feed_generation,
            market_generation: self.market_generation,
            market_ready: true,
            tick_sequence,
        };

        let mut evaluated_count = 0usize;
        let mut accepted_signals: Vec<StrategySignal> = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();
        let existing_keys: std::collections::HashSet<String> = self
            .oms
            .orders_sorted()
            .into_iter()
            .map(|o| o.idempotency_key.clone())
            .collect();

        for ev in evaluators.iter_mut() {
            let expected_id = ev.identity().clone();
            let qual_ok = qualification.simulation_only
                && !qualification.authorizes_live_trading
                && !qualification.mutates_oms_or_risk
                && qualification.state == "QUALIFIED"
                && qualification.qualification_status == "QUALIFIED"
                && qualification.eligible_dataset_available
                && qualification.independent_review_complete
                && qualification.experiments.iter().any(|exp| {
                    if exp.outcome != "QUALIFIED"
                        || !exp.identity_resolved
                        || !exp.simulation_only
                        || exp.authorizes_live_trading
                        || exp.mutates_oms_or_risk
                    {
                        return false;
                    }
                    if exp.experiment_id != expected_id.experiment_id
                        || exp.attempt_id != expected_id.attempt_id
                        || exp.candidate_sha256.as_deref()
                            != Some(expected_id.candidate_sha256.as_str())
                    {
                        return false;
                    }
                    let Some(obj) = exp.strategy_identity.as_object() else {
                        return false;
                    };
                    let id_ok = obj.get("strategy_id").and_then(|v| v.as_str())
                        == Some(expected_id.strategy_id.as_str());
                    let ver_ok = obj
                        .get("strategy_version")
                        .or_else(|| obj.get("version"))
                        .and_then(|v| v.as_str())
                        == Some(expected_id.strategy_version.as_str());
                    id_ok && ver_ok
                });

            if !qual_ok {
                abstentions.push((
                    expected_id.strategy_id,
                    StrategyAbstentionReason::UnqualifiedStrategy,
                ));
                continue;
            }

            evaluated_count += 1;
            match ev.evaluate(&obs) {
                PaperStrategyDecision::Abstain(reason) => {
                    abstentions.push((expected_id.strategy_id, reason));
                }
                PaperStrategyDecision::Signal(sig) => {
                    if sig.identity != expected_id {
                        abstentions.push((
                            expected_id.strategy_id,
                            StrategyAbstentionReason::IdentityMismatch,
                        ));
                        continue;
                    }
                    if sig.symbol != symbol {
                        abstentions.push((
                            expected_id.strategy_id,
                            StrategyAbstentionReason::SymbolMismatch,
                        ));
                        continue;
                    }
                    // Reject signals whose generation stamps don't match the current tick,
                    // and reject stale/future generated_at_ms.
                    if sig.metadata.feed_generation != feed_generation
                        || sig.metadata.market_generation != self.market_generation
                        || sig.metadata.tick_sequence != tick_sequence
                        || sig.metadata.generated_at_ms == 0
                        || sig.metadata.generated_at_ms > now_ms
                        || now_ms.saturating_sub(sig.metadata.generated_at_ms)
                            > self.signal_max_age_ms()
                    {
                        abstentions.push((
                            expected_id.strategy_id,
                            StrategyAbstentionReason::StaleData,
                        ));
                        continue;
                    }
                    let qintent = match build_qualified_paper_intent(&qualification, &sig) {
                        Ok(q) => q,
                        Err(err) => {
                            abstentions.push((
                                expected_id.strategy_id,
                                StrategyAbstentionReason::InvalidSignal(err.to_string()),
                            ));
                            continue;
                        }
                    };
                    let idem_key = qintent.intent().idempotency_key.clone();
                    if existing_keys.contains(&idem_key) || !seen_keys.insert(idem_key) {
                        abstentions.push((
                            expected_id.strategy_id,
                            StrategyAbstentionReason::DuplicateSignal,
                        ));
                        continue;
                    }
                    accepted_signals.push(sig);
                }
            }
        }

        let signals_emitted = accepted_signals.len();
        let tick_outcome =
            self.submit_qualified_strategy_signals(now_ms, jitter_ms, still_authorized, &accepted_signals)?;
        Ok(AutonomousPaperTickReport {
            tick_outcome,
            evaluated_count,
            signals_emitted,
            abstentions,
            preflight_stop_reason: None,
        })
    }
}

/// Configuration bounds for runtime heartbeat, drift, queue, and suspend checks (`V6-40`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeHealthConfig {
    pub heartbeat_timeout_ms: u64,
    pub max_clock_drift_ms: u64,
    pub max_queue_depth: usize,
    pub suspend_gap_ms: u64,
}

impl Default for RuntimeHealthConfig {
    fn default() -> Self {
        Self {
            heartbeat_timeout_ms: 5_000,
            max_clock_drift_ms: 2_000,
            max_queue_depth: 64,
            suspend_gap_ms: 15_000,
        }
    }
}

/// Observed runtime health state (`V6-40`). Non-healthy states pause new risk admission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeHealthState {
    Healthy,
    HeartbeatLost { silence_ms: u64 },
    ClockDriftExceeded { drift_ms: u64 },
    QueueSaturated { depth: usize, limit: usize },
    SuspendReauthRequired { gap_ms: u64 },
}

/// Fails-closed supervisor health guard enforcing re-authorization after OS suspend/wake (`V6-40`).
#[derive(Clone, Debug)]
pub struct RuntimeHealthGuard {
    config: RuntimeHealthConfig,
    reauth_required: bool,
    last_wall_ms: Option<u64>,
}

impl RuntimeHealthGuard {
    pub fn new(config: RuntimeHealthConfig) -> Self {
        Self {
            config,
            reauth_required: false,
            last_wall_ms: None,
        }
    }

    pub fn reauth_required(&self) -> bool {
        self.reauth_required
    }

    pub fn evaluate(
        &mut self,
        now_monotonic_ms: u64,
        wall_ms: u64,
        last_heartbeat_ms: u64,
        last_monotonic_ms: u64,
        queue_depth: usize,
    ) -> RuntimeHealthState {
        let gap_ms = now_monotonic_ms.saturating_sub(last_monotonic_ms);
        let prev_wall = self.last_wall_ms.unwrap_or(wall_ms);
        let wall_delta_ms = (wall_ms as i128) - (prev_wall as i128);
        self.last_wall_ms = Some(wall_ms);
        if gap_ms > self.config.suspend_gap_ms {
            self.reauth_required = true;
            return RuntimeHealthState::SuspendReauthRequired { gap_ms };
        }
        if self.reauth_required {
            return RuntimeHealthState::SuspendReauthRequired { gap_ms };
        }
        let silence_ms = now_monotonic_ms.saturating_sub(last_heartbeat_ms);
        if silence_ms > self.config.heartbeat_timeout_ms {
            return RuntimeHealthState::HeartbeatLost { silence_ms };
        }
        let drift_ms = wall_delta_ms.abs_diff(gap_ms as i128).min(u64::MAX as u128) as u64;
        if drift_ms > self.config.max_clock_drift_ms {
            return RuntimeHealthState::ClockDriftExceeded { drift_ms };
        }
        if queue_depth >= self.config.max_queue_depth {
            return RuntimeHealthState::QueueSaturated {
                depth: queue_depth,
                limit: self.config.max_queue_depth,
            };
        }
        RuntimeHealthState::Healthy
    }

    /// Requires both fresh market state and explicit operator re-authorization
    /// before clearing a suspend/wake gate.
    pub fn require_fresh_state_and_reauth_after_suspend(
        &mut self,
        operator_reauthorized: bool,
        market_state_fresh: bool,
    ) -> Result<(), &'static str> {
        if !self.reauth_required {
            return Ok(());
        }
        if !operator_reauthorized {
            return Err("operator re-authorization required after suspend/wake");
        }
        if !market_state_fresh {
            return Err("fresh market state required after suspend/wake");
        }
        self.reauth_required = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_service(label: &str) -> (PathBuf, ControlService) {
        let dir =
            std::env::temp_dir().join(format!("tide-sup-{}-{}", label, generate_session_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = AppConfig {
            data_dir: dir.display().to_string(),
            journal_path: dir.join("journal.sqlite").display().to_string(),
            emergency_lock_path: dir.join("emergency.lock").display().to_string(),
            ..AppConfig::default()
        };
        let svc = ControlService::open(config).unwrap();
        (dir, svc)
    }

    fn tcs_snapshot(stream_id: &str, now_ms: u64, bid: i64, ask: i64) -> SourceEvent {
        SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new(stream_id).unwrap(),
            instrument_id: InstrumentId::new("TCS").unwrap(),
            source_class: SourceClass::Synthetic,
            sequence: None,
            source_time_ms: now_ms,
            bids: vec![PriceLevelInput {
                price_paise: bid,
                qty_shares: 10,
            }],
            asks: vec![PriceLevelInput {
                price_paise: ask,
                qty_shares: 10,
            }],
            last_trade: None,
        })
    }

    fn start_ready_feed(svc: &mut ControlService, now_ms: u64) -> u64 {
        let ControlResponse::MarketFeed {
            action: FeedAction::Authorize { generation },
            ..
        } = svc
            .handle_command(
                ControlCommand::StartMarketFeed {
                    stream_id: "fake-feed".into(),
                    instrument_id: "TCS".into(),
                },
                now_ms,
            )
            .unwrap()
        else {
            panic!("expected FeedAction::Authorize");
        };
        svc.handle_command(
            ControlCommand::RegisterMarketInstrument {
                metadata: RawInstrumentMetadata {
                    instrument_id: InstrumentId::new("TCS").unwrap(),
                    source_class: SourceClass::Synthetic,
                    tick_size_paise: 1,
                    lot_size_shares: 1,
                    lower_circuit_paise: None,
                    upper_circuit_paise: None,
                    valid_from_ms: 0,
                    valid_until_ms: None,
                },
            },
            now_ms,
        )
        .unwrap();
        svc.handle_command(
            ControlCommand::MarketFeedTransportEvent {
                generation,
                event: FeedTransportEvent::Connected,
                jitter_ms: 0,
            },
            now_ms,
        )
        .unwrap();
        svc.handle_command(
            ControlCommand::MarketFeedTransportEvent {
                generation,
                event: FeedTransportEvent::MarketEligible(true),
                jitter_ms: 0,
            },
            now_ms,
        )
        .unwrap();
        svc.handle_command(
            ControlCommand::ApplyMarketFeedEvents {
                generation,
                events: vec![tcs_snapshot("fake-feed", now_ms, 100_00, 101_00)],
            },
            now_ms,
        )
        .unwrap();
        assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation });
        assert!(svc.feed_book_ready_at(now_ms));
        generation
    }

    fn bring_existing_generation_ready(svc: &mut ControlService, generation: u64, now_ms: u64) {
        svc.handle_command(
            ControlCommand::MarketFeedTransportEvent {
                generation,
                event: FeedTransportEvent::Connected,
                jitter_ms: 0,
            },
            now_ms,
        )
        .unwrap();
        svc.handle_command(
            ControlCommand::MarketFeedTransportEvent {
                generation,
                event: FeedTransportEvent::MarketEligible(true),
                jitter_ms: 0,
            },
            now_ms,
        )
        .unwrap();
        svc.handle_command(
            ControlCommand::ApplyMarketFeedEvents {
                generation,
                events: vec![tcs_snapshot("fake-feed", now_ms, 100_00, 101_00)],
            },
            now_ms,
        )
        .unwrap();
        assert_eq!(svc.feed_status(), FeedStatus::BookReady { generation });
    }

    #[test]
    fn supervisor_lifecycle_readiness_pause_resume_stop_drain_and_dedup() {
        let (dir, mut svc) = setup_service("lifecycle");
        // Feed not started yet: start requiring feed fails closed.
        assert!(svc.supervisor_start(100, &|| true, true).is_err());
        assert_eq!(svc.session.status, SessionStatus::Idle);

        start_ready_feed(&mut svc, 100);
        let session = svc.supervisor_start(100, &|| true, true).unwrap();
        assert_eq!(session.status, SessionStatus::Running);

        let intent = PaperOrderIntent {
            idempotency_key: "sup-buy-1".into(),
            symbol: "TCS".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(2),
            reduce_only: false,
        };
        let t1 = svc
            .supervisor_tick(120, 0, &|| true, &[intent.clone()])
            .unwrap();
        assert_eq!(t1.orders_submitted, 1);
        assert_eq!(svc.oms.orders_sorted().len(), 1);
        // Duplicate idempotency key produces no duplicate order.
        let _t2 = svc.supervisor_tick(130, 0, &|| true, &[intent]).unwrap();
        assert_eq!(svc.oms.orders_sorted().len(), 1);

        let paused = svc
            .supervisor_pause(140, Some("operator check".into()))
            .unwrap();
        assert_eq!(paused.status, SessionStatus::Paused);
        assert_eq!(svc.supervisor_pause_reason(), Some("operator check"));
        let resumed = svc.supervisor_resume(150, &|| true, true).unwrap();
        assert_eq!(resumed.status, SessionStatus::Running);
        assert_eq!(svc.supervisor_pause_reason(), None);

        let drained = svc.supervisor_stop_and_drain(160).unwrap();
        assert_eq!(drained.session_status, SessionStatus::Idle);
        assert_eq!(svc.feed_status(), FeedStatus::Stopped);
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn supervisor_auto_suspends_on_auth_revocation_and_requires_explicit_reauth() {
        let (dir, mut svc) = setup_service("auth");
        start_ready_feed(&mut svc, 100);
        assert!(svc.supervisor_start(100, &|| false, true).is_err());
        svc.supervisor_start(100, &|| true, true).unwrap();

        let intent = PaperOrderIntent {
            idempotency_key: "sup-auth-1".into(),
            symbol: "TCS".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(1),
            reduce_only: false,
        };
        let out = svc.supervisor_tick(120, 0, &|| false, &[intent]).unwrap();
        assert!(out.auto_paused);
        assert_eq!(out.session_status, SessionStatus::Paused);
        assert_eq!(out.orders_submitted, 0);
        assert!(svc.oms.orders_sorted().is_empty());

        // Still unauthorized: resume refused.
        assert!(svc.supervisor_resume(130, &|| false, true).is_err());
        assert_eq!(svc.session.status, SessionStatus::Paused);
        // Reauthenticated + fresh book: explicit resume succeeds.
        assert_eq!(
            svc.supervisor_resume(130, &|| true, true).unwrap().status,
            SessionStatus::Running
        );
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn supervisor_fake_transport_handles_disconnect_stale_backoff_and_recovery() {
        let (dir, mut svc) = setup_service("feed");
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();

        // Submit resting buy before disconnect.
        let intent = PaperOrderIntent {
            idempotency_key: "sup-feed-1".into(),
            symbol: "TCS".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(1),
            reduce_only: false,
        };
        svc.supervisor_tick(120, 0, &|| true, &[intent]).unwrap();
        assert_eq!(svc.oms.orders_sorted().len(), 1);

        // Stale book deadline expires at 100 + 500 = 600: auto-pauses and cancels unfilled entry.
        let stale = svc.supervisor_tick(600, 0, &|| true, &[]).unwrap();
        assert!(stale.auto_paused);
        assert_eq!(stale.session_status, SessionStatus::Paused);
        assert_eq!(stale.orders_canceled, 1);
        assert_eq!(
            stale.feed_action,
            FeedAction::DisconnectAndReset { generation: 1 }
        );
        assert_eq!(
            stale.feed_status,
            FeedStatus::Waiting { retry_at_ms: 1_600 }
        );

        // Before backoff expires, poll does not reconnect.
        let ControlResponse::MarketFeed { action, .. } = svc
            .handle_command(ControlCommand::PollMarketFeed { jitter_ms: 0 }, 1_599)
            .unwrap()
        else {
            panic!("expected MarketFeed");
        };
        assert_eq!(action, FeedAction::None);

        // At 1_600 ms, reconnect authorizes generation 2.
        let ControlResponse::MarketFeed { action, .. } = svc
            .handle_command(ControlCommand::PollMarketFeed { jitter_ms: 0 }, 1_600)
            .unwrap()
        else {
            panic!("expected MarketFeed");
        };
        assert_eq!(action, FeedAction::Authorize { generation: 2 });
        bring_existing_generation_ready(&mut svc, 2, 1_600);
        // Still paused (no auto-resume); explicit resume works now that book is fresh.
        assert_eq!(svc.session.status, SessionStatus::Paused);
        assert_eq!(
            svc.supervisor_resume(1_610, &|| true, true).unwrap().status,
            SessionStatus::Running
        );
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn supervisor_emergency_lock_blocks_entries_and_permits_reduce_only_exit() {
        let (dir, mut svc) = setup_service("emergency");
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now)
            .unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now)
            .unwrap();
        // Engage durable emergency lock via ControlService while supervisor is running.
        svc.handle_command(ControlCommand::EngageEmergencyLock, now)
            .unwrap();

        let entry = PaperOrderIntent {
            idempotency_key: "sup-emg-buy".into(),
            symbol: DEMO_SYMBOL.into(),
            side: Side::Buy,
            price: Price(2500_00),
            qty: Qty(1),
            reduce_only: false,
        };
        let exit = PaperOrderIntent {
            idempotency_key: "sup-emg-exit".into(),
            symbol: DEMO_SYMBOL.into(),
            side: Side::Sell,
            price: Price(2500_00),
            qty: Qty(40),
            reduce_only: true,
        };
        let out = svc
            .supervisor_tick(now, 0, &|| true, &[entry, exit])
            .unwrap();
        assert!(out.auto_paused);
        assert_eq!(out.session_status, SessionStatus::Paused);
        // Only the reduce-only exit was submitted; entry was blocked.
        assert_eq!(out.orders_submitted, 1);
        assert_eq!(svc.order_manager().sellable_quantity(DEMO_SYMBOL), Qty(60));
        assert!(svc.emergency_locked());
        assert!(svc.supervisor_resume(now + 10, &|| true, false).is_err());
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn runtime_health_guard_blocks_after_suspend_until_fresh_and_reauthorized() {
        let (dir, mut svc) = setup_service("suspend-reauth");
        svc.handle_command(ControlCommand::StartSimulation, 100)
            .unwrap();
        // Seed initial monotonic timestamp without triggering suspend.
        assert_eq!(svc.evaluate_runtime_health(1_000, 1_000, 0), RuntimeHealthState::Healthy);
        // Simulate a 20 s OS suspend/wake gap (> default 15 s threshold).
        let tick = svc.supervisor_tick(21_000, 0, &|| true, &[]).unwrap();
        assert!(tick.auto_paused);
        assert!(svc.runtime_health_reauth_required());
        let readiness = svc.check_supervisor_readiness(21_000, &|| true, false);
        assert!(!readiness.authorized);
        assert!(svc.acknowledge_suspend_reauth(false, true).is_err());
        assert!(svc.acknowledge_suspend_reauth(true, false).is_err());
        assert!(svc.acknowledge_suspend_reauth(true, true).is_ok());
        assert!(!svc.runtime_health_reauth_required());
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    const TEST_CANDIDATE_SHA: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn write_qualified_projection(dir: &Path, strategy_id: &str, version: &str, sha: &str) {
        let projection = serde_json::json!({
            "schema_version": "v1",
            "simulation_only": true,
            "eligible_dataset_available": true,
            "independent_review_complete": true,
            "experiments": [{
                "experiment_id": "exp-pt11",
                "attempt_id": "att-1",
                "strategy_identity": {
                    "strategy_id": strategy_id,
                    "strategy_version": version,
                },
                "candidate_sha256": sha,
                "stage": "validation",
                "outcome": "QUALIFIED",
                "failed_checks": [],
                "reason": "qualified for simulation",
                "trial_count": 1,
                "sample_info": { "session_count": 5 },
                "identity_resolved": true,
                "simulation_only": true,
                "authorizes_live_trading": false,
                "mutates_oms_or_risk": false,
            }]
        })
        .to_string();
        let manifest_path = dir.join("qualification_status.json");
        let pub_path = dir.join("qualification_projection_publication.json");
        let digest = sha256_hex(projection.as_bytes());
        std::fs::write(&manifest_path, &projection).unwrap();
        let pub_doc = serde_json::json!({
            "status": "OK",
            "projection_sha256": digest,
        })
        .to_string();
        std::fs::write(&pub_path, &pub_doc).unwrap();
    }

    fn sample_signal(
        strategy_id: &str,
        version: &str,
        sha: &str,
        signal_id: &str,
        feed_gen: u64,
        market_gen: u64,
        tick_seq: u64,
        generated_at_ms: u64,
    ) -> StrategySignal {
        StrategySignal {
            identity: StrategyIdentity {
                strategy_id: strategy_id.into(),
                strategy_version: version.into(),
                experiment_id: "exp-pt11".into(),
                attempt_id: "att-1".into(),
                candidate_sha256: sha.into(),
            },
            metadata: StrategySignalMetadata {
                signal_id: signal_id.into(),
                classification: TRADING_CLASSIFICATION_SIMULATION_ONLY.into(),
                generated_at_ms,
                reduce_only: false,
                rationale: Some("momentum breakout".into()),
                feed_generation: feed_gen,
                market_generation: market_gen,
                tick_sequence: tick_seq,
            },
            symbol: "TCS".into(),
            side: Side::Buy,
            price: Price(100_00),
            qty: Qty(2),
        }
    }

    #[test]
    fn pt11_qualified_signal_emits_simulation_only_intent_and_routes_through_oms() {
        let (dir, mut svc) = setup_service("pt11-ok");
        write_qualified_projection(&dir, "momentum.v1", "1.2.3", TEST_CANDIDATE_SHA);
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();

        // Admit a tick so current_tick >= 1 (validate_strategy_signal rejects tick_sequence == 0).
        let _warmup = svc.autonomous_paper_tick(100, 0, &|| true, "TCS", &mut []).unwrap();

        // Read live stamps instead of hardcoding (1,1,1).
        let feed_gen = match svc.feed_status() { FeedStatus::BookReady { generation } => generation, _ => panic!("feed not ready") };
        let mkt_gen = svc.market_generation();
        let tick_seq = svc.scheduler_tick_sequence();

        let signal = sample_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "sig-001", feed_gen, mkt_gen, tick_seq, 120);
        let qual = svc.qualification_status_view();
        let qintent = build_qualified_paper_intent(&qual, &signal).unwrap();
        assert!(qintent.simulation_only());
        assert_eq!(qintent.identity().strategy_id, "momentum.v1");
        assert_eq!(qintent.identity().strategy_version, "1.2.3");
        assert_eq!(
            qintent.intent().idempotency_key,
            "strat:momentum.v1:1.2.3:exp-pt11:att-1:sig-001"
        );

        let out = svc
            .submit_qualified_strategy_signals(120, 0, &|| true, &[signal])
            .unwrap();
        assert_eq!(out.orders_submitted, 1);
        let orders = svc.oms.orders_sorted();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].symbol, "TCS");
        assert_eq!(orders[0].qty, Qty(2));
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pt11_invalid_missing_or_unqualified_identity_fails_closed_atomically() {
        let (dir, mut svc) = setup_service("pt11-fail-closed");
        // No projection present -> EMPTY -> rejected.
        let valid_sig = sample_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "sig-empty", 0, 0, 0, 0);
        assert!(svc
            .submit_qualified_strategy_signals(120, 0, &|| true, &[valid_sig.clone()])
            .is_err());
        assert!(svc.oms.orders_sorted().is_empty());

        write_qualified_projection(&dir, "momentum.v1", "1.2.3", TEST_CANDIDATE_SHA);
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();

        // Admit a tick so current_tick >= 1.
        let _warmup = svc.autonomous_paper_tick(100, 0, &|| true, "TCS", &mut []).unwrap();

        // Read live stamps instead of hardcoding (1,1,1).
        let feed_gen = match svc.feed_status() { FeedStatus::BookReady { generation } => generation, _ => panic!("feed not ready") };
        let mkt_gen = svc.market_generation();
        let tick_seq = svc.scheduler_tick_sequence();
        let valid_sig = sample_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "sig-empty", feed_gen, mkt_gen, tick_seq, 120);
        let mut bad_id = valid_sig.clone();
        bad_id.identity.strategy_id = "BAD ID!".into();
        let mut bad_ver = valid_sig.clone();
        bad_ver.identity.strategy_version = "1.2.4".into();
        let mut bad_sha = valid_sig.clone();
        bad_sha.identity.candidate_sha256 = "f".repeat(64);
        let mut bad_short_sha = valid_sig.clone();
        bad_short_sha.identity.candidate_sha256 = "c1".into();
        let mut non_sim = valid_sig.clone();
        non_sim.metadata.classification = "LIVE".into();
        let mut bad_reduce = valid_sig.clone();
        bad_reduce.metadata.reduce_only = true;
        let mut non_pos_qty = valid_sig.clone();
        non_pos_qty.qty = Qty(0);

        for bad in [
            bad_id,
            bad_ver,
            bad_sha,
            bad_short_sha,
            non_sim,
            bad_reduce,
            non_pos_qty,
        ] {
            // Batch containing one valid + one bad signal must submit ZERO orders.
            assert!(svc
                .submit_qualified_strategy_signals(120, 0, &|| true, &[valid_sig.clone(), bad])
                .is_err());
            assert!(svc.oms.orders_sorted().is_empty());
        }

        // Projection claiming live authorization must be rejected even if QUALIFIED.
        let mut bad_qual = svc.qualification_status_view();
        bad_qual.authorizes_live_trading = true;
        assert!(build_qualified_paper_intent(&bad_qual, &valid_sig).is_err());

        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn pt_signal(strategy_id: &str, version: &str, sha: &str, signal_id: &str, feed_gen: u64, mkt_gen: u64, tick_seq: u64, gen_ms: u64) -> StrategySignal {
        sample_signal(strategy_id, version, sha, signal_id, feed_gen, mkt_gen, tick_seq, gen_ms)
    }

    struct FixedSignalEvaluator {
        identity: StrategyIdentity,
        decision: Option<PaperStrategyDecision>,
        calls: usize,
    }

    impl PaperStrategyEvaluator for FixedSignalEvaluator {
        fn identity(&self) -> &StrategyIdentity { &self.identity }
        fn evaluate(&mut self, _obs: &PaperObservation) -> PaperStrategyDecision {
            self.calls += 1;
            self.decision.clone().unwrap_or(PaperStrategyDecision::Abstain(StrategyAbstentionReason::WarmupIncomplete))
        }
    }

    #[test]
    fn scheduler_rejects_same_and_stale_cohort_and_encodes_collision_free_ids() {
        // encode_cohort_id injectivity across ':' boundaries, empty strings, digit-only parts.
        assert_ne!(encode_cohort_id("a", &["b:c"]), encode_cohort_id("a:b", &["c"]));
        assert_ne!(encode_cohort_id("ns", &[""]), encode_cohort_id("ns", &[]));
        assert_ne!(encode_cohort_id("ns", &["12"]), encode_cohort_id("ns1", &["2"]));
        // Nonce uniqueness.
        let n1 = generate_instance_nonce().unwrap();
        let n2 = generate_instance_nonce().unwrap();
        assert_ne!(n1, n2);
        assert_eq!(n1.len(), 32);
        // Distinct ControlService instances on the same session_id get distinct cohort ids.
        let (dir_a, svc_a) = setup_service("cohort-a");
        let (dir_b, svc_b) = setup_service("cohort-b");
        let id_a = svc_a.scheduler_cohort_id().to_string();
        let id_b = svc_b.scheduler_cohort_id().to_string();
        assert_ne!(id_a, id_b);
        // Stable across push_activity: same session_id yields stable cohort id.
        drop(svc_a);
        drop(svc_b);
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);

        // Direct admit_tick rejections.
        let (dir, mut svc) = setup_service("cohort-admit");
        let cohort = svc.scheduler_cohort_id().to_string();
        let sched = &mut svc.bounded_scheduler;
        let tick0 = sched.current_tick();
        // Seed a valid cohort first so stale/duplicate stamps are rejected against it.
        let good = CohortStamp { cohort_id: CohortId(cohort.clone()), feed_generation: 5, market_generation: 5, timestamp_ms: 100 };
        assert!(sched.admit_tick(good.clone()).is_ok());
        let seeded_tick = sched.current_tick();
        assert_eq!(seeded_tick, tick0 + 1);
        // Regressed feed_generation.
        let bad = CohortStamp { cohort_id: CohortId(cohort.clone()), feed_generation: 4, market_generation: 5, timestamp_ms: 100 };
        assert!(matches!(sched.admit_tick(bad), Err(PreflightStopReason::StaleCohort)));
        assert_eq!(sched.current_tick(), seeded_tick);
        // Regressed market_generation.
        let bad = CohortStamp { cohort_id: CohortId(cohort.clone()), feed_generation: 5, market_generation: 4, timestamp_ms: 100 };
        assert!(matches!(sched.admit_tick(bad), Err(PreflightStopReason::StaleCohort)));
        assert_eq!(sched.current_tick(), seeded_tick);
        // Regressed timestamp.
        let bad = CohortStamp { cohort_id: CohortId(cohort.clone()), feed_generation: 5, market_generation: 5, timestamp_ms: 99 };
        assert!(matches!(sched.admit_tick(bad), Err(PreflightStopReason::StaleCohort)));
        assert_eq!(sched.current_tick(), seeded_tick);
        // Identical stamp (re-submit) rejected without incrementing.
        assert!(matches!(sched.admit_tick(good), Err(PreflightStopReason::StaleCohort)));
        assert_eq!(sched.current_tick(), seeded_tick);
        // Wrong cohort id rejected.
        let wrong = CohortStamp { cohort_id: CohortId("wrong".into()), feed_generation: 6, market_generation: 6, timestamp_ms: 101 };
        assert!(matches!(sched.admit_tick(wrong), Err(PreflightStopReason::StaleCohort)));
        assert_eq!(sched.current_tick(), seeded_tick);
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn codex010_unauthorized_preflight_stops_before_evaluation() {
        let (dir, mut svc) = setup_service("codex010");
        write_qualified_projection(&dir, "momentum.v1", "1.2.3", TEST_CANDIDATE_SHA);

        let mut counting_eval = FixedSignalEvaluator {
            identity: StrategyIdentity {
                strategy_id: "momentum.v1".into(),
                strategy_version: "1.2.3".into(),
                experiment_id: "exp-pt11".into(),
                attempt_id: "att-1".into(),
                candidate_sha256: TEST_CANDIDATE_SHA.into(),
            },
            decision: None,
            calls: 0,
        };
        let report = svc.autonomous_paper_tick(100, 0, &|| false, "TCS", &mut [&mut counting_eval]).unwrap();
        assert_eq!(report.preflight_stop_reason, Some(PreflightStopReason::Unauthorized));
        assert_eq!(report.evaluated_count, 0);
        assert_eq!(report.signals_emitted, 0);
        assert_eq!(counting_eval.calls, 0, "evaluator must not be called on preflight stop");
        assert!(report.abstentions.iter().any(|(sid, reason)| {
            sid == "momentum.v1" && *reason == StrategyAbstentionReason::Unauthorized
        }), "evaluator must be abstained with Unauthorized");
        assert!(svc.oms.orders_sorted().is_empty());
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn signal_rejects_bad_timestamps_and_old_generations() {
        let (dir, mut svc) = setup_service("sig-reject");
        write_qualified_projection(&dir, "momentum.v1", "1.2.3", TEST_CANDIDATE_SHA);
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();

        // Zero sentinels rejected: generated_at_ms==0, feed_generation==0, market_generation==0, tick_sequence==0 all fail.
        let zero_sig = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "zero", 0, 0, 0, 0);
        assert!(svc.submit_qualified_strategy_signals(120, 0, &|| true, &[zero_sig]).is_err());
        assert!(svc.oms.orders_sorted().is_empty());

        // Old feed_generation rejected.
        let old_feed = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "old-feed", 0, 1, 1, 120);
        assert!(svc.submit_qualified_strategy_signals(120, 0, &|| true, &[old_feed]).is_err());
        assert!(svc.oms.orders_sorted().is_empty());

        // Old market_generation rejected.
        let old_mkt = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "old-mkt", 1, 0, 1, 120);
        assert!(svc.submit_qualified_strategy_signals(120, 0, &|| true, &[old_mkt]).is_err());
        assert!(svc.oms.orders_sorted().is_empty());

        // Old tick_sequence rejected.
        let old_tick = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "old-tick", 1, 1, 0, 120);
        assert!(svc.submit_qualified_strategy_signals(120, 0, &|| true, &[old_tick]).is_err());
        assert!(svc.oms.orders_sorted().is_empty());

        // Future generated_at_ms rejected.
        let future = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "future", 1, 1, 1, 9999);
        assert!(svc.submit_qualified_strategy_signals(120, 0, &|| true, &[future]).is_err());
        assert!(svc.oms.orders_sorted().is_empty());

        // Past-stale generated_at_ms rejected: age_ms > signal_max_age_ms().
        // Stop + restart feed at 10_000ms so book is ready, then test stale timestamp.
        svc.supervisor_pause(110, Some("feed disconnect".into())).unwrap();
        svc.handle_command(ControlCommand::StopMarketFeed, 110).unwrap();
        let gen = start_ready_feed(&mut svc, 10_000);
        svc.supervisor_resume(10_000, &|| true, true).unwrap();
        let stale = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "past-stale", gen, svc.market_generation(), svc.scheduler_tick_sequence(), 100);
        let err = svc.submit_qualified_strategy_signals(10_000, 0, &|| true, &[stale]).unwrap_err();
        assert!(err.to_string().contains("stale") || err.to_string().contains("feed not ready") || err.to_string().contains("mismatch"), "expected stale/freshness rejection, got: {err}");
        assert!(svc.oms.orders_sorted().is_empty());

        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn autonomous_warmup_disconnect_reconnect_uses_live_generations() {
        let (dir, mut svc) = setup_service("autonomous-warmup");
        write_qualified_projection(&dir, "momentum.v1", "1.2.3", TEST_CANDIDATE_SHA);

        // Phase 1: warmup at gen 1 — evaluator abstains (WarmupIncomplete), tick admitted.
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();

        let sig = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "sig-1", 1, 1, 1, 100);
        let mut eval = FixedSignalEvaluator {
            identity: sig.identity.clone(),
            decision: Some(PaperStrategyDecision::Abstain(StrategyAbstentionReason::WarmupIncomplete)),
            calls: 0,
        };
        let report = svc.autonomous_paper_tick(100, 0, &|| true, "TCS", &mut [&mut eval]).unwrap();
        assert_eq!(report.evaluated_count, 1);
        assert_eq!(eval.calls, 1);
        assert_eq!(report.signals_emitted, 0);
        assert_eq!(svc.scheduler_tick_sequence(), 1);
        assert_eq!(svc.oms.orders_sorted().len(), 0);

        // Phase 2: disconnect + reconnect at gen 2.
        svc.supervisor_pause(110, Some("feed disconnect".into())).unwrap();
        svc.handle_command(ControlCommand::StopMarketFeed, 110).unwrap();

        let gen2 = start_ready_feed(&mut svc, 120);
        assert_ne!(gen2, 1, "reconnected feed must use a new generation");

        svc.supervisor_resume(120, &|| true, true).unwrap();

        // Post-reconnect signal with live stamps (gen2, mkt_gen_2, tick_seq=2).
        let feed_gen = gen2;
        let mkt_gen = svc.market_generation();
        let tick_seq = svc.scheduler_tick_sequence(); // == 1

        let sig2 = pt_signal("momentum.v1", "1.2.3", TEST_CANDIDATE_SHA, "sig-2", feed_gen, mkt_gen, tick_seq + 1, 120);
        let mut eval2 = FixedSignalEvaluator {
            identity: sig2.identity.clone(),
            decision: Some(PaperStrategyDecision::Signal(sig2.clone())),
            calls: 0,
        };
        let report2 = svc.autonomous_paper_tick(120, 0, &|| true, "TCS", &mut [&mut eval2]).unwrap();
        assert_eq!(report2.evaluated_count, 1);
        assert_eq!(eval2.calls, 1);
        assert_eq!(report2.signals_emitted, 1);
        assert_eq!(svc.scheduler_tick_sequence(), 2);
        assert_eq!(svc.oms.orders_sorted().len(), 1);
        assert_eq!(svc.oms.orders_sorted()[0].symbol, "TCS");

        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }
}
