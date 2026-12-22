# Screen Implementation Matrix — Tide V6

**Date:** 2026-12-22
**Program:** Mandatory UI/UX Integration

Tracks all 9 supplied Stitch reference screens plus the additional implemented Tide desktop views across visual parity, functional implementation, backend integration, interaction verification, accessibility, and native Windows acceptance.

| # | Screen (Reference / Tide) | Code Entry Point (`desktop/src/desktop-ui/src/screens.rs`) | Visual Parity | Functional Impl. | Backend Integration | Cloud Interaction Tests | Accessibility Audit | Native Win10/11 Acceptance |
|---|---|---|---|---|---|---|---|---|
| 1 | **Home** / Trading Desk (`home_vajra_autonomous_trading`) | `render_home`, `render_market_status`, `render_market_visual`, `render_book_analytics`, `render_offline_feed_demo` | `PARTIAL` *(layout & tokens aligned; advanced chart polish in V6-24)* | `IMPLEMENTED` | `INTEGRATED` (`AccountSnapshot`, `RiskStateView`, `GenerationSnapshot`, `OfflineFeedDemoResult`) | `CLOUD_VERIFIED` (`51023521094`, viewport-clip fix verified) | `PLANNED` (V6-28) | `NOT_RUN` (on `0.1.0-rc1`) |
| 2 | **Returns** / Reports (`returns_vajra_autonomous_trading`) | `render_returns` | `PARTIAL` *(waterfall chart pending V6-26)* | `IMPLEMENTED` | `INTEGRATED` (`FinancialHistory`, `FinancialHistoryEntry`) | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` (V6-28) | `NOT_RUN` |
| 3 | **AI Intelligence** (`ai_intelligence_vajra_autonomous_trading`) | *(not yet wired — V6-20/V6-21/V6-27)* | `PLANNED` | `PLANNED` | `PLANNED` (`LlmProviderPort` Tier 0 default + `NumericFidelityGuard`) | `NOT_RUN` | `PLANNED` | `NOT_RUN` |
| 4 | **Safety** / Risk Controls (`safety_vajra_autonomous_trading`) | `render_safety` | `PARTIAL` | `IMPLEMENTED` | `INTEGRATED` (`RiskStateView`) | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 5 | **Settings** (`settings_vajra_autonomous_trading`) | `render_settings` | `PARTIAL` *(theme/privacy/provider settings in V6-28)* | `IMPLEMENTED` *(basic)* | `PARTIAL` | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 6 | **First-Time Setup** (`first_time_setup_vajra_autonomous_trading`) | `render_first_time_setup` | `PARTIAL` *(guided wizard in V6-28)* | `IMPLEMENTED` *(basic)* | `PARTIAL` | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 7 | **Live Trading Authorization** (`live_trading_authorization_vajra_autonomous_trading`) | `render_live_trading_authorization` | `INTENTIONAL_DEVIATION` *(locked permanently to `LIVE TRADING UNAVAILABLE`)* | `IMPLEMENTED` *(hard lock)* | `SIMULATION_ONLY` (no live path exists) | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 8 | **Emergency Stop & Recovery** (`emergency_stop_recovery_vajra_autonomous_trading`) | `render_emergency_recovery` + `dialogs::emergency_stop_control` | `PARTIAL` | `IMPLEMENTED` | `INTEGRATED` (T11 parity + signed-out redaction) | `CLOUD_VERIFIED` (`51023521094`, `emergency_stop_error_is_redacted`) | `PLANNED` | `NOT_RUN` (native `Win+L` pending) |
| 9 | **Advanced Mode** (`advanced_mode_vajra_autonomous_trading`) | `render_advanced_mode` | `PARTIAL` | `IMPLEMENTED` | `INTEGRATED` (T11 parity) | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 10 | **Orders** *(Tide primary nav)* | `render_orders` (`OrderFilter`) | `N/A` *(follows Design System)* | `IMPLEMENTED` | `INTEGRATED` (`AccountSnapshot` / bridge orders) | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 11 | **Positions** *(Tide sub-view)* | `render_positions` | `N/A` *(follows Design System)* | `IMPLEMENTED` | `INTEGRATED` | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 12 | **Strategy & Lab Evaluation** *(Tide primary nav)* | `render_strategy` + `evaluation.rs` | `N/A` *(follows Design System; comparison view in V6-25)* | `IMPLEMENTED` | `INTEGRATED` (`tide-lab`, bundled `rounds.csv`) | `CLOUD_VERIFIED` (`51023521094`) | `PLANNED` | `NOT_RUN` |
| 13 | **Connections & Replay Panel** *(Tide primary nav)* | `render_connections` + `replay_panel.rs` | `N/A` *(follows Design System)* | `IMPLEMENTED` | `INTEGRATED` (`feed_status`, `replay_control`) | `CLOUD_VERIFIED` (`51023521094`, bin `1/1`) | `PLANNED` | `NOT_RUN` |
