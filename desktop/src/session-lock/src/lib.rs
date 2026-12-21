#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]
//! Minimal, audited Windows session-lock notification adapter.
//!
//! The safe public surface starts a monitor, publishes session state, reports
//! health and performs a controlled shutdown. Every Win32 FFI call lives in the
//! private [`platform`] module; no window handle, pointer or arbitrary FFI
//! operation is exposed to the application.
//!
//! An epoch change invalidates existing operator authorization. Returning to
//! an available session never authenticates the operator automatically.

mod platform;

use std::fmt;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

/// Native Windows session transitions that matter for local authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionEvent {
    /// The workstation was locked (`WTS_SESSION_LOCK`).
    Locked,
    /// The workstation was unlocked (`WTS_SESSION_UNLOCK`). This never
    /// re-authenticates the operator by itself.
    Unlocked,
}

/// An atomic observation of both the authorization epoch and availability.
/// Even if lock and unlock both arrive between reads, the epoch changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionSnapshot(u64);

impl SessionSnapshot {
    pub fn permits_operator(self) -> bool {
        self.0 & 3 == 0
    }

    pub fn monitor_failed(self) -> bool {
        self.0 & 3 == 2
    }
}

/// Read-only authorization observation shared with the actor and renderer.
#[derive(Clone)]
pub struct SessionState(Arc<AtomicU64>);

impl SessionState {
    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1)))
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot(self.0.load(Ordering::SeqCst))
    }

    /// A permanently closed observation for consumers that can still perform
    /// unauthenticated safety actions when the monitor failed to initialize.
    pub fn unavailable() -> Self {
        Self(Arc::new(AtomicU64::new(2)))
    }

    fn publish(&self, status: u64) {
        let _ = self.0.try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            if current & 3 == status || SessionSnapshot(current).monitor_failed() {
                return None;
            }
            Some((current & !3).checked_add(4).map_or(u64::MAX - 1, |next| next | status))
        });
    }

    fn transition(&self, event: SessionEvent) {
        self.publish(match event {
            SessionEvent::Locked => 1,
            SessionEvent::Unlocked => 0,
        });
    }

    /// Permanently closes authorization for this observation.
    pub fn invalidate(&self) {
        self.publish(2);
    }
}

/// Initialization failure. A caller that requires lock monitoring must treat
/// this as a privileged-authorization failure, not as a warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorError {
    /// Only one monitor may own the notification window at a time.
    AlreadyRunning,
    /// The hidden notification window could not be created.
    Window(String),
    /// `WTSRegisterSessionNotification` failed.
    Registration(String),
    /// The notification thread could not be spawned or did not initialize.
    Thread(String),
}

impl fmt::Display for MonitorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MonitorError::AlreadyRunning => {
                write!(f, "a session-lock monitor is already running")
            }
            MonitorError::Window(error) => write!(f, "session-lock window failed: {error}"),
            MonitorError::Registration(error) => {
                write!(f, "session-lock registration failed: {error}")
            }
            MonitorError::Thread(error) => write!(f, "session-lock thread failed: {error}"),
        }
    }
}

impl std::error::Error for MonitorError {}

/// Owns the notification thread and its hidden window. Dropping it performs a
/// controlled shutdown (unregister, destroy window, join thread).
pub struct SessionLockMonitor {
    inner: platform::PlatformMonitor,
}

impl SessionLockMonitor {
    /// Start monitoring. Blocks only until the notification window is
    /// registered (or fails), never for the lifetime of the monitor.
    pub fn start() -> Result<(Self, SessionState), MonitorError> {
        let (inner, state) = platform::PlatformMonitor::start()?;
        Ok((Self { inner }, state))
    }

    /// Controlled shutdown; idempotent.
    pub fn shutdown(&mut self) {
        self.inner.shutdown();
    }
}

