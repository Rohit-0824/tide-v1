#![forbid(unsafe_code)]

//! Nonblocking GUI bridge.
//!
//! Routine control requests are serialized on a worker thread off the egui
//! render thread. The render thread never blocks on [`OperatorHandle::call`]:
//! it submits bounded requests through a [`sync_channel`] (render thread drops,
//! never waits, when full) and drains replies through a second bounded channel
//! (worker drops, never waits, when full). Market/service events are forwarded
//! from the worker to the render thread so the activity feed and emergency
//! state stay event-driven.
//!
//! Hardening:
//!   * Every outgoing request is assigned a monotonically increasing correlation
//!     id; every reply echoes the id that produced it. A reply is accepted only
//!     when its id matches the id the render thread is still awaiting, so
//!     dropped, delayed, or superseded replies are never misattributed.
//!   * The emergency lock is acknowledged only by a matching
//!     `BridgeReply::EmergencyLockEngaged` id. It is never cleared on an error
//!     path, never cleared by a mismatched reply, and never optimistically
//!     treated as safe. Emergency requests and replies have dedicated bounded
//!     channels and only one emergency request can be outstanding.
//!   * Outstanding reads are re-sent at the refresh interval when a reply is
//!     dropped by a bounded channel, so no request is permanently lost.

use hft_app::auth::{AuthError, Passphrase, SessionCapability};
use hft_app::authenticated_control::{
    spawn_operator_service, OperatorHandle, OperatorReply, OperatorRequest,
};
use hft_app::{AppConfig, ControlCommand, ControlEvent, ControlResponse, EVENT_CHANNEL_CAPACITY};
use hft_app::ai_provider::{GroundedContext, GroundedValue, MAX_EXPLANATION_BYTES, MAX_TOPIC_BYTES, ProviderUnavailable};
use session_lock::{SessionLockMonitor, SessionSnapshot, SessionState};
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::Duration;

/// Bound on the render-thread -> worker request queue. When full, the render
/// thread drops the request (never blocks) and retains its last coherent view.
pub const BRIDGE_REQUEST_CAPACITY: usize = 8;

/// Bound on the worker -> render-thread reply queue. When full, the worker
/// drops the reply (never blocks).
pub const BRIDGE_REPLY_CAPACITY: usize = 8;

/// How long the worker idles waiting for a request before re-draining events.
/// Bounds event-forwarding latency without busy spinning.
pub const WORKER_IDLE_POLL_MS: u64 = 50;

/// Routine control requests issued by the render thread. Read-only except the
/// user-activated emergency lock. Serialized on the worker thread: exactly one
/// blocking [`OperatorHandle::call`] is in flight at a time.
#[derive(Debug)]
pub enum BridgeRequest {
    EnrollOwner {
        password: Passphrase,
        confirmation: Passphrase,
    },
    SignIn(Passphrase),
    SignOut,
    OperatorActivity,
    VerifySession,
    ReadGenerationSnapshot,
    ReadAccountSnapshot,
    ReadRiskState,
    StartSimulation,
    PauseSimulation,
    ResumeSimulation,
    StopSimulation,
    CancelOrder {
        order_id: u64,
    },
    RunDemoScenario,
    ReadFinancialHistory {
        limit: usize,
    },
    ReadActivityAndAuditEvents {
        limit: usize,
    },
    ReadQualificationStatus,
    ReadOhlcSeries {
        symbol: String,
    },
    EngageEmergencyLock,
    UnlockEmergency {
        password: Passphrase,
        reason: String,
    },
    SubmitReduceOnlyExit {
        idempotency_key: String,
        symbol: String,
        price: i64,
        qty: i64,
    },
    RunOfflineFeedDemo,
    Replay(hft_app::ReplayCommand),
    Explain {
        topic: String,
        facts_json: String,
    },
}

