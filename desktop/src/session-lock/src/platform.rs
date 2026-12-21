#![allow(unsafe_code)]
//! The only module allowed to contain unsafe code. It owns one hidden
//! top-level notification window on a dedicated thread and forwards
//! `WM_WTSSESSION_CHANGE` transitions through a shared atomic snapshot.
//!
//! Invariants:
//! - The window is created, used and destroyed on the same thread.
//! - No pointer or handle crosses the public API; the handle is stored as an
//!   integer and only used for `PostMessageW` from the owning thread's caller.
//! - The window procedure never panics across the FFI boundary: it only uses
//!   thread-local access and atomic publication, without waiting for consumers.

use crate::{MonitorError, SessionEvent, SessionState};
use std::cell::OnceCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, WPARAM, ERROR_CLASS_ALREADY_EXISTS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
    WTSUnRegisterSessionNotification, WTSSessionInfoEx, WTS_CURRENT_SERVER_HANDLE,
    WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSINFOEXW,
    NOTIFY_FOR_THIS_SESSION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowThreadProcessId, PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
    TranslateMessage, MSG, WNDCLASSW, WM_CLOSE, WM_DESTROY, WM_QUIT, WM_WTSSESSION_CHANGE,
    WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT,
    WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_SESSION_UNLOCK,
};

/// One monitor at a time owns the notification window.
static ACTIVE: AtomicBool = AtomicBool::new(false);
thread_local! {
    static STATE: OnceCell<SessionState> = const { OnceCell::new() };
}

