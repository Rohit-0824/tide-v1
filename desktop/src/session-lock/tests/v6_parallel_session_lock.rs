#![deny(unsafe_code)]

//! Parallel verification suite: `session-lock` safe public state transitions
//! without spawning native WTS notification windows.
//!
//! NOT executed locally under workspace resource restrictions.

use session_lock::{MonitorError, SessionState};

#[test]
fn unavailable_session_state_permanently_blocks_operator() {
    let state = SessionState::unavailable();
    let snap = state.snapshot();
    assert!(snap.monitor_failed());
    assert!(!snap.permits_operator());

    // Repeated invalidation stays idempotent and keeps the failed snapshot stable.
    state.invalidate();
    let snap_after = state.snapshot();
    assert_eq!(snap_after, snap);
    assert!(snap_after.monitor_failed());
    assert!(!snap_after.permits_operator());
}

#[test]
fn monitor_error_display_covers_all_variants() {
    let variants = [
        MonitorError::AlreadyRunning,
        MonitorError::Window("hwnd".to_string()),
        MonitorError::Registration("wts".to_string()),
        MonitorError::Thread("spawn".to_string()),
    ];
    for err in variants {
        let msg = err.to_string();
        assert!(!msg.trim().is_empty(), "empty Display output for {err:?}");
    }
}
