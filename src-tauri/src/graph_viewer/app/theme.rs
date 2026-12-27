use super::*;

pub(super) fn min_node_radius_px(vis_nodes: usize) -> f32 {
    if vis_nodes > 4000 {
        2.2
    } else if vis_nodes > 1000 {
        3.0
    } else {
        4.0
    }
}

pub(super) fn label_budget_for_zoom(zoom: f32) -> usize {
    if zoom < 0.08 {
        24
    } else if zoom < 0.16 {
        30
    } else if zoom < 0.32 {
        42
    } else if zoom < 0.60 {
        56
    } else if zoom < 1.00 {
        74
    } else {
        96
    }
}

pub(super) fn node_label_text(node: &GraphNode) -> &str {
    if node.kind == NodeKind::File {
        node.file_path.rsplit('/').next().unwrap_or(&node.name)
    } else {
        &node.name
    }
}

pub(super) fn visibility_hash(node_visible: &[bool], edge_visible: &[bool]) -> u64 {
    let mut vis_hash: u64 = 0xcbf29ce484222325;
    for (i, &v) in node_visible.iter().enumerate() {
        if v {
            vis_hash ^= i as u64;
            vis_hash = vis_hash.wrapping_mul(0x100000001b3);
        }
    }
    for (i, &v) in edge_visible.iter().enumerate() {
        if v {
            vis_hash ^= (i as u64) | (1u64 << 63);
            vis_hash = vis_hash.wrapping_mul(0x100000001b3);
        }
    }
    vis_hash
}

pub(super) fn semantic_cluster_color(cluster_id: i64) -> Color32 {
    const PALETTE: [Color32; 12] = [
        Color32::from_rgb(125, 211, 252),
        Color32::from_rgb(244, 162, 97),
        Color32::from_rgb(134, 239, 172),
        Color32::from_rgb(196, 181, 253),
        Color32::from_rgb(251, 191, 36),
        Color32::from_rgb(240, 128, 134),
        Color32::from_rgb(45, 212, 191),
        Color32::from_rgb(167, 139, 250),
        Color32::from_rgb(251, 146, 60),
        Color32::from_rgb(74, 222, 128),
        Color32::from_rgb(96, 165, 250),
        Color32::from_rgb(244, 114, 182),
    ];
    let idx = cluster_id.rem_euclid(PALETTE.len() as i64) as usize;
    PALETTE[idx]
}

pub(super) fn normal_edge_color(kind: EdgeKind, vis_edges: usize, color_mode: ColorMode) -> Color32 {
    if matches!(
        color_mode,
        ColorMode::Hotspot | ColorMode::Complexity | ColorMode::MostHit | ColorMode::SemanticCluster
    ) {
        let a = if vis_edges > 6_000 {
            20
        } else if vis_edges > 1_500 {
            28
        } else if vis_edges > 300 {
            40
        } else {
            56
        };
        return Color32::from_rgba_unmultiplied(112, 132, 162, a);
    }

    let alpha_scale = if vis_edges > 25_000 {
        0.28_f32
    } else if vis_edges > 6_000 {
        0.38_f32
    } else if vis_edges > 1_500 {
        0.54_f32
    } else if vis_edges > 400 {
        0.74_f32
    } else {
        1.0_f32
    };
    let (r, g, b, base_a) = match EdgeCategory::from_kind(kind) {
        EdgeCategory::Calls => (96, 165, 218, 78),
        EdgeCategory::Imports => (168, 152, 118, 58),
        EdgeCategory::Extends => (176, 136, 232, 98),
    };
    let a = ((base_a as f32) * alpha_scale).clamp(18.0, 110.0) as u8;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

pub(super) fn bright_edge_color(kind: EdgeKind) -> Color32 {
    match EdgeCategory::from_kind(kind) {
        EdgeCategory::Calls => Color32::from_rgba_unmultiplied(108, 186, 230, 235),
        EdgeCategory::Imports => Color32::from_rgba_unmultiplied(218, 188, 118, 225),
        EdgeCategory::Extends => Color32::from_rgba_unmultiplied(192, 160, 236, 235),
    }
}

pub(super) fn dim_edge_color(vis_edges: usize) -> Color32 {
    let alpha = if vis_edges > 25_000 {
        7
    } else if vis_edges > 4_000 {
        10
    } else {
        14
    };
    Color32::from_rgba_unmultiplied(64, 78, 98, alpha)
}

pub(super) fn format_count_label(name: &str, count: Option<i64>) -> String {
    match count {
        Some(n) => format!("{name} ({n})"),
        None => name.to_string(),
    }
}

pub(super) fn short_edge_tag(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Calls => "call",
        EdgeKind::References => "ref",
        EdgeKind::Instantiates => "new",
        EdgeKind::Decorates => "dec",
        EdgeKind::Imports => "imp",
        EdgeKind::Exports => "exp",
        EdgeKind::Contains => "has",
        EdgeKind::Extends => "ext",
        EdgeKind::Implements => "impl",
        EdgeKind::Overrides => "ovr",
        EdgeKind::TypeOf => "type",
        EdgeKind::Returns => "ret",
    }
}