struct MonitorLifetime(SessionState);
impl Drop for MonitorLifetime {
    fn drop(&mut self) {
        self.0.invalidate();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn wait_finished(thread: &JoinHandle<()>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    thread.is_finished()
}

/// Query whether this session is already locked at startup. Any uncertainty
/// (query failure, malformed buffer, unknown flags) fails closed.
fn query_initially_locked() -> Result<bool, MonitorError> {
    let mut buffer: *mut u16 = ptr::null_mut();
    let mut bytes: u32 = 0;
    // SAFETY: WTS_CURRENT_SERVER_HANDLE is the local server; the buffer and
    // byte count are valid out-parameters owned by this call.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    if ok == 0 || buffer.is_null() {
        // SAFETY: reading the thread's last-error value is always valid.
        let error = unsafe { GetLastError() };
        return Err(MonitorError::Registration(format!(
            "initial session-state query: {error}"
        )));
    }
    let result = (|| {
        if (bytes as usize) < std::mem::size_of::<WTSINFOEXW>() {
            return Err(MonitorError::Registration(
                "initial session-state query returned a short buffer".to_string(),
            ));
        }
        // SAFETY: WTSQuerySessionInformationW allocated `bytes` bytes for us;
        // the size check above bounds this read to the returned allocation.
        let info = unsafe { (buffer as *const WTSINFOEXW).read_unaligned() };
        if info.Level != 1 {
            return Err(MonitorError::Registration(format!(
                "initial session-state query returned level {}",
                info.Level
            )));
        }
        // SAFETY: Level 1 means the WTSInfoExLevel1 union member is valid.
        let session = unsafe { info.Data.WTSInfoExLevel1 };
        if session.SessionState != WTSActive {
            return Ok(true);
        }
        let flags = session.SessionFlags;
        if flags == WTS_SESSIONSTATE_LOCK as i32 {
            Ok(true)
        } else if flags == WTS_SESSIONSTATE_UNLOCK as i32 {
            Ok(false)
        } else {
            Err(MonitorError::Registration(format!(
                "initial session-state query returned unknown flags {flags}"
            )))
        }
    })();
    // SAFETY: buffer came from WTSQuerySessionInformationW and must be freed
    // with WTSFreeMemory exactly once.
    unsafe { WTSFreeMemory(buffer as *mut c_void) };
    result
}

/// Pure mapping of `WM_WTSSESSION_CHANGE` payloads.
fn map_session_change(wparam: usize) -> Option<SessionEvent> {
    match wparam as u32 {
        WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT | WTS_SESSION_LOGOFF => {
            Some(SessionEvent::Locked)
        }
        WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => Some(SessionEvent::Unlocked),
        _ => None,
    }
}

/// Window procedure for the hidden notification window.
///
/// # Safety
/// Called by Windows with a valid `hwnd` belonging to this module's thread.
unsafe extern "system" fn notification_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_WTSSESSION_CHANGE => {
            if let Some(event) = map_session_change(wparam) {
                let _ = STATE.try_with(|slot| {
                    if let Some(state) = slot.get() {
                        match event {
                            SessionEvent::Locked => state.transition(event),
                            SessionEvent::Unlocked => match query_initially_locked() {
                                Ok(false) => state.transition(SessionEvent::Unlocked),
                                Ok(true) => state.transition(SessionEvent::Locked),
                                Err(_) => state.invalidate(),
                            },
                        }
                    }
                });
            }
            0
        }
        WM_CLOSE | WM_DESTROY => {
            let _ = STATE.try_with(|slot| {
                if let Some(state) = slot.get() {
                    state.invalidate();
                }
            });
            // SAFETY: posts a quit request to this thread's message queue.
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => {
            // SAFETY: forwards unhandled messages with their original
            // arguments to the default procedure.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

/// Body of the notification thread. Reports the live window handle (as an
/// integer, so no pointer crosses threads) or an initialization error.
fn notification_thread(state: SessionState, ready: SyncSender<Result<isize, MonitorError>>) {
    let _lifetime = MonitorLifetime(state.clone());
    STATE.with(|slot| {
        let _ = slot.set(state.clone());
    });
    // SAFETY: a null module name asks for this process's own module handle.
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let class_name: Vec<u16> = "TideSessionLockNotification\0".encode_utf16().collect();
    let window_name: Vec<u16> = "Tide session lock monitor\0".encode_utf16().collect();
    let window_class = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(notification_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: ptr::null_mut(),
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    // SAFETY: `window_class` is fully initialized and its string pointers
    // live until after the call.
    let atom = unsafe { RegisterClassW(&window_class) };
    if atom == 0 {
        // SAFETY: reading the thread's last-error value is always valid.
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            let _ = ready.send(Err(MonitorError::Window(format!(
                "RegisterClassW: {error}"
            ))));
            return;
        }
    }
    // A regular, never-shown top-level window: WTS notifications are
    // delivered to top-level windows (a message-only window is not
    // guaranteed to receive them).
    // SAFETY: class and title are valid NUL-terminated wide strings that
    // outlive the call; parent/menu are null and no user data is passed.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            window_name.as_ptr(),
            0, // no WS_VISIBLE: the window is never shown
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        // SAFETY: reading the thread's last-error value is always valid.
        let error = unsafe { GetLastError() };
        let _ = ready.send(Err(MonitorError::Window(format!(
            "CreateWindowExW: {error}"
        ))));
        return;
    }
    // SAFETY: hwnd is a live top-level window owned by this thread.
    let registered = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) };
    if registered == 0 {
        // SAFETY: read the error before destroying the window.
        let error = unsafe { GetLastError() };
        // SAFETY: destroys the window created above on this thread.
        unsafe { DestroyWindow(hwnd) };
        let _ = ready.send(Err(MonitorError::Registration(format!(
            "WTSRegisterSessionNotification: {error}"
        ))));
        return;
    }
    // Publish initial state before reporting readiness.
    match query_initially_locked() {
        Ok(true) => state.transition(SessionEvent::Locked),
        Ok(false) => state.transition(SessionEvent::Unlocked),
        Err(error) => {
            // SAFETY: unregisters and destroys the window created above on
            // this thread before reporting failure.
            unsafe {
                WTSUnRegisterSessionNotification(hwnd);
                DestroyWindow(hwnd);
            }
            let _ = ready.send(Err(error));
            return;
        }
    }
    if ready.send(Ok(hwnd as isize)).is_ok() {
      loop {
        // SAFETY: `message` is a valid MSG; a null window filters this
        // thread's queue.
        let mut message: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: as above; GetMessageW writes only into `message`.
        let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
        if result == 0 || result == -1 {
            break;
        }
        // SAFETY: `message` was filled by GetMessageW on this thread.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
      }
    }
    state.invalidate();
    // SAFETY: these cleanup calls run on the window-owning thread, including
    // after GetMessageW error or a fallback WM_QUIT.
    unsafe {
        WTSUnRegisterSessionNotification(hwnd);
        DestroyWindow(hwnd);
    }
}

