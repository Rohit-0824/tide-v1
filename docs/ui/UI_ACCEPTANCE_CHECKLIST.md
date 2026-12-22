# UI Acceptance Checklist — Tide V6

**Date:** 2026-12-22
**Target Candidate:** `0.1.0-rc1` (`UNSIGNED_CANDIDATE`, `E:\Tide-Workspace\Cloud-Artifacts\releases\0.1.0-rc1-1de6ee22-run51053876210\unpacked\desktop-ui.exe`)

> Automated cloud tests pass (`desktop-ui` `32/32` lib + `1/1` bin, run `51023521094`). **Every row below remains `NOT_RUN` until executed on native Windows 10/11 hardware by the owner.**

| # | Check | Expected Result | Status |
|---|---|---|---|
| 1 | **Startup & `SIMULATION_ONLY` badge** | Window opens cleanly without missing DLL errors; `SIMULATION_ONLY` badge and `Emergency Stop` visible. | `NOT_RUN` |
| 2 | **Theme toggle (Dark ↔ Light)** | High-contrast readable text, surfaces, and borders in both modes; no clipped labels. | `NOT_RUN` |
| 3 | **Responsive resize (`< 790 px` & `≥ 1280 px`)** | Summary cards stack cleanly below `790 px` and form two equal columns above; Status/Storage/Feed badges wrap cleanly. | `NOT_RUN` |
| 4 | **Signed-out state & redaction** | Financial values show `"Unavailable"` (never fabricated); raw backend error details redacted. | `NOT_RUN` |
| 5 | **Account creation / Sign-in & Auth** | Works without UI freeze; password input does not leak into undo history or logs. | `NOT_RUN` |
| 6 | **Synthetic Replay walkthrough** | Load fixture via `New-TideNativeReplayFixture.ps1`, advance replay, confirm deterministic orders/fills and provenance labels. | `NOT_RUN` |
| 7 | **Lab evaluation run** | Run bundled `lab/fixtures/rounds.csv` evaluation off UI thread; verify deterministic result and UI responsiveness. | `NOT_RUN` |
| 8 | **Orders, Positions & Returns** | Authoritative balances match backend; `₹` and tabular monospace align properly; gross vs net clear. | `NOT_RUN` |
| 9 | **Live Trading Authorization lock** | Clearly displays `LIVE TRADING UNAVAILABLE`; zero way to enable real-money trading. | `NOT_RUN` |
| 10 | **Emergency Stop & Recovery** | Confirmation dialog triggers latch; mutating actions disabled; recovery requires valid reason (`≤512` chars) & reconciled orders. | `NOT_RUN` |
| 11 | **Workstation `Win+L` lock/unlock** | Pressing `Win+L` revokes active session capability immediately upon unlock; re-auth required. | `NOT_RUN` |
| 12 | **Keyboard navigation & DPI scaling** | Tab order usable across primary nav & buttons; legible at 100%, 125%, and 150% Windows DPI. | `NOT_RUN` |
| 13 | **RAM footprint (8 GB baseline)** | Idle and during replay, Task Manager shows RSS within target (`≤400 MB` baseline). | `NOT_RUN` |