pub(super) fn color_checkbox(
    ui: &mut egui::Ui,
    value: &mut bool,
    label: &str,
    color: Color32,
    tooltip: &str,
) {
    ui.horizontal(|ui| {
        ui.checkbox(value, "").on_hover_text(tooltip);
        let (dot_rect, dot_resp) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
        ui.painter()
            .circle_filled(dot_rect.center(), 4.5, color);
        dot_resp.on_hover_text(tooltip);
        if ui
            .add(egui::Label::new(label).sense(Sense::click()))
            .on_hover_text(tooltip)
            .clicked()
        {
            *value = !*value;
        }
    });
}

pub(super) fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |ca: u8, cb: u8| -> u8 {
        ((ca as f32) + ((cb as f32) - (ca as f32)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

pub(super) fn focus_palette_color(t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let stops = [
        (0.00_f32, Color32::from_rgb(71, 85, 105)),
        (0.28_f32, Color32::from_rgb(77, 139, 153)),
        (0.56_f32, Color32::from_rgb(212, 180, 106)),
        (0.80_f32, Color32::from_rgb(223, 138, 95)),
        (1.00_f32, Color32::from_rgb(224, 108, 117)),
    ];
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let local = (t - t0) / (t1 - t0).max(1e-5);
            return lerp_color(c0, c1, local);
        }
    }
    stops[stops.len() - 1].1
}

pub(super) fn hotspot_tier_label(score: f64) -> &'static str {
    if score >= 65.0 {
        "High"
    } else if score >= 35.0 {
        "Moderate"
    } else if score >= 15.0 {
        "Mild"
    } else {
        "Low"
    }
}

pub(super) fn hotspot_severity_color(score: f64) -> Color32 {
    if score >= 65.0 {
        Color32::from_rgb(224, 108, 117)
    } else if score >= 35.0 {
        Color32::from_rgb(212, 180, 106)
    } else if score >= 15.0 {
        Color32::from_rgb(103, 167, 184)
    } else {
        Color32::from_rgb(148, 163, 184)
    }
}

pub(super) fn complexity_severity_color(cognitive: i64) -> Color32 {
    if cognitive >= 25 {
        Color32::from_rgb(224, 108, 117)
    } else if cognitive >= 12 {
        Color32::from_rgb(212, 180, 106)
    } else if cognitive >= 5 {
        Color32::from_rgb(103, 167, 184)
    } else {
        Color32::from_rgb(148, 163, 184)
    }
}

pub(super) fn nesting_severity_color(nesting: i64) -> Color32 {
    if nesting >= 5 {
        Color32::from_rgb(224, 108, 117)
    } else if nesting >= 3 {
        Color32::from_rgb(212, 180, 106)
    } else {
        Color32::from_rgb(148, 163, 184)
    }
}
