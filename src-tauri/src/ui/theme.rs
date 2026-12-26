use std::fs;
use std::path::Path;

use eframe::egui::{self, Color32, CornerRadius, Stroke, Style, Visuals};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::Light => ThemePalette::light(),
            Self::Dark => ThemePalette::dark(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UiPrefs {
    pub theme: ThemeMode,
}

impl UiPrefs {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub mode: ThemeMode,
    pub background: Color32,
    pub foreground: Color32,
    pub card: Color32,
    pub primary: Color32,
    pub primary_foreground: Color32,
    pub secondary: Color32,
    pub secondary_foreground: Color32,
    pub muted: Color32,
    pub muted_foreground: Color32,
    pub accent: Color32,
    pub accent_foreground: Color32,
    pub destructive: Color32,
    pub border: Color32,
    pub input: Color32,
    pub success: Color32,
    pub success_foreground: Color32,
    pub warning: Color32,
    pub warning_foreground: Color32,
    pub info: Color32,
    pub info_foreground: Color32,
    pub brand_gold: Color32,
    pub brand_gold_bright: Color32,
    pub brand_cyan: Color32,
    pub brand_cyan_light: Color32,
    pub brand_surface: Color32,
    pub sidebar: Color32,
    pub sidebar_foreground: Color32,
    pub sidebar_border: Color32,
    pub logo_blocks: [Color32; 9],
}

impl ThemePalette {
    pub const fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            background: Color32::from_rgb(0xf4, 0xf1, 0xec),
            foreground: Color32::from_rgb(0x06, 0x0b, 0x16),
            card: Color32::from_rgb(0xff, 0xfd, 0xfa),
            primary: Color32::from_rgb(0xca, 0x6a, 0x00),
            primary_foreground: Color32::from_rgb(0xfd, 0xfc, 0xf8),
            secondary: Color32::from_rgb(0xeb, 0xe7, 0xdf),
            secondary_foreground: Color32::from_rgb(0x14, 0x1b, 0x26),
            muted: Color32::from_rgb(0xe7, 0xe4, 0xdd),
            muted_foreground: Color32::from_rgb(0x54, 0x5e, 0x6f),
            accent: Color32::from_rgb(0xe5, 0xdd, 0xd1),
            accent_foreground: Color32::from_rgb(0x14, 0x1b, 0x26),
            destructive: Color32::from_rgb(0xe7, 0x00, 0x0b),
            border: Color32::from_rgb(0xcd, 0xc3, 0xb2),
            input: Color32::from_rgb(0xef, 0xeb, 0xe2),
            success: Color32::from_rgb(0x00, 0x8c, 0x3a),
            success_foreground: Color32::from_rgb(0xfd, 0xfc, 0xf8),
            warning: Color32::from_rgb(0xe8, 0x9d, 0x00),
            warning_foreground: Color32::from_rgb(0x0c, 0x12, 0x1a),
            info: Color32::from_rgb(0x00, 0x7e, 0xb7),
            info_foreground: Color32::from_rgb(0xfd, 0xfc, 0xf8),
            brand_gold: Color32::from_rgb(0xda, 0x95, 0x0b),
            brand_gold_bright: Color32::from_rgb(0xfe, 0xd2, 0x5f),
            brand_cyan: Color32::from_rgb(0x4e, 0xdd, 0xd8),
            brand_cyan_light: Color32::from_rgb(0x9e, 0xef, 0xec),
            brand_surface: Color32::from_rgb(0x20, 0x22, 0x24),
            sidebar: Color32::from_rgb(0xfb, 0xfa, 0xf7),
            sidebar_foreground: Color32::from_rgb(0x06, 0x0b, 0x16),
            sidebar_border: Color32::from_rgb(0xd5, 0xcd, 0xc0),
            logo_blocks: [
                Color32::from_rgb(0x06, 0x0b, 0x16),
                Color32::from_rgb(0x0f, 0x16, 0x21),
                Color32::from_rgb(0x1b, 0x22, 0x2e),
                Color32::from_rgb(0x26, 0x2e, 0x3c),
                Color32::from_rgb(0x31, 0x3b, 0x4a),
                Color32::from_rgb(0x3d, 0x48, 0x5b),
                Color32::from_rgb(0x48, 0x56, 0x6c),
                Color32::from_rgb(0x54, 0x64, 0x7d),
                Color32::from_rgb(0x61, 0x72, 0x8f),
            ],
        }
    }

    pub fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            background: Color32::from_rgb(0x1a, 0x1d, 0x22),
            foreground: Color32::from_rgb(0xf5, 0xee, 0xe0),
            card: Color32::from_rgb(0x23, 0x27, 0x2c),
            primary: Color32::from_rgb(0xf9, 0xb7, 0x3f),
            primary_foreground: Color32::from_rgb(0x09, 0x0b, 0x0f),
            secondary: Color32::from_rgb(0x2f, 0x33, 0x3a),
            secondary_foreground: Color32::from_rgb(0xeb, 0xe4, 0xd6),
            muted: Color32::from_rgb(0x2a, 0x2e, 0x34),
            muted_foreground: Color32::from_rgb(0xaf, 0xa3, 0x90),
            accent: Color32::from_rgb(0x3e, 0x37, 0x2e),
            accent_foreground: Color32::from_rgb(0xf5, 0xee, 0xe0),
            destructive: Color32::from_rgb(0xff, 0x64, 0x67),
            border: Color32::from_rgba_unmultiplied(0xeb, 0xb3, 0x60, 0x40),
            input: Color32::from_rgb(0x1f, 0x22, 0x27),
            success: Color32::from_rgb(0x2c, 0xbb, 0x67),
            success_foreground: Color32::from_rgb(0x09, 0x0b, 0x0f),
            warning: Color32::from_rgb(0xff, 0xc2, 0x49),
            warning_foreground: Color32::from_rgb(0x09, 0x0b, 0x0f),
            info: Color32::from_rgb(0x3d, 0xcf, 0xcb),
            info_foreground: Color32::from_rgb(0x09, 0x0b, 0x0f),
            brand_gold: Color32::from_rgb(0xf2, 0xa6, 0x18),
            brand_gold_bright: Color32::from_rgb(0xff, 0xd6, 0x5a),
            brand_cyan: Color32::from_rgb(0x47, 0xe8, 0xe4),
            brand_cyan_light: Color32::from_rgb(0x9a, 0xf8, 0xf4),
            brand_surface: Color32::from_rgb(0x20, 0x22, 0x24),
            sidebar: Color32::from_rgb(0x13, 0x16, 0x1c),
            sidebar_foreground: Color32::from_rgb(0xf5, 0xee, 0xe0),
            sidebar_border: Color32::from_rgba_unmultiplied(0xeb, 0xb4, 0x5f, 0x33),
            logo_blocks: [
                Color32::from_rgb(0xc0, 0x80, 0x00),
                Color32::from_rgb(0xd4, 0x8e, 0x00),
                Color32::from_rgb(0xe0, 0x9c, 0x1a),
                Color32::from_rgb(0xf2, 0xa6, 0x18),
                Color32::from_rgb(0xf9, 0xb7, 0x3f),
                Color32::from_rgb(0xfd, 0xc3, 0x57),
                Color32::from_rgb(0xff, 0xcf, 0x60),
                Color32::from_rgb(0xff, 0xd8, 0x72),
                Color32::from_rgb(0xff, 0xe1, 0x83),
            ],
        }
    }

    pub fn with_alpha(c: Color32, alpha: u8) -> Color32 {
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
    }

    pub fn apply_to_ctx(&self, ctx: &egui::Context) {
        let mut visuals = match self.mode {
            ThemeMode::Light => Visuals::light(),
            ThemeMode::Dark => Visuals::dark(),
        };
        visuals.panel_fill = self.background;
        visuals.window_fill = self.card;
        visuals.extreme_bg_color = self.input;
        visuals.faint_bg_color = self.muted;
        visuals.override_text_color = Some(self.foreground);
        visuals.selection.bg_fill = Self::with_alpha(self.brand_cyan, 90);
        visuals.selection.stroke = Stroke::new(1.0, self.brand_cyan);
        visuals.widgets.noninteractive.bg_fill = self.card;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.foreground);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
        visuals.widgets.inactive.bg_fill = self.secondary;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, self.border);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, self.foreground);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        visuals.widgets.hovered.bg_fill = self.accent;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, self.primary);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, self.accent_foreground);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        visuals.widgets.active.bg_fill = self.primary;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, self.primary);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, self.primary_foreground);
        visuals.widgets.active.corner_radius = CornerRadius::same(6);

        let mut style = Style {
            visuals,
            ..Default::default()
        };
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.interact_size = egui::vec2(36.0, 28.0);
        let theme = match self.mode {
            ThemeMode::Light => egui::Theme::Light,
            ThemeMode::Dark => egui::Theme::Dark,
        };
        ctx.set_theme(theme);
        ctx.set_style_of(theme, style);
    }
}

pub const SIDEBAR_WIDTH: f32 = 225.0;
pub const HEADER_HEIGHT: f32 = 64.0;
pub const DATA_MAX_WIDTH: f32 = 788.0;
pub const FORM_MAX_WIDTH: f32 = 768.0;
pub const WIZARD_MAX_WIDTH: f32 = 672.0;
