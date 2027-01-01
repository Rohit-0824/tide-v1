#![forbid(unsafe_code)]

use desktop_ui::bridge::{BridgeReply, BridgeRequest, GuiBridge};
use desktop_ui::{
    application_shell, empty_state, error_state, status_indicator,
    ActivityItem, DesignTokens, ShellState, StatusKind, ThemeMode,
};
use desktop_ui::evaluation::{EvaluationHandle, EvaluationResult, EvaluationStatus};
use desktop_ui::ohlc_chart::{OhlcPoint, OhlcSeries};
use desktop_ui::screens::{
    render_advanced_mode, render_ai_explanation, render_audit_records_filtered, render_connections,
    render_emergency_recovery, render_experiment_registry_cached, render_financial_news,
    render_first_time_setup_interactive, render_home, render_live_trading_authorization,
    render_market_depth, render_orders, render_qualification, render_returns, render_safety,
    render_settings_controls, render_strategy, render_view_matrix, ExperimentRegistryCache,
    FinancialNewsCache, OrderFilter, SetupChecklistState, StrategyAction, StrategyForm,
    UiSettingsState,
};
use eframe::egui;
use hft_app::{AppConfig, ControlEventKind, parse_virtual_capital, validate_virtual_capital};
use hft_app::auth::Passphrase;
use zeroize::{Zeroize, Zeroizing};
mod ai_explanation;
mod replay_panel;
use ai_explanation::AiExplanationState;
use replay_panel::ReplayPanel;

fn clear_private_text_undo(response: &egui::Response) {
    // TextEdit keeps a separate undo history even after its backing buffer
    // is cleared. Private form text must not return after re-authentication.
    if let Some(mut state) = egui::TextEdit::load_state(&response.ctx, response.id) {
        state.clear_undoer();
        egui::TextEdit::store_state(&response.ctx, response.id, state);
    }
}
use std::path::Path;
use std::time::{Duration, Instant};

enum View {
    Primary(usize),
    FirstTimeSetup,
    LiveTradingAuthorization,
    EmergencyRecovery,
    AdvancedMode,
    Qualification,
    MarketDepth,
    AuditRecords,
    AiExplanation,
    FinancialNews,
    ViewMatrix,
}

/// Bounded UI memory/display budget (`V6-30`). Caps only presentation caches;
/// accepted financial events and authoritative OMS state are never dropped.
#[derive(Copy, Clone, Debug, PartialEq)]
struct UiPressureBudget {
    max_activity_items: usize,
    max_strategy_history: usize,
    max_audit_display_rows: usize,
    max_history_display_rows: usize,
}

impl UiPressureBudget {
    const NORMAL: Self = Self {
        max_activity_items: hft_app::MAX_ACTIVITY_EVENTS,
        max_strategy_history: 32,
        max_audit_display_rows: hft_app::MAX_AUDIT_EVENTS_PER_READ,
        max_history_display_rows: hft_app::MAX_HISTORY_ENTRIES,
    };

    const CONSTRAINED: Self = Self {
        max_activity_items: 50,
        max_strategy_history: 8,
        max_audit_display_rows: 50,
        max_history_display_rows: 100,
    };

    fn for_settings(settings: &UiSettingsState) -> Self {
        if settings.constrained_pressure_mode {
            Self::CONSTRAINED
        } else {
            Self::NORMAL
        }
    }
}

fn history_request_limit(settings: &UiSettingsState) -> usize {
    UiPressureBudget::for_settings(settings).max_history_display_rows
}

fn trim_recent<T>(items: &mut Vec<T>, max_rows: usize) {
    if items.len() > max_rows {
        let drop = items.len() - max_rows;
        items.drain(..drop);
    }
}

const STYLE_ZOOM_MILLI: f32 = 1000.0;

fn style_cache_key(mode: ThemeMode, text_zoom: f32) -> (ThemeMode, u32) {
    (mode, (text_zoom * STYLE_ZOOM_MILLI).round() as u32)
}

fn style_needs_apply(last: Option<(ThemeMode, u32)>, key: (ThemeMode, u32)) -> bool {
    last != Some(key)
}

struct DemoApp {
    mode: ThemeMode,
    last_applied_style: Option<(ThemeMode, u32)>,
    shell: ShellState,
    /// Nonblocking bridge: owns the blocking `ControlServiceHandle` on a worker
    /// thread; the render thread never blocks on a control call.
    bridge: GuiBridge,
    owner_enrolled: bool,
    workstation_session: session_lock::SessionSnapshot,
    signed_in: bool,
    auth_pending: Option<(u64, Instant)>,
    passphrase: Zeroizing<String>,
    confirmation: Zeroizing<String>,
    unlock_password: Zeroizing<String>,
    last_session_check: Instant,
    operator_activity_pending: bool,
    emergency_confirmed: bool,
    snapshot: Option<hft_app::AccountSnapshot>,
    expired_snapshot: Option<(u64, hft_app::AccountSnapshot)>,
    risk: Option<hft_app::RiskStateView>,
    history: Option<hft_app::FinancialHistory>,
    audit: Option<hft_app::ActivityAndAuditEvents>,
    offline_feed_demo: Option<hft_app::OfflineFeedDemoResult>,
    activity: Vec<ActivityItem>,
    view: View,
    market: Option<hft_app::GenerationSnapshot>,
    pending_event_refresh: bool,
    last_snapshot_generation: u64,
    risk_generation: Option<u64>,
    history_generation: Option<u64>,
    audit_generation: Option<u64>,
    /// Outstanding-read sentinels. Each holds the correlation id returned by
    /// the bridge when the request was accepted, plus the instant it was sent.
    /// A reply is applied only when its id matches the sentinel's id, so
    /// dropped/delayed/superseded replies are never misattributed. A reply for
    /// an id that no longer matches is stale and discarded. Self-heal: if a
    /// reply is dropped by a bounded queue, the sentinel is refreshed after
    /// `MIN_UI_REFRESH_INTERVAL_MS` and the read is re-issued with a fresh id
    /// — no request can be permanently lost.
    ///
    /// `emergency_awaiting` holds the id of the emergency request awaiting a
    /// matching `EmergencyLockEngaged` acknowledgement. The lock is never
    /// acknowledged optimistically: it is cleared only by that matching reply,
    /// never on an error path and never by a mismatched reply.
    awaiting_snapshot: Option<(u64, Instant)>,
    awaiting_risk: Option<(u64, Instant)>,
    awaiting_history: Option<(u64, Instant)>,
    /// (bridge request id, market generation at dispatch time, sent at).
    awaiting_audit: Option<(u64, u64, Instant)>,
    audit_dirty: bool,
    audit_export_path: String,
    audit_export_overwrite: bool,
    audit_export_result: Option<String>,
    audit_order_filter: String,
    ui_settings: UiSettingsState,
    active_budget: UiPressureBudget,
    setup_state: SetupChecklistState,
    experiment_dir: String,
    experiment_cache: ExperimentRegistryCache,
    news_path: String,
    news_cache: FinancialNewsCache,
    ai: AiExplanationState,
    qualification: Option<hft_app::QualificationStatusView>,
    qualification_awaiting: Option<(u64, Instant)>,
    qualification_error: Option<String>,
    qualification_retries: u32,
    ohlc_series: Option<OhlcSeries>,
    ohlc_in_flight: Option<(u64, u64, Instant)>,
    ohlc_generation: Option<u64>,
    emergency_awaiting: Option<(u64, Instant)>,
    /// Correlation sentinel for the explicit offline-feed-demo action,
    /// mirroring the other sentinels: a reply is stored only when its id
    /// matches. Unlike reads it is never auto-resent (the backend rejects
    /// a replayed demo sequence as duplicate/late), and unlike
    /// emergency it is cleared on a matching error reply or after
    /// `OFFLINE_DEMO_AWAIT_TIMEOUT`, so a manual retry stays possible.
    awaiting_offline_feed_demo: Option<(u64, Instant)>,
    /// Explicit authorized-unlock request awaiting the authoritative
    /// `EmergencyUnlocked` confirmation. The latch is never cleared locally.
    unlock_awaiting: Option<(u64, Instant)>,
    unlock_authorized: bool,
    unlock_reason: String,
    ro_key: String,
    ro_symbol: String,
    ro_price: String,
    ro_qty: String,
    ro_awaiting: Option<(u64, Instant)>,
    ro_result: Option<String>,
    session_awaiting: Option<(u64, Instant)>,
    session_result: Option<String>,
    order_filter: OrderFilter,
    selected_order: Option<u64>,
    /// (bridge request id, order id, sent at) for an in-flight cancellation.
    cancel_awaiting: Option<(u64, u64, Instant)>,
    cancel_result: Option<String>,
    demo_awaiting: Option<(u64, Instant)>,
    demo_result: Option<String>,
    data_dir: String,
    export_path: String,
    export_overwrite: bool,
    export_result: Option<String>,
    strategy_form: StrategyForm,
    evaluation: EvaluationHandle,
    evaluation_id: Option<u64>,
    evaluation_status: EvaluationStatus,
    strategy_history: Vec<EvaluationResult>,
    replay: ReplayPanel,
    error: Option<String>,
}

const UI_REFRESH_INTERVAL: Duration = Duration::from_millis(hft_app::MIN_UI_REFRESH_INTERVAL_MS);

/// Bound on awaiting an offline-feed-demo reply before the sentinel is
/// cleared for a manual retry. No auto-resend: the backend demo replays
/// sequence numbers 1..=4 on its stream, which a resend would only get
/// rejected as duplicate/late.
const OFFLINE_DEMO_AWAIT_TIMEOUT: Duration = Duration::from_millis(5_000);

/// Bound on awaiting a routine command reply. A bounded reply queue may drop a
/// reply; without this the session/reduce-only controls could stay disabled
/// forever. The sentinel is cleared for a manual retry; the authoritative
/// refresh loop still reconciles the displayed state.
const COMMAND_AWAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound on automatic qualification-reply retries before surfacing a controlled
/// error. Keeps a single qualification request in flight and bounded.
const MAX_QUALIFICATION_RETRIES: u32 = 2;

