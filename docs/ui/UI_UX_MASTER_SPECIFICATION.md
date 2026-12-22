# UI/UX Master Specification — Tide V6

**Date:** 2026-12-22
**Framework:** `eframe` / `egui` `0.36.2` (preserved per Section 11 — no rewrite to Slint/Tauri)
**Reference Archive:** `stitch_autonomous_trading_ui_system (4).zip` (SHA-256 `19f2d48e...`)

---

## 1. Navigation Architecture (Preserving Primary 6 Destinations)

`PRIMARY_NAV` in [`desktop/src/desktop-ui/src/components/shell.rs`](../../desktop/src/desktop-ui/src/components/shell.rs) defines 6 primary destinations (avoiding navigation bloat per Section 11):

1. **Trading Desk (`desk`)** — Account value, risk summary, market snapshot, offline feed demo, activity feed, replay controls.
2. **Orders (`orders`)** — Paper orders, filters (`OrderFilter`), status & positions.
3. **Reports (`reports`)** — Returns, realized/unrealized P&L, brokerage/tax/fee breakdown, export.
4. **Strategy (`strategy`)** — Research rules, `lab` evaluation runner, experiment results, validation status.
5. **Risk Controls (`risk`)** — Risk limits (read-only), emergency latch, recovery flow, safety rules.
6. **Connections (`connections`)** — Local backend, market-data feed supervisor, execution adapter (`SIMULATION_ONLY`), settings & setup.

Secondary reference screens (`REFERENCE_SCREEN_LABELS`, 9 labels) map cleanly inside these destinations or as gated modal/sub-views (`Home`, `Returns`, `AI Intelligence`, `Safety`, `Settings`, `First-Time Setup`, `Live Trading Authorization` *[locked]*, `Emergency Stop & Recovery`, `Advanced Mode`).

---

## 2. Mandatory Screen State Contract

Every screen MUST handle all 7 explicit states (never showing fake demo data):

| State | Expected Behavior |
|---|---|
| **Empty** | Renders `empty_state(title, detail)` explaining how to populate (e.g., load fixture or sign in). |
| **Loading** | Shows bounded progress indicator while async worker (`GuiBridge` / `EvaluationHandle`) completes; UI remains responsive. |
| **Error** | Renders `error_state`; redacts raw backend/auth internals whenever signed out. |
| **Offline** | Clearly displays `Offline / Synthetic Snapshot` provenance badge; disables unavailable network actions. |
| **Disabled / Locked** | Disables mutating controls during `emergency_lock` or `SessionLock`; explains why inline. |
| **Data-Source Labeling** | Distinguishes `SYNTHETIC`, `REPLAY`, `DELAYED`, and `UNAVAILABLE` verbatim from backend snapshots. |
| **Accessibility** | Keyboard-navigable controls, readable `14 px` body / `13 px` tabular mono, non-color-only state cues, responsive stack below `790 px`. |

---

## 3. Core User Workflows & Modes

- **Beginner Default Mode:** Clean Trading Desk, plain-language fee & P&L explanations (`gross` vs `net`), prominent `SIMULATION_ONLY` badge, guided `First-Time Setup`.
- **Advanced Mode (`render_advanced_mode`):** Exposes detailed book analytics, replay cohort metadata, risk parameters, experiment diagnostics, and supervisor state without unlocking live trading.
- **Permanent Paper-Only Guard:** `Live Trading Authorization` renders strictly as `LIVE TRADING UNAVAILABLE` (`SIMULATION_ONLY`), regardless of mode.
- **Emergency Flow:** Visible top-bar `Emergency Stop` → `ConfirmationDialog` → durable latch → explicit `Emergency Stop & Recovery` flow requiring reconciled orders and bounded unlock reason (`≤512` chars).
