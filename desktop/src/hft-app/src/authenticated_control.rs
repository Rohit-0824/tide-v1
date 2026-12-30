//! Authenticated entry point for the local control service. Direct ControlService
//! calls are the trusted in-process engine API used by deterministic tests;
//! operator-facing entry points must use this gate.
use crate::{
    auth::{AuthError, LocalAuth, Passphrase, SessionCapability},
    current_timestamp_ms, AppConfig, AppError, ControlCommand, ControlResponse, ControlService,
    SessionStatus, Side,
};
use std::path::Path;

pub struct AuthenticatedControlService {
    auth: LocalAuth,
    service: ControlService,
    local_session: Option<(session_lock::SessionLockMonitor, SessionState, SessionSnapshot)>,
    instance_nonce: String,
}

impl AuthenticatedControlService {
    pub fn open(config: AppConfig) -> Result<Self, AppError> {
        crate::validate_config(&config)?;
        // Bind the owner profile to the journal directory, so a different
        // configured data_dir cannot supply a fresh credential store for an
        // existing financial journal.
        let journal = Path::new(&config.journal_path).with_extension("sqlite");
        let journal_dir = journal
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let auth = LocalAuth::open(journal_dir)?;
        let service = ControlService::open(config)?;
        let instance_nonce = crate::supervisor::generate_instance_nonce()?;
        Ok(Self { auth, service, local_session: None, instance_nonce })
    }

    /// One-shot CLI sessions hold the observation taken before the credential
    /// prompt. A lock/unlock requires a new invocation, including a new prompt.
    pub fn open_monitored(config: AppConfig) -> Result<Self, AppError> {
        let (monitor, session) = session_lock::SessionLockMonitor::start()
            .map_err(|error| AppError::Config(format!("Workstation lock monitoring is unavailable: {error}")))?;
        let initial = session.snapshot();
        if !initial.permits_operator() {
            return Err(AuthError::Failed.into());
        }
        let mut gate = Self::open(config)?;
        gate.local_session = Some((monitor, session, initial));
        Ok(gate)
    }