impl DemoApp {
    fn apply_reply(&mut self, reply: BridgeReply) {
        if !self.signed_in && !matches!(&reply, BridgeReply::OwnerEnrolled { .. } |
            BridgeReply::OwnerSignedIn { .. } | BridgeReply::OwnerSignedOut { .. } |
            BridgeReply::AuthExpired { .. } | BridgeReply::EmergencyAcknowledged { .. } |
            BridgeReply::EmergencyLockEngaged { .. } | BridgeReply::Error { .. }) {
            return;
        }
        match reply {
            BridgeReply::Replay { id, view } => {
                self.pending_event_refresh |= self.replay.accept(id, view);
            }
            BridgeReply::OwnerEnrolled { id } => {
                if self.auth_pending.is_some_and(|(pending, _)| pending == id) {
                    self.auth_pending = None;
                    self.owner_enrolled = true;
                    self.error = None;
                }
            }
            BridgeReply::OwnerSignedIn { id } => {
                if self.auth_pending.is_some_and(|(pending, _)| pending == id) {
                    self.auth_pending = None;
                    self.signed_in = true;
                    self.pending_event_refresh = true;
                    self.last_session_check = Instant::now();
                    self.error = None;
                }
            }
            BridgeReply::OwnerSignedOut { id } => {
                if self.auth_pending.is_some_and(|(pending, _)| pending == id) {
                    self.auth_pending = None;
                    self.clear_private_views();
                    self.error = None;
                }
            }
            BridgeReply::AuthExpired { id } => {
                if self.auth_pending.is_some_and(|(pending, _)| pending == id) {
                    self.auth_pending = None;
                    self.error = Some("Session expired. Sign in again.".into());
                } else if self.signed_in {
                    self.clear_private_views();
                    self.error = Some("Session expired. Sign in again.".into());
                }
            }
            BridgeReply::ActivityAcknowledged { .. } => {}
            BridgeReply::EmergencyAcknowledged { id, locked } => {
                if self.emergency_awaiting.is_some_and(|(pending, _)| pending == id) && locked {
                    self.emergency_awaiting = None;
                    self.shell.emergency_requested = false;
                    self.emergency_confirmed = true;
                    self.pending_event_refresh = self.signed_in;
                }
            }
            BridgeReply::GenerationSnapshot { id, bundle } => {
                if self.awaiting_snapshot.map_or(false, |(aid, _)| aid == id) {
                    self.awaiting_snapshot = None;
                    self.last_snapshot_generation = bundle.generation;
                    self.snapshot = Some(bundle.account.clone());
                    self.market = Some(bundle);
                    self.error = None;
                }
                // A reply whose id does not match the outstanding read is
                // stale (its request was superseded or already answered);
                // discard it so delayed/dropped replies are never misattributed.
            }
            BridgeReply::AccountSnapshot { id, snapshot } => {
                if self.awaiting_snapshot.map_or(false, |(aid, _)| aid == id) {
                    self.awaiting_snapshot = None;
                    self.snapshot = Some(snapshot);
                    self.error = None;
                }
            }
            BridgeReply::RiskState { id, risk } => {
                if self.awaiting_risk.map_or(false, |(aid, _)| aid == id) {
                    self.awaiting_risk = None;
                    self.risk_generation = self.market.as_ref().map(|b| b.generation);
                    self.risk = Some(risk);
                    self.error = None;
                }
            }
            BridgeReply::FinancialHistory { id, history } => {
                if self.awaiting_history.map_or(false, |(aid, _)| aid == id) {
                    self.awaiting_history = None;
                    self.history_generation = self.market.as_ref().map(|b| b.generation);
                    self.history = Some(history);
                    self.error = None;
                }
            }
            BridgeReply::ActivityAndAudit { id, events } => {
                if let Some((aid, dispatched_gen, _)) = self.awaiting_audit {
                    if aid == id {
                        self.awaiting_audit = None;
                        self.audit_generation = Some(dispatched_gen);
                        self.audit_dirty = false;
                        self.audit = Some(events);
                        self.error = None;
                    }
                }
            }
            BridgeReply::AiExplanation { id, explanation } => {
                self.ai.complete(id, Ok(explanation));
            }
            BridgeReply::AiExplanationFailed { id } => {
                self.ai.complete(
                    id,
                    Err("Explanation unavailable. Check the topic and facts, then retry."),
                );
            }
            BridgeReply::QualificationStatus { id, view } => {
                // Apply only when the correlation id matches the outstanding
                // qualification request; a stale/superseded reply is discarded,
                // never misattributed. Resets the retry budget on success.
                if self.qualification_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.qualification = Some(view);
                    self.qualification_awaiting = None;
                    self.qualification_retries = 0;
                    self.qualification_error = None;
                }
            }
            BridgeReply::OhlcSeries { id, series } => {
                if let Some((aid, gen, _)) = self.ohlc_in_flight {
                    if aid == id {
                        self.ohlc_in_flight = None;
                        self.ohlc_generation = Some(gen);
                        if series.available && !series.bars.is_empty() {
                            let mut converted = OhlcSeries::new(series.symbol);
                            for bar in series.bars {
                                converted.push(OhlcPoint {
                                    timestamp_ns: bar.bucket_start_ms.saturating_mul(1_000_000),
                                    open_paise: bar.open_paise,
                                    high_paise: bar.high_paise,
                                    low_paise: bar.low_paise,
                                    close_paise: bar.close_paise,
                                    volume_qty: bar.volume_qty,
                                });
                            }
                            self.ohlc_series = Some(converted);
                        } else {
                            self.ohlc_series = None;
                        }
                    }
                }
            }
            BridgeReply::OfflineFeedDemo { id, result } => {
                // Explicit user action result; store for display only when
                // its correlation id matches the outstanding demo request,
                // like every other reply. A mismatched (stale/superseded)
                // reply is discarded, never misattributed. No orders.
                if self
                    .awaiting_offline_feed_demo
                    .map_or(false, |(aid, _)| aid == id)
                {
                    self.awaiting_offline_feed_demo = None;
                    self.offline_feed_demo = Some(result);
                    self.error = None;
                }
            }
            BridgeReply::EmergencyLockEngaged { id, .. } => {
                // The emergency lock is acknowledged ONLY by a reply whose id
                // matches the outstanding emergency request. Any other id (a
                // dropped-then-re-sent request, or an unrelated reply) is
                // discarded: the lock is never acknowledged optimistically,
                // never cleared on an error path, and never cleared by a
                // mismatched reply.
                if self.emergency_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.emergency_awaiting = None;
                    self.shell.emergency_requested = false;
                    self.pending_event_refresh = true;
                    self.error = None;
                }
            }
            BridgeReply::EmergencyUnlocked { id, snapshot } => {
                // Authoritative unlock confirmation: only a matching reply may
                // clear the local emergency presentation. Never optimistic.
                if self.unlock_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.unlock_awaiting = None;
                    self.shell.emergency_requested = false;
                    self.emergency_awaiting = None;
                    // The backend confirmed the latch is clear; do not keep
                    // showing "Emergency lock engaged".
                    self.emergency_confirmed = false;
                    self.snapshot = Some(snapshot);
                    self.unlock_authorized = false;
                    self.unlock_reason.clear();
                    self.pending_event_refresh = true;
                    self.error = None;
                }
            }
            BridgeReply::ReduceOnlyExitSubmitted { id, order_id, snapshot } => {
                if self.ro_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.ro_awaiting = None;
                    self.snapshot = Some(snapshot);
                    self.ro_result = Some(format!("Reduce-only exit accepted: order {order_id}"));
                    self.pending_event_refresh = true;
                    self.error = None;
                }
            }
            BridgeReply::SessionChanged { id, label, snapshot } => {
                if self.session_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.session_awaiting = None;
                    self.snapshot = Some(snapshot);
                    self.session_result = Some(label);
                    self.pending_event_refresh = true;
                    self.error = None;
                }
            }
            BridgeReply::OrderCanceled { id, order_id, snapshot } => {
                if self.cancel_awaiting.map_or(false, |(aid, _, _)| aid == id) {
                    self.cancel_awaiting = None;
                    self.snapshot = Some(snapshot);
                    self.cancel_result =
                        Some(format!("Order {order_id} canceled by the backend."));
                    self.pending_event_refresh = true;
                    self.error = None;
                }
            }
            BridgeReply::DemoCompleted { id, message } => {
                if self.demo_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.demo_awaiting = None;
                    self.demo_result = Some(message);
                    self.pending_event_refresh = true;
                    self.error = None;
                }
            }
            BridgeReply::Event(event) => {
                self.pending_event_refresh = true;
                self.audit_dirty = true;
                self.activity.push(ActivityItem {
                    timestamp_label: event.timestamp_ms.to_string(),
                    title: event.title,
                    detail: event.detail,
                    kind: StatusKind::Info,
                });
                self.trim_activity();
                if event.kind == ControlEventKind::EmergencyLockEngaged && event.critical {
                    // Critical emergency event published immediately. The lock
                    // is confirmed only by the matching EmergencyLockEngaged
                    // reply above; the event alone never clears
                    // emergency_awaiting.
                }
            }
            BridgeReply::Error { id, message } => {
                if self.replay.fail(id, &message) {
                    return;
                }
                if self.auth_pending.is_some_and(|(pending, _)| pending == id) {
                    self.auth_pending = None;
                    self.error = Some(message);
                    return;
                }
                if !self.signed_in && !self.emergency_awaiting.is_some_and(|(pending, _)| pending == id) {
                    return;
                }
                self.error = Some(message.clone());
                self.pending_event_refresh = true;
                // Never clear a read/emergency awaiting sentinel on an
                // error path: reads retry on the interval and emergency
                // keeps its outstanding id awaiting a matching
                // acknowledgement. The offline-feed-demo sentinel is the
                // one exception: a matching error means that explicit
                // action finished (rejected), so clear it to allow a
                // manual retry. Safety fields are never flipped to safe;
                // last coherent views are retained.
                if self
                    .awaiting_offline_feed_demo
                    .map_or(false, |(aid, _)| aid == id)
                {
                    self.awaiting_offline_feed_demo = None;
                }
                // A rejected unlock is finished: allow correction and retry.
                // The latch itself stays exactly as the backend reports it.
                if self.unlock_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.unlock_awaiting = None;
                }
                if self.ro_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.ro_awaiting = None;
                    self.ro_result = Some(format!("Reduce-only exit rejected: {message}"));
                }
                if self.session_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.session_awaiting = None;
                    self.session_result = Some(format!("Command rejected: {message}"));
                }
                if self.qualification_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.qualification_awaiting = None;
                    self.qualification_error = Some(message.clone());
                    self.qualification_retries = 0;
                }
                if let Some((aid, order_id, _)) = self.cancel_awaiting {
                    if aid == id {
                        self.cancel_awaiting = None;
                        self.cancel_result =
                            Some(format!("Cancellation of order {order_id} failed: {message}"));
                    }
                }
                if self.awaiting_audit.map_or(false, |(aid, _, _)| aid == id) {
                    self.awaiting_audit = None;
                    self.audit_dirty = true;
                }
                if self.demo_awaiting.map_or(false, |(aid, _)| aid == id) {
                    self.demo_awaiting = None;
                    self.demo_result = Some(format!("Demo scenario failed: {message}"));
                }
                if self.ohlc_in_flight.map_or(false, |(aid, _, _)| aid == id) {
                    self.ohlc_in_flight = None;
                }
            }
        }
    }

    fn trim_activity(&mut self) {
        let cap = UiPressureBudget::for_settings(&self.ui_settings).max_activity_items;
        if self.activity.len() > cap {
            let drop = self.activity.len() - cap;
            self.activity.drain(0..drop);
        }
    }

    fn trim_strategy_history(&mut self) {
        let cap = UiPressureBudget::for_settings(&self.ui_settings).max_strategy_history;
        if self.strategy_history.len() > cap {
            let drop = self.strategy_history.len() - cap;
            self.strategy_history.drain(0..drop);
        }
    }

    fn refresh(&mut self) {
        let (session, replies) = self.bridge.drain_replies();
        self.observe_workstation_session(session);
        for reply in replies {
            self.apply_reply(reply);
        }
        self.ai.expire(Instant::now(), COMMAND_AWAIT_TIMEOUT);
        if self
            .ohlc_in_flight
            .is_some_and(|(_, _, sent_at)| sent_at.elapsed() >= COMMAND_AWAIT_TIMEOUT)
        {
            self.ohlc_in_flight = None;
        }
        // Strategy evaluation replies (separate worker; no trading authority).
        for reply in self.evaluation.poll() {
            if self.evaluation_id == Some(reply.id) {
                if let EvaluationStatus::Completed(result) = &reply.status {
                    self.strategy_history.push(result.clone());
                    self.trim_strategy_history();
                }
                self.evaluation_status = reply.status;
                if !matches!(self.evaluation_status, EvaluationStatus::Running) {
                    self.evaluation_id = None;
                }
            }
        }

        let now = Instant::now();

        // 2. Emergency has priority: checked before routine reads so a confirmed
        //    user lock request is issued first, never queued behind snapshot/risk.
        //    While awaiting acknowledgement the request is re-sent at the refresh
        //    cadence; it is never dropped silently and never optimistically cleared.
        let emergency_due = match self.emergency_awaiting {
            None => self.shell.emergency_requested,
            Some((_, sent_at)) => self.shell.emergency_requested
                && sent_at.elapsed() >= UI_REFRESH_INTERVAL,
        };
        if emergency_due {
            if let Some(id) = self.bridge.send_request(BridgeRequest::EngageEmergencyLock) {
                self.emergency_awaiting = Some((id, now));
            }
            // If the channel is full the request is dropped and
            // emergency_awaiting keeps its prior id (or None), so the request
            // is retried on the next frame. Never blocks.
        }

        if !self.signed_in {
            if self.auth_pending.is_some_and(|(_, sent)| sent.elapsed() >= COMMAND_AWAIT_TIMEOUT) {
                self.auth_pending = None;
                self.error = Some("Authentication response unavailable. Retry.".into());
            }
            return;
        }
        self.replay.poll(&mut self.bridge, now, COMMAND_AWAIT_TIMEOUT);

        // 2b. Offline-feed-demo await timeout: clear the sentinel for a
        // manual retry without auto-resending (a resend replays backend
        // sequence numbers and is rejected as duplicate/late). The demo
        // result event also drives a snapshot refresh below, so the
        // generation snapshot picks up the demo book analytics.
        if let Some((_, sent_at)) = self.awaiting_offline_feed_demo {
            if sent_at.elapsed() >= OFFLINE_DEMO_AWAIT_TIMEOUT {
                self.awaiting_offline_feed_demo = None;
            }
        }

        // 2c. Routine command await timeout: a dropped bounded reply must not
        // disable the controls forever. Clear for a manual retry; a late reply
        // no longer matches and is discarded, and the refresh loop reconciles.
        for (sentinel, result) in [
            (&mut self.session_awaiting, &mut self.session_result),
            (&mut self.ro_awaiting, &mut self.ro_result),
            (&mut self.demo_awaiting, &mut self.demo_result),
        ] {
            if let Some((_, sent_at)) = *sentinel {
                if sent_at.elapsed() >= COMMAND_AWAIT_TIMEOUT {
                    *sentinel = None;
                    *result = Some(
                        "No response from the service; re-reading the authoritative state."
                            .to_string(),
                    );
                    // The command outcome is unknown: force the re-read.
                    self.pending_event_refresh = true;
                }
            }
        }
        if let Some((_, order_id, sent_at)) = self.cancel_awaiting {
            if sent_at.elapsed() >= COMMAND_AWAIT_TIMEOUT {
                self.cancel_awaiting = None;
                // The outcome is unknown: force an authoritative re-read rather
                // than promising a refresh that no generation change triggers.
                self.pending_event_refresh = true;
                self.cancel_result = Some(format!(
                    "No response for the cancellation of order {order_id}; re-reading the authoritative state."
                ));
            }
        }

        // Audit read timeout: clear the sentinel so the read can be retried.
        if let Some((_, _, sent_at)) = self.awaiting_audit {
            if sent_at.elapsed() >= COMMAND_AWAIT_TIMEOUT {
                self.awaiting_audit = None;
                self.audit_dirty = true;
                self.pending_event_refresh = true;
            }
        }

        // Qualification read timeout: bounded automatic retry, then a controlled
        // error. Only one request is in flight; a late reply no longer matches
        // the sent id and is discarded.
        if matches!(self.view, View::Qualification) {
            if let Some((_, sent_at)) = self.qualification_awaiting {
                if sent_at.elapsed() >= COMMAND_AWAIT_TIMEOUT {
                    if self.qualification_retries < MAX_QUALIFICATION_RETRIES {
                        if let Some(id) = self.bridge.send_request(BridgeRequest::ReadQualificationStatus) {
                            self.qualification_awaiting = Some((id, Instant::now()));
                            self.qualification_retries += 1;
                        }
                    } else {
                        self.qualification_awaiting = None;
                        self.qualification_error = Some("Qualification status did not respond after retries.".to_string());
                        self.qualification_retries = MAX_QUALIFICATION_RETRIES;
                    }
                }
            }
        }

        // Any authoritative mutation (or a command whose outcome is unknown)
        // invalidates the cached order history. Re-read it instead of showing
        // a pre-command state as current.
        if self.pending_event_refresh {
            self.history_generation = None;
        }

        // 3. Snapshot: heartbeat/generation change/critical event/first load.
        // Re-send after UI_REFRESH_INTERVAL if a previous request was dropped.
        let snapshot_stale = self.market.is_none()
            || self
                .market
                .as_ref()
                .map_or(false, |b| b.generation != self.last_snapshot_generation)
            || self.pending_event_refresh
            || self.market_deadline_passed();
        let snapshot_due = match self.awaiting_snapshot {
            None => snapshot_stale,
            Some((_, sent_at)) => sent_at.elapsed() >= UI_REFRESH_INTERVAL,
        };
        if snapshot_due {
            if let Some(id) = self.bridge.send_request(BridgeRequest::ReadGenerationSnapshot) {
                self.awaiting_snapshot = Some((id, now));
                self.pending_event_refresh = false;
            }
        }

        // 4. Generation-gated risk read: only when the account generation
        // advanced past the cached risk view. Self-heals on interval if a
        // reply was dropped.
        let risk_stale = self
            .market
            .as_ref()
            .map_or(false, |b| self.risk_generation != Some(b.generation));
        let risk_due = match self.awaiting_risk {
            None => risk_stale,
            Some((_, sent_at)) => sent_at.elapsed() >= UI_REFRESH_INTERVAL,
        };
        if risk_due {
            if let Some(id) = self.bridge.send_request(BridgeRequest::ReadRiskState) {
                self.awaiting_risk = Some((id, now));
            }
        }

        // 5. Lazy bounded history: only while Orders or Returns is active and
        // only when the generation advanced past the cached history. Self-heals
        // on interval if a reply was dropped. Entering/leaving other
        // destinations never triggers a history read; the cache is reused.
        let history_stale = matches!(self.view, View::Primary(1) | View::Primary(2))
            && self
                .market
                .as_ref()
                .map_or(false, |b| self.history_generation != Some(b.generation));
        let history_due = match self.awaiting_history {
            None => history_stale,
            Some((_, sent_at)) => sent_at.elapsed() >= UI_REFRESH_INTERVAL,
        };
        if history_due {
            if let Some(id) = self.bridge.send_request(BridgeRequest::ReadFinancialHistory {
                limit: history_request_limit(&self.ui_settings),
            }) {
                self.awaiting_history = Some((id, now));
            }
        }

        // 6. Lazy bounded audit: only while Audit Records is active. Leaving
        //    the view clears the pending sentinel so stale replies never land.
        if !matches!(self.view, View::AuditRecords) {
            self.awaiting_audit = None;
        } else {
            let dispatched_gen = self.market.as_ref().map_or(0, |b| b.generation);
            let audit_stale = self.audit_dirty
                || self.audit.is_none()
                || self.market.as_ref().map_or(false, |b| self.audit_generation != Some(b.generation));
            let audit_due = match self.awaiting_audit {
                None => audit_stale,
                Some((_, _, sent_at)) => sent_at.elapsed() >= UI_REFRESH_INTERVAL,
            };
            if audit_due {
                let limit = UiPressureBudget::for_settings(&self.ui_settings)
                    .max_audit_display_rows
                    .min(hft_app::MAX_AUDIT_EVENTS_PER_READ);
                if let Some(id) = self
                    .bridge
                    .send_request(BridgeRequest::ReadActivityAndAuditEvents { limit })
                {
                    self.awaiting_audit = Some((id, dispatched_gen, now));
                }
            }
        }
    }

    fn observe_workstation_session(&mut self, session: session_lock::SessionSnapshot) {
        if session != self.workstation_session {
            self.workstation_session = session;
            self.clear_private_views();
        }
    }

    fn clear_private_views(&mut self) {
        self.signed_in = false;
        self.auth_pending = None;
        self.passphrase.zeroize();
        self.confirmation.zeroize();
        self.error = None;
        self.operator_activity_pending = false;
        self.snapshot = None;
        self.risk = None;
        self.history = None;
        self.audit = None;
        self.market = None;
        self.offline_feed_demo = None;
        self.activity.clear();
        self.awaiting_snapshot = None;
        self.awaiting_risk = None;
        self.awaiting_history = None;
        self.awaiting_audit = None;
        self.audit_dirty = false;
        self.audit_export_result = None;
        self.audit_order_filter.clear();
        self.experiment_cache = ExperimentRegistryCache::default();
        self.news_cache = FinancialNewsCache::default();
        self.ai.clear();
        self.ohlc_series = None;
        self.ohlc_in_flight = None;
        self.ohlc_generation = None;
        self.awaiting_offline_feed_demo = None;
        self.unlock_awaiting = None;
        self.ro_awaiting = None;
        self.session_awaiting = None;
        self.cancel_awaiting = None;
        self.demo_awaiting = None;
        self.unlock_reason.clear();
        self.unlock_authorized = false;
        self.unlock_password.zeroize();
        self.ro_key.clear();
        self.ro_symbol.clear();
        self.ro_price.clear();
        self.ro_qty.clear();
        self.ro_result = None;
        self.session_result = None;
        self.cancel_result = None;
        self.demo_result = None;
        self.export_result = None;
        self.strategy_history.clear();
        self.strategy_form = StrategyForm::default();
        self.replay = ReplayPanel::default();
        self.evaluation.cancel();
        self.evaluation_id = None;
        self.evaluation_status = EvaluationStatus::Idle;
        self.risk_generation = None;
        self.history_generation = None;
        self.audit_generation = None;
        self.qualification = None;
        self.qualification_awaiting = None;
        self.qualification_error = None;
        self.qualification_retries = 0;
        self.last_snapshot_generation = 0;
        self.order_filter = OrderFilter::All;
        self.selected_order = None;
        self.view = View::Primary(0);
        self.shell.selected_screen = 0;
        self.pending_event_refresh = false;
    }

    fn render_sign_in(&mut self, ui: &mut egui::Ui, tokens: &DesignTokens) {
        ui.vertical_centered(|ui| {
            ui.add_space(60.0);
            ui.heading(egui::RichText::new("Tide").size(32.0).color(tokens.on_surface));
            ui.add_space(16.0);
            ui.label(egui::RichText::new(if self.owner_enrolled { "Sign in" } else { "Create local owner profile" }).size(24.0));
            ui.add_space(16.0);
            let session = self.workstation_session;
            if !session.permits_operator() {
                let message = if session.monitor_failed() {
                    "Workstation lock monitoring is unavailable. Restart Tide to sign in."
                } else {
                    "Workstation locked. Unlock Windows before signing in."
                };
                ui.label(egui::RichText::new(message).color(tokens.error));
            } else {
                ui.label("Owner passphrase");
                let field = ui.add_sized(
                    [320.0, 36.0],
                    egui::TextEdit::singleline(&mut *self.passphrase)
                        .password(true)
                        .char_limit(hft_app::auth::MAX_PASSWORD_BYTES),
                );
                clear_private_text_undo(&field);
                if !self.owner_enrolled {
                    ui.label("Confirm passphrase");
                    let field = ui.add_sized(
                        [320.0, 36.0],
                        egui::TextEdit::singleline(&mut *self.confirmation)
                            .password(true)
                            .char_limit(hft_app::auth::MAX_PASSWORD_BYTES),
                    );
                    clear_private_text_undo(&field);
                    ui.label("Use a unique passphrase between 15 and 1024 bytes.");
                }
                let ready = self.auth_pending.is_none()
                    && !self.passphrase.is_empty()
                    && self.passphrase.len() <= hft_app::auth::MAX_PASSWORD_BYTES
                    && (self.owner_enrolled
                        || (!self.confirmation.is_empty()
                            && self.confirmation.len() <= hft_app::auth::MAX_PASSWORD_BYTES));
                let action = if self.owner_enrolled { "Sign in" } else { "Create profile" };
                let clicked = ui.add_enabled(ready, egui::Button::new(action)).clicked();
                let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if clicked || (ready && enter) {
                    let password = Passphrase::new(std::mem::take(&mut *self.passphrase));
                    let request = if self.owner_enrolled {
                        BridgeRequest::SignIn(password)
                    } else {
                        BridgeRequest::EnrollOwner {
                            password,
                            confirmation: Passphrase::new(std::mem::take(&mut *self.confirmation)),
                        }
                    };
                    if let Some(id) = self.bridge.send_request(request) {
                        self.auth_pending = Some((id, Instant::now()));
                        self.error = None;
                    } else {
                        self.error = Some("Service busy. Retry.".into());
                    }
                }
                if self.auth_pending.is_some() {
                    ui.spinner();
                }
            }
            if let Some(error) = &self.error { ui.label(egui::RichText::new(error).color(tokens.error)); }
            ui.add_space(30.0);
            if ui.button(egui::RichText::new("Emergency stop").color(tokens.error)).clicked() {
                self.emergency_confirmed = false;
                self.shell.emergency_requested = true;
            }
            if self.emergency_confirmed { ui.label("Emergency lock engaged"); }
            else if self.shell.emergency_requested { ui.label("Awaiting durable emergency acknowledgement"); }
        });
    }

    fn market_deadline_passed(&self) -> bool {
        self.market.as_ref().and_then(|market| market.freshness_deadline_ms)
            .is_some_and(|deadline| self.replay.market_now_ms().unwrap_or_else(hft_app::current_timestamp_ms) > deadline)
    }

    fn sync_pressure_budget(&mut self) {
        let budget = UiPressureBudget::for_settings(&self.ui_settings);
        if self.active_budget == budget {
            return;
        }
        trim_recent(&mut self.activity, budget.max_activity_items);
        trim_recent(&mut self.strategy_history, budget.max_strategy_history);
        if let Some(history) = self.history.as_mut() {
            trim_recent(&mut history.entries, budget.max_history_display_rows);
        }
        if let Some(audit) = self.audit.as_mut() {
            trim_recent(&mut audit.audit_events, budget.max_audit_display_rows);
        }
        self.history_generation = None;
        self.awaiting_history = None;
        self.audit_generation = None;
        self.awaiting_audit = None;
        self.active_budget = budget;
    }
}

