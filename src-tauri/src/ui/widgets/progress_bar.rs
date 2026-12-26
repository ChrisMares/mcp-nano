use eframe::egui::{self, CornerRadius, Sense, Vec2};

use crate::ui::theme::ThemePalette;

pub fn job_progress_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    percent: i32,
    width: f32,
) -> (egui::Rect, egui::Rect) {
    let clamped = percent.clamp(0, 100) as f32 / 100.0;
    let track_width = width.max(60.0);
    let (track_rect, resp) =
        ui.allocate_exact_size(Vec2::new(track_width, 6.0), Sense::hover());
    let fill_width = (track_width * clamped).max(0.0);
    let fill_rect = egui::Rect::from_min_size(track_rect.min, Vec2::new(fill_width, 6.0));
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::ProgressIndicator,
            true,
            format!("{}%", percent.clamp(0, 100)),
        )
    });
    if ui.is_rect_visible(track_rect) {
        ui.painter()
            .rect_filled(track_rect, CornerRadius::same(3), palette.muted);
        if fill_width > 0.0 {
            ui.painter()
                .rect_filled(fill_rect, CornerRadius::same(3), palette.info);
        }
    }
    (track_rect, fill_rect)
}
