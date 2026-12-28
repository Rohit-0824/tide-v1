use crate::components::dialogs::{
    confirmation_dialog, emergency_stop_control, ConfirmationDialog, ConfirmationOutcome,
};
use crate::components::status::simulation_mode_indicator;
use crate::theme::{DesignTokens, SIDEBAR_WIDTH, TOP_BAR_HEIGHT, TYPE_BODY_SM, TYPE_HEADLINE_MD};
use eframe::egui::{Align, CentralPanel, Layout, Panel, RichText, ScrollArea, Ui};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct NavItem {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const PRIMARY_NAV: &[NavItem] = &[
    NavItem {
        id: "desk",
        label: "Trading Desk",
        description: "Your account value, market snapshot and what Tide is doing now.",
    },
    NavItem {
        id: "orders",
        label: "Orders",
        description: "Paper orders, their status and available actions.",
    },
    NavItem {
        id: "reports",
        label: "Reports",
        description: "Profit or loss after brokerage, taxes, exchange fees, and export.",
    },
    NavItem {
        id: "strategy",
        label: "Strategy",
        description: "Research rules available in this build and what evidence exists.",
    },
    NavItem {
        id: "risk",
        label: "Risk Controls",
        description: "The risk limits, emergency latch and controlled exits. Read-only limits.",
    },
    NavItem {
        id: "connections",
        label: "Connections",
        description: "Local backend, market-data and execution adapter status.",
    },
];

pub const REFERENCE_SCREEN_LABELS: &[&str] = &[
    "Home",
    "Returns",
    "AI Intelligence",
    "Safety",
    "Settings",
    "First-Time Setup",
    "Live Trading Authorization",
    "Emergency Stop & Recovery",
    "Advanced Mode",
];

/// Disposition for each of the 22 target application views (`V6-45`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewDisposition {
    Implemented,
    Partial,
    Deferred,
    Blocked,
}