impl DemoApp {
    fn with_bridge(bridge: GuiBridge, data_dir: String) -> Self {
        // Views start absent ("Service starting"); the first refresh issues
        // bootstrap reads nonblocking. Safety is never acknowledged before a
        // coherent snapshot arrives.
        let owner_enrolled = bridge.owner_enrolled();
        let workstation_session = bridge.workstation_session();
        let ui_settings = UiSettingsState::default();
        let active_budget = UiPressureBudget::for_settings(&ui_settings);
        Self {
            mode: ThemeMode::Dark,
            last_applied_style: None,
            shell: ShellState::default(),
            bridge,
            owner_enrolled,
            workstation_session,
            signed_in: false,
            auth_pending: None,
            passphrase: Zeroizing::new(String::new()),
            confirmation: Zeroizing::new(String::new()),
            unlock_password: Zeroizing::new(String::new()),
            last_session_check: Instant::now(),
            operator_activity_pending: false,
            emergency_confirmed: false,
            snapshot: None,
            expired_snapshot: None,
            risk: None,
            history: None,
            audit: None,
            offline_feed_demo: None,
            activity: Vec::new(),
            view: View::Primary(0),
            market: None,
            pending_event_refresh: false,
            last_snapshot_generation: 0,
            risk_generation: None,
            history_generation: None,
            audit_generation: None,
            awaiting_snapshot: None,
            awaiting_risk: None,
            awaiting_history: None,
            awaiting_audit: None,
            audit_dirty: false,
            audit_export_path: format!("{}\\tide-audit.csv", data_dir),
            audit_export_overwrite: false,
            audit_export_result: None,
            audit_order_filter: String::new(),
            ui_settings,
            active_budget,
            setup_state: SetupChecklistState::default(),
            experiment_dir: format!("{}\\experiments", data_dir),
            experiment_cache: ExperimentRegistryCache::default(),
            news_path: format!("{}\\news\\records.jsonl", data_dir),
            news_cache: FinancialNewsCache::default(),
            ai: AiExplanationState::default(),
            qualification: None,
            qualification_awaiting: None,
            qualification_error: None,
            qualification_retries: 0,
            ohlc_series: None,
            ohlc_in_flight: None,
            ohlc_generation: None,
            emergency_awaiting: None,
            awaiting_offline_feed_demo: None,
            unlock_awaiting: None,
            unlock_authorized: false,
            unlock_reason: String::new(),
            ro_key: String::new(),
            ro_symbol: "RELIANCE".to_string(),
            ro_price: "250000".to_string(),
            ro_qty: "1".to_string(),
            ro_awaiting: None,
            ro_result: None,
            session_awaiting: None,
            session_result: None,
            order_filter: OrderFilter::All,
            selected_order: None,
            cancel_awaiting: None,
            cancel_result: None,
            demo_awaiting: None,
            demo_result: None,
            export_path: format!("{}\\tide-report.csv", data_dir),
            data_dir,
            export_overwrite: false,
            export_result: None,
            strategy_form: StrategyForm::default(),
            evaluation: EvaluationHandle::open(),
            evaluation_id: None,
            evaluation_status: EvaluationStatus::Idle,
            strategy_history: Vec::new(),
            replay: ReplayPanel::default(),
            error: None,
        }
    }
}

