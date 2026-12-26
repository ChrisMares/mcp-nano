use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Stroke};

use crate::models::response::BackendStatusResponse;
use crate::ui::theme::ThemePalette;

pub fn status_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

pub fn pill(ui: &mut egui::Ui, bg: Color32, fg: Color32, stroke: Stroke, text: &str) -> egui::Response {
    Frame::NONE
        .fill(bg)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.5).strong().color(fg));
        })
        .response
}

pub fn alert_error(ui: &mut egui::Ui, palette: &ThemePalette, message: &str) {
    Frame::NONE
        .fill(ThemePalette::with_alpha(palette.destructive, 28))
        .stroke(Stroke::new(1.0, ThemePalette::with_alpha(palette.destructive, 90)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(message).size(13.0).color(palette.destructive));
        });
}

pub fn alert_success(ui: &mut egui::Ui, palette: &ThemePalette, message: &str) {
    Frame::NONE
        .fill(ThemePalette::with_alpha(palette.success, 30))
        .stroke(Stroke::new(1.0, ThemePalette::with_alpha(palette.success, 110)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(message).size(13.0).strong().color(palette.success));
        });
}

pub fn embedding_device_badge(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    status: Option<&BackendStatusResponse>,
) -> egui::Response {
    let device = status.and_then(|s| s.embedding_device.as_deref());
    let ready = status.map(|s| s.embedders_ready).unwrap_or(false);
    let lower = device.unwrap_or("").to_lowercase();
    let is_gpu = ready && (lower.contains("cuda") || lower.contains("directml") || lower.contains("gpu"));
    let is_fallback = ready && lower.contains("fallback");

    let label = if !ready {
        "..."
    } else if is_fallback {
        "CPU fallback"
    } else if lower.starts_with("cuda") || lower.starts_with("directml") {
        "GPU"
    } else if lower.starts_with("cpu") {
        "CPU"
    } else {
        device.unwrap_or("...")
    };

    let (dot, bg, fg, stroke_color) = if !ready {
        (
            palette.muted_foreground,
            palette.muted,
            palette.muted_foreground,
            palette.border,
        )
    } else if is_gpu && !is_fallback {
        let g = Color32::from_rgb(0x10, 0xb9, 0x81);
        (
            g,
            ThemePalette::with_alpha(g, 28),
            palette.success,
            ThemePalette::with_alpha(g, 110),
        )
    } else if is_fallback {
        let a = Color32::from_rgb(0xf5, 0x9e, 0x0b);
        (
            a,
            ThemePalette::with_alpha(a, 28),
            palette.warning,
            ThemePalette::with_alpha(a, 110),
        )
    } else {
        (
            palette.muted_foreground,
            palette.muted,
            palette.muted_foreground,
            palette.border,
        )
    };

    let reason = status
        .and_then(|s| s.model_statuses.iter().find(|m| m.role == "Dense"))
        .and_then(|m| m.cpu_reason.as_deref());
    let tooltip = if ready {
        match reason {
            Some(r) => format!("Embedding device: {}. {r}", device.unwrap_or("unknown")),
            None => format!("Embedding device: {}", device.unwrap_or("unknown")),
        }
    } else {
        "Embedders loading...".to_string()
    };

    let resp = Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_max_width(if is_fallback { 112.0 } else { 64.0 });
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                status_dot(ui, dot);
                ui.label(egui::RichText::new(label).size(12.0).strong().color(fg));
            });
        })
        .response;
    resp.on_hover_text(tooltip)
}

pub fn format_bytes(bytes: Option<u64>, fallback: &str) -> String {
    let Some(b) = bytes else {
        return fallback.to_string();
    };
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else if b < 1024 * 1024 * 1024 {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", b as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
