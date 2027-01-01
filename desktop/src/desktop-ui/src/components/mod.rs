pub mod dialogs;
pub mod feedback;
pub mod financial;
pub mod shell;
pub mod status;

pub use dialogs::{
    confirmation_dialog, emergency_stop_control, ConfirmationDialog, ConfirmationOutcome,
};
pub use feedback::{activity_feed, empty_state, error_state, ActivityItem, MAX_ACTIVITY_DISPLAYED};
pub use financial::{
    account_summary, financial_value, pnl_value, price_value, qty_value, risk_summary,
    AccountSummaryData, RiskSummaryData,
};
pub use shell::{
    application_shell, navigation_sidebar, NavItem, ShellState, ViewDisposition, ViewMatrixEntry,
    PRIMARY_NAV, REFERENCE_SCREEN_LABELS, VIEW_DISPOSITIONS,
};
pub use status::{simulation_mode_indicator, status_indicator, StatusKind};