/// Replies produced by the worker thread and consumed nonblocking by the
/// render thread. Every reply echoes the correlation id of the request that
/// produced it so delayed/dropped replies are never misattributed.
#[derive(Debug, Clone)]
pub enum BridgeReply {
    Replay {
        id: u64,
        view: Option<hft_app::ReplayView>,
    },
    OwnerEnrolled {
        id: u64,
    },
    OwnerSignedIn {
        id: u64,
    },
    OwnerSignedOut {
        id: u64,
    },
    AuthExpired {
        id: u64,
    },
    ActivityAcknowledged {
        id: u64,
    },
    EmergencyAcknowledged {
        id: u64,
        locked: bool,
    },
    GenerationSnapshot {
        id: u64,
        bundle: hft_app::GenerationSnapshot,
    },
    AccountSnapshot {
        id: u64,
        snapshot: hft_app::AccountSnapshot,
    },
    RiskState {
        id: u64,
        risk: hft_app::RiskStateView,
    },
    FinancialHistory {
        id: u64,
        history: hft_app::FinancialHistory,
    },
    ActivityAndAudit {
        id: u64,
        events: hft_app::ActivityAndAuditEvents,
    },
    EmergencyLockEngaged {
        id: u64,
        view: hft_app::EmergencyLockView,
    },
    EmergencyUnlocked {
        id: u64,
        snapshot: hft_app::AccountSnapshot,
    },
    ReduceOnlyExitSubmitted {
        id: u64,
        order_id: u64,
        snapshot: hft_app::AccountSnapshot,
    },
    SessionChanged {
        id: u64,
        label: String,
        snapshot: hft_app::AccountSnapshot,
    },
    OrderCanceled {
        id: u64,
        order_id: u64,
        snapshot: hft_app::AccountSnapshot,
    },
    DemoCompleted {
        id: u64,
        message: String,
    },
    OfflineFeedDemo {
        id: u64,
        result: hft_app::OfflineFeedDemoResult,
    },
    Event(ControlEvent),
    Error {
        id: u64,
        message: String,
    },
    AiExplanation {
        id: u64,
        explanation: hft_app::ai_provider::Explanation,
    },
    AiExplanationFailed {
        id: u64,
    },
    QualificationStatus {
        id: u64,
        view: hft_app::QualificationStatusView,
    },
    OhlcSeries {
        id: u64,
        series: hft_app::OhlcSeriesView,
    },
}

/// Outgoing request paired with a correlation id assigned by the bridge. The
/// id lets the render thread match a reply to the request that produced it and
/// discard stale replies whose request has already been superseded.
#[derive(Debug)]
struct OutgoingRequest {
    id: u64,
    request: BridgeRequest,
    /// Workstation-lock epoch captured at submission. Requests from before a
    /// lock/unlock transition are discarded by the worker, never executed.
    session: SessionSnapshot,
}

/// Owns the blocking [`OperatorHandle`] on a worker thread and exposes a
/// nonblocking bounded request/reply channel to the egui render thread.
pub struct GuiBridge {
    req_tx: Option<SyncSender<OutgoingRequest>>,
    rep_rx: Receiver<(SessionSnapshot, BridgeReply)>,
    emergency_tx: Option<SyncSender<OutgoingRequest>>,
    emergency_rx: Receiver<BridgeReply>,
    emergency_in_flight: bool,
    worker: Option<thread::JoinHandle<()>>,
    next_id: u64,
    owner_enrolled: bool,
    session_monitor: Option<SessionLockMonitor>,
    session: SessionState,
    observed: SessionSnapshot,
}

impl GuiBridge {
    pub fn open(config: AppConfig) -> Result<Self, hft_app::AppError> {
        // Monitoring failure closes authorization while preserving emergency stop.
        let (session_monitor, session) = match SessionLockMonitor::start() {
            Ok((monitor, session)) => (Some(monitor), session),
            Err(_) => (None, SessionState::unavailable()),
        };
        let emergency_config = config.clone();
        let (handle, events, service_join) = spawn_operator_service(config, session.clone())?;
        let owner_enrolled = match handle.call(OperatorRequest::Status)? {
            OperatorReply::Status { enrolled } => enrolled,
            _ => {
                return Err(hft_app::AppError::Internal(
                    "Unexpected authentication status".into(),
                ))
            }
        };
        // The worker owns the service handle; dropping it ends the actor thread.
        let (req_tx, req_rx) = mpsc::sync_channel(BRIDGE_REQUEST_CAPACITY);
        let (rep_tx, rep_rx) = mpsc::sync_channel(BRIDGE_REPLY_CAPACITY);
        let (emergency_tx, emergency_requests) = mpsc::sync_channel(1);
        let (emergency_replies, emergency_rx) = mpsc::sync_channel(1);
        // Emergency admission bypasses routine authentication/hash work and
        // uses the existing independently transactional journal latch. The
        // owning actor then reconciles cancellations through the OMS.
        thread::spawn(move || {
            while let Ok(OutgoingRequest { id, request, .. }) = emergency_requests.recv() {
                if !matches!(request, BridgeRequest::EngageEmergencyLock) {
                    continue;
                }
                let reply = format_emergency_stop_reply(
                    id,
                    hft_app::request_emergency_stop(&emergency_config),
                );
                if emergency_replies.send(reply).is_err() {
                    break;
                }
            }
        });
        let worker_session = session.clone();
        let worker = thread::spawn(move || {
            bridge_worker(handle, events, req_rx, rep_tx, worker_session);
            let _ = service_join.join();
        });
        Ok(Self {
            req_tx: Some(req_tx),
            rep_rx,
            emergency_tx: Some(emergency_tx),
            emergency_rx,
            emergency_in_flight: false,
            worker: Some(worker),
            next_id: 0,
            owner_enrolled,
            session_monitor,
            observed: session.snapshot(),
            session,
        })
    }

