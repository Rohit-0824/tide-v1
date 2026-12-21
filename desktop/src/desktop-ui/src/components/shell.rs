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
    ui.ctx().input(|i| i.raw.screen_rect.map_or(1920.0, |r| r.width())) < 1040.0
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
        if response.clicked() && !is_selected {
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
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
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
}
