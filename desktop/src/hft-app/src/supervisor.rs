//! Autonomous paper-trading supervisor (T09 / R10) and FeedSupervisor
//! integration (T07 Phase 2) on the single authoritative `ControlService`.
//!
//! Strictly single-owner: never creates a second financial state machine,
//! ledger, or order book. Every order/cancel/exit executes through `self.oms`
//! and every market event executes through `self.normalizer`.

use super::*;
use market_data::{FeedAction, FeedEvent, FeedFailure, FeedStatus};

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedStepResult {
    pub status: FeedStatus,
    pub action: FeedAction,
    pub normalizer_reset: bool,
    pub auto_paused: bool,
    pub canceled_entry_ids: Vec<u64>,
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
        self.feed_supervisor.status()
    }

    pub fn feed_book_ready_at(&self, now_ms: u64) -> bool {
        self.feed_supervisor.book_ready_at(now_ms)
    }

    pub fn supervisor_pause_reason(&self) -> Option<&str> {
        self.supervisor_pause_reason.as_deref()
    }

    fn apply_feed_action(&mut self, action: FeedAction, now_ms: u64) -> Result<FeedStepResult, AppError> {
        let mut normalizer_reset = false;
        let mut auto_paused = false;
        let mut canceled_entry_ids = Vec::new();
        if matches!(action, FeedAction::DisconnectAndReset { .. }) {
            let (paused, canceled) = self.handle_feed_disconnect_and_reset(now_ms)?;
            normalizer_reset = true;
            auto_paused = paused;
            canceled_entry_ids = canceled;
        }
        Ok(FeedStepResult {
            status: self.feed_supervisor.status(),
            action,
            normalizer_reset,
            auto_paused,
            canceled_entry_ids,
        })
    }

    fn handle_feed_disconnect_and_reset(&mut self, now_ms: u64) -> Result<(bool, Vec<u64>), AppError> {
        self.normalizer.reset_all();
        self.market_observations.clear();
        self.market_generation = self.market_generation.saturating_add(1);

        let now_ns = now_ms.saturating_mul(1_000_000);
        let entry_ids: Vec<u64> = self
            .oms
            .orders_sorted()
            .into_iter()
            .filter(|o| o.side == Side::Buy && !o.reduce_only && o.state.is_active())
            .map(|o| o.order_id)
            .collect();
        let mut canceled = Vec::with_capacity(entry_ids.len());
        for order_id in entry_ids {
            self.oms.cancel_order(order_id, now_ns)?;
            canceled.push(order_id);
        }

        let mut auto_paused = false;
        if self.session.status == SessionStatus::Running {
            let reason = "feed disconnect/reset".to_string();
            self.transition(SessionStatus::Paused, Some(reason.clone()))?;
            self.supervisor_pause_reason = Some(reason.clone());
            self.push_activity(
                ControlEventKind::SimulationPaused,
                "Supervisor paused on feed disconnect".to_string(),
                Some(reason),
                true,
                now_ms,
            );
            auto_paused = true;
        }
        Ok((auto_paused, canceled))
    }

    pub fn feed_start(&mut self, now_ms: u64) -> FeedStepResult {
        let action = self.feed_supervisor.start(now_ms);
        FeedStepResult {
            status: self.feed_supervisor.status(),
            action,
            normalizer_reset: false,
            auto_paused: false,
            canceled_entry_ids: Vec::new(),
        }
    }

    pub fn feed_stop(&mut self, now_ms: u64) -> Result<FeedStepResult, AppError> {
        let action = self.feed_supervisor.stop();
        self.apply_feed_action(action, now_ms)
    }

    pub fn feed_poll(&mut self, now_ms: u64, jitter_ms: u64) -> Result<FeedStepResult, AppError> {
        let action = self.feed_supervisor.poll(now_ms, jitter_ms);
        self.apply_feed_action(action, now_ms)
    }

    pub fn feed_event(
        &mut self,
        generation: u64,
        event: FeedEvent,
        now_ms: u64,
        jitter_ms: u64,
    ) -> Result<FeedStepResult, AppError> {
        let action = self.feed_supervisor.event(generation, event, now_ms, jitter_ms);
        self.apply_feed_action(action, now_ms)
    }

    /// Feed a batch through the authoritative `Normalizer` first and only
    /// report `FeedEvent::ValidatedBook` when the resulting mark is fresh.
    pub fn feed_ingest_batch(
        &mut self,
        generation: u64,
        stream_id: &str,
        instrument_id: &str,
        events: Vec<SourceEvent>,
        full_snapshot: bool,
        now_ms: u64,
        jitter_ms: u64,
    ) -> Result<FeedStepResult, AppError> {
        let applied = self.apply_market_events(events, now_ms);
        let event = match applied {
            Ok(_) => match self
                .normalizer
                .usable_mark_at(stream_id, instrument_id, now_ms)
            {
                Some(mark) => FeedEvent::ValidatedBook {
                    full_snapshot,
                    source_age_ms: now_ms.saturating_sub(mark.source_time_ms()),
                },
                None => FeedEvent::Failed(FeedFailure::InvalidMarketData),
            },
            Err(_) => FeedEvent::Failed(FeedFailure::InvalidMarketData),
        };
        let action = self.feed_supervisor.event(generation, event, now_ms, jitter_ms);
        self.apply_feed_action(action, now_ms)
    }

    pub fn check_supervisor_readiness(
        &self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        require_feed_ready: bool,
    ) -> SupervisorReadiness {
        let mut reasons = Vec::new();
        let authorized = still_authorized();
        if !authorized {
            reasons.push("operator authorization missing or revoked".into());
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
            self.feed_supervisor.book_ready_at(now_ms)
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

    pub fn supervisor_start(
        &mut self,
        now_ms: u64,
        still_authorized: &dyn Fn() -> bool,
        require_feed_ready: bool,
    ) -> Result<SessionState, AppError> {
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
        if self.session.status != SessionStatus::Idle {
            return Err(AppError::InvalidTransition(format!(
                "supervisor start requires Idle (state: {:?})",
                self.session.status
            )));
        }
        self.transition(SessionStatus::Starting, None)?;
        self.transition(SessionStatus::Running, None)?;
        self.supervisor_pause_reason = None;
        self.push_activity(
            ControlEventKind::SimulationStarted,
            "Supervisor started paper session".to_string(),
            Some(format!("account_id={}", self.oms.account_id())),
            false,
            now_ms,
        );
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
        self.transition(SessionStatus::Paused, reason.clone())?;
        self.supervisor_pause_reason = reason.clone();
        self.push_activity(
            ControlEventKind::SimulationPaused,
            "Supervisor paused paper session".to_string(),
            reason,
            false,
            now_ms,
        );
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
        if self.session.status != SessionStatus::Paused {
            return Err(AppError::InvalidTransition(format!(
                "supervisor resume requires Paused (state: {:?})",
                self.session.status
            )));
        }
        self.transition(SessionStatus::Running, None)?;
        self.supervisor_pause_reason = None;
        self.push_activity(
            ControlEventKind::SimulationResumed,
            "Supervisor resumed paper session".to_string(),
            None,
            false,
            now_ms,
        );
        Ok(self.session.clone())
    }

    /// Controlled stop/drain: cancels all active resting orders through the
    /// authoritative OMS while preserving confirmed positions, stops any active
    /// feed supervision, and returns the session to `Idle`.
    pub fn supervisor_stop_and_drain(&mut self, now_ms: u64) -> Result<SupervisorDrainReport, AppError> {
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
        if self.feed_supervisor.status() != FeedStatus::Stopped {
            let _ = self.feed_stop(now_ms)?;
        }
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
                feed_status: self.feed_supervisor.status(),
                feed_action: FeedAction::None,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted: 0,
                orders_canceled: 0,
            });
        }

        let locked = self.emergency_locked();
        if locked {
            if self.session.status == SessionStatus::Running {
                let _ = self.supervisor_pause(now_ms, Some("emergency lock engaged".into()))?;
                auto_paused = true;
            }
            // Under emergency lock, ONLY bounded reduce-only sell exits are permitted.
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
                feed_status: self.feed_supervisor.status(),
                feed_action: FeedAction::None,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted,
                orders_canceled: 0,
            });
        }

        let feed_step = self.feed_poll(now_ms, jitter_ms)?;
        orders_canceled += feed_step.canceled_entry_ids.len();
        auto_paused |= feed_step.auto_paused;
        if feed_step.status != FeedStatus::Stopped && !self.feed_supervisor.book_ready_at(now_ms) {
            if self.session.status == SessionStatus::Running {
                let _ = self.supervisor_pause(now_ms, Some("feed stale or disconnected".into()))?;
                auto_paused = true;
            }
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status: feed_step.status,
                feed_action: feed_step.action,
                auto_paused,
                pause_reason: self.supervisor_pause_reason.clone(),
                orders_submitted: 0,
                orders_canceled,
            });
        }

        if self.session.status != SessionStatus::Running {
            return Ok(SupervisorTickOutcome {
                session_status: self.session.status,
                feed_status: feed_step.status,
                feed_action: feed_step.action,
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
            if intent.reduce_only && intent.side == Side::Sell {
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
            feed_status: feed_step.status,
            feed_action: feed_step.action,
            auto_paused,
            pause_reason: self.supervisor_pause_reason.clone(),
            orders_submitted,
            orders_canceled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_service(label: &str) -> (PathBuf, ControlService) {
        let dir = std::env::temp_dir().join(format!("tide-sup-{}-{}", label, generate_session_id()));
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

    fn register_tcs(svc: &mut ControlService, now_ms: u64) {
        svc.register_market_instrument(
            RawInstrumentMetadata {
                instrument_id: InstrumentId::new("TCS").unwrap(),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            },
            now_ms,
        )
        .unwrap();
    }

    fn tcs_snapshot(now_ms: u64, bid: i64, ask: i64) -> SourceEvent {
        SourceEvent::Snapshot(RawSnapshot {
            stream_id: StreamId::new("fake-feed").unwrap(),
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

    fn bring_feed_ready(svc: &mut ControlService, generation: u64, now_ms: u64) {
        assert_eq!(
            svc.feed_event(generation, FeedEvent::Connected, now_ms, 0)
                .unwrap()
                .action,
            FeedAction::Subscribe { generation }
        );
        assert_eq!(
            svc.feed_event(generation, FeedEvent::MarketEligible(true), now_ms, 0)
                .unwrap()
                .action,
            FeedAction::None
        );
        let step = svc
            .feed_ingest_batch(
                generation,
                "fake-feed",
                "TCS",
                vec![tcs_snapshot(now_ms, 100_00, 101_00)],
                true,
                now_ms,
                0,
            )
            .unwrap();
        assert_eq!(step.status, FeedStatus::BookReady { generation });
        assert!(svc.feed_book_ready_at(now_ms));
    }

    #[test]
    fn supervisor_lifecycle_readiness_pause_resume_stop_drain_and_dedup() {
        let (dir, mut svc) = setup_service("lifecycle");
        register_tcs(&mut svc, 100);
        // Feed not started yet: start requiring feed fails closed.
        assert!(svc.supervisor_start(100, &|| true, true).is_err());
        assert_eq!(svc.session.status, SessionStatus::Idle);

        let started = svc.feed_start(100);
        assert_eq!(started.action, FeedAction::Authorize { generation: 1 });
        bring_feed_ready(&mut svc, 1, 100);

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
        let t1 = svc.supervisor_tick(120, 0, &|| true, &[intent.clone()]).unwrap();
        assert_eq!(t1.orders_submitted, 1);
        assert_eq!(svc.oms.orders_sorted().len(), 1);
        // Duplicate idempotency key produces no duplicate order.
        let _t2 = svc.supervisor_tick(130, 0, &|| true, &[intent]).unwrap();
        assert_eq!(svc.oms.orders_sorted().len(), 1);

        let paused = svc.supervisor_pause(140, Some("operator check".into())).unwrap();
        assert_eq!(paused.status, SessionStatus::Paused);
        let resumed = svc.supervisor_resume(150, &|| true, true).unwrap();
        assert_eq!(resumed.status, SessionStatus::Running);

        let drained = svc.supervisor_stop_and_drain(160).unwrap();
        assert_eq!(drained.session_status, SessionStatus::Idle);
        assert_eq!(drained.canceled_order_ids.len(), 1);
        assert_eq!(svc.feed_status(), FeedStatus::Stopped);
        drop(svc);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn supervisor_auto_suspends_on_auth_revocation_and_requires_explicit_reauth() {
        let (dir, mut svc) = setup_service("auth");
        register_tcs(&mut svc, 100);
        svc.feed_start(100);
        bring_feed_ready(&mut svc, 1, 100);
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
        register_tcs(&mut svc, 100);
        assert_eq!(
            svc.feed_start(100).action,
            FeedAction::Authorize { generation: 1 }
        );
        bring_feed_ready(&mut svc, 1, 100);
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
        assert_eq!(stale.feed_status, FeedStatus::Waiting { retry_at_ms: 1_600 });

        // Before backoff expires, poll does not reconnect.
        assert_eq!(svc.feed_poll(1_599, 0).unwrap().action, FeedAction::None);
        // At 1_600 ms, reconnect authorizes generation 2.
        assert_eq!(
            svc.feed_poll(1_600, 0).unwrap().action,
            FeedAction::Authorize { generation: 2 }
        );
        bring_feed_ready(&mut svc, 2, 1_600);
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
}