/// Owns the notification thread. All operations run on the caller's thread.
pub struct PlatformMonitor {
    state: SessionState,
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl PlatformMonitor {
    pub fn start() -> Result<(Self, SessionState), MonitorError> {
        if ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(MonitorError::AlreadyRunning);
        }
        let state = SessionState::new();
        let thread_state = state.clone();
        let (ready_tx, ready_rx) = sync_channel(0);
        let thread = match std::thread::Builder::new()
            .name("tide-session-lock".to_string())
            .spawn(move || notification_thread(thread_state, ready_tx))
        {
            Ok(handle) => handle,
            Err(error) => {
                ACTIVE.store(false, Ordering::SeqCst);
                return Err(MonitorError::Thread(error.to_string()));
            }
        };
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => Ok((
                Self {
                    state: state.clone(),
                    hwnd,
                    thread: Some(thread),
                },
                state,
            )),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                state.invalidate();
                Err(MonitorError::Thread(
                    "notification thread did not finish initialization".to_string(),
                ))
            }
        }
    }

    /// Idempotent controlled shutdown: ask the window thread to unregister and
    /// destroy its window, then join it. Shutdown is bounded: if the thread
    /// does not finish it is left registered (and unhealthy) for a later retry
    /// instead of hanging the caller forever.
    pub fn shutdown(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Stop accepting events from this generation before signalling close.
        self.state.invalidate();
        if thread.is_finished() {
            let _ = thread.join();
            return;
        }
        // SAFETY: hwnd is the notification window created by this thread;
        // PostMessageW only queues WM_CLOSE. All window lifetime operations
        // stay on the owning thread.
        unsafe { PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0) };
        let mut finished = wait_finished(&thread, Duration::from_secs(2));
        if !finished {
            // Fall back to a thread quit message, then wait a bounded time.
            // SAFETY: thread id comes from the live window handle.
            let thread_id = unsafe { GetWindowThreadProcessId(self.hwnd as HWND, ptr::null_mut()) };
            if thread_id != 0 && !thread.is_finished() {
                // SAFETY: WM_QUIT to the window's own thread wakes its loop.
                unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
            }
            finished = wait_finished(&thread, Duration::from_secs(2));
        }
        if finished {
            let _ = thread.join();
        } else {
            // Still owning a live window: keep the handle for a later retry
            // and stay registered so no second monitor can start.
            self.thread = Some(thread);
        }
    }
}

impl Drop for PlatformMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    #[test]
    fn native_constants_map_to_explicit_events() {
        assert_eq!(
            map_session_change(WTS_SESSION_LOCK as usize),
            Some(SessionEvent::Locked)
        );
        assert_eq!(
            map_session_change(WTS_SESSION_UNLOCK as usize),
            Some(SessionEvent::Unlocked)
        );
        assert_eq!(map_session_change(0x1234), None);
    }

    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn initial_session_state_is_queryable() {
        assert!(query_initially_locked().is_ok());
    }

    #[test]
    fn synthetic_notifications_update_state_without_a_consumer() {
        let _serial = SERIAL.lock().unwrap();
        let (mut monitor, state) = PlatformMonitor::start().unwrap();
        let before = state.snapshot();
        assert!(before.permits_operator(), "fixture must be unlocked");
        let notify = |event| {
            // SAFETY: the test owns this live fixture monitor and SendMessageW
            // returns after its window procedure has processed the event.
            unsafe { SendMessageW(monitor.hwnd as HWND, WM_WTSSESSION_CHANGE, event, 0) };
        };
        for _ in 0..32 {
            notify(WTS_SESSION_LOCK as WPARAM);
            notify(WTS_SESSION_UNLOCK as WPARAM);
        }
        let after = state.snapshot();
        assert!(after.permits_operator());
        assert_ne!(before, after);
        notify(WTS_REMOTE_DISCONNECT as WPARAM);
        let disconnected = state.snapshot();
        assert!(!disconnected.permits_operator());
        notify(WTS_SESSION_LOCK as WPARAM);
        assert_eq!(state.snapshot(), disconnected);
        monitor.shutdown();
        assert!(state.snapshot().monitor_failed());
    }

    #[test]
    fn second_monitor_is_rejected_and_shutdown_is_repeatable() {
        let _serial = SERIAL.lock().unwrap();
        let (mut first, _events) = PlatformMonitor::start().unwrap();
        assert!(matches!(
            PlatformMonitor::start(),
            Err(MonitorError::AlreadyRunning)
        ));
        first.shutdown();
        first.shutdown();
        let (mut again, _events) = PlatformMonitor::start().unwrap();
        again.shutdown();
    }
}
