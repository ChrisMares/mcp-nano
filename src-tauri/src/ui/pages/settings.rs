use eframe::egui::{self, Color32, Stroke};

use crate::models::response::BackendStatusResponse;
use crate::ui::theme::ThemePalette;
use crate::ui::widgets::badges::{format_bytes, pill};
use crate::ui::widgets::card::{card, page_heading};

pub fn render_settings(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    status: Option<&BackendStatusResponse>,
) {
    page_heading(ui, palette, "Settings", None);

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.label(egui::RichText::new("Model Status").size(16.0).strong().color(palette.foreground));
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Application Version").strong().size(13.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill(
                    ui,
                    palette.muted,
                    palette.muted_foreground,
                    Stroke::NONE,
                    env!("CARGO_PKG_VERSION"),
                );
            });
        });

        let Some(s) = status else {
            ui.separator();
            ui.label(egui::RichText::new("Loading model status...").size(13.0).color(palette.muted_foreground));
            return;
        };

        if s.model_statuses.is_empty() {
            ui.separator();
            ui.label(
                egui::RichText::new("Model status is unavailable because the embedding models have not loaded.")
                    .size(13.0)
                    .color(palette.muted_foreground),
            );
        } else {
            for model in &s.model_statuses {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&model.role).strong().size(13.5));
                    ui.label(egui::RichText::new(&model.model).size(13.0).color(palette.muted_foreground));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let is_gpu = model.device.contains("GPU");
                        let (bg, fg) = if is_gpu {
                            (ThemePalette::with_alpha(palette.success, 35), palette.success)
                        } else {
                            (palette.muted, palette.muted_foreground)
                        };
                        pill(ui, bg, fg, Stroke::NONE, &model.device);
                    });
                });
                if let Some(reason) = &model.cpu_reason {
                    ui.label(egui::RichText::new(reason).size(12.5).color(palette.muted_foreground));
                }
            }
        }

        let locations: [(&str, Option<&str>, Option<Option<u64>>); 3] = [
            ("Qdrant", s.qdrant_storage_path.as_deref(), None),
            ("SQLite", s.sqlite_path.as_deref(), None),
            ("Logs", s.logs_path.as_deref(), Some(s.logs_size_bytes)),
        ];

        for (name, path, maybe_size) in locations {
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(name).strong().size(13.5));
                ui.label(egui::RichText::new("Local storage").size(12.5).color(palette.muted_foreground));
                if let Some(sz) = maybe_size {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        pill(
                            ui,
                            palette.muted,
                            palette.muted_foreground,
                            Stroke::NONE,
                            &format_bytes(sz, "Size unavailable"),
                        );
                    });
                }
            });
            ui.label(
                egui::RichText::new(path.unwrap_or("Location unavailable"))
                    .monospace()
                    .size(12.5)
                    .color(Color32::from(palette.muted_foreground)),
            );
        }
    });
}
