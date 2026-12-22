# Component Registry — Tide V6

**Date:** 2026-12-22
**Crate:** `desktop/src/desktop-ui/src/` (`#![forbid(unsafe_code)]`)

Maps the 12 required modular UI areas (Mandatory UI/UX Integration) to existing reusable Rust components and planned V6 extensions.

| Area | Current Module / Public Symbols | Status | Planned V6 Extension |
|---|---|---|---|
| **1. Application shell & navigation** | `components/shell.rs`: `application_shell`, `navigation_sidebar`, `NavItem`, `ShellState`, `PRIMARY_NAV`, `REFERENCE_SCREEN_LABELS` | `CLOUD_VERIFIED` | Keyboard shortcuts, focus indicators, offline banner polish (V6-23) |
| **2. Design tokens & themes** | `theme.rs`: `DesignTokens`, `ThemeMode`, `DARK_TOKENS`, `LIGHT_TOKENS`, spacing/radius/type constants | `CLOUD_VERIFIED` | Formal WCAG 2.1 AA contrast test + Okabe-Ito chart series tokens (V6-28) |
| **3. Charts & market visualization** | `screens.rs`: `render_market_visual`, `render_market_status` | `PARTIAL` | `egui_plot`-backed time-series/equity charts from backend snapshots (V6-24) |
| **4. Market depth** | `screens.rs`: `render_book_analytics` (`BookAnalyticsSnapshot`) | `PARTIAL` | Depth ladder table & unobservable-queue disclaimer (V6-24) |
| **5. Strategy research** | `screens.rs`: `render_strategy`, `StrategyForm`, `StrategyAction` | `PARTIAL` | `StrategyPort` registry browser & rejection reason table (V6-25) |
| **6. Backtesting** | `evaluation.rs`: `EvaluationHandle`, `EvaluationRequest`, `EvaluationResult`, `EvaluationStatus`, `LabPolicyChoice`, `DatasetChoice`, `BUNDLED_FIXTURE` | `CLOUD_VERIFIED` | Versioned `ExperimentManifest`, DSR/PBO/Holdout gate badges (V6-25) |
| **7. Orders & positions** | `screens.rs`: `render_orders`, `OrderFilter`, `render_positions` | `CLOUD_VERIFIED` | Reservation detail column & export action (V6-26) |
| **8. Portfolio & P&L** | `components/financial.rs`: `account_summary`, `financial_value`, `pnl_value`, `price_value`, `qty_value`, `risk_summary`, `AccountSummaryData`, `RiskSummaryData`; `format.rs`: `format_money_inr`, `format_money_ascii`, `format_pnl_inr`, `format_price_inr`, `format_qty` | `CLOUD_VERIFIED` | Gross-to-net `PnlWaterfallBuilder` (brokerage, STT, GST, exchange fees) (V6-26) |
| **9. Reports** | `screens.rs`: `render_returns` | `PARTIAL` | Structured CSV/JSON export with provenance & `SIMULATION_ONLY` header (V6-26) |
| **10. Settings & feedback** | `screens.rs`: `render_settings`, `render_first_time_setup`; `components/feedback.rs`: `activity_feed`, `empty_state`, `error_state`, `ActivityItem`, `MAX_ACTIVITY_DISPLAYED` | `PARTIAL` | Full onboarding wizard, privacy & provider settings (V6-28) |
| **11. AI assistant** | *(slot reserved in `REFERENCE_SCREEN_LABELS`: `"AI Intelligence"`)* | `PLANNED` | Q-driven explanation drawer, 50-dot dotplots/HOPs, `NumericFidelityGuard` indicator (V6-27) |
| **12. Replay & emergency controls** | `replay_panel.rs`: `ReplayPanel`; `components/dialogs.rs`: `confirmation_dialog`, `emergency_stop_control`, `ConfirmationDialog`, `ConfirmationOutcome`; `components/status.rs`: `simulation_mode_indicator`, `status_indicator`, `StatusKind` | `CLOUD_VERIFIED` | Replay speed/profile switcher (`Conservative`/`Baseline`/`Stress`) (V6-24) |
