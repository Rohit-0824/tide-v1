//! Offline replay commands on the existing ControlService. MARKET playback
//! only: no strategy evaluation, liquidity, or order entry is implied.
use super::*;
use market_data::replay::{
    CsvReplay, ReplayBatch, ReplayClock, ReplayError, ReplaySessionStatus, ReplaySessionWindow,
    ReplaySpeed, ReplayState, MAX_TAPE_BYTES,
};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::time::Instant;

#[derive(Clone, Debug, Deserialize)]
pub struct ReplayRegistration {
    pub path: PathBuf,
    pub expected_sha256: String,
    pub stream_id: StreamId,
    pub instrument: RawInstrumentMetadata,
    pub session: ReplaySessionWindow,
    pub max_gap_ms: u64,
}

#[derive(Clone, Debug)]
pub enum ReplayCommand {
    Load(Box<ReplayRegistration>),
    LoadManifest(PathBuf),
    Inspect,
    Play(ReplaySpeed),
    Pause,
    Step,
    Stop,
    Rewind,
    Close,
    SetPaperMatching(bool),
}

fn verify_replay_path(path: &Path) -> Result<(), AppError> {
    if !path.is_absolute() {
        return Err(AppError::Config("replay paths must be absolute".into()));
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err(AppError::Config("replay paths must use a drive path; UNC and device paths are refused".into()));
        }
    }
    reject_reparse_components(path)?;
    Ok(())
}

