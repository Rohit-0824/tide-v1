#![forbid(unsafe_code)]

//! Reusable eframe/egui presentation components for Vajra Autonomous Trading.
//!
//! This crate contains presentation only: it holds no trading, OMS, risk, or
//! persistence logic and never calls a broker. Callers (W04 application
//! wiring) supply plain view-model data and route confirmed actions through
//! the application service. All financial values are optional: `None` is
//! always rendered as "Unavailable", never interpolated or fabricated.
//! Live trading remains disabled; the demo binary is SIMULATION_ONLY.

pub mod bridge;
pub mod components;
pub mod evaluation;
pub mod format;
pub mod ohlc_chart;
pub mod screens;
pub mod theme;

pub use screens::{
    render_advanced_mode, render_ai_explanation, render_audit_records, render_audit_records_filtered, render_connections,
    render_emergency_recovery, render_experiment_registry_cached,
    render_experiment_registry_summary, render_financial_news, render_first_time_setup,
    render_first_time_setup_interactive, render_home, render_live_trading_authorization,
    render_market_depth, render_market_visual, render_orders, render_pnl_waterfall,
    render_positions, render_qualification, render_returns, render_safety, render_settings, render_settings_controls,
    render_strategy, render_view_matrix, ExperimentRegistryCache, ExperimentSummaryRow,
    FinancialNewsCache, NewsRecordView, OrderFilter, SetupChecklistState, UiExperienceMode,
    UiSettingsState,
};

pub use eframe::egui;

pub use components::{
    account_summary, activity_feed, application_shell, confirmation_dialog, emergency_stop_control,
    empty_state, error_state, financial_value, navigation_sidebar, pnl_value, price_value,
    qty_value, risk_summary, simulation_mode_indicator, status_indicator, AccountSummaryData,
    ActivityItem, ConfirmationDialog, ConfirmationOutcome, NavItem, RiskSummaryData, ShellState,
    StatusKind, ViewDisposition, ViewMatrixEntry, PRIMARY_NAV, REFERENCE_SCREEN_LABELS,
    VIEW_DISPOSITIONS,
};
pub use format::{
    format_money_ascii, format_money_inr, format_pnl_inr, format_price_inr, format_qty,
};
pub use theme::{
    clamp_text_zoom, DesignTokens, ThemeMode, DARK_TOKENS, HIGH_CONTRAST_DARK_TOKENS,
    HIGH_CONTRAST_LIGHT_TOKENS, LIGHT_TOKENS, MAX_TEXT_ZOOM, MIN_TEXT_ZOOM,
};
