use eframe::egui::{self, CornerRadius, Stroke};

use crate::ui::theme::ThemePalette;

pub fn number_stepper(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    id: impl egui::AsIdSalt,
    value: &mut i64,
    min: i64,
    max: i64,
    enabled: bool,
) -> bool {
    let mut changed = false;
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let dec = ui.add_enabled(
                enabled && *value > min,
                egui::Button::new("-")
                    .fill(palette.card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(4))
                    .min_size(egui::vec2(24.0, 24.0)),
            );
            if dec.clicked() {
                *value = (*value - 1).max(min);
                changed = true;
            }
            ui.add_sized(
                egui::vec2(32.0, 24.0),
                egui::Label::new(
                    egui::RichText::new(value.to_string())
                        .size(12.5)
                        .strong()
                        .color(palette.foreground),
                ),
            );
            let inc = ui.add_enabled(
                enabled && *value < max,
                egui::Button::new("+")
                    .fill(palette.card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(4))
                    .min_size(egui::vec2(24.0, 24.0)),
            );
            if inc.clicked() {
                *value = (*value + 1).min(max);
                changed = true;
            }
        });
    });
    changed
}
