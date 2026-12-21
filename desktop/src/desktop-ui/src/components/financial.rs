use crate::components::status::{status_indicator, StatusKind};
use crate::format::{format_money_inr, format_pnl_inr, format_price_inr, format_qty};
use crate::theme::{DesignTokens, TYPE_BODY_SM, TYPE_HEADLINE_SM, TYPE_MONO_MD};
use core_types::{Money, Price, Qty};
use eframe::egui::{Frame, RichText, Ui};

const UNAVAILABLE: &str = "Unavailable";

fn value_row(
    ui: &mut Ui,
    tokens: &DesignTokens,
    label: &str,
    value_text: String,
    value_colour: eframe::egui::Color32,
) {
    // Stacked rows are width-independent: the label and value can never
    // overlap, even when the containing panel is squeezed to zero width.
    ui.vertical(|ui| {
        ui.label(RichText::new(label).color(tokens.on_surface_variant));
        let full_value = value_text.clone();
        ui.add(
            eframe::egui::Label::new(RichText::new(value_text).monospace().color(value_colour))
                .truncate(),
        )
        .on_hover_text(full_value);
    });
}

pub fn financial_value(ui: &mut Ui, tokens: &DesignTokens, label: &str, value: Option<Money>) {
    ui.vertical(|ui| {
        ui.label(
            RichText::new(label)
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
        match value {
            Some(amount) => {
                ui.label(
                    RichText::new(format_money_inr(amount))
                        .monospace()
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface),
                );
            }
            None => {
                ui.label(
                    RichText::new(UNAVAILABLE)
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface_variant),
                );
            }
        }
    });
}

pub fn pnl_value(ui: &mut Ui, tokens: &DesignTokens, label: &str, value: Option<Money>) {
    ui.vertical(|ui| {
        ui.label(
            RichText::new(label)
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
        match value {
            Some(amount) => {
                let colour = if amount.0 > 0 {
                    tokens.success
                } else if amount.0 < 0 {
                    tokens.error
                } else {
                    tokens.on_surface
                };
                ui.label(
                    RichText::new(format_pnl_inr(amount))
                        .monospace()
                        .size(TYPE_MONO_MD)
                        .color(colour),
                );
            }
            None => {
                ui.label(
                    RichText::new(UNAVAILABLE)
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface_variant),
                );
            }
        }
    });
}

pub fn price_value(ui: &mut Ui, tokens: &DesignTokens, label: &str, value: Option<Price>) {
    ui.vertical(|ui| {
        ui.label(
            RichText::new(label)
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
        match value {
            Some(price) => {
                ui.label(
                    RichText::new(format_price_inr(price))
                        .monospace()
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface),
                );
            }
            None => {
                ui.label(
                    RichText::new(UNAVAILABLE)
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface_variant),
                );
            }
        }
    });
}

pub fn qty_value(ui: &mut Ui, tokens: &DesignTokens, label: &str, value: Option<Qty>) {
    ui.vertical(|ui| {
        ui.label(
            RichText::new(label)
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
        match value {
            Some(qty) => {
                ui.label(
                    RichText::new(format_qty(qty))
                        .monospace()
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface),
                );
            }
            None => {
                ui.label(
                    RichText::new(UNAVAILABLE)
                        .size(TYPE_MONO_MD)
                        .color(tokens.on_surface_variant),
                );
            }
        }
    });
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountSummaryData {
    pub account_value: Option<Money>,
    pub net_pnl: Option<Money>,
    pub available_funds: Option<Money>,
    pub cash_balance: Option<Money>,
}

pub fn account_summary(ui: &mut Ui, tokens: &DesignTokens, data: &AccountSummaryData) {
    Frame::group(ui.style()).show(ui, |ui| {
        // Cap, do not force: the panel must fit its column at the minimum
        // window width instead of overflowing horizontally.
        ui.set_max_width(360.0);
        ui.heading(
            RichText::new("Account summary")
                .size(TYPE_HEADLINE_SM)
                .strong()
                .color(tokens.on_surface),
        );
        ui.add_space(8.0);
        match data.account_value {
            Some(v) => value_row(
                ui,
                tokens,
                "Account value",
                format_money_inr(v),
                tokens.on_surface,
            ),
            None => value_row(
                ui,
                tokens,
                "Account value",
                UNAVAILABLE.to_string(),
                tokens.on_surface_variant,
            ),
        }
        match data.net_pnl {
            Some(v) => {
                let colour = if v.0 > 0 {
                    tokens.success
                } else if v.0 < 0 {
                    tokens.error
                } else {
                    tokens.on_surface
                };
                value_row(
                    ui,
                    tokens,
                    "Net profit / loss (after costs)",
                    format_pnl_inr(v),
                    colour,
                );
            }
            None => value_row(
                ui,
                tokens,
                "Net profit / loss (after costs)",
                UNAVAILABLE.to_string(),
                tokens.on_surface_variant,
            ),
        }
        match data.available_funds {
            Some(v) => value_row(
                ui,
                tokens,
                "Available funds",
                format_money_inr(v),
                tokens.on_surface,
            ),
            None => value_row(
                ui,
                tokens,
                "Available funds",
                UNAVAILABLE.to_string(),
                tokens.on_surface_variant,
            ),
        }
        match data.cash_balance {
            Some(v) => value_row(
                ui,
                tokens,
                "Cash balance",
                format_money_inr(v),
                tokens.on_surface,
            ),
            None => value_row(
                ui,
                tokens,
                "Cash balance",
                UNAVAILABLE.to_string(),
                tokens.on_surface_variant,
            ),
        }
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiskSummaryData {
    pub status: StatusKind,
    pub status_label: String,
    pub max_daily_loss: Option<Money>,
    pub max_position_exposure: Option<Money>,
    pub available_funds: Option<Money>,
}

pub fn risk_summary(ui: &mut Ui, tokens: &DesignTokens, data: &RiskSummaryData) {
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_max_width(360.0);
        ui.heading(RichText::new("Risk limits").size(TYPE_HEADLINE_SM).strong().color(tokens.on_surface));
        ui.add_space(8.0);
        status_indicator(ui, tokens, data.status, &data.status_label);
        ui.add_space(8.0);
        match data.max_daily_loss {
            Some(v) => value_row(ui, tokens, "Maximum loss in one day", format_money_inr(v), tokens.on_surface),
            None => value_row(ui, tokens, "Maximum loss in one day", UNAVAILABLE.to_string(), tokens.on_surface_variant),
        }
        match data.max_position_exposure {
            Some(v) => value_row(ui, tokens, "Maximum total position value", format_money_inr(v), tokens.on_surface),
            None => value_row(ui, tokens, "Maximum total position value", UNAVAILABLE.to_string(), tokens.on_surface_variant),
        }
        match data.available_funds {
            Some(v) => value_row(ui, tokens, "Available funds", format_money_inr(v), tokens.on_surface),
            None => value_row(ui, tokens, "Available funds", UNAVAILABLE.to_string(), tokens.on_surface_variant),
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new("Limits are set and checked by the independent risk engine. This screen only shows them; it cannot change them.")
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
    });
}
