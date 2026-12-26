use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::ui::theme::ThemePalette;

#[allow(clippy::too_many_arguments)]
pub fn expandable_card(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    title: &str,
    subtitle: Option<&str>,
    badge_text: Option<&str>,
    expanded: bool,
    on_toggle: &mut bool,
    actions: impl FnOnce(&mut egui::Ui),
    body: impl FnOnce(&mut egui::Ui),
) {
    Frame::NONE
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let arrow = if expanded { "v" } else { ">" };
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(format!("{arrow}  {title}"))
                                .strong()
                                .size(14.5)
                                .color(palette.foreground),
                        )
                        .frame(false),
                    )
                    .clicked()
                {
                    *on_toggle = true;
                }
                if let Some(badge) = badge_text {
                    Frame::NONE
                        .fill(ThemePalette::with_alpha(palette.primary, 28))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new(badge).size(11.5).color(palette.primary));
                        });
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    actions(ui);
                });
            });
            if let Some(sub) = subtitle {
                if !sub.is_empty() {
                    ui.label(egui::RichText::new(sub).size(12.0).color(palette.muted_foreground));
                }
            }
            if expanded {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
                body(ui);
            }
        });
}