impl eframe::App for DemoApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.sync_pressure_budget();
        self.refresh();
        self.observe_workstation_session(self.bridge.workstation_session());
        ui.ctx().request_repaint_after(Duration::from_millis(
            hft_app::MIN_UI_REFRESH_INTERVAL_MS,
        ));
        self.mode = self.ui_settings.mode;
        let style_key = style_cache_key(self.mode, self.ui_settings.text_zoom);
        if style_needs_apply(self.last_applied_style, style_key) {
            let tokens = DesignTokens::for_mode(self.mode);
            tokens.apply_with_zoom(ui.ctx(), self.mode, self.ui_settings.text_zoom);
            self.last_applied_style = Some(style_key);
        }
        let tokens = DesignTokens::for_mode(self.mode);

        if !self.signed_in {
            self.render_sign_in(ui, tokens);
            return;
        }
        self.operator_activity_pending |= ui.ctx().input(|input| !input.events.is_empty());
        if self.last_session_check.elapsed() >= Duration::from_secs(2) {
            let request = if self.operator_activity_pending { BridgeRequest::OperatorActivity } else { BridgeRequest::VerifySession };
            if self.bridge.send_request(request).is_some() {
                self.last_session_check = Instant::now();
                self.operator_activity_pending = false;
            }
        }
        if ui.button("Sign out").clicked() {
            if let Some(id) = self.bridge.send_request(BridgeRequest::SignOut) {
                self.clear_private_views();
                self.auth_pending = Some((id, Instant::now()));
                return;
            }
            self.error = Some("Service busy. Retry sign-out.".into());
        }
        let ready = self.snapshot.is_some() && self.risk.is_some();
        let market_expired = self.market_deadline_passed();
        let service_status = if let Some(message) = &self.error {
            (StatusKind::Error, message.clone())
        } else if self.emergency_awaiting.is_some() {
            (StatusKind::Error, "Emergency stop pending acknowledgement".to_string())
        } else if ready {
            (StatusKind::Ok, "Service connected".to_string())
        } else {
            (StatusKind::Info, "Service starting".to_string())
        };

        let prev_selected = self.shell.selected_screen;
        let top_freshness = self.market.as_ref().map(|b| b.data_freshness);
        let top_locked = self.emergency_confirmed
            || self.risk.as_ref().is_some_and(|r| r.emergency_lock)
            || self.snapshot.as_ref().is_some_and(|s| s.emergency_lock);
        let top_lock_pending = self.emergency_awaiting.is_some() || self.shell.emergency_requested;
        let top_lock_unknown = self.risk.is_none() || self.snapshot.is_none();
        let emergency_requested = self.shell.emergency_requested || self.emergency_awaiting.is_some();

        application_shell(
            ui,
            tokens,
            &mut self.shell,
            |ui| {
                let (lock_kind, lock_label) = if top_locked {
                    (StatusKind::Error, "Locked")
                } else if top_lock_pending {
                    (StatusKind::Warning, "Lock pending")
                } else if top_lock_unknown {
                    (StatusKind::Unknown, "Lock unknown")
                } else {
                    (StatusKind::Ok, "Unlocked")
                };
                status_indicator(ui, tokens, lock_kind, lock_label);
                let (fresh_kind, fresh_label) = match top_freshness {
                    Some(hft_app::DataFreshness::Fresh) if !market_expired => (StatusKind::Ok, "Fresh"),
                    Some(hft_app::DataFreshness::Stale) => (StatusKind::Warning, "Stale"),
                    Some(hft_app::DataFreshness::Fresh) => (StatusKind::Warning, "Stale"),
                    Some(hft_app::DataFreshness::Unknown) | None => (StatusKind::Unknown, "Unknown"),
                };
                status_indicator(ui, tokens, fresh_kind, fresh_label);
                status_indicator(ui, tokens, service_status.0, &service_status.1);
            },
            |ui| {
                if !ready {
                    empty_state(
                        ui,
                        tokens,
                        "Service starting",
                        "Connecting to the control service...",
                    );
                    return;
                }
                let snapshot_ref = self.snapshot.as_ref().unwrap();
                let market = self.market.as_ref().filter(|_| !market_expired);
                let snapshot: std::borrow::Cow<hft_app::AccountSnapshot> =
                    if market_expired && !snapshot_ref.positions.is_empty() {
                        let generation = self.market.as_ref().map_or(0, |b| b.generation);
                        let cached_generation = self.expired_snapshot.as_ref().map(|(gen, _)| *gen);
                        if cached_generation != Some(generation) {
                            let mut zeroed = snapshot_ref.clone();
                            zeroed.account_equity = None;
                            zeroed.market_value = None;
                            zeroed.unrealized_pnl = None;
                            zeroed.net_pnl = None;
                            zeroed.data_freshness = hft_app::DataFreshness::Stale;
                            self.expired_snapshot = Some((generation, zeroed));
                        }
                        match self.expired_snapshot.as_ref() {
                            Some((_, zeroed)) => std::borrow::Cow::Borrowed(zeroed),
                            None => unreachable!("expired snapshot cache was populated"),
                        }
                    } else {
                        self.expired_snapshot = None;
                        std::borrow::Cow::Borrowed(snapshot_ref)
                    };
                let risk = self.risk.as_ref().unwrap();

                let mut run_offline_demo = false;
                match &self.view {
                    View::FirstTimeSetup => {
                        let _ = render_first_time_setup_interactive(ui, tokens, &mut self.setup_state);
                    }
                    View::LiveTradingAuthorization => render_live_trading_authorization(ui, tokens),
                    View::EmergencyRecovery => {
                        render_emergency_recovery(ui, tokens, risk, Some(&snapshot), self.history.as_ref());
                        if risk.emergency_lock {
                            ui.add_space(8.0);
                            ui.checkbox(
                                &mut self.unlock_authorized,
                                "I am the authorized operator and exposure has been reconciled",
                            );
                            ui.horizontal(|ui| {
                                ui.label("Unlock reason:");
                                ui.add(egui::TextEdit::singleline(&mut self.unlock_reason).char_limit(512));
                            });
                            ui.label("Confirm owner passphrase");
                            let field = ui.add(egui::TextEdit::singleline(&mut *self.unlock_password)
                                .password(true)
                                .char_limit(hft_app::auth::MAX_PASSWORD_BYTES));
                            clear_private_text_undo(&field);
                            let can_request = self.unlock_authorized
                                && !self.unlock_password.is_empty()
                                && self.unlock_password.len() <= hft_app::auth::MAX_PASSWORD_BYTES
                                && !self.unlock_reason.trim().is_empty()
                                && self.unlock_awaiting.is_none();
                            if ui
                                .add_enabled(can_request, egui::Button::new("Request authorized unlock"))
                                .clicked()
                            {
                                if let Some(id) = self.bridge.send_request(BridgeRequest::UnlockEmergency {
                                    password: Passphrase::new(std::mem::take(&mut *self.unlock_password)),
                                    reason: self.unlock_reason.trim().to_string(),
                                }) {
                                    self.unlock_awaiting = Some((id, Instant::now()));
                                }
                            }
                            if self.unlock_awaiting.is_some() {
                                ui.label(
                                    egui::RichText::new(
                                        "Unlock request pending authoritative confirmation...",
                                    )
                                    .color(tokens.on_surface_variant),
                                );
                            }
                        }
                    }
                    View::AdvancedMode => render_advanced_mode(ui, tokens, risk, &snapshot, market, self.history.as_ref(), self.activity.len()),
                    View::Qualification => {
                        if self.qualification.is_none()
                            && self.qualification_awaiting.is_none()
                            && self.qualification_error.is_none()
                        {
                            if self.qualification_retries < MAX_QUALIFICATION_RETRIES {
                                if let Some(id) = self.bridge.send_request(BridgeRequest::ReadQualificationStatus) {
                                    self.qualification_awaiting = Some((id, Instant::now()));
                                }
                            } else {
                                self.qualification_error =
                                    Some("Qualification status did not respond after retries.".to_string());
                                self.qualification_retries = MAX_QUALIFICATION_RETRIES;
                            }
                        }
                        if let Some(err) = &self.qualification_error {
                            ui.label(egui::RichText::new(err).color(tokens.error));
                            if ui.button("Retry").clicked() {
                                self.qualification_error = None;
                                self.qualification_retries = 0;
                                self.qualification_awaiting = None;
                            }
                        }
                        render_qualification(ui, tokens, self.qualification.as_ref())
                    }
                    View::Primary(i) => match *i {
                        0 => {
                            if self.ohlc_in_flight.is_none() {
                                if let Some(m) = market {
                                    if self.ohlc_generation != Some(m.market_generation) {
                                        if let Some((_, symbol)) = m.mark_bindings.first() {
                                            if let Some(id) = self.bridge.send_request(
                                                BridgeRequest::ReadOhlcSeries {
                                                    symbol: symbol.clone(),
                                                },
                                            ) {
                                                self.ohlc_in_flight = Some((
                                                    id,
                                                    m.market_generation,
                                                    Instant::now(),
                                                ));
                                            }
                                        } else {
                                            self.ohlc_series = None;
                                            self.ohlc_generation = Some(m.market_generation);
                                        }
                                    }
                                }
                            }
                            run_offline_demo = render_home(
                                ui,
                                tokens,
                                &snapshot,
                                Some(risk),
                                market,
                                self.ohlc_series.as_ref(),
                                self.offline_feed_demo.as_ref(),
                                self.awaiting_offline_feed_demo.is_some()
                                    || emergency_requested,
                                &self.activity,
                            );
                            ui.add_space(8.0);
                            self.replay.render(ui, &mut self.bridge);
                            ui.horizontal(|ui| {
                                let enabled = self.session_awaiting.is_none() && self.replay.market_now_ms().is_none();
                                for (label, request) in [
                                    ("Start paper session", BridgeRequest::StartSimulation),
                                    ("Pause", BridgeRequest::PauseSimulation),
                                    ("Resume", BridgeRequest::ResumeSimulation),
                                    ("Stop", BridgeRequest::StopSimulation),
                                ] {
                                    if ui
                                        .add_enabled(enabled, egui::Button::new(label))
                                        .clicked()
                                    {
                                        if let Some(id) = self.bridge.send_request(request) {
                                            self.session_awaiting =
                                                Some((id, Instant::now()));
                                        }
                                    }
                                }
                            });
                            if let Some(result) = &self.session_result {
                                ui.label(
                                    egui::RichText::new(result)
                                        .color(tokens.on_surface_variant),
                                );
                            }
                            if ui
                                .add_enabled(
                                    self.demo_awaiting.is_none(),
                                    egui::Button::new("Run demo scenario"),
                                )
                                .clicked()
                            {
                                if let Some(id) =
                                    self.bridge.send_request(BridgeRequest::RunDemoScenario)
                                {
                                    self.demo_awaiting = Some((id, Instant::now()));
                                }
                            }
                            if let Some(result) = &self.demo_result {
                                ui.label(
                                    egui::RichText::new(result)
                                        .color(tokens.on_surface_variant),
                                );
                            }
                        }
                        1 => {
                            if let Some(order_id) = render_orders(
                                ui,
                                tokens,
                                self.history.as_ref(),
                                &snapshot,
                                market,
                                &mut self.order_filter,
                                &mut self.selected_order,
                                self.cancel_awaiting.is_some(),
                                self.cancel_result.as_deref(),
                            ) {
                                if self.cancel_awaiting.is_none() {
                                    if let Some(id) = self
                                        .bridge
                                        .send_request(BridgeRequest::CancelOrder { order_id })
                                    {
                                        self.cancel_awaiting =
                                            Some((id, order_id, Instant::now()));
                                    }
                                }
                            }
                        }
                        2 => {
                            render_returns(ui, tokens, &snapshot, self.history.as_ref());
                            ui.add_space(8.0);
                            ui.heading(egui::RichText::new("Export").color(tokens.on_surface));
                            ui.horizontal(|ui| {
                                ui.label("File:");
                                ui.text_edit_singleline(&mut self.export_path);
                            });
                            ui.checkbox(
                                &mut self.export_overwrite,
                                "Allow overwrite if the file already exists",
                            );
                            if ui.button("Export orders as CSV").clicked() {
                                self.export_result = Some(export_financial_csv(
                                    self.history.as_ref(),
                                    self.export_path.trim(),
                                    self.export_overwrite,
                                ));
                            }
                            if let Some(result) = &self.export_result {
                                ui.label(egui::RichText::new(result).color(tokens.on_surface_variant));
                            }
                        }
                        3 => {
                            if let Some(action) = render_strategy(
                                ui,
                                tokens,
                                &mut self.strategy_form,
                                &self.evaluation_status,
                                &self.strategy_history,
                            ) {
                                match action {
                                    StrategyAction::Run(request) => {
                                        if self.evaluation_id.is_none() {
                                            if let Some(id) = self.evaluation.submit(request) {
                                                self.evaluation_id = Some(id);
                                                self.evaluation_status = EvaluationStatus::Running;
                                            }
                                        }
                                    }
                                    StrategyAction::Cancel => self.evaluation.cancel(),
                                }
                            }
                            let exp_cap = UiPressureBudget::for_settings(&self.ui_settings)
                                .max_audit_display_rows
                                .min(32);
                            if !self.experiment_cache.loaded {
                                self.experiment_cache.refresh(&self.experiment_dir, exp_cap);
                            }
                            render_experiment_registry_cached(ui, tokens, &self.experiment_cache);
                            if ui.button("Refresh experiments").clicked() {
                                self.experiment_cache.refresh(&self.experiment_dir, exp_cap);
                            }
                        }
                        4 => {
                            render_safety(ui, tokens, risk);
                            ui.add_space(8.0);
                            ui.heading(
                                egui::RichText::new("Reduce-only exit").color(tokens.on_surface),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Sends a SELL bounded by confirmed inventory through the ControlService. This is not an ordinary order path.",
                                )
                                .color(tokens.on_surface_variant),
                            );
                            egui::Grid::new("reduce_only_form")
                                .num_columns(2)
                                .show(ui, |ui| {
                                    ui.label("Idempotency key");
                                    ui.text_edit_singleline(&mut self.ro_key);
                                    ui.end_row();
                                    ui.label("Instrument");
                                    ui.text_edit_singleline(&mut self.ro_symbol);
                                    ui.end_row();
                                    ui.label("Limit price (paise)");
                                    ui.text_edit_singleline(&mut self.ro_price);
                                    ui.end_row();
                                    ui.label("Quantity (shares)");
                                    ui.text_edit_singleline(&mut self.ro_qty);
                                    ui.end_row();
                                });
                            let can_send = self.ro_awaiting.is_none()
                                && !self.ro_key.trim().is_empty()
                                && !self.ro_symbol.trim().is_empty();
                            if ui
                                .add_enabled(can_send, egui::Button::new("Submit reduce-only exit"))
                                .clicked()
                            {
                                match (
                                    self.ro_price.trim().parse::<i64>(),
                                    self.ro_qty.trim().parse::<i64>(),
                                ) {
                                    (Ok(price), Ok(qty)) if price > 0 && qty > 0 => {
                                        if let Some(id) = self.bridge.send_request(
                                            BridgeRequest::SubmitReduceOnlyExit {
                                                idempotency_key: self.ro_key.trim().to_string(),
                                                symbol: self.ro_symbol.trim().to_string(),
                                                price,
                                                qty,
                                            },
                                        ) {
                                            self.ro_awaiting = Some((id, Instant::now()));
                                        }
                                    }
                                    _ => {
                                        self.ro_result = Some(
                                            "Price and quantity must be positive whole numbers."
                                                .to_string(),
                                        );
                                    }
                                }
                            }
                            if self.ro_awaiting.is_some() {
                                ui.label(
                                    egui::RichText::new("Awaiting authoritative result...")
                                        .color(tokens.on_surface_variant),
                                );
                            }
                            if let Some(result) = &self.ro_result {
                                ui.label(egui::RichText::new(result).color(tokens.on_surface));
                            }
                        }
                        5 => {
                            render_connections(
                                ui,
                                tokens,
                                &snapshot,
                                market,
                                &self.data_dir,
                                risk,
                            );
                            ui.add_space(8.0);
                            render_settings_controls(ui, tokens, &mut self.ui_settings);
                            let budget = UiPressureBudget::for_settings(&self.ui_settings);
                            ui.label(
                                egui::RichText::new(format!(
                                    "Active UI pressure budget: activity={}, strategy_history={}, audit_rows={}, history_rows={}",
                                    budget.max_activity_items,
                                    budget.max_strategy_history,
                                    budget.max_audit_display_rows,
                                    budget.max_history_display_rows
                                ))
                                .color(tokens.on_surface_variant),
                            );
                        }
                        _ => {}
                    },
                    View::MarketDepth => render_market_depth(ui, tokens, market),
                    View::AuditRecords => {
                        let audit_cap = UiPressureBudget::for_settings(&self.ui_settings).max_audit_display_rows;
                        render_audit_records_filtered(
                            ui,
                            tokens,
                            self.audit.as_ref(),
                            &mut self.audit_order_filter,
                            audit_cap,
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Refresh audit").clicked() {
                                self.audit_dirty = true;
                                self.awaiting_audit = None;
                            }
                            if let Some(audit_gen) = self.audit_generation {
                                ui.label(
                                    egui::RichText::new(format!("Displayed audit generation: {audit_gen}"))
                                        .color(tokens.on_surface_variant),
                                );
                            }
                        });
                        ui.add_space(6.0);
                        ui.heading(egui::RichText::new("Export Audit CSV (redacted)").color(tokens.on_surface));
                        ui.horizontal(|ui| {
                            ui.label("File:");
                            ui.text_edit_singleline(&mut self.audit_export_path);
                        });
                        ui.checkbox(
                            &mut self.audit_export_overwrite,
                            "Allow overwrite if the audit CSV already exists",
                        );
                        if ui.button("Export audit records as CSV").clicked() {
                            self.audit_export_result = Some(export_audit_csv(
                                self.audit.as_ref(),
                                self.audit_export_path.trim(),
                                self.audit_export_overwrite,
                                UiPressureBudget::for_settings(&self.ui_settings).max_audit_display_rows,
                            ));
                        }
                        if let Some(result) = &self.audit_export_result {
                            ui.label(egui::RichText::new(result).color(tokens.on_surface_variant));
                        }
                    }
                    View::FinancialNews => {
                        let news_cap = UiPressureBudget::for_settings(&self.ui_settings).max_audit_display_rows;
                        if !self.news_cache.loaded {
                            self.news_cache.refresh(&self.news_path, news_cap);
                        }
                        render_financial_news(ui, tokens, &self.news_cache);
                        ui.add_space(6.0);
                        if ui.button("Refresh news").clicked() {
                            self.news_cache.refresh(&self.news_path, news_cap);
                        }
                    }
                    View::AiExplanation => {
                        ui.heading(egui::RichText::new("AI Explanation (read-only, SIMULATION_ONLY, PROVIDERS_OFF)").color(tokens.on_surface));
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new("Enter a topic and optional facts (JSON) to request a deterministic explanation. Output never authorizes live trading and never mutates OMS or risk state.").color(tokens.on_surface_variant));
                        ui.add_space(8.0);
                        ui.label("Topic:");
                        let topic = ui.add(egui::TextEdit::singleline(&mut self.ai.topic)
                            .char_limit(hft_app::ai_provider::MAX_TOPIC_BYTES));
                        clear_private_text_undo(&topic);
                        ui.add_space(6.0);
                        use hft_app::ai_provider::GroundedValue;
                        ui.add_space(8.0);
                        ui.label("Snapshot-grounded presets (read-only):");
                        ui.add_enabled_ui(!self.ai.is_pending(), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Account equity").clicked() {
                                    if let Some(snap) = &self.snapshot {
                                        self.ai.topic = "What is my current account equity?".into();
                                        self.ai.facts_json = serde_json::json!({
                                            "account_equity_paise": snap.account_equity.map(|money| GroundedValue::IntPaise(money.0)),
                                            "available_funds_paise": snap.available_funds.map(|money| GroundedValue::IntPaise(money.0)),
                                            "cash_balance_paise": snap.cash_balance.map(|money| GroundedValue::IntPaise(money.0)),
                                        }).to_string();
                                    }
                                }
                                if ui.button("Risk status").clicked() {
                                    if let Some(risk) = &self.risk {
                                        self.ai.topic = "What is my current risk status?".into();
                                        self.ai.facts_json = serde_json::json!({
                                            "risk_status": risk.risk_status,
                                            "max_daily_loss_paise": GroundedValue::IntPaise(risk.max_daily_loss.0),
                                            "max_position_exposure_paise": GroundedValue::IntPaise(risk.max_position_exposure.0),
                                            "available_funds_paise": risk.available_funds.map(|money| GroundedValue::IntPaise(money.0)),
                                        }).to_string();
                                    }
                                }
                                if ui.button("Daily PnL").clicked() {
                                    if let Some(risk) = &self.risk {
                                        self.ai.topic = "What is my daily PnL?".into();
                                        self.ai.facts_json = serde_json::json!({
                                            "daily_pnl_paise": risk.daily_pnl.map(|money| GroundedValue::IntPaise(money.0)),
                                        }).to_string();
                                    }
                                }
                            });
                        });
                        ui.label("Facts (optional JSON object). Use {\"IntPaise\":400} for ₹4.00.");
                        let facts = ui.add(egui::TextEdit::multiline(&mut self.ai.facts_json)
                            .char_limit(hft_app::ai_provider::MAX_EXPLANATION_BYTES));
                        clear_private_text_undo(&facts);
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!self.ai.is_pending(), egui::Button::new("Explain"))
                                .clicked()
                            {
                                if let Some(id) = self.bridge.send_request(BridgeRequest::Explain {
                                    topic: self.ai.topic.clone(),
                                    facts_json: self.ai.facts_json.clone(),
                                }) {
                                    self.ai.begin(id, Instant::now());
                                } else {
                                    self.ai.error = Some("Service busy. Retry.");
                                }
                            }
                            if ui.button("Clear").clicked() {
                                self.ai.clear();
                            }
                        });
                        if self.ai.is_pending() {
                            ui.label("Waiting for the offline explanation.");
                        }
                        if let Some(error) = self.ai.error {
                            ui.label(egui::RichText::new(error).color(tokens.error));
                        }
                        render_ai_explanation(ui, tokens, self.ai.explanation.as_ref());
                    }
                    View::ViewMatrix => render_view_matrix(ui, tokens),
                }
                if run_offline_demo && self.awaiting_offline_feed_demo.is_none() {
                    // Explicit user action only. On channel-full the request
                    // is dropped, no sentinel is set, and the button stays
                    // enabled for a manual retry. Never blocks.
                    if let Some(id) =
                        self.bridge.send_request(BridgeRequest::RunOfflineFeedDemo)
                    {
                        self.awaiting_offline_feed_demo = Some((id, Instant::now()));
                    }
                }
                if emergency_requested {
                    status_indicator(ui, tokens, StatusKind::Error, "Emergency stop requested");
                }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                    if ui.button("First-Time Setup").clicked() {
                        self.view = View::FirstTimeSetup;
                    }
                    if ui.button("Live Trading Auth").clicked() {
                        self.view = View::LiveTradingAuthorization;
                    }
                    if ui.button("Emergency Recovery").clicked() {
                        self.view = View::EmergencyRecovery;
                    }
                    if ui.button("Advanced Mode").clicked() {
                        self.view = View::AdvancedMode;
                    }
                    if ui.button("Qualification").clicked() {
                        self.view = View::Qualification;
                    }
                    if ui.button("Trading Desk").clicked() {
                        self.view = View::Primary(0);
                    }
                    if ui.button("Market Depth").clicked() {
                        self.view = View::MarketDepth;
                    }
                    if ui.button("Audit Records").clicked() {
                        self.view = View::AuditRecords;
                    }
                    if ui.button("Financial News").clicked() {
                        self.view = View::FinancialNews;
                    }
                    if ui.button("AI Explanation").clicked() {
                        self.view = View::AiExplanation;
                    }
                    if ui.button("View Matrix").clicked() {
                        self.view = View::ViewMatrix;
                    }
                });
                if let Some(message) = &self.error {
                    if error_state(ui, tokens, "Error", message, Some("Retry")) {
                        self.error = None;
                        self.awaiting_snapshot = None;
                        self.awaiting_risk = None;
                        self.awaiting_history = None;
                        self.awaiting_audit = None;
                        self.audit_dirty = true;
                        // emergency_awaiting is intentionally NOT cleared: the
                        // emergency lock keeps awaiting its matching
                        // acknowledgement and is never optimistically dropped.
                        self.pending_event_refresh = true;
                    }
                }
            },
        );
        if self.shell.selected_screen != prev_selected {
            self.view = View::Primary(self.shell.selected_screen);
        }
    }
}

