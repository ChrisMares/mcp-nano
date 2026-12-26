use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::ui::theme::ThemePalette;

pub fn card(ui: &mut egui::Ui, palette: &ThemePalette, add: impl FnOnce(&mut egui::Ui)) {
    Frame::NONE
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, add);
}

pub fn card_inner(ui: &mut egui::Ui, palette: &ThemePalette, add: impl FnOnce(&mut egui::Ui)) {
    Frame::NONE
        .fill(palette.background)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, add);
}

pub fn page_heading(ui: &mut egui::Ui, palette: &ThemePalette, title: &str, subtitle: Option<&str>) {
    ui.label(
        egui::RichText::new(title)
            .size(22.0)
            .strong()
            .color(palette.foreground),
    );
    if palette.mode == crate::ui::theme::ThemeMode::Light {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(60.0, 3.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::same(2), palette.brand_cyan);
    }
    if let Some(sub) = subtitle {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(sub).size(13.0).color(palette.muted_foreground));
    }
    ui.add_space(10.0);
}

pub fn primary_button(ui: &mut egui::Ui, palette: &ThemePalette, text: &str, enabled: bool) -> egui::Response {
    primary_button_sized(ui, palette, text, enabled, 0.0)
}

pub fn primary_button_full(ui: &mut egui::Ui, palette: &ThemePalette, text: &str, enabled: bool) -> egui::Response {
    primary_button_sized(ui, palette, text, enabled, ui.available_width())
}

fn primary_button_sized(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    text: &str,
    enabled: bool,
    min_width: f32,
) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(
            egui::RichText::new(text)
                .strong()
                .color(if enabled {
                    palette.primary_foreground
                } else {
                    palette.muted_foreground
                }),
        )
        .fill(if enabled {
            palette.primary
        } else {
            ThemePalette::with_alpha(palette.primary, 90)
        })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(egui::vec2(min_width, 36.0)),
    )
}

pub fn secondary_button(ui: &mut egui::Ui, palette: &ThemePalette, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(palette.foreground))
            .fill(palette.card)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 32.0)),
    )
}

pub fn danger_button(ui: &mut egui::Ui, palette: &ThemePalette, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).color(palette.destructive))
            .fill(ThemePalette::with_alpha(palette.destructive, 18))
            .stroke(Stroke::new(1.0, ThemePalette::with_alpha(palette.destructive, 90)))
            .corner_radius(CornerRadius::same(6)),
    )
}

pub fn confirm_danger_button(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    text: &str,
    enabled: bool,
) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(text).strong().color(egui::Color32::WHITE))
            .fill(if enabled {
                palette.destructive
            } else {
                ThemePalette::with_alpha(palette.destructive, 100)
            })
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(6)),
    )
}
