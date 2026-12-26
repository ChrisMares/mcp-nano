use eframe::egui::{self, Align2, Color32, CornerRadius, Frame, Margin, Order, Stroke};

use crate::ui::theme::ThemePalette;

pub fn modal_overlay(
    ctx: &egui::Context,
    palette: &ThemePalette,
    id: &str,
    body: impl FnOnce(&mut egui::Ui),
) -> bool {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique((id, "backdrop")))
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let resp = ui.allocate_response(screen.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 128));
            let _ = resp;
        });

    let escaped = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    egui::Window::new("modal_dialog")
        .order(Order::Tooltip)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .fixed_size(egui::vec2(420.0, 0.0))
        .frame(
            Frame::NONE
                .fill(palette.card)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(24)),
        )
        .show(ctx, body);
    escaped
}