/// Default location is per-user application data, so identity and durable
/// state do not depend on the directory the executable was launched from.
fn default_config_path() -> std::path::PathBuf {
    match std::env::var_os("APPDATA") {
        Some(appdata) => std::path::PathBuf::from(appdata)
            .join("Tide")
            .join("tide-desktop.json"),
        None => std::path::PathBuf::from("tide-desktop.json"),
    }
}

fn csv_field(value: &str) -> String {
    // Prefix formula-injection guard BEFORE RFC 4180 double-quote escaping
    // so e.g. `=foo,bar` becomes `"'=foo,bar"` rather than invalid `'"=foo,bar"`.
    let guarded = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_string()
    };
    if guarded.contains(',')
        || guarded.contains('"')
        || guarded.contains('\n')
        || guarded.contains('\r')
    {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

fn optional_paise(value: Option<core_types::Money>) -> String {
    value
        .map(|m| m.0.to_string())
        .unwrap_or_else(|| "Unavailable".to_string())
}

/// Write authoritative order data as a documented CSV. Integer paise only;
/// unavailable values are the literal `Unavailable`. Read-only with respect
/// to trading state, refuses silent overwrite, and verifies the row count by
/// reading the file back.
fn export_financial_csv(
    history: Option<&hft_app::FinancialHistory>,
    path: &str,
    overwrite: bool,
) -> String {
    let Some(history) = history else {
        return "Export unavailable: no financial history is loaded yet.".to_string();
    };
    if path.is_empty() {
        return "Export unavailable: choose a destination file.".to_string();
    }
    let path = std::path::Path::new(path);
    if path.exists() && !overwrite {
        return format!(
            "Export refused: {} already exists. Enable overwrite or choose another file.",
            path.display()
        );
    }
    let mut out = String::new();
    out.push_str("# Tide financial export\n# schema: tide.orders.v1\n");
    out.push_str(&format!(
        "# classification: {}\n# account_id: {}\n# session_id: {}\n# generated_at_ms: {}\n",
        history.trading_classification,
        history.account_id,
        history.session_id,
        history.generated_at_ms
    ));
    out.push_str(&format!(
        "# starting_capital_paise: {}\n# cash_balance_paise: {}\n# realized_pnl_paise: {}\n# cumulative_fees_paise: {}\n",
        optional_paise(history.starting_capital),
        optional_paise(history.cash_balance),
        optional_paise(history.realized_pnl),
        optional_paise(history.cumulative_fees)
    ));
    out.push_str(&format!(
        "# order_count_total: {}\n# order_count_exported: {}\n",
        history.total_order_count,
        history.entries.len()
    ));
    out.push_str("# money fields are integer paise; Unavailable means the backend did not provide the value\n");
    out.push_str("# free-text fields beginning with = + - @ are prefixed with ' to prevent spreadsheet formula injection\n");
    out.push_str("order_id,instrument,side,price_paise,qty,filled_qty,state,reserved_capital_paise,created_at_ns,updated_at_ns\n");
    for e in &history.entries {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{}\n",
            e.order_id,
            csv_field(&e.symbol),
            csv_field(&e.side),
            e.price.0,
            e.qty.0,
            e.filled_qty.0,
            csv_field(&e.state),
            e.reserved_capital.0,
            e.created_at_ns,
            e.updated_at_ns
        ));
    }
    let bounded_note = if history.entries.len() < history.total_order_count {
        format!(
            " (bounded: {} of {} orders, backend history limit)",
            history.entries.len(),
            history.total_order_count
        )
    } else {
        String::new()
    };
    match std::fs::write(path, &out) {
        Ok(()) => match std::fs::read_to_string(path) {
            Ok(readback) if readback == out => format!(
                "Exported {} orders to {}{} (read-back content verified).",
                history.entries.len(),
                path.display(),
                bounded_note
            ),
            Ok(_) => format!(
                "Export written to {} but read-back content differs.",
                path.display()
            ),
            Err(e) => format!(
                "Export written to {} but read-back failed: {e}",
                path.display()
            ),
        },
        Err(e) => format!("Export failed: {e}"),
    }
}