    fn local_authorization(&self) -> impl Fn() -> bool + 'static {
        let observation = self.local_session.as_ref().map(|(_, state, snapshot)| (state.clone(), *snapshot));
        move || observation.as_ref().is_none_or(|(state, snapshot)| state.snapshot() == *snapshot)
    }

    fn check_local_authorization(&mut self) -> Result<(), AppError> {
        if !self.local_authorization()() {
            self.close()?;
            return Err(AuthError::Failed.into());
        }
        Ok(())
    }

    pub fn is_enrolled(&self) -> Result<bool, AppError> {
        Ok(self.auth.is_enrolled()?)
    }

    pub fn enroll(
        &mut self,
        password: Passphrase,
        confirmation: Passphrase,
    ) -> Result<(), AppError> {
        self.check_local_authorization()?;
        let authorized = self.local_authorization();
        self.auth.enroll_if(password, confirmation, authorized)?;
        self.check_local_authorization()
    }

    pub fn login(&mut self, password: Passphrase) -> Result<SessionCapability, AppError> {
        self.expire()?;
        self.check_local_authorization()?;
        let authorized = self.local_authorization();
        let result = self.auth.login_if(password, authorized);
        self.check_local_authorization()?;
        Ok(result?)
    }

    pub fn logout(&mut self, capability: &SessionCapability) -> Result<(), AppError> {
        self.check_local_authorization()?;
        self.require_capability(capability, false)?;
        self.auth.revoke();
        self.service.event_sink = None;
        self.suspend_entries()
    }

    /// Invalidated capabilities must stop entry admission even if there is no UI
    /// refresh or incoming quote. The actor calls this on its idle watchdog.
    pub fn expire(&mut self) -> Result<(), AppError> {
        if self.auth.expire() {
            self.service.event_sink = None;
            self.suspend_entries()?;
        }
        Ok(())
    }

    pub fn touch(&mut self, capability: &SessionCapability) -> Result<(), AppError> {
        self.check_local_authorization()?;
        self.require_capability(capability, true)?;
        self.check_local_authorization()
    }

    pub fn command(
        &mut self,
        capability: Option<&SessionCapability>,
        command: ControlCommand,
    ) -> Result<ControlResponse, AppError> {
        if matches!(command, ControlCommand::EngageEmergencyLock) {
            return self.command_if(capability, command, self.local_authorization());
        }
        self.check_local_authorization()?;
        let result = self.command_if(capability, command, self.local_authorization());
        self.check_local_authorization()?;
        result
    }

    fn command_if(
        &mut self,
        capability: Option<&SessionCapability>,
        command: ControlCommand,
        still_authorized: impl Fn() -> bool,
    ) -> Result<ControlResponse, AppError> {
        if matches!(command, ControlCommand::EngageEmergencyLock) {
            // This command remains available without credentials. The protected
            // account snapshot is never exposed to a signed-out caller.
            let authorized = still_authorized()
                && capability.is_some_and(|cap| self.auth.authorize(cap, true));
            let response = self.service.handle_command_now(command);
            let epoch_current = still_authorized();
            if !epoch_current && self.close().is_err() {
                return Err(AppError::Internal("Emergency lock could not be confirmed".into()));
            }
            let authorized = authorized && epoch_current
                && capability.is_some_and(|cap| self.auth.authorize(cap, false));
            return match response {
                Ok(ControlResponse::EmergencyLockEngaged(view)) if !authorized => {
                    Ok(ControlResponse::EmergencyAcknowledged {
                        locked: view.emergency_locked,
                    })
                }
                Err(_) if !authorized => Err(AppError::Internal(
                    "Emergency lock could not be confirmed".into(),
                )),
                other => other,
            };
        }
        self.expire()?;
        let capability = capability.ok_or(AuthError::Failed)?;
        // Routine reads, including all periodic GUI refreshes, do not reset
        // the inactivity timer. Operator commands and explicit UI input do.
        let read = matches!(
            &command,
            ControlCommand::ReadGenerationSnapshot
                | ControlCommand::ReadAccountSnapshot
                | ControlCommand::ReadCurrentSession
                | ControlCommand::ReadFinancialHistory { .. }
                | ControlCommand::ReadRiskState
                | ControlCommand::ReadQualificationStatus
                | ControlCommand::ReadOhlcSeries { .. }
                | ControlCommand::ReadActivityAndAuditEvents { .. }
                | ControlCommand::Replay(crate::ReplayCommand::Inspect)
        );
        self.require_capability(capability, !read)?;
        if matches!(&command, ControlCommand::UnlockEmergency { .. }) {
            return Err(AuthError::Failed.into());
        }
        let pausing = matches!(&command, ControlCommand::PauseSimulation);
        let stopping = matches!(&command, ControlCommand::StopSimulation);
        let response = self
            .service
            .handle_command_if(command, current_timestamp_ms(), &still_authorized)?;
        if pausing || stopping {
            self.suspend_entries()?;
            let session = self.service.session.clone();
            let snapshot = self.service.account_snapshot(current_timestamp_ms());
            return if pausing {
                Ok(ControlResponse::SimulationPaused { session, snapshot })
            } else {
                Ok(ControlResponse::SimulationStopped { session, snapshot })
            };
        }
        Ok(response)
    }

    /// Requires the current capability AND a fresh password check, then rotates
    /// the capability. The core service independently revalidates reconciliation.
    pub fn unlock_emergency(
        &mut self,
        capability: &SessionCapability,
        password: Passphrase,
        reason: String,
    ) -> Result<(SessionCapability, Result<ControlResponse, AppError>), AppError> {
        self.check_local_authorization()?;
        let result = self.unlock_emergency_if(capability, password, reason, self.local_authorization());
        self.check_local_authorization()?;
        result
    }

    fn unlock_emergency_if(
        &mut self,
        capability: &SessionCapability,
        password: Passphrase,
        reason: String,
        still_authorized: impl Fn() -> bool,
    ) -> Result<(SessionCapability, Result<ControlResponse, AppError>), AppError> {
        self.require_capability(capability, false)?;
        let renewed = self.auth.login_if(password, &still_authorized);
        if !still_authorized() {
            self.close()?;
            return Err(AuthError::Failed.into());
        }
        let renewed = renewed?;
        let outcome = self
            .service
            .handle_command_if(ControlCommand::UnlockEmergency {
                operator_authorized: true,
                reason,
            }, current_timestamp_ms(), &still_authorized);
        Ok((renewed, outcome))
    }

    pub fn backup(
        &mut self,
        capability: &SessionCapability,
        destination: &Path,
    ) -> Result<(), AppError> {
        self.check_local_authorization()?;
        self.require_capability(capability, true)?;
        if self.service.session.status == SessionStatus::Running {
            return Err(AppError::InvalidTransition(
                "pause the paper session before backup".into(),
            ));
        }
        let journal = self
            .service
            .oms
            .journal()
            .ok_or_else(|| AppError::Internal("durable journal unavailable".into()))?;
        journal.backup_to(destination)?;
        self.check_local_authorization()
    }

    pub fn restore_backup(
        &mut self,
        capability: &SessionCapability,
        backup: &Path,
        destination: &Path,
    ) -> Result<(), AppError> {
        self.check_local_authorization()?;
        self.require_capability(capability, true)?;
        if self.service.session.status == SessionStatus::Running {
            return Err(AppError::InvalidTransition(
                "pause the paper session before restore".into(),
            ));
        }
        event_journal::EventJournal::restore_to_new(backup, destination)?;
        self.check_local_authorization()
    }

    fn require_capability(
        &mut self,
        capability: &SessionCapability,
        activity: bool,
    ) -> Result<(), AppError> {
        self.expire()?;
        let was_active = self.auth.has_session();
        if self.auth.authorize(capability, activity) {
            Ok(())
        } else {
            if was_active && !self.auth.has_session() {
                self.service.event_sink = None;
                self.suspend_entries()?;
            }
            Err(AuthError::Failed.into())
        }
    }

    fn suspend_entries(&mut self) -> Result<(), AppError> {
        let replay_pause = self.service.pause_replay();
        if self.service.session.status == SessionStatus::Running {
            self.service.pause_simulation(current_timestamp_ms())?;
        }
        let active_buys = self
            .service
            .oms
            .orders_sorted()
            .into_iter()
            .filter(|order| order.side == Side::Buy && order.state.is_active())
            .map(|order| order.order_id)
            .collect::<Vec<_>>();
        for id in active_buys {
            if let Err(error) = self.service.cancel_order(id, current_timestamp_ms()) {
                // A cancellation failure cannot be treated as safe suspension.
                // Latch emergency using the existing durable interlock.
                self.service.engage_emergency_lock(current_timestamp_ms())?;
                return Err(error);
            }
        }
        replay_pause
    }

    pub(crate) fn close(&mut self) -> Result<(), AppError> {
        self.auth.revoke();
        self.service.event_sink = None;
        self.suspend_entries()
    }

    /// Source-scoped cohort identity for this authenticated session. Distinct
    /// per session scope; uses instance nonce + length-prefixed encoding to
    /// prevent collisions across restarts and `:`-joined IDs.
    pub fn cohort_identity(&self) -> String {
        crate::supervisor::encode_cohort_id("auth", &[
            &self.service.session.session_id.to_string(),
            &self.instance_nonce,
        ])
    }
}

