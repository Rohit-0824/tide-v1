use crate::theme::DesignTokens;
use eframe::egui::{Color32, RichText, Ui};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Ok,
    Warning,
    Error,
    Unknown,
    Info,
    Pending,
}

impl StatusKind {
    pub fn symbol(self) -> &'static str {
        match self {
            StatusKind::Ok => "[OK]",
            StatusKind::Warning => "[!]",
            StatusKind::Error => "[X]",
            StatusKind::Unknown => "[?]",
            StatusKind::Info => "[i]",
            StatusKind::Pending => "[...]",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            StatusKind::Ok => "OK",
            StatusKind::Warning => "Warning",
            StatusKind::Error => "Error",
            StatusKind::Unknown => "Unknown",
            StatusKind::Info => "Info",
            StatusKind::Pending => "Pending",
        }
    }

    pub fn color(self, tokens: &DesignTokens) -> Color32 {
        match self {
            StatusKind::Ok => tokens.success,
            StatusKind::Warning => tokens.warning,
            StatusKind::Error => tokens.error,
            StatusKind::Unknown | StatusKind::Pending => tokens.on_surface_variant,
            StatusKind::Info => tokens.primary,
        }
    }
}

pub fn status_indicator(ui: &mut Ui, tokens: &DesignTokens, kind: StatusKind, label: &str) {
    ui.add(
        eframe::egui::Label::new(
            RichText::new(format!("{} {}: {}", kind.symbol(), kind.word(), label))
                .strong()
                .color(kind.color(tokens)),
        )
        .truncate(),
    );
}

pub fn simulation_mode_indicator(ui: &mut Ui, tokens: &DesignTokens, compact: bool) {
    eframe::egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("[!] SIMULATION")
                    .strong()
                    .color(tokens.warning),
            );
            if !compact {
                ui.add(
                    eframe::egui::Label::new(
                        RichText::new("Paper trading only - no real orders")
                            .color(tokens.on_surface_variant),
                    )
                    .truncate(),
                );
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_text_symbol_and_word_not_colour_only() {
        let kinds = [
            StatusKind::Ok,
            StatusKind::Warning,
            StatusKind::Error,
            StatusKind::Unknown,
            StatusKind::Info,
            StatusKind::Pending,
        ];
        let mut symbols: Vec<&str> = kinds.iter().map(|k| k.symbol()).collect();
        symbols.sort_unstable();
        symbols.dedup();
        assert_eq!(symbols.len(), kinds.len());
        assert_eq!(StatusKind::Warning.symbol(), "[!]");
        assert_eq!(StatusKind::Unknown.word(), "Unknown");
    }

    #[test]
    fn status_colours_come_from_active_tokens() {
        assert_eq!(
            StatusKind::Ok.color(&crate::theme::DARK_TOKENS),
            crate::theme::DARK_TOKENS.success
        );
        assert_eq!(
            StatusKind::Error.color(&crate::theme::LIGHT_TOKENS),
            crate::theme::LIGHT_TOKENS.error
        );
        assert_eq!(
            StatusKind::Info.color(&crate::theme::DARK_TOKENS),
            crate::theme::DARK_TOKENS.primary
        );
    }
}
