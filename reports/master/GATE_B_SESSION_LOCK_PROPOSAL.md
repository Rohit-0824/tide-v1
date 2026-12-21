# Gate B proposal: Windows session-lock revocation (design only)

Status: **PROPOSED — awaiting owner decision.** No unsafe code was added; both affected
crates still declare `#![forbid(unsafe_code)]`.

## Problem
The local capability must be revoked when the Windows workstation is locked. Today the
session is process-local and revoked only by logout, expiry or process exit. Window focus
loss is **not** an acceptable substitute (it also happens on ordinary app switches).

## Survey result
- `windows` / `windows-sys` are already in the dependency graph but expose the WTS
  functions as `unsafe` FFI.
- No reviewed general-purpose safe wrapper for `WTSRegisterSessionNotification` /
  `WM_WTSSESSION_CHANGE` was found on crates.io. The closest candidates are
  Tauri-specific (`tauri-plugin-idlemonitor`) or low-trust, unaudited single-purpose
  crates (`rightkit-power`), which are not appropriate for a security boundary.
- `winit`/`eframe` expose no session-lock event.

## Recommended adapter (isolated unsafe boundary)
A new file `desktop/src/desktop-ui/src/session_lock.rs` (or a tiny separate crate
`desktop/src/session-lock` if the crate root must stay `forbid`):

Safe public interface:
```rust
pub enum SessionEvent { Locked, Unlocked }
pub struct SessionLockMonitor { /* receiver + shutdown handle */ }
impl SessionLockMonitor {
    pub fn start() -> Result<(Self, std::sync::mpsc::Receiver<SessionEvent>), SessionLockError>;
}
```

Unsafe internals, confined to that module:
1. Spawn one thread that creates a hidden message-only window
   (`CreateWindowExW(HWND_MESSAGE, …)`) with a module-local `WndProc`.
2. Register with `WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION)`.
3. Run a `GetMessageW` loop; on `WM_WTSSESSION_CHANGE`, map
   `WTS_SESSION_LOCK` → `Locked` and `WTS_SESSION_UNLOCK` → `Unlocked`, and forward over a
   `std::sync::mpsc` channel (safe code only outside the callback).
4. On shutdown post `WM_CLOSE`, call `WTSUnRegisterSessionNotification`, join the thread.

Every unsafe block carries a `// SAFETY:` comment (valid HWND owned by this thread,
Win32 struct sizes, callback lifetime tied to the joined thread). No raw pointer escapes
the module.

## Application wiring
- On `Locked`: send the existing revoke/sign-out command through `GuiBridge`, which
  already suspends entries and clears private views; require fresh authentication after
  unlock (no automatic resume).
- On `Unlocked`: no automatic sign-in; the user re-authenticates.
- Registration failure is surfaced at startup (visible warning + documented fallback),
  never silently ignored.

## Testing plan
- Pure mapping unit test (`WTS_SESSION_LOCK` → `Locked`).
- Adapter test posting a synthetic `WM_WTSSESSION_CHANGE` to the hidden window.
- Manual native test: lock/unlock the workstation and observe revoke + signed-out views
  (requires the owner's desktop session).

## Decision required from the owner
1. Approve one audited unsafe module in `desktop-ui` (crate root changes from `forbid` to
   `deny` plus a single `#[allow(unsafe_code)]` on the module), **or**
2. Approve a small separate adapter crate that alone contains the unsafe boundary, **or**
3. Explicitly defer OS-lock revocation to a later gate with the residual risk recorded.

Option 2 preserves the existing `forbid` invariant and is the recommended choice.
