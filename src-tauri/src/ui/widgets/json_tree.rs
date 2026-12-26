use eframe::egui;
use serde_json::Value;

use crate::ui::theme::ThemePalette;

pub fn json_tree(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    id: impl egui::AsIdSalt,
    value: &Value,
    expanded_all: bool,
) {
    ui.push_id(id, |ui| {
        render_value(ui, palette, "root", value, expanded_all, 0);
    });
}

fn render_value(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    key: &str,
    value: &Value,
    expanded_all: bool,
    depth: usize,
) {
    let default_open = expanded_all || depth == 0;
    match value {
        Value::Object(map) => {
            egui::CollapsingHeader::new(format!("{key} {{{}}}", map.len()))
                .id_salt((key, depth, map.len(), expanded_all))
                .default_open(default_open)
                .show(ui, |ui| {
                    for (k, v) in map {
                        render_value(ui, palette, k, v, expanded_all, depth + 1);
                    }
                });
        }
        Value::Array(arr) => {
            egui::CollapsingHeader::new(format!("{key} [{}]", arr.len()))
                .id_salt((key, depth, arr.len(), expanded_all))
                .default_open(default_open)
                .show(ui, |ui| {
                    for (i, v) in arr.iter().enumerate() {
                        render_value(ui, palette, &format!("[{i}]"), v, expanded_all, depth + 1);
                    }
                });
        }
        Value::String(s) => {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(format!("{key}:")).monospace().size(12.0).color(palette.foreground));
                ui.label(egui::RichText::new(format!("\"{s}\"")).monospace().size(12.0).color(palette.success));
            });
        }
        Value::Number(n) => {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{key}:")).monospace().size(12.0).color(palette.foreground));
                ui.label(egui::RichText::new(n.to_string()).monospace().size(12.0).color(palette.info));
            });
        }
        Value::Bool(b) => {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{key}:")).monospace().size(12.0).color(palette.foreground));
                ui.label(egui::RichText::new(b.to_string()).monospace().size(12.0).color(palette.primary));
            });
        }
        Value::Null => {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{key}:")).monospace().size(12.0).color(palette.foreground));
                ui.label(egui::RichText::new("null").monospace().size(12.0).color(palette.muted_foreground));
            });
        }
    }
}
