#![deny(unsafe_code)]

//! Adversarial fail-closed contracts for the `session_lock` safe public API.
//!
//! Covers `SessionState`/`SessionSnapshot` failure semantics, clone sharing,
//! concurrent fail-closed monotonicity, `HostResourceProbe` sampling bounds and
//! `disk_available` path handling.
//!
//! `SessionLockMonitor::start()` is deliberately excluded: it creates a native
//! hidden WTS notification window plus a process-global single-instance guard
//! (platform.rs:48, 501-541), which is flaky in isolated/headless CI. Every test
//! here stays on the safe, window-free public surface.

use session_lock::{
    HostResourceProbe, HostResourceSample, MonitorError, SessionSnapshot, SessionState,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let name = format!(
            "tide-qh10e-{}-{}-{}",
            tag,
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).expect("create unique temp directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        self.path.as_path()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn assert_sample_sanity(sample: &HostResourceSample) {
    // platform.rs:262-298 initializes disk_avail_bytes to None and never sets it.
    assert_eq!(sample.disk_avail_bytes, None);
    // Physical and process memory are each published as an all-or-nothing pair.
    assert_eq!(
        sample.total_phys_bytes.is_some(),
        sample.avail_phys_bytes.is_some(),
        "physical memory pair published partially"
    );
    if let (Some(total), Some(avail)) = (sample.total_phys_bytes, sample.avail_phys_bytes) {
        assert!(total > 0, "reported total physical memory must be positive");
        assert!(avail <= total, "available physical memory exceeded total");
    }
    assert_eq!(
        sample.process_private_bytes.is_some(),
        sample.process_working_set_bytes.is_some(),
        "process memory pair published partially"
    );
    if let (Some(private), Some(working_set)) = (
        sample.process_private_bytes,
        sample.process_working_set_bytes,
    ) {
        assert!(
            private > 0,
            "current process private bytes must be positive"
        );
        assert!(
            working_set > 0,
            "current process working set must be positive"
        );
    }
    if let Some(bps) = sample.cpu_busy_bps {
        // platform.rs:161-181 rejects busy > total, so the ratio stays bounded.
        assert!(bps <= 10_000, "CPU busy ratio out of range: {bps}");
    }
}

#[test]
fn unavailable_snapshot_reports_monitor_failed_without_operator_permit() {
    let state = SessionState::unavailable();
    let snapshot = state.snapshot();
    assert!(snapshot.monitor_failed());
    assert!(!snapshot.permits_operator());

    // Repeated observations are identical and never become permitting
    // (lib.rs:37-43: failed means low bits 0b10; permitting means 0b00).
    for _ in 0..16 {
        let repeated = state.snapshot();
        assert_eq!(repeated, snapshot);
        assert!(repeated.monitor_failed());
        assert!(!repeated.permits_operator());
    }
}

#[test]
fn unavailable_invalidate_is_idempotent_and_snapshot_stays_failed() {
    let state = SessionState::unavailable();
    let before = state.snapshot();
    assert!(before.monitor_failed());

    // publish(2) returns None when the state is already failed (lib.rs:65-72),
    // so invalidate() must not change the encoding or bump the epoch.
    state.invalidate();
    let after_one = state.snapshot();
    assert_eq!(after_one, before);

    state.invalidate();
    state.invalidate();
    let after_many = state.snapshot();
    assert_eq!(after_many, before);
    assert!(after_many.monitor_failed());
    assert!(!after_many.permits_operator());
}

#[test]
fn clone_shares_failure_state_with_original() {
    let state = SessionState::unavailable();
    let clone = state.clone();
    let baseline = state.snapshot();

    // A Clone that rebuilt a fresh permitting state (`SessionState::new()`,
    // value 1, lib.rs:50-53) instead of sharing the Arc would fail here.
    assert_eq!(clone.snapshot(), baseline);
    assert!(clone.snapshot().monitor_failed());
    assert!(!clone.snapshot().permits_operator());

    state.invalidate();
    assert_eq!(state.snapshot(), baseline);
    assert_eq!(clone.snapshot(), baseline);

    clone.invalidate();
    assert_eq!(state.snapshot(), baseline);
    assert_eq!(clone.snapshot(), baseline);

    let deep_clone = clone.clone();
    deep_clone.invalidate();
    assert_eq!(state.snapshot(), baseline);
    assert_eq!(clone.snapshot(), baseline);
    assert_eq!(deep_clone.snapshot(), baseline);
    assert!(state.snapshot().monitor_failed());
    assert!(!clone.snapshot().permits_operator());
}

#[test]
fn concurrent_snapshot_race_is_monotonic_fail_closed() {
    const READERS: usize = 6;
    const ITERATIONS: usize = 4_000;

    let state = SessionState::unavailable();
    let baseline = state.snapshot();
    let barrier = Arc::new(Barrier::new(READERS + 1));
    let mut handles = Vec::with_capacity(READERS + 1);

    for _ in 0..READERS {
        let state = state.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut saw_failed = false;
            for _ in 0..ITERATIONS {
                let snapshot = state.snapshot();
                assert!(
                    !(snapshot.permits_operator() && snapshot.monitor_failed()),
                    "snapshot both permitted and failed: {snapshot:?}"
                );
                if saw_failed {
                    assert!(
                        snapshot.monitor_failed(),
                        "fail-closed regressed to {snapshot:?}"
                    );
                    assert!(
                        !snapshot.permits_operator(),
                        "failed state regained operator permit: {snapshot:?}"
                    );
                }
                if snapshot.monitor_failed() {
                    saw_failed = true;
                }
                assert_eq!(snapshot, baseline);
            }
            assert!(saw_failed, "reader never observed a failed snapshot");
            state.snapshot()
        }));
    }

    {
        let state = state.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..ITERATIONS {
                state.invalidate();
            }
            state.snapshot()
        }));
    }

    for handle in handles {
        let final_snapshot = handle.join().expect("worker thread panicked");
        assert_eq!(final_snapshot, baseline);
        assert!(final_snapshot.monitor_failed());
        assert!(!final_snapshot.permits_operator());
    }
    assert_eq!(state.snapshot(), baseline);
}