    pub fn owner_enrolled(&self) -> bool {
        self.owner_enrolled
    }

    pub fn workstation_session(&self) -> SessionSnapshot {
        self.session.snapshot()
    }

    /// Nonblocking submit. Assigns a fresh correlation id and returns it when
    /// the request is accepted; returns `None` when the bounded queue is full
    /// and the request is dropped. The render thread never waits.
    pub fn send_request(&mut self, request: BridgeRequest) -> Option<u64> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1)?;
        let emergency = matches!(&request, BridgeRequest::EngageEmergencyLock);
        let session = self.session.snapshot();
        if (emergency && self.emergency_in_flight)
            || (!emergency && (session != self.observed || !session.permits_operator()))
        {
            return None;
        }
        let outgoing = OutgoingRequest {
            id,
            request,
            session,
        };
        let sender = if emergency {
            &self.emergency_tx
        } else {
            &self.req_tx
        };
        sender.as_ref()?.try_send(outgoing).ok()?;
        self.emergency_in_flight |= emergency;
        Some(id)
    }

    /// Nonblocking drain of every reply currently available, oldest first.
    pub fn drain_replies(&mut self) -> (SessionSnapshot, Vec<BridgeReply>) {
        let session = self.session.snapshot();
        self.observed = session;
        let mut out = Vec::new();
        if let Ok(reply) = self.emergency_rx.try_recv() {
            self.emergency_in_flight = false;
            out.push(reply);
        }
        for _ in 0..BRIDGE_REPLY_CAPACITY {
            match self.rep_rx.try_recv() {
                Ok((reply_session, reply)) if reply_session == session && session.permits_operator() => {
                    out.push(reply);
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        (session, out)
    }
}

impl Drop for GuiBridge {
    fn drop(&mut self) {
        // Disconnect the request channel so the worker wakes and exits;
        // the worker drops the service handle, ending the actor thread.
        // Never block the render thread on join: detach the worker handle and
        // let it finish after the channels disconnect.
        drop(self.session_monitor.take());
        self.emergency_tx.take();
        self.req_tx.take();
        let _ = self.worker.take();
    }
}

/// Worker loop: owns the service handle and service thread.
fn bridge_worker(
    handle: OperatorHandle,
    events: Receiver<ControlEvent>,
    req_rx: Receiver<OutgoingRequest>,
    rep_tx: SyncSender<(SessionSnapshot, BridgeReply)>,
    session: SessionState,
) {
    let mut capability = None;
    let mut observed = session.snapshot();
    loop {
        let current = session.snapshot();
        if observed != current {
            observed = current;
            capability = None;
        }
        for _ in 0..EVENT_CHANNEL_CAPACITY {
            match events.try_recv() {
                Ok(event) => {
                    if capability.is_some() && observed.permits_operator() {
                        let _ = rep_tx.try_send((observed, BridgeReply::Event(event)));
                    }
                }
                Err(_) => break,
            }
        }
        match req_rx.recv_timeout(Duration::from_millis(WORKER_IDLE_POLL_MS)) {
            Ok(outgoing) => {
                let submitted = outgoing.session;
                if submitted != session.snapshot() || !submitted.permits_operator() {
                    continue;
                }
                if observed != submitted {
                    observed = submitted;
                    capability = None;
                }
                let reply = call(&handle, &mut capability, outgoing);
                if matches!(reply, BridgeReply::OwnerSignedIn { .. }) {
                    // Discard old private events still buffered by the actor.
                    for _ in 0..EVENT_CHANNEL_CAPACITY {
                        if events.try_recv().is_err() {
                            break;
                        }
                    }
                }
                let _ = rep_tx.try_send((submitted, reply));
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn call(
    handle: &OperatorHandle,
    capability: &mut Option<SessionCapability>,
    outgoing: OutgoingRequest,
) -> BridgeReply {
    let id = outgoing.id;
    let is_explanation = matches!(&outgoing.request, BridgeRequest::Explain { .. });
    let request = match outgoing.request {
        BridgeRequest::EnrollOwner {
            password,
            confirmation,
        } => OperatorRequest::Enroll {
            password,
            confirmation,
        },
        BridgeRequest::SignIn(password) => OperatorRequest::Login(password),
        BridgeRequest::SignOut => match capability.take() {
            Some(cap) => OperatorRequest::Logout(cap),
            None => return BridgeReply::OwnerSignedOut { id },
        },
        BridgeRequest::VerifySession => match capability.clone() {
            Some(cap) => OperatorRequest::Validate(cap),
            None => return BridgeReply::AuthExpired { id },
        },
        BridgeRequest::OperatorActivity => match capability.clone() {
            Some(cap) => OperatorRequest::Touch(cap),
            None => return BridgeReply::AuthExpired { id },
        },
        BridgeRequest::UnlockEmergency { password, reason } => match capability.clone() {
            Some(cap) => OperatorRequest::Unlock {
                capability: cap,
                password,
                reason,
            },
            None => return BridgeReply::AuthExpired { id },
        },
        other => match request_to_command(other) {
            Ok(command) => OperatorRequest::Command {
                capability: capability.clone(),
                command,
            },
            Err(_) => return BridgeReply::AiExplanationFailed { id },
        },
    };
    let credential_check = matches!(
        &request,
        OperatorRequest::Login(_) | OperatorRequest::Enroll { .. } | OperatorRequest::Unlock { .. }
    );
    let enrolling = matches!(&request, OperatorRequest::Enroll { .. });
    let reply = match handle.call_at(outgoing.session, request) {
        Ok(OperatorReply::Enrolled) => BridgeReply::OwnerEnrolled { id },
        Ok(OperatorReply::SignedIn(cap)) => {
            *capability = Some(cap);
            BridgeReply::OwnerSignedIn { id }
        }
        Ok(OperatorReply::SignedOut) => BridgeReply::OwnerSignedOut { id },
        Ok(OperatorReply::Touched) => BridgeReply::ActivityAcknowledged { id },
        Ok(OperatorReply::Control(response)) => map_response(id, response),
        Ok(OperatorReply::Unlock {
            capability: renewed,
            outcome,
        }) => {
            *capability = Some(renewed);
            match outcome {
                Ok(response) => map_response(id, response),
                Err(error) => BridgeReply::Error {
                    id,
                    message: redact_operator_error(&error),
                },
            }
        }
        Err(hft_app::AppError::Auth(AuthError::Failed)) if !credential_check => {
            *capability = None;
            BridgeReply::AuthExpired { id }
        }
        Err(hft_app::AppError::Auth(AuthError::AlreadyEnrolled)) if enrolling => {
            BridgeReply::OwnerEnrolled { id }
        }
        Err(error) => BridgeReply::Error {
            id,
            message: redact_operator_error(&error),
        },
        Ok(_) => BridgeReply::Error {
            id,
            message: "Unexpected operator response".into(),
        },
    };
    // Explain failures stay in the AI view and obey its request ID. A session
    // expiry still reaches the authentication path and clears private views.
    match reply {
        BridgeReply::Error { id, .. } if is_explanation => BridgeReply::AiExplanationFailed { id },
        reply => reply,
    }
}

fn request_to_command(
    request: BridgeRequest,
) -> Result<ControlCommand, ProviderUnavailable> {
    let command = match request {
        BridgeRequest::ReadGenerationSnapshot => ControlCommand::ReadGenerationSnapshot,
        BridgeRequest::ReadAccountSnapshot => ControlCommand::ReadAccountSnapshot,
        BridgeRequest::ReadRiskState => ControlCommand::ReadRiskState,
        BridgeRequest::ReadQualificationStatus => ControlCommand::ReadQualificationStatus,
        BridgeRequest::ReadOhlcSeries { symbol } => ControlCommand::ReadOhlcSeries { symbol },
        BridgeRequest::StartSimulation => ControlCommand::StartSimulation,
        BridgeRequest::PauseSimulation => ControlCommand::PauseSimulation,
        BridgeRequest::ResumeSimulation => ControlCommand::ResumeSimulation,
        BridgeRequest::StopSimulation => ControlCommand::StopSimulation,
        BridgeRequest::CancelOrder { order_id } => ControlCommand::CancelOrder { order_id },
        BridgeRequest::RunDemoScenario => ControlCommand::RunDemoScenario,
        BridgeRequest::ReadFinancialHistory { limit } => {
            ControlCommand::ReadFinancialHistory { limit }
        }
        BridgeRequest::ReadActivityAndAuditEvents { limit } => {
            ControlCommand::ReadActivityAndAuditEvents { limit }
        }
        BridgeRequest::EngageEmergencyLock => ControlCommand::EngageEmergencyLock,
        BridgeRequest::EnrollOwner { .. }
        | BridgeRequest::SignIn(_)
        | BridgeRequest::SignOut
        | BridgeRequest::OperatorActivity
        | BridgeRequest::VerifySession
        | BridgeRequest::UnlockEmergency { .. } => {
            unreachable!("handled by the authentication bridge")
        }
        BridgeRequest::SubmitReduceOnlyExit {
            idempotency_key,
            symbol,
            price,
            qty,
        } => ControlCommand::SubmitReduceOnlyExit {
            idempotency_key,
            symbol,
            price: core_types::Price(price),
            qty: core_types::Qty(qty),
        },
        BridgeRequest::RunOfflineFeedDemo => ControlCommand::RunOfflineFeedDemo,
        BridgeRequest::Replay(command) => ControlCommand::Replay(command),
        BridgeRequest::Explain { topic, facts_json } => {
            return parse_grounded_context(&topic, &facts_json)
                .map(|context| ControlCommand::Explain { context });
        }
    };
    Ok(command)
}

/// Parse a `GroundedContext` from a topic string and JSON facts object.
/// Enforces byte-length limits before parsing and fails closed on invalid
/// JSON, non-object roots, or unsupported values. Blank facts_json yields
/// empty facts (not an error).
fn parse_grounded_context(topic: &str, facts_json: &str) -> Result<GroundedContext, ProviderUnavailable> {
    if topic.len() > MAX_TOPIC_BYTES {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "topic byte size {} exceeds max {}",
            topic.len(),
            MAX_TOPIC_BYTES
        )));
    }
    if !facts_json.trim().is_empty() && facts_json.len() > MAX_EXPLANATION_BYTES {
        return Err(ProviderUnavailable::SchemaViolation(format!(
            "facts_json byte size {} exceeds max {}",
            facts_json.len(),
            MAX_EXPLANATION_BYTES
        )));
    }
    let mut facts: BTreeMap<String, GroundedValue> = BTreeMap::new();
    if !facts_json.trim().is_empty() {
        let value: serde_json::Value = serde_json::from_str(facts_json).map_err(|e| {
            ProviderUnavailable::SchemaViolation(format!("invalid JSON: {e}"))
        })?;
        let map = match value {
            serde_json::Value::Object(map) => map,
            _ => {
                return Err(ProviderUnavailable::SchemaViolation(
                    "facts_json root must be a JSON object".into(),
                ))
            }
        };
        for (k, v) in map {
            let fact = json_to_grounded_value(v).map_err(|_| {
                ProviderUnavailable::SchemaViolation(
                    "unsupported fact value; signed money requires an IntPaise tag".into(),
                )
            })?;
            facts.insert(k, fact);
        }
    }
    Ok(GroundedContext {
        schema_version: hft_app::ai_provider::AI_PROVIDER_SCHEMA_VERSION,
        topic: topic.to_string(),
        simulation_only: true,
        snapshot_sha256: None,
        facts,
    })
}

/// Bare scalars retain their JSON meaning. Currency requires the explicit
/// provider-schema tag, independent of the fact name and numeric sign.
fn json_to_grounded_value(v: serde_json::Value) -> Result<GroundedValue, ()> {
    match v {
        serde_json::Value::Null => Ok(GroundedValue::Unavailable),
        serde_json::Value::Bool(value) => Ok(GroundedValue::Bool(value)),
        serde_json::Value::String(value) => Ok(GroundedValue::Text(value)),
        serde_json::Value::Number(value) if value.is_u64() => {
            value.as_u64().map(GroundedValue::Count).ok_or(())
        }
        serde_json::Value::Number(value) if value.is_f64() => {
            value.as_f64().filter(|value| value.is_finite()).map(GroundedValue::Float).ok_or(())
        }
        tagged @ serde_json::Value::Object(_) => serde_json::from_value(tagged).map_err(|_| ()),
        _ => Err(()),
    }
}

fn map_response(id: u64, response: ControlResponse) -> BridgeReply {
    match response {
        ControlResponse::Replay(view) => BridgeReply::Replay { id, view },
        ControlResponse::Explanation(explanation) => BridgeReply::AiExplanation {
            id,
            explanation,
        },
        ControlResponse::GenerationSnapshot(bundle) => BridgeReply::GenerationSnapshot {
            id,
            bundle: *bundle,
        },
        ControlResponse::Snapshot(snapshot) => BridgeReply::AccountSnapshot { id, snapshot },
        ControlResponse::SimulationStarted { snapshot, .. } => BridgeReply::SessionChanged {
            id,
            label: "Simulation started".to_string(),
            snapshot,
        },
        ControlResponse::SimulationPaused { snapshot, .. } => BridgeReply::SessionChanged {
            id,
            label: "Simulation paused".to_string(),
            snapshot,
        },
        ControlResponse::SimulationResumed { snapshot, .. } => BridgeReply::SessionChanged {
            id,
            label: "Simulation resumed".to_string(),
            snapshot,
        },
        ControlResponse::SimulationStopped { snapshot, .. } => BridgeReply::SessionChanged {
            id,
            label: "Simulation stopped".to_string(),
            snapshot,
        },
        ControlResponse::RiskState(risk) => BridgeReply::RiskState { id, risk: *risk },
        ControlResponse::QualificationStatus(view) => BridgeReply::QualificationStatus {
            id,
            view: *view,
        },
        ControlResponse::OhlcSeries(series) => BridgeReply::OhlcSeries {
            id,
            series: *series,
        },
        ControlResponse::FinancialHistory(history) => BridgeReply::FinancialHistory {
            id,
            history: *history,
        },
        ControlResponse::ActivityAndAudit(activity) => BridgeReply::ActivityAndAudit {
            id,
            events: *activity,
        },
        ControlResponse::EmergencyAcknowledged { locked } => {
            BridgeReply::EmergencyAcknowledged { id, locked }
        }
        ControlResponse::EmergencyLockEngaged(view) => {
            BridgeReply::EmergencyLockEngaged { id, view: *view }
        }
        ControlResponse::EmergencyUnlocked { snapshot } => {
            BridgeReply::EmergencyUnlocked { id, snapshot }
        }
        ControlResponse::ReduceOnlyExitSubmitted { order_id, snapshot } => {
            BridgeReply::ReduceOnlyExitSubmitted {
                id,
                order_id,
                snapshot,
            }
        }
        ControlResponse::OrderCanceled { order_id, snapshot } => BridgeReply::OrderCanceled {
            id,
            order_id,
            snapshot,
        },
        ControlResponse::DemoScenario(result) => BridgeReply::DemoCompleted {
            id,
            message: format!(
                "Demo completed: valid order {:?} filled={} invalid_rejected={}",
                result.valid_order_id, result.valid_order_filled, result.invalid_order_rejected
            ),
        },
        ControlResponse::OfflineFeedDemo(result) => BridgeReply::OfflineFeedDemo {
            id,
            result: *result,
        },
        other => BridgeReply::Error {
            id,
            message: "Unexpected control response".into(),
        },
    }
}

const REDACTED_EMERGENCY_ERROR: &str = "Emergency lock could not be confirmed";

fn redact_operator_error(error: &hft_app::AppError) -> String {
    match error {
        hft_app::AppError::Auth(auth_err) => match auth_err {
            AuthError::Failed => "Authentication failed".into(),
            AuthError::AlreadyEnrolled => "Already enrolled".into(),
            AuthError::InvalidEnrollment => "Invalid enrollment".into(),
            AuthError::Unavailable => "Authentication unavailable".into(),
        },
        hft_app::AppError::Io(_) => "I/O error".into(),
        hft_app::AppError::Journal(_) => "Journal error".into(),
        hft_app::AppError::Config(_) => "Configuration error".into(),
        hft_app::AppError::Internal(_) => "Internal error".into(),
        hft_app::AppError::Json(_) => "Data format error".into(),
        hft_app::AppError::Replay(_) => "Replay error".into(),
        hft_app::AppError::RiskEngine(_) => "Risk engine error".into(),
        hft_app::AppError::Oms(_) => "OMS error".into(),
        hft_app::AppError::MarketData(_) => "Market data error".into(),
        hft_app::AppError::InstrumentMetadata(_) => "Instrument metadata error".into(),
        hft_app::AppError::InvalidTransition(_) => "Invalid transition".into(),
        hft_app::AppError::EmergencyLock(_) => "Emergency lock".into(),
        hft_app::AppError::Ownership(_) => "Ownership error".into(),
        hft_app::AppError::SessionNotFound => "Session not found".into(),
        hft_app::AppError::ChannelClosed => "Channel closed".into(),
    }
}

fn format_emergency_stop_reply(id: u64, result: Result<(), hft_app::AppError>) -> BridgeReply {
    match result {
        Ok(()) => BridgeReply::EmergencyAcknowledged { id, locked: true },
        Err(_) => BridgeReply::Error {
            id,
            message: REDACTED_EMERGENCY_ERROR.into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_stop_error_is_redacted() {
        assert!(matches!(
            format_emergency_stop_reply(7, Ok(())),
            BridgeReply::EmergencyAcknowledged {
                id: 7,
                locked: true
            }
        ));
        let reply = format_emergency_stop_reply(
            8,
            Err(hft_app::AppError::Internal(
                "sqlite path C:\\secret\\journal.sqlite balance=5000600".into(),
            )),
        );
        match reply {
            BridgeReply::Error { id, message } => {
                assert_eq!(id, 8);
                assert_eq!(message, REDACTED_EMERGENCY_ERROR);
                assert!(!message.contains("sqlite"));
                assert!(!message.contains("secret"));
                assert!(!message.contains("5000600"));
            }
            other => panic!("expected redacted error reply, got {other:?}"),
        }
    }

    #[test]
    fn emergency_keeps_its_slot_and_reply_when_routine_channels_are_full() {
        let (req_tx, _req_rx) = mpsc::sync_channel(1);
        let (rep_tx, rep_rx) = mpsc::sync_channel(1);
        let (emergency_tx, emergency_requests) = mpsc::sync_channel(1);
        let (emergency_replies, emergency_rx) = mpsc::sync_channel(1);
        let (mut monitor, session) = SessionLockMonitor::start().unwrap();
        let initial = session.snapshot();
        assert!(initial.permits_operator(), "fixture must be unlocked");
        let mut bridge = GuiBridge {
            req_tx: Some(req_tx),
            rep_rx,
            emergency_tx: Some(emergency_tx),
            emergency_rx,
            emergency_in_flight: false,
            worker: None,
            next_id: 0,
            owner_enrolled: false,
            session_monitor: None,
            observed: initial,
            session,
        };
        let routine_id = bridge
            .send_request(BridgeRequest::ReadGenerationSnapshot)
            .unwrap();
        assert!(bridge.send_request(BridgeRequest::ReadRiskState).is_none());
        rep_tx
            .try_send((initial, BridgeReply::Error {
                id: routine_id,
                message: "routine".into(),
            }))
            .unwrap();

        let emergency_id = bridge
            .send_request(BridgeRequest::EngageEmergencyLock)
            .unwrap();
        assert_eq!(emergency_requests.try_recv().unwrap().id, emergency_id);
        emergency_replies
            .try_send(BridgeReply::Error {
                id: emergency_id,
                message: "emergency result".into(),
            })
            .unwrap();
        assert!(bridge
            .send_request(BridgeRequest::EngageEmergencyLock)
            .is_none());
        monitor.shutdown();
        let (state, replies) = bridge.drain_replies();
        assert!(state.monitor_failed());
        assert!(bridge.send_request(BridgeRequest::ReadRiskState).is_none());
        assert!(
            matches!(replies.first(), Some(BridgeReply::Error { id, .. }) if *id == emergency_id)
        );
        assert_eq!(replies.len(), 1);
        assert!(bridge
            .send_request(BridgeRequest::EngageEmergencyLock)
            .is_some());
    }

    #[test]
    fn grounded_value_requires_explicit_currency_tag() {
        let context = parse_grounded_context(
            "topic",
            r#"{"money_paise":{"IntPaise":4},"loss_paise":{"IntPaise":-400},"custom_paise":4,"missing":null}"#,
        ).unwrap();
        assert_eq!(context.facts["money_paise"], GroundedValue::IntPaise(4));
        assert_eq!(context.facts["loss_paise"], GroundedValue::IntPaise(-400));
        assert_eq!(context.facts["custom_paise"], GroundedValue::Count(4));
        assert_eq!(context.facts["missing"], GroundedValue::Unavailable);

        for invalid in [
            r#"{"delta":-5}"#,
            r#"{"money":{"IntPaise":1.5}}"#,
            r#"{"money":{"IntPaise":9223372036854775808}}"#,
            r#"{"nested":{"unknown":1}}"#,
        ] {
            assert!(parse_grounded_context("topic", invalid).is_err());
        }
    }

    #[test]
    fn parse_grounded_context_blank_facts_is_empty() {
        let ctx = parse_grounded_context("topic", "").unwrap();
        assert!(ctx.facts.is_empty());
        assert_eq!(ctx.topic, "topic");
        assert!(ctx.simulation_only);
    }

    #[test]
    fn parse_grounded_context_malformed_json_fails() {
        let err = parse_grounded_context("topic", "{bad").unwrap_err();
        assert!(matches!(err, ProviderUnavailable::SchemaViolation(_)));
    }

    #[test]
    fn parse_grounded_context_non_object_root_fails() {
        let err = parse_grounded_context("topic", "[1,2]").unwrap_err();
        assert!(matches!(err, ProviderUnavailable::SchemaViolation(_)));
    }

    #[test]
    fn parse_grounded_context_oversize_rejected_before_parse() {
        let oversize = "x".repeat(MAX_EXPLANATION_BYTES + 1);
        let err = parse_grounded_context("topic", &oversize).unwrap_err();
        assert!(matches!(err, ProviderUnavailable::SchemaViolation(_)));
    }

    #[test]
    fn parse_grounded_context_oversize_topic_rejected() {
        let oversize_topic = "x".repeat(MAX_TOPIC_BYTES + 1);
        let err = parse_grounded_context(&oversize_topic, "{}").unwrap_err();
        assert!(matches!(err, ProviderUnavailable::SchemaViolation(_)));
    }

    #[test]
    fn parse_grounded_context_valid_object_facts() {
        let ctx = parse_grounded_context(
            "topic",
            r#"{"trade_count": 4, "pnl_paise": {"IntPaise": -2533}, "symbol": "RELIANCE"}"#,
        )
        .unwrap();
        assert_eq!(ctx.facts.len(), 3);
        assert!(matches!(
            ctx.facts.get("trade_count"),
            Some(GroundedValue::Count(4))
        ));
        assert!(matches!(
            ctx.facts.get("pnl_paise"),
            Some(GroundedValue::IntPaise(-2533))
        ));
        assert!(matches!(
            ctx.facts.get("symbol"),
            Some(GroundedValue::Text(_))
        ));
    }
    #[test]
    fn redact_operator_error_auth_failed() {
        let err = hft_app::AppError::Auth(AuthError::Failed);
        assert_eq!(redact_operator_error(&err), "Authentication failed");
    }

    #[test]
    fn redact_operator_error_io_error_is_generic() {
        let err = hft_app::AppError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "secret path /foo/bar"));
        let msg = redact_operator_error(&err);
        assert_eq!(msg, "I/O error");
        assert!(!msg.contains("secret path"));
        assert!(!msg.contains("/foo/bar"));
    }

    #[test]
    fn redact_operator_error_internal_is_generic() {
        let err = hft_app::AppError::Internal("internal details with path /secret".into());
        let msg = redact_operator_error(&err);
        assert_eq!(msg, "Internal error");
        assert!(!msg.contains("internal details"));
        assert!(!msg.contains("/secret"));
    }
}