/// Bounded redacted audit CSV export (`Section H`). Never exports raw
/// journal payloads or secrets; refuses silent overwrite.
fn export_audit_csv(
    audit: Option<&hft_app::ActivityAndAuditEvents>,
    path: &str,
    overwrite: bool,
    max_rows: usize,
) -> String {
    let Some(audit) = audit else {
        return "Audit export unavailable: no audit events are loaded yet.".to_string();
    };
    if path.is_empty() {
        return "Audit export unavailable: choose a destination file.".to_string();
    }
    let path = std::path::Path::new(path);
    // Reject UNC and device paths (CON, NUL, COM1, LPT1, etc.).
    let path_str = path.to_string_lossy();
    if path_str.starts_with("\\\\")
        || matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some("CON" | "NUL" | "CONIN$" | "CONOUT$" | "COM1" | "COM2" | "LPT1" | "LPT2")
        )
    {
        return format!(
            "Audit export refused: path '{path_str}' is a reserved device or UNC path."
        );
    }
    let mut out = String::new();
    out.push_str("# Tide redacted audit export\n# schema: tide.audit.v1\n# classification: SIMULATION_ONLY\n");
    out.push_str(&format!("# dropped_event_count: {}\n", audit.dropped_event_count));
    out.push_str("id,event_type,classification\n");
    let count = audit.audit_events.len().min(max_rows);
    for ev in audit.audit_events.iter().take(count) {
        out.push_str(&format!(
            "{},{},{}\n",
            ev.id,
            csv_field(&ev.event_type),
            csv_field(&ev.classification),
        ));
    }
    let result = if overwrite {
        std::fs::write(path, &out)
    } else {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(mut file) => std::io::Write::write_all(&mut file, out.as_bytes()),
            Err(_e) => {
                return format!(
                    "Audit export refused: {} already exists. Enable overwrite or choose another file.",
                    path.display()
                );
            }
        }
    };
    match result {
        Ok(()) => {
            // Read-back verification: confirm the file was written correctly.
            match std::fs::read_to_string(path) {
                Ok(written) if written == out => format!(
                    "Exported {count} of {} redacted audit records to {}.",
                    audit.audit_events.len(),
                    path.display()
                ),
                Ok(_) => "Audit export failed: read-back verification mismatch.".to_string(),
                Err(e) => format!("Audit export failed: read-back verification error: {e}"),
            }
        }
        Err(e) => format!("Audit export failed: {e}"),
    }
}