#[test]
fn probe_new_and_default_first_sample_never_report_cpu_ratio() {
    let mut fresh = HostResourceProbe::new();
    let first_fresh = fresh.sample();
    assert_eq!(first_fresh.cpu_busy_bps, None);
    assert_sample_sanity(&first_fresh);

    let mut defaulted = HostResourceProbe::default();
    let first_defaulted = defaulted.sample();
    assert_eq!(first_defaulted.cpu_busy_bps, None);
    assert_sample_sanity(&first_defaulted);

    // CPU counters are per-probe (platform.rs:255-260); a fresh instance must
    // not inherit counters from any other probe.
    let mut independent = HostResourceProbe::new();
    assert_eq!(independent.sample().cpu_busy_bps, None);
}

#[test]
fn probe_consecutive_samples_stay_bounded_and_paired() {
    let mut probe = HostResourceProbe::new();
    let first = probe.sample();
    assert_eq!(first.cpu_busy_bps, None);
    assert_sample_sanity(&first);

    // Back-to-back samples must never panic and stay within the ratio bound,
    // whether the delta is zero (`None`) or valid (`Some(0..=10_000)`).
    for _ in 0..8 {
        let sample = probe.sample();
        assert_sample_sanity(&sample);
    }
}

#[test]
fn host_resource_sample_default_never_fabricates_zero() {
    let sample = HostResourceSample::default();
    assert_eq!(sample.total_phys_bytes, None);
    assert_eq!(sample.avail_phys_bytes, None);
    assert_eq!(sample.process_private_bytes, None);
    assert_eq!(sample.process_working_set_bytes, None);
    assert_eq!(sample.cpu_busy_bps, None);
    assert_eq!(sample.disk_avail_bytes, None);

    let explicit_none = HostResourceSample {
        total_phys_bytes: None,
        avail_phys_bytes: None,
        process_private_bytes: None,
        process_working_set_bytes: None,
        cpu_busy_bps: None,
        disk_avail_bytes: None,
    };
    assert_eq!(sample, explicit_none);
    assert_eq!(sample, sample.clone());
}

