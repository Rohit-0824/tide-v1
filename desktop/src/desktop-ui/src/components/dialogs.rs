use crate::theme::DesignTokens;
use eframe::egui::{Align2, Button, Color32, Context, Key, RichText, Stroke, Ui, Vec2, Window};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmationDialog {
    pub open: bool,
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub cancel_label: String,
    pub danger: bool,
}

impl ConfirmationDialog {
    pub fn new(
        title: impl Into<String>,
        body: impl Into<String>,
        confirm_label: impl Into<String>,
        cancel_label: impl Into<String>,
        danger: bool,
    ) -> Self {
        Self {
            open: false,
            title: title.into(),
            body: body.into(),
            confirm_label: confirm_label.into(),
            cancel_label: cancel_label.into(),
            danger,
        }
    }

    pub fn emergency_stop() -> Self {
        Self::new(
            "Stop automated trading?",
            "This stops new orders in simulation and locks automation until recovery is reviewed. Existing positions are not closed just by stopping new orders.",
            "Yes, stop now",
            "Cancel",
            true,
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ConfirmationOutcome {
    Pending,
    Confirmed,
    Cancelled,
}

pub fn confirmation_dialog(
    ctx: &Context,
    tokens: &DesignTokens,
    dialog: &mut ConfirmationDialog,
) -> ConfirmationOutcome {
    if !dialog.open {
        return ConfirmationOutcome::Pending;
    }
    if ctx.input(|input| input.key_pressed(Key::Escape)) {
        dialog.open = false;
        return ConfirmationOutcome::Cancelled;
    }

    let mut outcome = ConfirmationOutcome::Pending;
    let title = dialog.title.clone();
    let body = dialog.body.clone();
    let confirm_label = dialog.confirm_label.clone();
    let cancel_label = dialog.cancel_label.clone();
    let danger = dialog.danger;

    Window::new(title)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(&body).color(tokens.on_surface));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let cancel = ui.add(
                    Button::new(RichText::new(&cancel_label).color(tokens.on_surface))
                        .min_size(Vec2::new(140.0, 40.0)),
                );
                if cancel.clicked() {
                    outcome = ConfirmationOutcome::Cancelled;
                }
                let (fill, on_fill) = if danger {
                    (tokens.error, tokens.on_error)
                } else {
                    (tokens.primary, tokens.on_primary)
                };
                let confirm = ui.add(
                    Button::new(
                        RichText::new(format!("[!] {}", confirm_label))
                            .strong()
                            .color(on_fill),
                    )
                    .fill(fill)
                    .stroke(Stroke::new(1.0, fill))
                    .min_size(Vec2::new(160.0, 40.0)),
                );
                if confirm.clicked() {
                    outcome = ConfirmationOutcome::Confirmed;
                }
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new("Press Escape to cancel. Use Tab to move between buttons, then Enter to choose.")
                    .size(12.0)
                    .color(tokens.on_surface_variant),
            );
        });

    if outcome != ConfirmationOutcome::Pending {
        dialog.open = false;
    }
    outcome
}

pub fn emergency_stop_control(ui: &mut Ui, tokens: &DesignTokens, enabled: bool) -> bool {
    let label = if enabled {
        "[!] Emergency Stop"
    } else {
        "[!] Emergency Stop (unavailable)"
    };
    let fill: Color32 = tokens.error;
    let response = ui.add_enabled(
        enabled,
        Button::new(RichText::new(label).strong().color(tokens.on_error))
            .fill(fill)
            .stroke(Stroke::new(1.0, fill))
            .min_size(Vec2::new(190.0, 40.0)),
    );
    let response = response.on_hover_text(
        "Immediately latches the emergency stop: blocks new simulated orders and preserves existing positions. It never sends a real-money order.",
    );
    response.clicked()
}
