use eframe::egui::{
    Color32, Context, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Theme, Vec2,
};
use std::collections::BTreeMap;

pub const SIDEBAR_WIDTH: f32 = 240.0;
pub const TOP_BAR_HEIGHT: f32 = 64.0;
pub const PAGE_MARGIN: f32 = 24.0;
pub const CONTENT_MAX_WIDTH: f32 = 1440.0;

pub const SPACING_XS: f32 = 4.0;
pub const SPACING_SM: f32 = 8.0;
pub const SPACING_MD: f32 = 16.0;
pub const SPACING_LG: f32 = 24.0;
pub const SPACING_XL: f32 = 32.0;

pub const RADIUS_SM: f32 = 4.0;
pub const RADIUS_DEFAULT: f32 = 8.0;
pub const RADIUS_MD: f32 = 10.0;
pub const RADIUS_LG: f32 = 12.0;
pub const RADIUS_XL: f32 = 16.0;

pub const TYPE_DISPLAY_LG: f32 = 44.0;
pub const TYPE_HEADLINE_LG: f32 = 28.0;
pub const TYPE_HEADLINE_MD: f32 = 22.0;
pub const TYPE_HEADLINE_SM: f32 = 18.0;
pub const TYPE_TITLE_MD: f32 = 16.0;
pub const TYPE_BODY_MD: f32 = 14.0;
pub const TYPE_BODY_SM: f32 = 12.0;
pub const TYPE_LABEL_SM: f32 = 11.0;
pub const TYPE_MONO_MD: f32 = 13.0;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    HighContrastDark,
    HighContrastLight,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 4] = [
        ThemeMode::Dark,
        ThemeMode::Light,
        ThemeMode::HighContrastDark,
        ThemeMode::HighContrastLight,
    ];

    pub fn toggle(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::HighContrastDark => ThemeMode::HighContrastLight,
            ThemeMode::HighContrastLight => ThemeMode::HighContrastDark,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
            ThemeMode::HighContrastDark => "High Contrast Dark",
            ThemeMode::HighContrastLight => "High Contrast Light",
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, ThemeMode::Dark | ThemeMode::HighContrastDark)
    }

    fn egui_theme(self) -> Theme {
        if self.is_dark() {
            Theme::Dark
        } else {
            Theme::Light
        }
    }
}

pub const MIN_TEXT_ZOOM: f32 = 0.9;
pub const MAX_TEXT_ZOOM: f32 = 1.5;