/// Typed local operator requests; credentials and capabilities have redacted
/// Debug representations and are never serialized.
#[derive(Debug)]
pub enum OperatorRequest {
    Status,
    Enroll {
        password: Passphrase,
        confirmation: Passphrase,
    },
    Login(Passphrase),
    Logout(SessionCapability),
    Touch(SessionCapability),
    Validate(SessionCapability),
    Command {
        capability: Option<SessionCapability>,
        command: ControlCommand,
    },
    Unlock {
        capability: SessionCapability,
        password: Passphrase,
        reason: String,
    },
}
#[derive(Debug)]
pub enum OperatorReply {
    Status {
        enrolled: bool,
    },
    Enrolled,
    SignedIn(SessionCapability),
    SignedOut,
    Touched,
    Control(ControlResponse),
    Unlock {
        capability: SessionCapability,
        outcome: Result<ControlResponse, AppError>,
    },
}

use crate::{
    ControlEvent, COMMAND_CHANNEL_CAPACITY, EVENT_CHANNEL_CAPACITY, MIN_UI_REFRESH_INTERVAL_MS,
};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use session_lock::{SessionSnapshot, SessionState};

struct OperatorMessage {
    request: OperatorRequest,
    session: SessionSnapshot,
    reply: SyncSender<Result<OperatorReply, AppError>>,
}
pub struct OperatorHandle {
    tx: SyncSender<OperatorMessage>,
    session: SessionState,
}
impl OperatorHandle {
    pub fn call(&self, request: OperatorRequest) -> Result<OperatorReply, AppError> {
        self.call_at(self.session.snapshot(), request)
    }