impl ViewDisposition {
    pub fn label(self) -> &'static str {
        match self {
            ViewDisposition::Implemented => "Implemented",
            ViewDisposition::Partial => "Partial",
            ViewDisposition::Deferred => "Deferred",
            ViewDisposition::Blocked => "Blocked",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ViewMatrixEntry {
    pub index: u8,
    pub label: &'static str,
    pub route: &'static str,
    pub disposition: ViewDisposition,
    pub reason: &'static str,
}

/// Complete 22-target view disposition matrix routed through the desktop shell.
pub const VIEW_DISPOSITIONS: &[ViewMatrixEntry] = &[
    ViewMatrixEntry { index: 1, label: "Trading Desk (Home)", route: "Primary(0)", disposition: ViewDisposition::Implemented, reason: "Account, risk, freshness, bounded market view, replay launcher." },
    ViewMatrixEntry { index: 2, label: "Orders & Positions Split", route: "Primary(1)", disposition: ViewDisposition::Implemented, reason: "Authoritative orders, Unknown state, cancel flow, confirmed/reserved/available OMS split (V6-26)." },
    ViewMatrixEntry { index: 3, label: "Reports / Returns", route: "Primary(2)", disposition: ViewDisposition::Implemented, reason: "Balances, history, CSV export with formula guard." },
    ViewMatrixEntry { index: 4, label: "P&L Waterfall", route: "Primary(2)", disposition: ViewDisposition::Implemented, reason: "Starting capital to net P&L table (V6-26)." },
    ViewMatrixEntry { index: 5, label: "Strategy Lab", route: "Primary(3)", disposition: ViewDisposition::Implemented, reason: "tide-lab evaluation runner, cached catalog descriptors, comparison table (V6-25)." },
    ViewMatrixEntry { index: 6, label: "Experiment Registry View", route: "Primary(3)", disposition: ViewDisposition::Implemented, reason: "Cached read-only V6-17/V6-18 manifest summary; rejected items non-activatable." },
    ViewMatrixEntry { index: 7, label: "Risk Controls (Safety)", route: "Primary(4)", disposition: ViewDisposition::Implemented, reason: "Read-only risk limits, lock state, controlled reduce-only exit." },
    ViewMatrixEntry { index: 8, label: "Connections", route: "Primary(5)", disposition: ViewDisposition::Implemented, reason: "Local backend, offline feed, SIMULATION_ONLY status." },
    ViewMatrixEntry { index: 9, label: "Settings & Accessibility", route: "Primary(5)", disposition: ViewDisposition::Implemented, reason: "Theme mode, text zoom (0.9..=1.5), reset, experience mode (V6-23)." },
    ViewMatrixEntry { index: 10, label: "Market Depth (Observed)", route: "MarketDepth", disposition: ViewDisposition::Implemented, reason: "Observed L1/L2 depth and typed SourceClass fidelity; zero fabrication." },
    ViewMatrixEntry { index: 11, label: "Audit Records", route: "AuditRecords", disposition: ViewDisposition::Implemented, reason: "Generation-accurate lazy audit trail, order-ID search, refresh, redacted CSV export." },
    ViewMatrixEntry { index: 12, label: "Offline Replay Panel", route: "Primary(0)", disposition: ViewDisposition::Implemented, reason: "Virtual tape timestamp, last receive time, inline disabled reasons." },
    ViewMatrixEntry { index: 13, label: "First-Time Setup", route: "FirstTimeSetup", disposition: ViewDisposition::Implemented, reason: "Interactive offline simulation checklist; explicit confirmation." },
    ViewMatrixEntry { index: 14, label: "Emergency Stop & Recovery", route: "EmergencyRecovery", disposition: ViewDisposition::Implemented, reason: "Latch status, unresolved counts, password-confirmed unlock." },
    ViewMatrixEntry { index: 15, label: "Advanced Mode", route: "AdvancedMode", disposition: ViewDisposition::Implemented, reason: "Diagnostics, SQLite health, pressure budget, feed supervisor." },
    ViewMatrixEntry { index: 16, label: "View Matrix", route: "ViewMatrix", disposition: ViewDisposition::Implemented, reason: "Shell-routed disposition table for all 22 target views (V6-45)." },
    ViewMatrixEntry { index: 17, label: "Financial News & Filings", route: "FinancialNews", disposition: ViewDisposition::Implemented, reason: "Read-only local bi-temporal news/filings view showing observed time, corrections, and disputed claims (V6-41/V6-45)." },
    ViewMatrixEntry { index: 18, label: "Sign-In & Session Lock", route: "Gate", disposition: ViewDisposition::Implemented, reason: "Local owner passphrase gate and OS workstation lock monitor." },
    ViewMatrixEntry { index: 19, label: "AI Intelligence / Explanations", route: "AiExplanation", disposition: ViewDisposition::Partial, reason: "Offline Tier 0 explanation form. Snapshot grounding, the Q-driven drawer and uncertainty visualization remain pending (V6-27)." },
    ViewMatrixEntry { index: 20, label: "Live Trading Authorization", route: "LiveTradingAuthorization", disposition: ViewDisposition::Blocked, reason: "SIMULATION_ONLY / permanently disabled until regulatory & broker gates." },
    ViewMatrixEntry { index: 21, label: "Live Broker Feed & Order Routing", route: "N/A", disposition: ViewDisposition::Blocked, reason: "PROVIDERS_OFF default; no live broker adapter authorized." },
    ViewMatrixEntry { index: 22, label: "Native Windows Acceptance / Installer", route: "N/A", disposition: ViewDisposition::Deferred, reason: "V6-33 NEEDS_OWNER: Win+L, DPI, installer validation outside coding-only pass." },
];

#[derive(Clone, Debug)]
pub struct ShellState {
    pub selected_screen: usize,
    pub emergency_dialog: ConfirmationDialog,
    pub emergency_requested: bool,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            selected_screen: 0,
            emergency_dialog: ConfirmationDialog::emergency_stop(),
            emergency_requested: false,
        }
    }
}

/// Approved design contract: collapse the navigation at 1040 px.
fn is_narrow(ui: &Ui) -> bool {
    ui.ctx()
        .input(|i| i.raw.screen_rect.map_or(1920.0, |r| r.width()))
        < 1040.0
}

fn sidebar_width(ui: &Ui) -> f32 {
    if is_narrow(ui) {
        180.0
    } else {
        SIDEBAR_WIDTH
    }
}