/// Resolve the desktop configuration path from `TIDE_DESKTOP_CONFIG`, else
/// `%APPDATA%\Tide\tide-desktop.json`.
fn desktop_config_path() -> std::path::PathBuf {
    std::env::var_os("TIDE_DESKTOP_CONFIG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_config_path)
}

/// Persist a user-defined virtual starting capital as a durable desktop
/// account configuration. Fails closed when an account journal or data
/// folder already exists: an existing account is never silently reset or
/// replaced by a new setup.
fn create_desktop_config(path: &Path, capital: core_types::Money) -> Result<(), String> {
    use std::io::Write;

    let mut config = AppConfig::default();
    validate_virtual_capital(capital, config.risk.live_trading_enabled)
        .map_err(|error| error.to_string())?;
    config.demo_capital = capital;
    hft_app::validate_config(&config).map_err(|error| error.to_string())?;

    let destination = std::path::absolute(path).map_err(|error| error.to_string())?;
    let directory = destination.parent().ok_or("Configuration directory is missing.")?;
    let mut resolved = config.clone();
    hft_app::resolve_desktop_data_paths(&mut resolved, &destination)
        .map_err(|error| error.to_string())?;

    let journal = Path::new(&resolved.journal_path).with_extension("sqlite");
    if journal.try_exists().map_err(|error| error.to_string())? {
        return Err("An account journal already exists. Restore its configuration before opening Tide.".to_string());
    }
    if let Ok(mut entries) = std::fs::read_dir(&resolved.data_dir) {
        if entries.next().is_some() {
            return Err("Account data already exists. Restore its configuration before opening Tide.".to_string());
        }
    }

    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let contents = serde_json::to_vec_pretty(&config).map_err(|error| error.to_string())?;
    let staged = directory.join(format!(".tide-config-{}.tmp", config.risk.session_id));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)
        .map_err(|error| error.to_string())?;
    let written = file.write_all(&contents).and_then(|()| file.sync_all());
    drop(file);
    let published = written.and_then(|()| std::fs::hard_link(&staged, &destination));
    let _ = std::fs::remove_file(&staged);
    published.map_err(|error| error.to_string())
}

