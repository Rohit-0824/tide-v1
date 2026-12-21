use crate::components::status::StatusKind;
use crate::theme::{DesignTokens, TYPE_BODY_SM, TYPE_HEADLINE_SM};
use eframe::egui::{Frame, RichText, ScrollArea, Ui};

pub const MAX_ACTIVITY_DISPLAYED: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityItem {
    pub timestamp_label: String,
    pub title: String,
    pub detail: Option<String>,
    pub kind: StatusKind,
}

pub fn empty_state(ui: &mut Ui, tokens: &DesignTokens, title: &str, detail: &str) {
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(360.0);
        ui.label(
            RichText::new(title)
                .strong()
                .size(TYPE_HEADLINE_SM)
                .color(tokens.on_surface),
        );
        ui.label(
            RichText::new(detail)
                .size(TYPE_BODY_SM)
                .color(tokens.on_surface_variant),
        );
    });
}

pub fn error_state(
    ui: &mut Ui,
    tokens: &DesignTokens,
    title: &str,
    message: &str,
    retry_label: Option<&str>,
) -> bool {
    let mut retry_clicked = false;
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(360.0);
        ui.label(
            RichText::new(format!("[X] Error: {}", title))
                .strong()
                .size(TYPE_HEADLINE_SM)
                .color(tokens.error),
        );
        ui.label(RichText::new(message).color(tokens.on_surface));
        if let Some(label) = retry_label {
            if ui.button(label).clicked() {
                retry_clicked = true;
            }
        }
    });
    retry_clicked
}

pub fn activity_feed(ui: &mut Ui, tokens: &DesignTokens, items: &[ActivityItem]) {
    ui.heading(
        RichText::new("Recent activity")
            .size(TYPE_HEADLINE_SM)
            .strong()
            .color(tokens.on_surface),
    );
    ui.add_space(8.0);
    if items.is_empty() {
        empty_state(
            ui,
            tokens,
            "No activity yet",
            "When Tide does something in simulation, it will appear here in plain English.",
        );
        return;
    }
    ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
        for item in items.iter().rev().take(MAX_ACTIVITY_DISPLAYED) {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} {}", item.kind.symbol(), item.kind.word()))
                        .strong()
                        .color(item.kind.color(tokens)),
                );
                ui.label(
                    RichText::new(&item.timestamp_label)
                        .monospace()
                        .size(TYPE_BODY_SM)
                        .color(tokens.on_surface_variant),
                );
                ui.label(RichText::new(&item.title).color(tokens.on_surface));
            });
            if let Some(detail) = &item.detail {
                ui.label(
                    RichText::new(detail)
                        .size(TYPE_BODY_SM)
                        .color(tokens.on_surface_variant),
                );
            }
            ui.separator();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_display_is_bounded() {
        assert_eq!(MAX_ACTIVITY_DISPLAYED, 50);
        let item = ActivityItem {
            timestamp_label: "14:32:08 IST".to_string(),
            title: "Simulation started".to_string(),
            detail: None,
            kind: StatusKind::Info,
        };
        assert_eq!(item.kind, StatusKind::Info);
    }
}
