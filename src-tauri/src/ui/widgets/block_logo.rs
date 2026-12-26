use eframe::egui::{self, Rect, Sense, Vec2};

use crate::ui::theme::ThemePalette;

const LETTERS: &[(&[&str], usize)] = &[
    (&["10001", "11011", "10101", "10101", "10001", "10001", "10001"], 4),
    (&["01111", "10000", "10000", "10000", "10000", "10000", "01111"], 5),
    (&["11110", "10001", "10001", "11110", "10000", "10000", "10000"], 6),
    (&["10001", "11001", "10101", "10011", "10001", "10001", "10001"], 6),
    (&["01110", "10001", "10001", "11111", "10001", "10001", "10001"], 7),
    (&["10001", "11001", "10101", "10011", "10001", "10001", "10001"], 7),
    (&["01110", "10001", "10001", "10001", "10001", "10001", "01110"], 8),
];

pub fn paint_block_logo(ui: &mut egui::Ui, palette: &ThemePalette, max_width: f32) -> egui::Response {
    let aspect = 35.0 / 217.0;
    let width = max_width.min(190.0);
    let height = width * aspect;
    let scale = width / 217.0;

    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "mcp nano"));

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        for (letter_idx, (pattern, color_idx)) in LETTERS.iter().enumerate() {
            let x_offset = (letter_idx * 31 + if letter_idx > 2 { 6 } else { 0 }) as f32;
            let color = palette.logo_blocks[*color_idx];
            for (row_idx, row) in pattern.iter().enumerate() {
                for (col_idx, ch) in row.bytes().enumerate() {
                    if ch == b'1' {
                        let min_x = rect.min.x + (x_offset + (col_idx as f32) * 5.0) * scale;
                        let min_y = rect.min.y + ((row_idx as f32) * 5.0) * scale;
                        let cell = Rect::from_min_size(
                            egui::pos2(min_x, min_y),
                            Vec2::splat(5.0 * scale + 0.25),
                        );
                        painter.rect_filled(cell, 0.0, color);
                    }
                }
            }
        }
    }
    response
}