fn open_desktop_account(path: &Path) -> Result<DemoApp, String> {
    let config = hft_app::load_desktop_account_config(path).map_err(|error| {
        format!("Configuration could not be loaded from {}: {error}", path.display())
    })?;
    let data_dir = config.data_dir.clone();
    let bridge = GuiBridge::open(config)
        .map_err(|error| format!("The simulation backend could not start: {error}"))?;
    Ok(DemoApp::with_bridge(bridge, data_dir))
}

struct CapitalSetupApp {
    path: std::path::PathBuf,
    amount: String,
    error: Option<String>,
    account: Option<DemoApp>,
}

impl eframe::App for CapitalSetupApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(account) = &mut self.account {
            eframe::App::ui(account, ui, _frame);
            return;
        }
        let tokens = DesignTokens::for_mode(ThemeMode::Dark);
        tokens.apply(ui.ctx(), ThemeMode::Dark);
        let saved = self.path.try_exists().unwrap_or(false);
        if saved {
            ui.label("An account configuration is saved. Open it to continue with its starting capital.");
        } else {
            ui.heading("Set up your simulation account");
            ui.label("Virtual starting capital (INR)");
            ui.add(egui::TextEdit::singleline(&mut self.amount).char_limit(24));
            ui.label("Enter up to two decimal places. Within the checked i64 paise bound.");
        }
        let action = if saved { "Open saved account" } else { "Create simulation account" };
        if ui.button(action).clicked() {
            let result = match self.path.try_exists() {
                Ok(true) => open_desktop_account(&self.path),
                Ok(false) => parse_virtual_capital(&self.amount)
                    .and_then(|capital| create_desktop_config(&self.path, capital))
                    .and_then(|()| open_desktop_account(&self.path)),
                Err(error) => Err(format!("Could not check {}: {error}", self.path.display())),
            };
            match result {
                Ok(account) => {
                    self.account = Some(account);
                    self.error = None;
                    ui.ctx().request_repaint();
                }
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(error) = &self.error {
            ui.label(egui::RichText::new(error).color(tokens.error));
        }
    }
}

/// Rendered instead of the trading shell when startup cannot be done safely.
struct StartupErrorApp {
    message: String,
}

impl eframe::App for StartupErrorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let tokens = DesignTokens::for_mode(ThemeMode::Dark);
        tokens.apply(ui.ctx(), ThemeMode::Dark);
        ui.heading(egui::RichText::new("Tide could not start").color(tokens.on_surface));
        ui.add_space(8.0);
        ui.label(egui::RichText::new(&self.message).color(tokens.error));
        ui.add_space(8.0);
        ui.label(egui::RichText::new("No trading state was changed. Fix the configuration or data folder and restart.").color(tokens.on_surface_variant));
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([960.0, 600.0])
            .with_maximized(true),
        ..Default::default()
    };
    let config_path = desktop_config_path();
    eframe::run_native(
        "Tide Paper Trading - Simulation UI",
        options,
        Box::new(move |cc| {
            DesignTokens::for_mode(ThemeMode::Dark).apply(&cc.egui_ctx, ThemeMode::Dark);
            let app: Box<dyn eframe::App> = match config_path.try_exists() {
                Ok(false) => Box::new(CapitalSetupApp {
                    path: config_path,
                    amount: String::new(),
                    error: None,
                    account: None,
                }),
                Ok(true) => match open_desktop_account(&config_path) {
                    Ok(account) => Box::new(account),
                    Err(message) => Box::new(StartupErrorApp { message }),
                },
                Err(error) => Box::new(StartupErrorApp {
                    message: format!("Could not check {}: {error}", config_path.display()),
                }),
            };
            Ok(app)
        }),
    )
}

#[cfg(test)]
mod capital_setup_tests {
    use super::*;
    use hft_app::load_config;

    #[test]
    fn create_desktop_config_persists_capital_and_refuses_to_replace() {
        let id = AppConfig::default().risk.session_id;
        let dir = std::env::temp_dir().join(format!("tide-capital-setup-{id}"));
        let path = dir.join("tide-desktop.json");
        assert!(create_desktop_config(&path, core_types::Money(120_005)).is_ok());
        assert!(create_desktop_config(&path, core_types::Money(200_000)).is_err());
        let stored = load_config(&path).unwrap();
        assert_eq!(stored.demo_capital, core_types::Money(120_005));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod opt_p0_06e_tests {
    use super::*;

    fn settings(constrained_pressure_mode: bool) -> UiSettingsState {
        UiSettingsState {
            constrained_pressure_mode,
            ..Default::default()
        }
    }

    #[test]
    fn constrained_history_budget_caps_display_rows() {
        assert_eq!(
            UiPressureBudget::for_settings(&settings(true)).max_history_display_rows,
            100
        );
        assert_eq!(
            UiPressureBudget::for_settings(&settings(false)).max_history_display_rows,
            hft_app::MAX_HISTORY_ENTRIES
        );
    }

    #[test]
    fn history_read_limit_follows_pressure_budget() {
        assert_eq!(history_request_limit(&settings(true)), 100);
        assert_eq!(
            history_request_limit(&settings(false)),
            hft_app::MAX_HISTORY_ENTRIES
        );
    }

    #[test]
    fn trim_recent_keeps_newest_rows_in_order() {
        let mut items = vec![1, 2, 3, 4, 5];
        trim_recent(&mut items, 3);
        assert_eq!(items, vec![3, 4, 5]);
    }

    #[test]
    fn trim_recent_leaves_short_lists_untouched() {
        let mut items = vec![1, 2];
        trim_recent(&mut items, 3);
        assert_eq!(items, vec![1, 2]);
    }

    #[test]
    fn style_cache_skips_redundant_apply() {
        let key = style_cache_key(ThemeMode::Dark, 1.0);
        assert!(style_needs_apply(None, key));
        assert!(!style_needs_apply(Some(key), key));
    }

    #[test]
    fn style_cache_reapplies_on_mode_or_zoom_change() {
        let dark = style_cache_key(ThemeMode::Dark, 1.0);
        assert!(style_needs_apply(Some(dark), style_cache_key(ThemeMode::Light, 1.0)));
        assert!(style_needs_apply(Some(dark), style_cache_key(ThemeMode::Dark, 1.25)));
        assert!(!style_needs_apply(Some(dark), style_cache_key(ThemeMode::Dark, 1.0)));
    }

    #[test]
    fn style_cache_quantizes_zoom_to_milli_units() {
        assert_eq!(
            style_cache_key(ThemeMode::Dark, 1.0004),
            style_cache_key(ThemeMode::Dark, 1.0)
        );
        assert_ne!(
            style_cache_key(ThemeMode::Dark, 1.0006),
            style_cache_key(ThemeMode::Dark, 1.0)
        );
    }
}