pub fn navigation_sidebar(
    ui: &mut Ui,
    tokens: &DesignTokens,
    items: &[NavItem],
    selected: &mut usize,
) -> bool {
    let mut changed = false;
    ui.set_width(sidebar_width(ui) - 32.0);
    ui.label(
        RichText::new("Tide")
            .strong()
            .size(TYPE_HEADLINE_MD)
            .color(tokens.on_surface),
    );
    ui.label(
        RichText::new("Autonomous Trading")
            .size(TYPE_BODY_SM)
            .color(tokens.on_surface_variant),
    );
    ui.add_space(16.0);
    for (index, item) in items.iter().enumerate() {
        let is_selected = index == *selected;
        let text = if is_selected {
            format!("> {} (current)", item.label)
        } else {
            item.label.to_string()
        };
        let response = ui.selectable_label(is_selected, text);
        if response.clicked() {
            *selected = index;
            changed = true;
        }
    }
    ui.add_space(16.0);
    ui.separator();
    if let Some(item) = items.get(*selected) {
        ui.label(
            RichText::new(item.description)
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
    }
    changed
}

pub fn application_shell<F, G>(
    ui: &mut Ui,
    tokens: &DesignTokens,
    state: &mut ShellState,
    mut header_status: F,
    content: G,
) where
    F: FnMut(&mut Ui),
    G: FnOnce(&mut Ui),
{
    Panel::left("vajra_navigation")
        .exact_size(sidebar_width(ui))
        .resizable(false)
        .show(ui, |ui| {
            navigation_sidebar(ui, tokens, PRIMARY_NAV, &mut state.selected_screen);
        });

    Panel::top("vajra_top_bar")
        .exact_size(TOP_BAR_HEIGHT)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(
                    RichText::new("Tide")
                        .strong()
                        .size(TYPE_HEADLINE_MD)
                        .color(tokens.on_surface),
                );
                simulation_mode_indicator(ui, tokens, is_narrow(ui));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Emergency activation is one action: the stop is persisted
                    // before it is acknowledged. No confirmation dialog stands
                    // between the operator and the latch.
                    if emergency_stop_control(ui, tokens, true) {
                        state.emergency_requested = true;
                    }
                    header_status(ui);
                });
            });
        });

    CentralPanel::default().show(ui, |ui| {
        // Every view is scrollable: content must stay reachable on small
        // displays and at high DPI instead of being clipped below the fold.
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Wrap at the visible width, never at the wider content cap: text
                // must stay readable and reachable on narrow windows.
                let visible = ui.available_width();
                ui.set_max_width(visible.min(crate::theme::CONTENT_MAX_WIDTH));
                content(ui);
            });
    });

    let outcome = confirmation_dialog(ui.ctx(), tokens, &mut state.emergency_dialog);
    if outcome == ConfirmationOutcome::Confirmed {
        state.emergency_requested = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_navigation_matches_home_reference() {
        let labels: Vec<&str> = PRIMARY_NAV.iter().map(|item| item.label).collect();
        assert_eq!(
            labels,
            vec![
                "Trading Desk",
                "Orders",
                "Reports",
                "Strategy",
                "Risk Controls",
                "Connections"
            ]
        );
        assert_eq!(REFERENCE_SCREEN_LABELS.len(), 9);
    }

    #[test]
    fn default_shell_state_is_home_without_emergency() {
        let state = ShellState::default();
        assert_eq!(state.selected_screen, 0);
        assert!(!state.emergency_dialog.open);
        assert!(!state.emergency_requested);
        assert!(state.emergency_dialog.danger);
    }

    #[test]
    fn view_dispositions_cover_all_22_targets() {
        assert_eq!(VIEW_DISPOSITIONS.len(), 22);
        assert!(VIEW_DISPOSITIONS
            .iter()
            .any(|e| e.route == "AiExplanation" && e.disposition == ViewDisposition::Partial));
        assert!(VIEW_DISPOSITIONS
            .iter()
            .any(|e| e.label.contains("Native Windows Acceptance")
                && e.disposition == ViewDisposition::Deferred));
    }
}
