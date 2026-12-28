#![forbid(unsafe_code)]

//! Parallel verification suite: emergency stop precedence in `supervisor_resume`,
//! `RuntimeHealthGuard` drift/saturation/suspend transitions (including backward
//! wall-clock drift), and feed-supervisor polling before the health gate.
//!
//! Prepared independently on `feat/v6-parallel-verification-prep`.
//! NOT executed locally under workspace resource restrictions.

use hft_app::{
    AppConfig, AppError, ControlCommand, ControlService, RuntimeHealthConfig, RuntimeHealthGuard,
    RuntimeHealthState, SessionStatus,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn setup_service(label: &str) -> (PathBuf, ControlService) {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tide-v6-par-sup-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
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

#[test]
fn runtime_health_guard_detects_heartbeat_forward_backward_drift_queue_and_sticky_suspend() {
    let cfg = RuntimeHealthConfig {
        heartbeat_timeout_ms: 5_000,
        max_clock_drift_ms: 2_000,
        max_queue_depth: 4,
        suspend_gap_ms: 15_000,
    };
    let mut guard = RuntimeHealthGuard::new(cfg);

    assert_eq!(
        guard.evaluate(1_000, 1_000, 1_000, 1_000, 0),
        RuntimeHealthState::Healthy
    );

    // Heartbeat silence exceeding threshold.
    assert_eq!(
        guard.evaluate(7_000, 7_000, 1_000, 6_000, 0),
        RuntimeHealthState::HeartbeatLost { silence_ms: 6_000 }
    );

    // Forward wall-clock drift exceeding threshold (monotonic +1000, wall +5000 -> drift 4000).
    assert_eq!(
        guard.evaluate(8_000, 12_000, 8_000, 7_000, 0),
        RuntimeHealthState::ClockDriftExceeded { drift_ms: 4_000 }
    );

    // Backward wall-clock jump exceeding threshold (monotonic +1000, wall -3000 -> drift 4000).
    assert_eq!(
        guard.evaluate(9_000, 9_000, 9_000, 8_000, 0),
        RuntimeHealthState::ClockDriftExceeded { drift_ms: 4_000 }
    );

    // Queue saturation at exact limit.
    assert_eq!(
        guard.evaluate(10_000, 10_000, 10_000, 9_000, 4),
        RuntimeHealthState::QueueSaturated { depth: 4, limit: 4 }
    );

    // Suspend gap latches `reauth_required` even after subsequent healthy samples.
    assert_eq!(
        guard.evaluate(30_000, 30_000, 30_000, 10_000, 0),
        RuntimeHealthState::SuspendReauthRequired { gap_ms: 20_000 }
    );
    assert!(guard.reauth_required());
    assert_eq!(
        guard.evaluate(31_000, 31_000, 31_000, 30_000, 0),
        RuntimeHealthState::SuspendReauthRequired { gap_ms: 1_000 }
    );

    // Requires BOTH operator re-authorization AND fresh market state.
    assert!(guard
        .require_fresh_state_and_reauth_after_suspend(false, true)
        .is_err());
    assert!(guard
        .require_fresh_state_and_reauth_after_suspend(true, false)
        .is_err());
    assert!(guard.reauth_required());
    assert!(guard
        .require_fresh_state_and_reauth_after_suspend(true, true)
        .is_ok());
    assert!(!guard.reauth_required());
}

#[test]
fn emergency_lock_takes_precedence_over_paused_check_in_supervisor_resume() {
    let (dir, mut svc) = setup_service("emerg-precedence");

    // Start simulation so session is Running (not Paused).
    svc.handle_command(ControlCommand::StartSimulation, 100)
        .unwrap();
    svc.handle_command(ControlCommand::EngageEmergencyLock, 200)
        .unwrap();

    // Even when NOT in Paused state, emergency lock must be reported first.
    let err_running = svc
        .supervisor_resume(300, &|| true, false)
        .expect_err("emergency lock must reject supervisor_resume");
    assert!(
        matches!(err_running, AppError::EmergencyLock),
        "expected AppError::EmergencyLock, got {err_running:?}"
    );

    // Also verify readiness reports emergency_clear == false even when authorized.
    let readiness = svc.check_supervisor_readiness(300, &|| true, false);
    assert!(!readiness.emergency_clear);
    assert!(!readiness.is_ready());

    drop(svc);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn suspend_gap_blocks_risk_increasing_commands_until_reauthorized_and_fresh() {
    let (dir, mut svc) = setup_service("suspend-cmds");

    svc.handle_command(ControlCommand::StartSimulation, 100)
        .unwrap();
    assert_eq!(
        svc.evaluate_runtime_health(1_000, 1_000, 0),
        RuntimeHealthState::Healthy
    );

    // 25 s gap exceeds default 15 s suspend threshold -> auto-pause and latch.
    let outcome = svc.supervisor_tick(26_000, 0, &|| true, &[]).unwrap();
    assert!(outcome.auto_paused);
    assert_eq!(outcome.session_status, SessionStatus::Paused);
    assert!(svc.runtime_health_reauth_required());

    for cmd in [
        ControlCommand::StartSimulation,
        ControlCommand::ResumeSimulation,
        ControlCommand::RunDemoScenario,
    ] {
        let err = svc
            .handle_command(cmd, 26_100)
            .expect_err("suspend latch must block risk-increasing command");
        assert!(matches!(err, AppError::InvalidTransition(_)));
    }

    assert!(svc.acknowledge_suspend_reauth(false, true).is_err());
    assert!(svc.acknowledge_suspend_reauth(true, false).is_err());
    assert!(svc.acknowledge_suspend_reauth(true, true).is_ok());
    assert!(!svc.runtime_health_reauth_required());

    let resumed = svc
        .supervisor_resume(26_200, &|| true, false)
        .expect("resume allowed after latch cleared");
    assert_eq!(resumed.status, SessionStatus::Running);

    drop(svc);
    let _ = std::fs::remove_dir_all(dir);
}
