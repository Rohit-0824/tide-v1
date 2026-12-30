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

/// A single, non-blocking observation of host resource usage.
///
/// Every field is `None` when the corresponding Win32 query failed or was not
/// collected; this crate never fabricates a zero for a failed metric.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostResourceSample {
    /// Total physical memory in bytes, when available.
    pub total_phys_bytes: Option<u64>,
    /// Available physical memory in bytes, when available.
    pub avail_phys_bytes: Option<u64>,
    /// Private (committed, non-shared) bytes of this process, when available.
    pub process_private_bytes: Option<u64>,
    /// Working set size of this process in bytes, when available.
    pub process_working_set_bytes: Option<u64>,
    /// Busy system CPU in parts per 10,000 (`0` idle, `10_000` full), `None`
    /// on the first sample or when the counters cannot be trusted.
    pub cpu_busy_bps: Option<u16>,
    /// Free space on the probed volume in bytes, when a disk probe was run.
    pub disk_avail_bytes: Option<u64>,
}

/// Samples host resources without exposing handles, pointers, or raw FFI types.
///
/// The first [`HostResourceProbe::sample`] returns `cpu_busy_bps: None` because
/// no previous system-time counters exist; later samples return a bounded busy
/// ratio. Failures are per metric and fail closed.
pub struct HostResourceProbe {
    platform: platform::PlatformProbe,
}

impl HostResourceProbe {
    /// Creates a probe with no previous CPU counters.
    pub fn new() -> Self {
        Self {
            platform: platform::PlatformProbe::new(),
        }
    }

    /// Collects one resource snapshot. RAM and process metrics are collected
    /// independently; a failure in one leaves only that metric as `None`.
    pub fn sample(&mut self) -> HostResourceSample {
        self.platform.sample()
    }

    /// Returns free space available to the calling process on the volume
    /// backing `path`.
    ///
    /// The path is canonicalized first. UNC and server-UNC paths are rejected
    /// before the probe because `GetDiskFreeSpaceExW` can block on them. A
    /// nonexistent or offline path, or an API failure, returns `None`.
    pub fn disk_available(&self, path: &std::path::Path) -> Option<u64> {
        self.platform.disk_available(path)
    }
}

impl Default for HostResourceProbe {
    fn default() -> Self {
        Self::new()
    }
}
