use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};

pub fn icon_dashboard(ui: &mut egui::Ui, color: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let pad = size * 0.12;
    let g = size * 0.12;
    let cw = (size - 2.0 * pad - g) * 0.5;
    let s = Stroke::new(1.5, color);
    p.rect_stroke(Rect::from_min_size(r.min + egui::vec2(pad, pad), egui::vec2(cw, cw * 1.15)), 2.0, s, egui::StrokeKind::Inside);
    p.rect_stroke(Rect::from_min_size(r.min + egui::vec2(pad + cw + g, pad), egui::vec2(cw, cw * 0.72)), 2.0, s, egui::StrokeKind::Inside);
    p.rect_stroke(Rect::from_min_size(r.min + egui::vec2(pad, pad + cw * 1.15 + g), egui::vec2(cw, cw * 0.72)), 2.0, s, egui::StrokeKind::Inside);
    p.rect_stroke(Rect::from_min_size(r.min + egui::vec2(pad + cw + g, pad + cw * 0.72 + g), egui::vec2(cw, cw * 1.15)), 2.0, s, egui::StrokeKind::Inside);
}

pub fn icon_folder(ui: &mut egui::Ui, color: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.5, color);
    let body = Rect::from_min_max(
        Pos2::new(r.min.x + size * 0.1, r.min.y + size * 0.30),
        Pos2::new(r.max.x - size * 0.1, r.max.y - size * 0.16),
    );
    p.rect_stroke(body, 2.0, s, egui::StrokeKind::Inside);
    let tab = Rect::from_min_max(
        Pos2::new(r.min.x + size * 0.1, r.min.y + size * 0.18),
        Pos2::new(r.min.x + size * 0.45, r.min.y + size * 0.32),
    );
    p.rect_stroke(tab, 1.5, s, egui::StrokeKind::Inside);
}

pub fn icon_chat(ui: &mut egui::Ui, color: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.5, color);
    let c = r.center() - egui::vec2(0.0, size * 0.04);
    p.circle_stroke(c, size * 0.36, s);
    for dx in [-0.14_f32, 0.0, 0.14] {
        p.circle_filled(c + egui::vec2(dx * size, 0.0), 1.3, color);
    }
}

pub fn icon_plug(ui: &mut egui::Ui, color: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.6, color);
    let cx = r.center().x;
    p.line_segment([Pos2::new(cx - size * 0.16, r.min.y + size * 0.14), Pos2::new(cx - size * 0.16, r.min.y + size * 0.36)], s);
    p.line_segment([Pos2::new(cx + size * 0.16, r.min.y + size * 0.14), Pos2::new(cx + size * 0.16, r.min.y + size * 0.36)], s);
    let body = Rect::from_min_max(
        Pos2::new(cx - size * 0.28, r.min.y + size * 0.36),
        Pos2::new(cx + size * 0.28, r.min.y + size * 0.66),
    );
    p.rect_stroke(body, 3.0, s, egui::StrokeKind::Inside);
    p.line_segment([Pos2::new(cx, r.min.y + size * 0.66), Pos2::new(cx, r.max.y - size * 0.12)], s);
}

pub fn icon_graph(ui: &mut egui::Ui, color: Color32, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.4, color);
    let top = Pos2::new(r.center().x, r.min.y + size * 0.22);
    let bl = Pos2::new(r.min.x + size * 0.22, r.max.y - size * 0.22);
    let br = Pos2::new(r.max.x - size * 0.22, r.max.y - size * 0.22);
    p.line_segment([top, bl], s);
    p.line_segment([top, br], s);
    p.line_segment([bl, br], s);
    for pt in [top, bl, br] {
        p.circle_filled(pt, size * 0.11, color);
    }
}

pub fn icon_theme(ui: &mut egui::Ui, color: Color32, is_dark: bool, size: f32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let c = r.center();
    let s = Stroke::new(1.5, color);
    if is_dark {
        p.circle_stroke(c, size * 0.22, s);
        for i in 0..8 {
            let a = (i as f32) * std::f32::consts::FRAC_PI_4;
            let d = egui::vec2(a.cos(), a.sin());
            p.line_segment([c + d * (size * 0.30), c + d * (size * 0.42)], s);
        }
    } else {
        p.circle_stroke(c, size * 0.30, s);
        p.circle_filled(c + egui::vec2(size * 0.13, -size * 0.10), size * 0.22, ui.visuals().panel_fill);
    }
}