#[test]
fn disk_available_rejects_missing_paths_and_unc_paths() {
    let probe = HostResourceProbe::new();

    // platform.rs:301-307 rejects UNC and verbatim-UNC prefixes before
    // canonicalization or any Win32 call, so these never touch the network.
    for unc in [
        r"\\server\share",
        r"\\server\share\nonexistent",
        r"\\?\UNC\server\share",
        r"\\?\UNC\server\share\nonexistent",
    ] {
        assert_eq!(
            probe.disk_available(Path::new(unc)),
            None,
            "UNC path must be rejected without probing: {unc}"
        );
    }

    // platform.rs:304 fails closed when canonicalization fails.
    let dir = TempDir::new("missing");
    let missing = dir.path().join("does-not-exist");
    assert!(!missing.exists());
    assert_eq!(probe.disk_available(missing.as_path()), None);
    assert_eq!(probe.disk_available(missing.join("nested").as_path()), None);

    let relative = format!(
        "tide-qh10e-missing-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
    );
    assert_eq!(probe.disk_available(Path::new(&relative)), None);
}

#[test]
fn disk_available_reports_existing_directories_and_pins_file_path_behavior() {
    let probe = HostResourceProbe::new();

    let temp_root = std::env::temp_dir();
    assert!(
        probe.disk_available(temp_root.as_path()).is_some(),
        "system temp directory must resolve to its backing volume"
    );

    let dir = TempDir::new("disk");
    let file = dir.path().join("probe.bin");
    fs::write(&file, b"tide").expect("write probe file");
    assert!(file.is_file());

    assert!(
        probe.disk_available(dir.path()).is_some(),
        "existing directory must report free space"
    );

    // Sharp edge: lib.rs:182-187 describes free space "on the volume backing
    // `path`", but platform.rs:300-326 forwards any canonicalized non-UNC path
    // to GetDiskFreeSpaceExW, which accepts only directories (a regular file
    // path fails with ERROR_DIRECTORY = 267). An existing regular file thus
    // fails closed with None instead of resolving to its parent volume. Pinned
    // as verified current behavior; see FINDINGS.
    assert_eq!(probe.disk_available(file.as_path()), None);
}

#[test]
fn snapshot_is_copy_clone_and_value_equal() {
    // SessionState exposes only `unavailable()` as a public constructor
    // (lib.rs:50-63; `new()` and `publish()` are private), so the observable
    // snapshot value is always the failed encoding.
    let state = SessionState::unavailable();
    let original: SessionSnapshot = state.snapshot();
    let copied = original; // requires Copy (lib.rs:33)
    let cloned = original.clone();
    assert_eq!(original, copied);
    assert_eq!(original, cloned);
    assert_eq!(copied, cloned);
    assert_eq!(copied.monitor_failed(), original.monitor_failed());
    assert_eq!(copied.permits_operator(), original.permits_operator());
    assert!(copied.monitor_failed());
    assert!(!copied.permits_operator());
    assert!(!format!("{original:?}").is_empty());
}

#[test]
fn monitor_error_display_and_equality_are_pinned() {
    let window = MonitorError::Window("hwnd".to_string());
    assert_eq!(window.clone(), MonitorError::Window("hwnd".to_string()));
    assert_ne!(window, MonitorError::Window("other".to_string()));
    assert_ne!(window, MonitorError::Registration("hwnd".to_string()));
    assert_eq!(
        MonitorError::AlreadyRunning,
        MonitorError::AlreadyRunning.clone()
    );
    assert_ne!(
        MonitorError::AlreadyRunning,
        MonitorError::Thread("spawn".to_string())
    );

    assert_eq!(
        MonitorError::AlreadyRunning.to_string(),
        "a session-lock monitor is already running"
    );
    assert_eq!(window.to_string(), "session-lock window failed: hwnd");
    assert_eq!(
        MonitorError::Registration("wts".to_string()).to_string(),
        "session-lock registration failed: wts"
    );
    assert_eq!(
        MonitorError::Thread("spawn".to_string()).to_string(),
        "session-lock thread failed: spawn"
    );

    // lib.rs:116 provides std::error::Error with no hidden source.
    let error: &dyn std::error::Error = &window;
    assert_eq!(error.to_string(), "session-lock window failed: hwnd");
    assert!(error.source().is_none());
}