impl ReplayRegistration {
    fn from_manifest(path: &Path) -> Result<Self, AppError> {
        verify_replay_path(path)?;
        let source = File::open(path)?;
        if !source.metadata()?.is_file() {
            return Err(AppError::Config("replay manifest must be a file".into()));
        }
        let mut input = Vec::new();
        source.take(16_385).read_to_end(&mut input)?;
        if input.len() > 16_384 {
            return Err(AppError::Config("replay manifest exceeds 16 KiB".into()));
        }
        Ok(serde_json::from_slice(&input)?)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ReplayView {
    pub run_id: u64,
    pub state: ReplayState,
    pub source_class: SourceClass,
    pub dataset_sha256: String,
    pub calendar_version: String,
    pub session_status: ReplaySessionStatus,
    pub clock_ms: u64,
    pub last_receive_ms: Option<u64>,
    pub frames_applied: u64,
    pub gaps: u64,
    pub fault: Option<String>,
    /// Source-scoped cohort identity derived from `(stream_id, instrument_id)`.
    /// Distinct per replay data source; never reused across disjoint sources.
    pub cohort_id: String,
    /// Monotonic cohort sequence bumped on every successfully applied cohort batch.
    pub cohort_seq: u64,
}

pub(super) struct ActiveReplay {
    registration: ReplayRegistration,
    tape: CsvReplay<BufReader<File>>,
    clock: ReplayClock,
    monotonic_origin: Instant,
    last_receive_ms: Option<u64>,
    frames_applied: u64,
    cohort_seq: u64,
    instance_nonce: String,
    paper_matching_enabled: bool,
    gaps: u64,
    fault: Option<String>,
}

impl ActiveReplay {
    fn open(registration: ReplayRegistration, run_id: u64) -> Result<Self, AppError> {
        if registration.expected_sha256.len() != 64
            || !registration.expected_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(AppError::Config("replay requires a valid dataset SHA-256".into()));
        }
        verify_replay_path(&registration.path)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ: pin the verified bytes against outside writes
            // and replacement for the lifetime of this Windows replay.
            options.share_mode(1);
        }
        let mut file = options.open(&registration.path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_TAPE_BYTES as u64 {
            return Err(ReplayError::Bound.into());
        }
        let mut hash = Sha256::new();
        let mut remaining = MAX_TAPE_BYTES as u64;
        let mut buffer = [0; 16 * 1024];
        loop {
            let bytes = file.read(&mut buffer)?;
            if bytes == 0 {
                break;
            }
            remaining = remaining.checked_sub(bytes as u64).ok_or(ReplayError::Bound)?;
            hash.update(&buffer[..bytes]);
        }
        let digest = format!("{:x}", hash.finalize());
        if !digest.eq_ignore_ascii_case(&registration.expected_sha256) {
            return Err(AppError::Config("replay dataset SHA-256 mismatch".into()));
        }
        file.seek(SeekFrom::Start(0))?;
        let mut tape = CsvReplay::new(
            BufReader::new(file), registration.stream_id.clone(),
            registration.instrument.instrument_id.clone(), registration.instrument.source_class,
            registration.session.clone(), registration.max_gap_ms,
        )?;
        let start = tape.next_receive_ms()?.ok_or(ReplayError::Empty)?;
        Ok(Self {
            registration,
            tape,
            clock: ReplayClock::new(run_id, start)?,
            monotonic_origin: Instant::now(),
            last_receive_ms: None,
            frames_applied: 0,
            cohort_seq: 0,
            instance_nonce: crate::supervisor::generate_instance_nonce()?,
            paper_matching_enabled: false,
            gaps: 0,
            fault: None,
        })
    }

    fn elapsed_ns(&self) -> u64 {
        u64::try_from(self.monotonic_origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn view(&self) -> ReplayView {
        let event_time = self.last_receive_ms.unwrap_or_else(|| self.clock.now_ms());
        ReplayView {
            run_id: self.clock.run_id(),
            state: self.clock.state(),
            source_class: self.registration.instrument.source_class,
            dataset_sha256: self.registration.expected_sha256.to_ascii_lowercase(),
            calendar_version: self.registration.session.calendar_version.clone(),
            session_status: self.registration.session.status_at(event_time),
            clock_ms: self.clock.now_ms(),
            last_receive_ms: self.last_receive_ms,
            frames_applied: self.frames_applied,
            gaps: self.gaps,
            fault: self.fault.clone(),
            cohort_id: crate::supervisor::encode_cohort_id("replay", &[
                &self.clock.run_id().to_string(),
                &self.instance_nonce,
                self.registration.stream_id.as_str(),
                self.registration.instrument.instrument_id.as_str(),
            ]),
            cohort_seq: self.cohort_seq,
        }
    }

    fn next(&mut self, manual: bool) -> Result<Option<ReplayBatch>, AppError> {
        if self.fault.is_some() {
            return Err(ReplayError::Faulted.into());
        }
        if manual {
            if !matches!(self.clock.state(), ReplayState::Ready | ReplayState::Paused) {
                return Err(ReplayError::ClockState.into());
            }
        } else {
            self.clock.advance(self.elapsed_ns())?;
        }
        let Some(next) = self.tape.next_receive_ms()? else {
            self.clock.finish();
            return Ok(None);
        };
        if manual {
            if self.clock.now_ns() <= next * 1_000_000 {
                self.clock.step_to(next)?;
            }
        } else if next > self.clock.now_ms() {
            return Ok(None);
        }
        Ok(self.tape.next_batch()?)
    }
}

impl ControlService {
    fn reset_replay_market(&mut self) -> Result<(), AppError> {
        self.normalizer = Normalizer::with_registry(
            MarketDataConfig::new(self.config.risk.max_mark_age_ms.min(HARD_MAX_MARK_AGE_MS))?,
            InstrumentRegistry::new(),
        );
        self.mark_bindings.clear();
        self.market_observations.clear();
        self.ohlc_bars.clear();
        self.market_generation += 1;
        Ok(())
    }

    fn install_replay(
        &mut self,
        registration: ReplayRegistration,
        still_authorized: &dyn Fn() -> bool,
    ) -> Result<(), AppError> {
        self.check_recovery_and_emergency()?;
        if self.feed_binding.is_some() {
            return Err(AppError::InvalidTransition(
                "stop the market feed before opening replay".into(),
            ));
        }
        if self.session.status != SessionStatus::Idle
            || self.oms.orders_sorted().iter().any(|order| {
                order.state.is_active() || order.state == OrderState::Unknown
            })
            || !self.oms.ledger().positions().is_empty()
        {
            return Err(AppError::InvalidTransition("replay requires an idle, flat paper account with no active orders".into()));
        }
        let run_id = self.replay_run_id.checked_add(1).ok_or(ReplayError::ClockTime)?;
        let metadata = InstrumentMetadata::new(registration.instrument.clone())?;
        let replay = ActiveReplay::open(registration, run_id)?;
        // File validation may outlast the workstation epoch that admitted it.
        if !still_authorized() {
            return Err(crate::auth::AuthError::Failed.into());
        }
        self.reset_replay_market()?;
        self.normalizer.register_instrument(metadata)?;
        self.replay_run_id = run_id;
        self.replay = Some(replay);
        Ok(())
    }

    pub(super) fn pause_replay(&mut self) -> Result<(), AppError> {
        if let Some(replay) = &mut self.replay {
            if replay.clock.state() == ReplayState::Running {
                replay.clock.pause(replay.elapsed_ns())?;
            }
        }
        Ok(())
    }

    fn apply_replay_cohort(&mut self, replay: &mut ActiveReplay, manual: bool) -> Result<(), AppError> {
        let Some(batch) = replay.next(manual)? else {
            return Ok(());
        };
        if batch.frames[0].gap_before {
            self.normalizer.reset_stream(
                replay.registration.stream_id.as_str(),
                replay.registration.instrument.instrument_id.as_str(),
            );
            self.market_observations.remove(replay.registration.instrument.instrument_id.as_str());
            self.market_generation += 1;
            replay.gaps += 1;
        }
        for chunk in batch.frames.chunks(MAX_MARKET_EVENTS_PER_BATCH) {
            self.apply_market_events(
                chunk.iter().map(|frame| frame.event.clone()).collect(),
                batch.receive_ms,
                None,
            )?;
        }
        replay.last_receive_ms = Some(batch.receive_ms);
        replay.frames_applied += batch.frames.len() as u64;
        replay.cohort_seq = replay.cohort_seq.checked_add(1).ok_or(ReplayError::ClockTime)?;
        if replay.paper_matching_enabled {
            let gap_before = batch.frames[0].gap_before;
            let session_status = replay.registration.session.status_at(batch.receive_ms);
            let (allow_entries, allow_exits) = match session_status {
                ReplaySessionStatus::Open => (true, true),
                ReplaySessionStatus::ExitOnly => (false, true),
                ReplaySessionStatus::BeforeOpen | ReplaySessionStatus::Closed => (false, false),
            };
            let mark = self.normalizer.usable_mark_at(
                replay.registration.stream_id.as_str(),
                replay.registration.instrument.instrument_id.as_str(),
                batch.receive_ms,
            );
            let input = oms::ReplayCohortInput {
                run_id: replay.clock.run_id(),
                cohort_seq: replay.cohort_seq,
                dataset_sha256: &replay.registration.expected_sha256,
                receive_ms: batch.receive_ms,
                now_ns: batch.receive_ms.saturating_mul(1_000_000),
                symbol: replay.registration.instrument.instrument_id.as_str(),
                best_bid: mark.and_then(|m| m.bids().first().copied()),
                best_ask: mark.and_then(|m| m.asks().first().copied()),
                allow_entries,
                allow_exits,
                market_invalid: gap_before || replay.fault.is_some() || mark.is_none(),
                max_eligible_order_id: None,
            };
            self.oms.match_replay_cohort(&input)?;
        }
        Ok(())
    }

    pub(super) fn step_replay(&mut self, manual: bool) -> Result<(), AppError> {
        if self.emergency_locked() {
            self.pause_replay()?;
            return Err(AppError::EmergencyLock);
        }
        let Some(mut replay) = self.replay.take() else {
            return Err(AppError::InvalidTransition("no replay loaded".into()));
        };
        let result = self.apply_replay_cohort(&mut replay, manual);
        if let Err(error) = &result {
            if !matches!(error, AppError::Replay(ReplayError::ClockState | ReplayError::Faulted)) {
                replay.fault = Some(error.to_string());
                replay.clock.stop();
                self.normalizer.reset_stream(
                    replay.registration.stream_id.as_str(),
                    replay.registration.instrument.instrument_id.as_str(),
                );
                self.market_observations.remove(replay.registration.instrument.instrument_id.as_str());
                self.market_generation += 1;
            }
        }
        self.replay = Some(replay);
        result
    }

    pub(super) fn replay_is_playing(&self) -> bool {
        self.replay.as_ref().is_some_and(|replay| replay.clock.state() == ReplayState::Running)
    }

    pub(super) fn replay_market_time(&self) -> Option<u64> {
        self.replay.as_ref().map(|replay| replay.clock.now_ms())
    }

    pub(super) fn handle_replay(
        &mut self,
        command: ReplayCommand,
        still_authorized: &dyn Fn() -> bool,
    ) -> Result<ControlResponse, AppError> {
        match command {
            ReplayCommand::Load(registration) => {
                if self.replay.is_some() {
                    return Err(AppError::InvalidTransition("close the existing replay before loading another dataset".into()));
                }
                self.install_replay(*registration, still_authorized)?;
            }
            ReplayCommand::LoadManifest(path) => {
                if self.replay.is_some() {
                    return Err(AppError::InvalidTransition("close the existing replay before loading another dataset".into()));
                }
                self.install_replay(ReplayRegistration::from_manifest(&path)?, still_authorized)?;
            }
            ReplayCommand::Rewind => {
                let replay = self.replay.as_ref().ok_or(ReplayError::ClockState)?;
                if !matches!(replay.clock.state(), ReplayState::Stopped | ReplayState::Finished) {
                    return Err(ReplayError::ClockState.into());
                }
                self.install_replay(replay.registration.clone(), still_authorized)?;
            }
            ReplayCommand::Close => {
                if self.replay.is_some() {
                    self.reset_replay_market()?;
                    self.replay = None;
                }
            }
            ReplayCommand::Step => self.step_replay(true)?,
            ReplayCommand::Pause => self.pause_replay()?,
            ReplayCommand::Play(speed) => {
                if self.emergency_locked() {
                    return Err(AppError::EmergencyLock);
                }
                let replay = self.replay.as_mut().ok_or(ReplayError::ClockState)?;
                if replay.fault.is_some() {
                    return Err(ReplayError::Faulted.into());
                }
                if !matches!(replay.clock.state(), ReplayState::Ready | ReplayState::Paused) {
                    return Err(ReplayError::ClockState.into());
                }
                replay.clock.set_speed(speed)?;
                replay.clock.start(replay.elapsed_ns())?;
            }
            ReplayCommand::Stop => {
                let replay = self.replay.as_mut().ok_or(ReplayError::ClockState)?;
                replay.clock.stop();
            }
            ReplayCommand::SetPaperMatching(enabled) => {
                let replay = self.replay.as_mut().ok_or(ReplayError::ClockState)?;
                replay.paper_matching_enabled = enabled;
            }
            ReplayCommand::Inspect => {}
        }
        Ok(ControlResponse::Replay(self.replay.as_ref().map(ActiveReplay::view)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_control_checks_provenance_cohorts_and_calendar() {
        let dir = std::env::temp_dir().join(format!("tide-replay-control-{}", generate_session_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,90,100,101,5,5\n100,92,101,102,5,5\n600,590,102,103,5,5\n1500,1499,103,104,5,5\n";
        let tape = dir.join("tape.csv");
        std::fs::write(&tape, data).unwrap();
        let config = AppConfig {
            data_dir: dir.display().to_string(),
            journal_path: dir.join("journal.sqlite").display().to_string(),
            emergency_lock_path: dir.join("emergency.lock").display().to_string(),
            ..AppConfig::default()
        };
        let mut service = ControlService::open(config).unwrap();
        let mut registration = ReplayRegistration {
            path: tape,
            expected_sha256: "0".repeat(64),
            stream_id: StreamId::new("fixture").unwrap(),
            instrument: RawInstrumentMetadata {
                instrument_id: InstrumentId::new("TCS").unwrap(),
                source_class: SourceClass::Synthetic,
                tick_size_paise: 1,
                lot_size_shares: 1,
                lower_circuit_paise: None,
                upper_circuit_paise: None,
                valid_from_ms: 0,
                valid_until_ms: None,
            },
            session: ReplaySessionWindow {
                calendar_version: "synthetic-test-v1".into(),
                open_ms: 100,
                entry_cutoff_ms: 550,
                close_ms: 1_500,
                verified_open_session: true,
            },
            max_gap_ms: 550,
        };
        assert!(matches!(
            service.handle_command_now(ControlCommand::Replay(ReplayCommand::Load(Box::new(registration.clone())))),
            Err(AppError::Config(message)) if message.contains("SHA-256 mismatch")
        ));
        registration.expected_sha256 = format!("{:x}", Sha256::digest(data));
        let manifest = dir.join("manifest.json");
        std::fs::write(&manifest, serde_json::to_vec(&serde_json::json!({
            "path": registration.path,
            "expected_sha256": registration.expected_sha256,
            "stream_id": registration.stream_id,
            "instrument": registration.instrument,
            "session": registration.session,
            "max_gap_ms": registration.max_gap_ms,
        })).unwrap()).unwrap();
        let checks = std::cell::Cell::new(0);
        assert!(matches!(
            service.handle_command_if(
                ControlCommand::Replay(ReplayCommand::LoadManifest(manifest.clone())),
                0,
                &|| {
                    checks.set(checks.get() + 1);
                    checks.get() == 1
                },
            ),
            Err(AppError::Auth(crate::auth::AuthError::Failed))
        ));
        assert!(service.replay.is_none());
        assert_eq!(service.replay_run_id, 0);
        service.handle_command_now(ControlCommand::Replay(ReplayCommand::LoadManifest(manifest))).unwrap();
        assert!(service.handle_command_now(ControlCommand::StartSimulation).is_err());

        let step = |service: &mut ControlService| match
            service.handle_command_now(ControlCommand::Replay(ReplayCommand::Step)).unwrap()
        {
            ControlResponse::Replay(Some(view)) => view,
            _ => panic!("expected loaded replay"),
        };
        let first = step(&mut service);
        assert_eq!((first.frames_applied, first.last_receive_ms, first.session_status), (2, Some(100), ReplaySessionStatus::Open));
        let second = step(&mut service);
        assert_eq!((second.frames_applied, second.gaps, second.session_status), (3, 0, ReplaySessionStatus::ExitOnly));
        let third = step(&mut service);
        assert_eq!((third.frames_applied, third.gaps, third.session_status), (4, 1, ReplaySessionStatus::Closed));
        assert_eq!(step(&mut service).state, ReplayState::Finished);
        service.handle_command_now(ControlCommand::Replay(ReplayCommand::Rewind)).unwrap();
        let replayed = step(&mut service);
        assert_eq!((replayed.run_id, replayed.frames_applied, replayed.last_receive_ms), (2, 2, Some(100)));
        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replay_cohort_id_is_collision_free_and_stable() {
        let dir = std::env::temp_dir().join(format!("tide-replay-cohort-{}", generate_session_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,90,100,101,5,5\n";
        let tape = dir.join("tape.csv");
        std::fs::write(&tape, data).unwrap();
        let sha = format!("{:x}", Sha256::digest(data));
        let config = AppConfig {
            data_dir: dir.display().to_string(),
            journal_path: dir.join("journal.sqlite").display().to_string(),
            emergency_lock_path: dir.join("emergency.lock").display().to_string(),
            ..AppConfig::default()
        };
        let manifest = dir.join("manifest.json");
        std::fs::write(
            &manifest,
            serde_json::to_vec(&serde_json::json!({
                "path": tape,
                "expected_sha256": sha,
                "stream_id": "fixture",
                "instrument": {
                    "instrument_id": "TCS",
                    "source_class": "Synthetic",
                    "tick_size_paise": 1,
                    "lot_size_shares": 1,
                    "lower_circuit_paise": null,
                    "upper_circuit_paise": null,
                    "valid_from_ms": 0,
                    "valid_until_ms": null
                },
                "session": {
                    "calendar_version": "synthetic-test-v1",
                    "open_ms": 100,
                    "entry_cutoff_ms": 500,
                    "close_ms": 1000,
                    "verified_open_session": true
                },
                "max_gap_ms": 600
            }))
            .unwrap(),
        )
        .unwrap();

        let mut service = ControlService::open(config.clone()).unwrap();
        service.handle_command_now(ControlCommand::Replay(ReplayCommand::LoadManifest(manifest))).unwrap();
        let step = |service: &mut ControlService| match
            service.handle_command_now(ControlCommand::Replay(ReplayCommand::Step)).unwrap()
        {
            ControlResponse::Replay(Some(view)) => view,
            _ => panic!("expected loaded replay"),
        };
        let first = step(&mut service);
        // cohort_id must be length-prefixed, injective, and contain no path substring.
        assert!(first.cohort_id.starts_with("6:replay:"));
        assert_ne!(first.cohort_id, "");
        assert!(!first.cohort_id.contains('/'));
        assert!(!first.cohort_id.contains('\\'));
        assert!(first.cohort_seq > 0);

        // encode_cohort_id injectivity across ':' boundaries (replay namespace).
        assert_ne!(
            crate::supervisor::encode_cohort_id("replay", &["a:b", "c"]),
            crate::supervisor::encode_cohort_id("replay", &["a", "b:c"])
        );
        assert_ne!(
            crate::supervisor::encode_cohort_id("replay", &["ns", ""]),
            crate::supervisor::encode_cohort_id("replay", &["ns"])
        );

        drop(service);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replay_paper_matching_persists_run_id_and_respects_session_window() {
        let dir = std::env::temp_dir().join(format!("tide-replay-match-{}", generate_session_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = b"now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n100,95,100,101,5,5\n600,595,102,103,5,5\n";
        let tape = dir.join("tape.csv");
        std::fs::write(&tape, data).unwrap();
        let sha = format!("{:x}", Sha256::digest(data));
        let config = AppConfig {
            data_dir: dir.display().to_string(),
            journal_path: dir.join("journal.sqlite").display().to_string(),
            emergency_lock_path: dir.join("emergency.lock").display().to_string(),
            ..AppConfig::default()
        };
        let manifest = dir.join("manifest.json");
        std::fs::write(
            &manifest,
            serde_json::to_vec(&serde_json::json!({
                "path": tape,
                "expected_sha256": sha,
                "stream_id": "fixture",
                "instrument": {
                    "instrument_id": "TCS",
                    "source_class": "Synthetic",
                    "tick_size_paise": 1,
                    "lot_size_shares": 1,
                    "lower_circuit_paise": null,
                    "upper_circuit_paise": null,
                    "valid_from_ms": 0,
                    "valid_until_ms": null
                },
                "session": {
                    "calendar_version": "synthetic-test-v1",
                    "open_ms": 100,
                    "entry_cutoff_ms": 500,
                    "close_ms": 1000,
                    "verified_open_session": true
                },
                "max_gap_ms": 600
            }))
            .unwrap(),
        )
        .unwrap();

        let mut service = ControlService::open(config.clone()).unwrap();
        assert_eq!(service.replay_run_id, 0);
        service
            .handle_command_now(ControlCommand::Replay(ReplayCommand::LoadManifest(
                manifest.clone(),
            )))
            .unwrap();
        service
            .handle_command_now(ControlCommand::Replay(ReplayCommand::SetPaperMatching(true)))
            .unwrap();
        service
            .handle_command_now(ControlCommand::Replay(ReplayCommand::Step))
            .unwrap();
        assert_eq!(service.replay_run_id, 1);
        assert_eq!(service.oms.max_matcher_run_id(), 1);
        service
            .handle_command_now(ControlCommand::Replay(ReplayCommand::Close))
            .unwrap();
        drop(service);

        let reopened = ControlService::open(config).unwrap();
        assert_eq!(reopened.replay_run_id, 1);
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn replay_rejects_unc_paths_without_opening_them() {
        assert!(matches!(
            verify_replay_path(Path::new(r"\\example.invalid\paper\manifest.json")),
            Err(AppError::Config(message)) if message.contains("UNC")
        ));
    }
}
