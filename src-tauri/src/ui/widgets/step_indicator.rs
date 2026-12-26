use eframe::egui::{self, CornerRadius, Sense, Stroke, Vec2};

use crate::ui::theme::ThemePalette;

pub fn step_indicator(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    current: usize,
    labels: &[&str],
) -> Option<usize> {
    let mut clicked = None;
    let total = labels.len();
    ui.vertical_centered(|ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (idx, label) in labels.iter().enumerate() {
                let step_num = idx + 1;
                let completed = step_num < current;
                let active = step_num == current;

                ui.vertical(|ui| {
                    ui.set_min_width(96.0);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                        let (circle_rect, resp) =
                            ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
                        let (fill, fg, stroke) = if active {
                            (palette.primary, palette.primary_foreground, Stroke::NONE)
                        } else if completed {
                            (palette.success, palette.success_foreground, Stroke::NONE)
                        } else {
                            (
                                palette.muted,
                                palette.muted_foreground,
                                Stroke::new(1.0, palette.border),
                            )
                        };
                        ui.painter().circle_filled(circle_rect.center(), 16.0, fill);
                        if stroke != Stroke::NONE {
                            ui.painter().circle_stroke(circle_rect.center(), 16.0, stroke);
                        }
                        let glyph = if completed {
                            "OK".to_string()
                        } else {
                            step_num.to_string()
                        };
                        ui.painter().text(
                            circle_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            glyph,
                            egui::FontId::proportional(13.0),
                            fg,
                        );
                        if completed && resp.clicked() {
                            clicked = Some(step_num);
                        }
                        let label_color = if active {
                            palette.primary
                        } else if completed {
                            palette.success
                        } else {
                            palette.muted_foreground
                        };
                        ui.label(egui::RichText::new(*label).size(12.0).strong().color(label_color));
                    });
                });

                if step_num < total {
                    let (line_rect, _) =
                        ui.allocate_exact_size(egui::vec2(72.0, 2.0), Sense::hover());
                    let color = if completed {
                        palette.success
                    } else {
                        palette.border
                    };
                    ui.painter()
                        .rect_filled(line_rect, CornerRadius::same(1), color);
                }
            }
        });
    });
    ui.add_space(12.0);
    clicked
}
