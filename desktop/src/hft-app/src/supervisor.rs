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

/// A strategy admitted to the supervised session tick loop. Only
/// `qualified && enabled` strategies are evaluated; unqualified strategies
/// never emit an order intent (SIMULATION_ONLY paper trading).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualifiedStrategy {
    pub id: String,
    pub symbol: String,
    pub qualified: bool,
    pub enabled: bool,
    /// The strategy's current entry signal. `None` = flat / abstaining.
    pub signal: Option<PaperOrderIntent>,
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

impl ControlService {
    pub fn feed_status(&self) -> FeedStatus {
        self.feed.status()
    }

    pub fn feed_book_ready_at(&self, now_ms: u64) -> bool {
        self.feed.book_ready_at(now_ms)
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
        // Evaluate qualified strategies for SIMULATION_ONLY entry intents, then
        // merge with any externally supplied intents. Dedup by idempotency key
        // so the same signal is never evaluated or submitted twice in one tick.
        let strategy_intents = self.evaluate_qualified_strategies(now_ms);
        let mut all_intents: Vec<PaperOrderIntent> = strategy_intents;
        for intent in intents {
            if !all_intents.iter().any(|existing| existing.idempotency_key == intent.idempotency_key) {
                all_intents.push(intent.clone());
            }
        }
        for intent in &all_intents {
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

    /// Register a strategy for evaluation in the supervised tick loop.
    pub fn register_strategy(&mut self, strategy: QualifiedStrategy) {
        if let Some(existing) = self.strategies.iter_mut().find(|s| s.id == strategy.id) {
            *existing = strategy;
        } else {
            self.strategies.push(strategy);
        }
    }

    /// Unregister a strategy by id.
    pub fn unregister_strategy(&mut self, id: &str) {
        self.strategies.retain(|s| s.id != id);
    }

    /// Evaluate qualified, enabled strategies for SIMULATION_ONLY entry
    /// intents. Stale market snapshots trigger abstention: a strategy whose
    /// symbol has no fresh mark at `now_ms` is skipped. Duplicate intents
    /// (same idempotency key) are collapsed to one per tick.
    fn evaluate_qualified_strategies(&self, now_ms: u64) -> Vec<PaperOrderIntent> {
        let mut seen = std::collections::HashSet::new();
        let mut intents = Vec::new();
        for strategy in &self.strategies {
            if !strategy.qualified || !strategy.enabled {
                continue;
            }
            let Some(signal) = &strategy.signal else {
                continue;
            };
            // Stale-data rejection: abstain when the symbol's mark is not
            // fresh at now_ms (quote_for returns None for stale/missing marks).
            if self.quote_for(&strategy.symbol, now_ms).is_none() {
                continue;
            }
            if seen.insert(signal.idempotency_key.clone()) {
                intents.push(signal.clone());
            }
        }
        intents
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

    #[test]
    fn k003_unqualified_strategy_never_emits_order_intent() {
        let (dir, mut svc) = setup_service("k003-unqual");
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();
        assert_eq!(svc.session.status, SessionStatus::Running);

        svc.register_strategy(QualifiedStrategy {
            id: "unqual-1".into(),
            symbol: "TCS".into(),
            qualified: false,
            enabled: true,
            signal: Some(PaperOrderIntent {
                idempotency_key: "unqual-buy-1".into(),
                symbol: "TCS".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(2),
                reduce_only: false,
            }),
        });

        let out = svc.supervisor_tick(120, 0, &|| true, &[]).unwrap();
        assert_eq!(out.orders_submitted, 0);
        assert!(svc.oms.orders_sorted().is_empty());
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn k003_stale_market_snapshot_triggers_abstention() {
        let (dir, mut svc) = setup_service("k003-stale");
        start_ready_feed(&mut svc, 100);

        svc.register_strategy(QualifiedStrategy {
            id: "strat-stale".into(),
            symbol: "TCS".into(),
            qualified: true,
            enabled: true,
            signal: Some(PaperOrderIntent {
                idempotency_key: "stale-buy-1".into(),
                symbol: "TCS".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(2),
                reduce_only: false,
            }),
        });

        // Fresh mark at 100: strategy emits its intent.
        let fresh = svc.evaluate_qualified_strategies(100);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].idempotency_key, "stale-buy-1");

        // Stale mark at 20_000 (past default 10_000 ms max_mark_age): abstention.
        let stale = svc.evaluate_qualified_strategies(20_000);
        assert!(stale.is_empty());
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn k003_duplicate_tick_does_not_emit_duplicate_intent() {
        let (dir, mut svc) = setup_service("k003-dup");
        start_ready_feed(&mut svc, 100);
        svc.supervisor_start(100, &|| true, true).unwrap();

        svc.register_strategy(QualifiedStrategy {
            id: "strat-dup".into(),
            symbol: "TCS".into(),
            qualified: true,
            enabled: true,
            signal: Some(PaperOrderIntent {
                idempotency_key: "dup-key-1".into(),
                symbol: "TCS".into(),
                side: Side::Buy,
                price: Price(100_00),
                qty: Qty(2),
                reduce_only: false,
            }),
        });

        // First tick submits the entry intent.
        let t1 = svc.supervisor_tick(120, 0, &|| true, &[]).unwrap();
        assert_eq!(t1.orders_submitted, 1);
        assert_eq!(svc.oms.orders_sorted().len(), 1);

        // Second tick with the same strategy signal: idempotency prevents a duplicate order.
        let t2 = svc.supervisor_tick(130, 0, &|| true, &[]).unwrap();
        assert_eq!(svc.oms.orders_sorted().len(), 1);
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn k003_emergency_lock_blocks_new_entry_intents() {
        let (dir, mut svc) = setup_service("k003-emg");
        let now = current_timestamp_ms();
        svc.handle_command(ControlCommand::StartSimulation, now).unwrap();
        svc.handle_command(ControlCommand::RunDemoScenario, now).unwrap();
        svc.handle_command(ControlCommand::EngageEmergencyLock, now).unwrap();
        assert!(svc.emergency_locked());

        svc.register_strategy(QualifiedStrategy {
            id: "strat-emg".into(),
            symbol: DEMO_SYMBOL.into(),
            qualified: true,
            enabled: true,
            signal: Some(PaperOrderIntent {
                idempotency_key: "emg-entry-1".into(),
                symbol: DEMO_SYMBOL.into(),
                side: Side::Buy,
                price: Price(2500_00),
                qty: Qty(1),
                reduce_only: false,
            }),
        });

        let out = svc
            .supervisor_tick(now, 0, &|| true, &[])
            .unwrap();
        // Emergency lock blocks the strategy entry intent entirely.
        assert_eq!(out.orders_submitted, 0);
        assert!(svc.oms.orders_sorted().is_empty());
        assert!(svc.emergency_locked());
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }
}