    pub fn call_at(
        &self,
        session: SessionSnapshot,
        request: OperatorRequest,
    ) -> Result<OperatorReply, AppError> {
        let (reply, receiver) = sync_channel(1);
        self.tx
            .send(OperatorMessage { request, session, reply })
            .map_err(|_| AppError::ChannelClosed)?;
        receiver.recv().map_err(|_| AppError::ChannelClosed)?
    }
}

pub type SpawnedOperatorService = (
    OperatorHandle,
    Receiver<ControlEvent>,
    std::thread::JoinHandle<Result<(), AppError>>,
);

struct ActorLifetime(SessionState);
impl Drop for ActorLifetime {
    fn drop(&mut self) {
        self.0.invalidate();
    }
}

pub fn spawn_operator_service(
    config: AppConfig,
    session: SessionState,
) -> Result<SpawnedOperatorService, AppError> {
    crate::validate_config(&config)?;
    let (tx, rx) = sync_channel::<OperatorMessage>(COMMAND_CHANNEL_CAPACITY);
    let (event_tx, event_rx) = sync_channel(EVENT_CHANNEL_CAPACITY);
    let actor_session = session.clone();
    let join = std::thread::spawn(move || {
        let _lifetime = ActorLifetime(actor_session.clone());
        let mut gate = AuthenticatedControlService::open(config)?;
        let mut observed = actor_session.snapshot();
        loop {
            let message = rx.recv_timeout(std::time::Duration::from_millis(
                MIN_UI_REFRESH_INTERVAL_MS,
            ));
            let current = actor_session.snapshot();
            if current != observed {
                gate.close()?;
                observed = current;
            }
            match message {
                Ok(message) => {
                    let independent = matches!(
                        &message.request,
                        OperatorRequest::Status
                            | OperatorRequest::Command { command: ControlCommand::EngageEmergencyLock, .. }
                    );
                    let authorized = || {
                        message.session.permits_operator() && actor_session.snapshot() == message.session
                    };
                    if !independent && (message.session != observed || !authorized()) {
                        let _ = message.reply.send(Err(AuthError::Failed.into()));
                        continue;
                    }
                    let result = match message.request {
                        OperatorRequest::Status => gate
                            .is_enrolled()
                            .map(|enrolled| OperatorReply::Status { enrolled }),
                        OperatorRequest::Enroll {
                            password,
                            confirmation,
                        } => gate.auth.enroll_if(password, confirmation, authorized)
                            .map(|_| OperatorReply::Enrolled)
                            .map_err(AppError::from),
                        OperatorRequest::Login(password) => {
                            gate.expire().and_then(|_| {
                                gate.auth.login_if(password, authorized)
                                    .map(OperatorReply::SignedIn).map_err(AppError::from)
                            })
                        }
                        OperatorRequest::Logout(capability) => {
                            gate.logout(&capability).map(|_| OperatorReply::SignedOut)
                        }
                        OperatorRequest::Validate(capability) => gate
                            .require_capability(&capability, false)
                            .map(|_| OperatorReply::Touched),
                        OperatorRequest::Touch(capability) => {
                            gate.touch(&capability).map(|_| OperatorReply::Touched)
                        }
                        OperatorRequest::Command { command: ControlCommand::EngageEmergencyLock, .. } => gate
                            .command(None, ControlCommand::EngageEmergencyLock)
                            .map(OperatorReply::Control),
                        OperatorRequest::Command {
                            capability,
                            command,
                        } => gate
                            .command_if(capability.as_ref(), command, authorized)
                            .map(OperatorReply::Control),
                        OperatorRequest::Unlock {
                            capability,
                            password,
                            reason,
                        } => gate.unlock_emergency_if(&capability, password, reason, authorized).map(
                            |(capability, outcome)| OperatorReply::Unlock {
                                capability,
                                outcome,
                            },
                        ),
                    };
                    let current = actor_session.snapshot();
                    let result = if current != observed {
                        gate.close()?;
                        observed = current;
                        if independent { result } else { Err(AuthError::Failed.into()) }
                    } else {
                        result
                    };
                    // Private account event delivery is permitted only while
                    // a process-local authenticated session exists.
                    gate.service.event_sink = gate.auth.has_session().then(|| event_tx.clone());
                    let _ = message.reply.send(result);
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    gate.expire()?;
                    let _ = gate.service.reconcile_emergency(current_timestamp_ms());
                }
            }
            if gate.auth.has_session()
                && observed.permits_operator()
                && actor_session.snapshot() == observed
                && gate.service.replay_is_playing()
            {
                let _ = gate.service.step_replay(false);
            }
        }
        gate.close()
    });
    Ok((OperatorHandle { tx, session }, event_rx, join))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use argon2::password_hash::rand_core::{OsRng, RngCore};
    use zeroize::Zeroizing;

    fn random_string() -> Zeroizing<String> {
        let mut bytes = [0u8; 32];
        OsRng.try_fill_bytes(&mut bytes).unwrap();
        Zeroizing::new(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }
    fn password(secret: &str) -> Passphrase {
        Passphrase::new(secret.to_owned())
    }

    #[test]
    fn revoked_epoch_during_emergency_redacts_snapshot_and_preserves_lock() {
        let dir = std::env::temp_dir().join(format!("tide-emergency-epoch-{}", random_string().as_str()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = AppConfig::default();
        config.data_dir = dir.display().to_string();
        config.journal_path = dir.join("journal.sqlite").display().to_string();
        config.emergency_lock_path = dir.join("emergency.lock").display().to_string();
        let mut gate = AuthenticatedControlService::open(config).unwrap();
        let pass = random_string();
        gate.enroll(password(&pass), password(&pass)).unwrap();
        let cap = gate.login(password(&pass)).unwrap();
        let checks = std::cell::Cell::new(0);
        let response = gate.command_if(Some(&cap), ControlCommand::EngageEmergencyLock, || {
            checks.set(checks.get() + 1);
            checks.get() == 1
        }).unwrap();
        assert!(matches!(response, ControlResponse::EmergencyAcknowledged { locked: true }));
        assert!(!gate.auth.has_session());
        assert!(gate.service.oms.journal().unwrap().load_emergency_lock().unwrap());
        drop(gate);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn anonymous_emergency_failure_redacts_recovery_error_and_latches_journal() {
        let dir = std::env::temp_dir().join(format!("tide-emergency-blocked-{}", random_string().as_str()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = AppConfig::default();
        config.data_dir = dir.display().to_string();
        config.journal_path = dir.join("journal.sqlite").display().to_string();
        config.emergency_lock_path = dir.join("emergency.lock").display().to_string();
        drop(AuthenticatedControlService::open(config.clone()).unwrap());
        let mut mismatched = config.clone();
        mismatched.demo_capital = core_types::Money(config.demo_capital.0 / 2);
        let mut gate = AuthenticatedControlService::open(mismatched).unwrap();
        assert!(gate.service.oms.is_recovery_blocked());
        assert!(matches!(gate.command(None, ControlCommand::EngageEmergencyLock),
            Err(AppError::Internal(message)) if message == "Emergency lock could not be confirmed"));
        drop(gate);
        let gate = AuthenticatedControlService::open(config).unwrap();
        assert!(gate.service.oms.journal().unwrap().load_emergency_lock().unwrap());
        drop(gate);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn actor_requires_owner_and_redacts_signed_out_emergency() {
        let dir =
            std::env::temp_dir().join(format!("tide-auth-actor-{}", random_string().as_str()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = AppConfig::default();
        config.data_dir = dir.display().to_string();
        config.journal_path = dir.join("journal.jsonl").display().to_string();
        config.emergency_lock_path = dir.join("emergency.lock").display().to_string();
        let (mut monitor, session) = session_lock::SessionLockMonitor::start().unwrap();
        let epoch = session.snapshot();
        let (handle, _events, join) = spawn_operator_service(config.clone(), session).unwrap();
        assert!(matches!(
            handle.call(OperatorRequest::Status).unwrap(),
            OperatorReply::Status { enrolled: false }
        ));
        let anonymous = |command| OperatorRequest::Command {
            capability: None,
            command,
        };
        assert!(matches!(
            handle.call(anonymous(ControlCommand::ReadAccountSnapshot)),
            Err(AppError::Auth(AuthError::Failed))
        ));
        assert!(matches!(
            handle.call(anonymous(ControlCommand::StartSimulation)),
            Err(AppError::Auth(AuthError::Failed))
        ));
        let load_invalid_manifest = || ControlCommand::Replay(crate::ReplayCommand::LoadManifest(
            std::path::PathBuf::from("relative-replay-manifest.json"),
        ));
        assert!(matches!(
            handle.call(anonymous(load_invalid_manifest())),
            Err(AppError::Auth(AuthError::Failed))
        ));
        assert!(matches!(
            handle
                .call(anonymous(ControlCommand::EngageEmergencyLock))
                .unwrap(),
            OperatorReply::Control(ControlResponse::EmergencyAcknowledged { locked: true })
        ));
        let pass = random_string();
        assert!(matches!(
            handle
                .call(OperatorRequest::Enroll {
                    password: password(&pass),
                    confirmation: password(&pass)
                })
                .unwrap(),
            OperatorReply::Enrolled
        ));
        let OperatorReply::SignedIn(capability) = handle
            .call(OperatorRequest::Login(password(&pass)))
            .unwrap()
        else {
            panic!("expected authenticated capability");
        };
        let authorized = |command| OperatorRequest::Command {
            capability: Some(capability.clone()),
            command,
        };
        assert!(matches!(
            handle.call(authorized(load_invalid_manifest())),
            Err(AppError::Config(message)) if message.contains("absolute")
        ));
        assert!(matches!(
            handle.call(authorized(ControlCommand::Replay(crate::ReplayCommand::Inspect))).unwrap(),
            OperatorReply::Control(ControlResponse::Replay(None))
        ));
        assert!(
            matches!(handle.call(authorized(ControlCommand::ReadAccountSnapshot)).unwrap(), OperatorReply::Control(ControlResponse::Snapshot(snapshot)) if snapshot.emergency_lock)
        );
        assert!(matches!(
            handle.call(authorized(ControlCommand::UnlockEmergency {
                operator_authorized: true,
                reason: "test".into()
            })),
            Err(AppError::Auth(AuthError::Failed))
        ));
        let OperatorReply::Unlock {
            capability: renewed,
            outcome,
        } = handle
            .call(OperatorRequest::Unlock {
                capability: capability.clone(),
                password: password(&pass),
                reason: "isolated test".into(),
            })
            .unwrap()
        else {
            panic!("expected reauthenticated unlock response");
        };
        assert!(matches!(
            outcome.unwrap(),
            ControlResponse::EmergencyUnlocked { .. }
        ));
        assert!(matches!(
            handle.call(authorized(ControlCommand::ReadAccountSnapshot)),
            Err(AppError::Auth(AuthError::Failed))
        ));
        assert!(matches!(
            handle
                .call(OperatorRequest::Command {
                    capability: Some(renewed.clone()),
                    command: ControlCommand::StartSimulation
                })
                .unwrap(),
            OperatorReply::Control(ControlResponse::SimulationStarted { .. })
        ));
        assert!(matches!(
            handle
                .call(OperatorRequest::Logout(renewed.clone()))
                .unwrap(),
            OperatorReply::SignedOut
        ));
        assert!(matches!(
            handle.call(OperatorRequest::Command {
                capability: Some(renewed),
                command: ControlCommand::ReadCurrentSession
            }),
            Err(AppError::Auth(AuthError::Failed))
        ));
        let OperatorReply::SignedIn(new_capability) = handle
            .call(OperatorRequest::Login(password(&pass)))
            .unwrap()
        else {
            panic!("expected new capability");
        };
        assert!(
            matches!(handle.call(OperatorRequest::Command { capability: Some(new_capability.clone()), command: ControlCommand::ReadCurrentSession }).unwrap(), OperatorReply::Control(ControlResponse::Session(session)) if session.status == SessionStatus::Paused)
        );
        monitor.shutdown();
        assert!(matches!(
            handle.call_at(epoch, OperatorRequest::Command {
                capability: Some(new_capability),
                command: ControlCommand::ResumeSimulation,
            }),
            Err(AppError::Auth(AuthError::Failed))
        ));
        assert!(matches!(
            handle.call(OperatorRequest::Login(password(&pass))),
            Err(AppError::Auth(AuthError::Failed))
        ));
        assert!(matches!(
            handle.call(anonymous(ControlCommand::EngageEmergencyLock)).unwrap(),
            OperatorReply::Control(ControlResponse::EmergencyAcknowledged { locked: true })
        ));
        drop(handle);
        join.join().unwrap().unwrap();
        let mut gate = AuthenticatedControlService::open(config).unwrap();
        let capability = gate.login(password(&pass)).unwrap();
        let checks = std::cell::Cell::new(0);
        assert!(matches!(
            gate.unlock_emergency_if(&capability, password(&pass), "interrupted reauthentication".into(), || {
                checks.set(checks.get() + 1);
                checks.get() == 1
            }),
            Err(AppError::Auth(AuthError::Failed))
        ));
        assert!(gate.service.oms.journal().unwrap().load_emergency_lock().unwrap());
        assert!(matches!(
            gate.command(Some(&capability), ControlCommand::ReadCurrentSession),
            Err(AppError::Auth(AuthError::Failed))
        ));
        drop(gate);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn authenticated_cohort_identity_is_distinct_and_stable() {
        let dir = std::env::temp_dir().join(format!("tide-auth-cohort-{}", random_string().as_str()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = AppConfig::default();
        config.data_dir = dir.display().to_string();
        config.journal_path = dir.join("journal.sqlite").display().to_string();
        config.emergency_lock_path = dir.join("emergency.lock").display().to_string();

        let mut gate_a = AuthenticatedControlService::open(config.clone()).unwrap();
        let pass = random_string();
        gate_a.enroll(password(&pass), password(&pass)).unwrap();
        let cap = gate_a.login(password(&pass)).unwrap();
        let id_a = gate_a.cohort_identity();
        assert!(id_a.starts_with("4:auth:"), "cohort_identity must be length-prefixed: got {id_a}");
        assert!(!id_a.contains('/'));
        assert!(!id_a.contains('\\'));

        // Stable across push_activity.
        let _ = gate_a.command(Some(&cap), ControlCommand::ReadAccountSnapshot);
        assert_eq!(gate_a.cohort_identity(), id_a);

        // Distinct instance on the same config/session gets a different cohort id.
        let dir_b = std::env::temp_dir().join(format!("tide-auth-cohort-b-{}", random_string().as_str()));
        std::fs::create_dir_all(&dir_b).unwrap();
        let mut config_b = AppConfig::default();
        config_b.data_dir = dir_b.display().to_string();
        config_b.journal_path = dir_b.join("journal.sqlite").display().to_string();
        config_b.emergency_lock_path = dir_b.join("emergency.lock").display().to_string();
        let mut gate_b = AuthenticatedControlService::open(config_b).unwrap();
        gate_b.enroll(password(&pass), password(&pass)).unwrap();
        let _cap_b = gate_b.login(password(&pass)).unwrap();
        let id_b = gate_b.cohort_identity();
        assert_ne!(id_a, id_b, "distinct instances must have distinct cohort ids");

        // encode_cohort_id injectivity across ':' boundaries (auth namespace).
        assert_ne!(
            crate::supervisor::encode_cohort_id("auth", &["a:b", "c"]),
            crate::supervisor::encode_cohort_id("auth", &["a", "b:c"])
        );
        assert_ne!(
            crate::supervisor::encode_cohort_id("auth", &["ns", ""]),
            crate::supervisor::encode_cohort_id("auth", &["ns"])
        );

        drop(gate_a);
        drop(gate_b);
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(dir_b).unwrap();
    }
}