pub fn clamp_text_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        zoom.clamp(MIN_TEXT_ZOOM, MAX_TEXT_ZOOM)
    } else {
        1.0
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DesignTokens {
    pub primary: Color32,
    pub on_primary: Color32,
    pub primary_container: Color32,
    pub on_primary_container: Color32,
    pub secondary: Color32,
    pub on_secondary: Color32,
    pub secondary_container: Color32,
    pub on_secondary_container: Color32,
    pub success: Color32,
    pub on_success: Color32,
    pub success_container: Color32,
    pub on_success_container: Color32,
    pub warning: Color32,
    pub on_warning: Color32,
    pub warning_container: Color32,
    pub on_warning_container: Color32,
    pub error: Color32,
    pub on_error: Color32,
    pub error_container: Color32,
    pub on_error_container: Color32,
    pub background: Color32,
    pub on_background: Color32,
    pub surface: Color32,
    pub surface_container_lowest: Color32,
    pub surface_container_low: Color32,
    pub surface_container: Color32,
    pub surface_container_high: Color32,
    pub surface_container_highest: Color32,
    pub on_surface: Color32,
    pub on_surface_variant: Color32,
    pub outline: Color32,
    pub outline_variant: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const LIGHT_TOKENS: DesignTokens = DesignTokens {
    primary: rgb(0x00, 0x4A, 0xC6),
    on_primary: rgb(0xFF, 0xFF, 0xFF),
    primary_container: rgb(0xDB, 0xE1, 0xFF),
    on_primary_container: rgb(0x00, 0x17, 0x4B),
    secondary: rgb(0x49, 0x5C, 0x95),
    on_secondary: rgb(0xFF, 0xFF, 0xFF),
    secondary_container: rgb(0xEE, 0xF0, 0xFF),
    on_secondary_container: rgb(0x18, 0x2D, 0x63),
    success: rgb(0x0F, 0x6B, 0x3A),
    on_success: rgb(0xFF, 0xFF, 0xFF),
    success_container: rgb(0xD3, 0xF4, 0xDF),
    on_success_container: rgb(0x06, 0x3B, 0x1E),
    warning: rgb(0x8C, 0x52, 0x00),
    on_warning: rgb(0xFF, 0xFF, 0xFF),
    warning_container: rgb(0xFF, 0xEB, 0xCC),
    on_warning_container: rgb(0x4A, 0x2A, 0x00),
    error: rgb(0xBA, 0x1A, 0x1A),
    on_error: rgb(0xFF, 0xFF, 0xFF),
    error_container: rgb(0xFF, 0xDA, 0xD6),
    on_error_container: rgb(0x41, 0x00, 0x02),
    background: rgb(0xF5, 0xF6, 0xFA),
    on_background: rgb(0x19, 0x1B, 0x23),
    surface: rgb(0xF5, 0xF6, 0xFA),
    surface_container_lowest: rgb(0xFF, 0xFF, 0xFF),
    surface_container_low: rgb(0xEE, 0xF0, 0xF6),
    surface_container: rgb(0xE6, 0xE8, 0xF0),
    surface_container_high: rgb(0xDD, 0xE0, 0xEA),
    surface_container_highest: rgb(0xD4, 0xD7, 0xE2),
    on_surface: rgb(0x19, 0x1B, 0x23),
    on_surface_variant: rgb(0x43, 0x46, 0x55),
    outline: rgb(0x73, 0x76, 0x86),
    outline_variant: rgb(0xC3, 0xC6, 0xD7),
};

pub const DARK_TOKENS: DesignTokens = DesignTokens {
    primary: rgb(0xB4, 0xC5, 0xFF),
    on_primary: rgb(0x00, 0x2A, 0x78),
    primary_container: rgb(0x1E, 0x3A, 0x8A),
    on_primary_container: rgb(0xDB, 0xE1, 0xFF),
    secondary: rgb(0x96, 0xA9, 0xE7),
    on_secondary: rgb(0x18, 0x2D, 0x63),
    secondary_container: rgb(0x24, 0x30, 0x54),
    on_secondary_container: rgb(0xDB, 0xE1, 0xFF),
    success: rgb(0x4A, 0xDE, 0x80),
    on_success: rgb(0x05, 0x2E, 0x16),
    success_container: rgb(0x11, 0x38, 0x22),
    on_success_container: rgb(0xBB, 0xF7, 0xD0),
    warning: rgb(0xFB, 0xBF, 0x24),
    on_warning: rgb(0x3B, 0x20, 0x00),
    warning_container: rgb(0x3B, 0x28, 0x09),
    on_warning_container: rgb(0xFD, 0xE6, 0x8A),
    error: rgb(0xF8, 0x71, 0x71),
    on_error: rgb(0x45, 0x0A, 0x0A),
    error_container: rgb(0x4C, 0x16, 0x18),
    on_error_container: rgb(0xFE, 0xCA, 0xCA),
    background: rgb(0x11, 0x13, 0x1B),
    on_background: rgb(0xE1, 0xE2, 0xED),
    surface: rgb(0x11, 0x13, 0x1B),
    surface_container_lowest: rgb(0x0C, 0x0E, 0x16),
    surface_container_low: rgb(0x19, 0x1B, 0x23),
    surface_container: rgb(0x1D, 0x1F, 0x27),
    surface_container_high: rgb(0x28, 0x2A, 0x32),
    surface_container_highest: rgb(0x32, 0x34, 0x3D),
    on_surface: rgb(0xE1, 0xE2, 0xED),
    on_surface_variant: rgb(0xB6, 0xB9, 0xC9),
    outline: rgb(0x8D, 0x90, 0xA0),
    outline_variant: rgb(0x32, 0x35, 0x42),
};

pub const HIGH_CONTRAST_DARK_TOKENS: DesignTokens = DesignTokens {
    primary: rgb(0xFF, 0xE6, 0x6D),
    on_primary: rgb(0x00, 0x00, 0x00),
    primary_container: rgb(0x33, 0x2B, 0x00),
    on_primary_container: rgb(0xFF, 0xF3, 0xB0),
    secondary: rgb(0x7C, 0xDA, 0xFF),
    on_secondary: rgb(0x00, 0x00, 0x00),
    secondary_container: rgb(0x00, 0x29, 0x3A),
    on_secondary_container: rgb(0xC2, 0xEE, 0xFF),
    success: rgb(0x52, 0xFF, 0x9A),
    on_success: rgb(0x00, 0x00, 0x00),
    success_container: rgb(0x00, 0x33, 0x18),
    on_success_container: rgb(0xC8, 0xFF, 0xDF),
    warning: rgb(0xFF, 0xD1, 0x47),
    on_warning: rgb(0x00, 0x00, 0x00),
    warning_container: rgb(0x3A, 0x28, 0x00),
    on_warning_container: rgb(0xFF, 0xEC, 0xAA),
    error: rgb(0xFF, 0x7A, 0x7A),
    on_error: rgb(0x00, 0x00, 0x00),
    error_container: rgb(0x3D, 0x00, 0x00),
    on_error_container: rgb(0xFF, 0xD6, 0xD6),
    background: rgb(0x00, 0x00, 0x00),
    on_background: rgb(0xFF, 0xFF, 0xFF),
    surface: rgb(0x00, 0x00, 0x00),
    surface_container_lowest: rgb(0x00, 0x00, 0x00),
    surface_container_low: rgb(0x0A, 0x0A, 0x0A),
    surface_container: rgb(0x14, 0x14, 0x14),
    surface_container_high: rgb(0x22, 0x22, 0x22),
    surface_container_highest: rgb(0x30, 0x30, 0x30),
    on_surface: rgb(0xFF, 0xFF, 0xFF),
    on_surface_variant: rgb(0xE0, 0xE0, 0xE0),
    outline: rgb(0xFF, 0xFF, 0xFF),
    outline_variant: rgb(0xA6, 0xA6, 0xA6),
};

pub const HIGH_CONTRAST_LIGHT_TOKENS: DesignTokens = DesignTokens {
    primary: rgb(0x00, 0x2B, 0x80),
    on_primary: rgb(0xFF, 0xFF, 0xFF),
    primary_container: rgb(0xD6, 0xE4, 0xFF),
    on_primary_container: rgb(0x00, 0x11, 0x33),
    secondary: rgb(0x1C, 0x31, 0x5E),
    on_secondary: rgb(0xFF, 0xFF, 0xFF),
    secondary_container: rgb(0xE0, 0xE8, 0xF8),
    on_secondary_container: rgb(0x0A, 0x14, 0x2B),
    success: rgb(0x00, 0x52, 0x24),
    on_success: rgb(0xFF, 0xFF, 0xFF),
    success_container: rgb(0xC8, 0xF5, 0xDA),
    on_success_container: rgb(0x00, 0x26, 0x10),
    warning: rgb(0x6E, 0x3B, 0x00),
    on_warning: rgb(0xFF, 0xFF, 0xFF),
    warning_container: rgb(0xFF, 0xE4, 0xB8),
    on_warning_container: rgb(0x33, 0x1B, 0x00),
    error: rgb(0x8E, 0x00, 0x00),
    on_error: rgb(0xFF, 0xFF, 0xFF),
    error_container: rgb(0xFF, 0xD2, 0xD2),
    on_error_container: rgb(0x33, 0x00, 0x00),
    background: rgb(0xFF, 0xFF, 0xFF),
    on_background: rgb(0x00, 0x00, 0x00),
    surface: rgb(0xFF, 0xFF, 0xFF),
    surface_container_lowest: rgb(0xFF, 0xFF, 0xFF),
    surface_container_low: rgb(0xF2, 0xF2, 0xF2),
    surface_container: rgb(0xE6, 0xE6, 0xE6),
    surface_container_high: rgb(0xD9, 0xD9, 0xD9),
    surface_container_highest: rgb(0xCC, 0xCC, 0xCC),
    on_surface: rgb(0x00, 0x00, 0x00),
    on_surface_variant: rgb(0x1F, 0x1F, 0x1F),
    outline: rgb(0x00, 0x00, 0x00),
    outline_variant: rgb(0x4D, 0x4D, 0x4D),
};

impl DesignTokens {
    pub fn for_mode(mode: ThemeMode) -> &'static Self {
        match mode {
            ThemeMode::Dark => &DARK_TOKENS,
            ThemeMode::Light => &LIGHT_TOKENS,
            ThemeMode::HighContrastDark => &HIGH_CONTRAST_DARK_TOKENS,
            ThemeMode::HighContrastLight => &HIGH_CONTRAST_LIGHT_TOKENS,
        }
    }

    pub fn apply(&self, ctx: &Context, mode: ThemeMode) {
        self.apply_with_zoom(ctx, mode, 1.0);
    }

    /// Apply design tokens and a clamped text zoom (`0.9..=1.5`) without
    /// altering OS DPI scaling.
    pub fn apply_with_zoom(&self, ctx: &Context, mode: ThemeMode, zoom: f32) {
        let tokens = *self;
        let z = clamp_text_zoom(zoom);
        ctx.set_theme(mode.egui_theme());
        ctx.style_mut_of(mode.egui_theme(), move |style| {
            style.animation_time = 0.0;
            style.spacing.item_spacing = Vec2::new(SPACING_SM, SPACING_SM);
            style.spacing.button_padding = Vec2::new(SPACING_MD, 6.0);
            style.spacing.window_margin = Margin::same(16);
            style.spacing.interact_size = Vec2::new(72.0, 36.0);
            style.spacing.indent = SPACING_MD;

            let mut text_styles: BTreeMap<TextStyle, FontId> = BTreeMap::new();
            text_styles.insert(
                TextStyle::Heading,
                FontId::new(TYPE_HEADLINE_LG * z, FontFamily::Proportional),
            );
            text_styles.insert(
                TextStyle::Body,
                FontId::new(TYPE_BODY_MD * z, FontFamily::Proportional),
            );
            text_styles.insert(
                TextStyle::Button,
                FontId::new(TYPE_BODY_MD * z, FontFamily::Proportional),
            );
            text_styles.insert(
                TextStyle::Small,
                FontId::new(TYPE_BODY_SM * z, FontFamily::Proportional),
            );
            text_styles.insert(
                TextStyle::Monospace,
                FontId::new(TYPE_MONO_MD * z, FontFamily::Monospace),
            );
            style.text_styles = text_styles;

            let v = &mut style.visuals;
            v.dark_mode = mode.is_dark();
            v.panel_fill = tokens.background;
            v.window_fill = tokens.surface_container_lowest;
            v.faint_bg_color = tokens.surface_container_low;
            v.extreme_bg_color = tokens.surface_container_lowest;
            v.code_bg_color = tokens.surface_container;
            v.hyperlink_color = tokens.primary;
            v.warn_fg_color = tokens.warning;
            v.error_fg_color = tokens.error;
            v.weak_text_color = Some(tokens.on_surface_variant);
            v.window_stroke = Stroke::new(1.0, tokens.outline_variant);
            v.window_shadow = Shadow::NONE;
            v.popup_shadow = Shadow::NONE;
            v.selection.bg_fill = tokens.primary_container;
            v.selection.stroke = Stroke::new(1.5, tokens.on_primary_container);

            v.widgets.noninteractive.bg_fill = tokens.surface_container_lowest;
            v.widgets.noninteractive.weak_bg_fill = tokens.surface_container_low;
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, tokens.outline_variant);
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, tokens.on_surface);

            v.widgets.inactive.bg_fill = tokens.surface_container;
            v.widgets.inactive.weak_bg_fill = tokens.surface_container;
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, tokens.outline);
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, tokens.on_surface);

            v.widgets.hovered.bg_fill = tokens.surface_container_high;
            v.widgets.hovered.weak_bg_fill = tokens.surface_container_high;
            v.widgets.hovered.bg_stroke = Stroke::new(1.5, tokens.primary);
            v.widgets.hovered.fg_stroke = Stroke::new(1.0, tokens.on_surface);

            v.widgets.active.bg_fill = tokens.primary_container;
            v.widgets.active.weak_bg_fill = tokens.primary_container;
            v.widgets.active.bg_stroke = Stroke::new(2.0, tokens.primary);
            v.widgets.active.fg_stroke = Stroke::new(1.0, tokens.on_primary_container);

            v.widgets.open.bg_fill = tokens.surface_container_high;
            v.widgets.open.weak_bg_fill = tokens.surface_container_high;
            v.widgets.open.bg_stroke = Stroke::new(1.5, tokens.primary);
            v.widgets.open.fg_stroke = Stroke::new(1.0, tokens.on_surface);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_tokens_match_design_system() {
        assert_eq!(DARK_TOKENS.primary, rgb(0xB4, 0xC5, 0xFF));
        assert_eq!(DARK_TOKENS.background, rgb(0x11, 0x13, 0x1B));
        assert_eq!(DARK_TOKENS.success, rgb(0x4A, 0xDE, 0x80));
        assert_eq!(DARK_TOKENS.warning, rgb(0xFB, 0xBF, 0x24));
        assert_eq!(DARK_TOKENS.error, rgb(0xF8, 0x71, 0x71));
        assert_eq!(DARK_TOKENS.on_surface, rgb(0xE1, 0xE2, 0xED));
    }

    #[test]
    fn light_tokens_match_design_system() {
        assert_eq!(LIGHT_TOKENS.primary, rgb(0x00, 0x4A, 0xC6));
        assert_eq!(LIGHT_TOKENS.background, rgb(0xF5, 0xF6, 0xFA));
        assert_eq!(LIGHT_TOKENS.success, rgb(0x0F, 0x6B, 0x3A));
        assert_eq!(LIGHT_TOKENS.warning, rgb(0x8C, 0x52, 0x00));
        assert_eq!(LIGHT_TOKENS.error, rgb(0xBA, 0x1A, 0x1A));
        assert_eq!(LIGHT_TOKENS.on_surface, rgb(0x19, 0x1B, 0x23));
    }

    #[test]
    fn themes_are_distinct_and_dark_is_default() {
        assert_eq!(ThemeMode::default(), ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.toggle(), ThemeMode::Light);
        assert_ne!(DARK_TOKENS.background, LIGHT_TOKENS.background);
        assert_ne!(DARK_TOKENS.primary, LIGHT_TOKENS.primary);
        assert_eq!(*DesignTokens::for_mode(ThemeMode::Dark), DARK_TOKENS);
        assert_eq!(*DesignTokens::for_mode(ThemeMode::Light), LIGHT_TOKENS);
    }

    #[test]
    fn layout_tokens_match_design_system() {
        assert_eq!(SIDEBAR_WIDTH, 240.0);
        assert_eq!(TOP_BAR_HEIGHT, 64.0);
        assert_eq!(PAGE_MARGIN, 24.0);
        assert_eq!(CONTENT_MAX_WIDTH, 1440.0);
    }
}
