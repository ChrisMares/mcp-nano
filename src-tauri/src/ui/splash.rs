use std::time::Instant;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Vec2};

use crate::ui::theme::ThemePalette;

const ROCKET_PIXELS: &[(f32, f32, u8)] = &[
    // body (0 = foreground)
    (32.0, 0.0, 0),
    (24.0, 8.0, 0), (32.0, 8.0, 0), (40.0, 8.0, 0),
    (24.0, 16.0, 0), (32.0, 16.0, 0), (40.0, 16.0, 0),
    (16.0, 24.0, 0), (24.0, 24.0, 0), (32.0, 24.0, 0), (40.0, 24.0, 0), (48.0, 24.0, 0),
    (16.0, 32.0, 0), (24.0, 32.0, 0), (32.0, 32.0, 0), (40.0, 32.0, 0), (48.0, 32.0, 0),
    (16.0, 40.0, 0), (24.0, 40.0, 0), (40.0, 40.0, 0), (48.0, 40.0, 0),
    (16.0, 48.0, 0), (24.0, 48.0, 0), (40.0, 48.0, 0), (48.0, 48.0, 0),
    (16.0, 56.0, 0), (24.0, 56.0, 0), (32.0, 56.0, 0), (40.0, 56.0, 0), (48.0, 56.0, 0),
    // window (1 = cyan)
    (32.0, 40.0, 1), (32.0, 48.0, 1),
    // fins (2 = gold)
    (8.0, 64.0, 2), (16.0, 64.0, 2), (48.0, 64.0, 2), (56.0, 64.0, 2),
    (0.0, 72.0, 2), (8.0, 72.0, 2), (56.0, 72.0, 2), (64.0, 72.0, 2),
    // engine (3 = muted)
    (24.0, 64.0, 3), (32.0, 64.0, 3), (40.0, 64.0, 3),
    (16.0, 72.0, 3), (24.0, 72.0, 3), (32.0, 72.0, 3), (40.0, 72.0, 3), (48.0, 72.0, 3),
    (16.0, 80.0, 3), (24.0, 80.0, 3), (32.0, 80.0, 3), (40.0, 80.0, 3), (48.0, 80.0, 3),
];

pub fn render_splash(ui: &mut egui::Ui, started_at: Instant) {
    let dark = ThemePalette::dark();
    let rect = ui.max_rect();
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, Color32::BLACK);

    let elapsed = started_at.elapsed().as_secs_f32();
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);

    // Deterministic parallax starfield
    for i in 0..48u32 {
        let fx = ((i.wrapping_mul(73856093)) % 1000) as f32 / 1000.0;
        let fy = (((i.wrapping_mul(19349663)) % 1000) as f32 / 1000.0 + elapsed / 9.0) % 1.0;
        let color = match i % 3 {
            0 => Color32::from_rgb(0x70, 0x76, 0x82),
            1 => dark.brand_cyan_light,
            _ => Color32::WHITE,
        };
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(rect.min.x + fx * w, rect.min.y + fy * h), Vec2::splat(1.5)),
            0.0,
            color,
        );
    }
    for i in 0..24u32 {
        let fx = ((i.wrapping_mul(83492791)) % 1000) as f32 / 1000.0;
        let fy = (((i.wrapping_mul(2971215073)) % 1000) as f32 / 1000.0 + elapsed / 3.5) % 1.0;
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(rect.min.x + fx * w, rect.min.y + fy * h), Vec2::splat(2.0)),
            0.0,
            Color32::WHITE,
        );
    }

    let hover_y = -(elapsed * std::f32::consts::PI * 2.0 / 1.6).sin().abs() * 3.0;
    let stage_origin = Pos2::new(rect.center().x - 36.0, rect.center().y - 68.0 + hover_y);

    for &(px, py, kind) in ROCKET_PIXELS {
        let c = match kind {
            0 => dark.foreground,
            1 => dark.brand_cyan,
            2 => dark.brand_gold,
            _ => dark.muted_foreground,
        };
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(stage_origin.x + px, stage_origin.y + py), Vec2::splat(8.0)),
            0.0,
            c,
        );
    }

    // Flickering flame
    let big_flame = ((elapsed / 0.22) as u64) % 2 == 1;
    let flame_base = Pos2::new(stage_origin.x, stage_origin.y + 88.0);
    if big_flame {
        for &(px, py, bright) in &[
            (16.0, 0.0, true), (24.0, 0.0, true), (32.0, 0.0, true), (40.0, 0.0, true),
            (24.0, 8.0, true), (32.0, 8.0, true), (16.0, 8.0, false), (40.0, 8.0, false),
            (24.0, 16.0, false), (32.0, 16.0, false),
        ] {
            let c = if bright { dark.brand_gold_bright } else { dark.brand_gold };
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(flame_base.x + px, flame_base.y + py), Vec2::splat(8.0)),
                0.0,
                c,
            );
        }
    } else {
        for &(px, py, bright) in &[
            (24.0, 0.0, true), (32.0, 0.0, false), (24.0, 8.0, false), (32.0, 8.0, false),
        ] {
            let c = if bright { dark.brand_gold_bright } else { dark.brand_gold };
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(flame_base.x + px, flame_base.y + py), Vec2::splat(8.0)),
                0.0,
                c,
            );
        }
    }

    let phase = ((elapsed % 3.5) / 3.5 * 14.0) as usize;
    let dot_count = if phase < 8 { phase + 1 } else { 15 - phase }.clamp(1, 8);
    let dots = ".".repeat(dot_count);
    painter.text(
        Pos2::new(rect.center().x, rect.center().y + 62.0),
        Align2::CENTER_CENTER,
        format!("LOADING{dots}"),
        FontId::monospace(15.0),
        dark.brand_cyan,
    );

    ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
}
