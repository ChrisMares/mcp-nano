use eframe::egui;

use crate::ui::state::Page;
use crate::ui::theme::ThemePalette;
use crate::ui::widgets::card::{card, card_inner, page_heading, primary_button_full};

pub struct DashboardStatsView {
    pub repos: usize,
    pub documents: usize,
    pub servers: usize,
    pub tools: usize,
    pub loading: bool,
}

pub fn render_dashboard(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    stats: &DashboardStatsView,
) -> Option<Page> {
    let mut nav = None;
    let has_data = stats.repos + stats.documents > 0;

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(ui, palette, "Welcome to MCP Nano", None);
    });

    ui.add_space(18.0);
    ui.label(egui::RichText::new("Getting Started").size(17.0).strong().color(palette.foreground));
    ui.add_space(8.0);

    let step_cards = [
        (
            1,
            "Embed Your Data",
            "Upload documents or code repositories. Files are indexed as embeddings for search and MCP tools.",
            "Start Embedding",
            Page::UploadFiles,
            palette.primary,
            palette.primary_foreground,
        ),
        (
            2,
            "Fetch Context",
            "Run natural-language queries against embedded data and review the returned context.",
            "Try a Search",
            Page::FetchContext,
            palette.brand_cyan,
            palette.brand_surface,
        ),
        (
            3,
            "Create MCP Server & Tools",
            "Create MCP servers and tools, then scope each tool to selected repos, document groups, or websites.",
            "Create a Server",
            Page::McpCreate,
            palette.primary,
            palette.primary_foreground,
        ),
    ];

    ui.columns(3, |cols| {
        for (i, (num, title, desc, cta, target, badge_bg, badge_fg)) in step_cards.iter().enumerate() {
            let disabled = !stats.loading && !has_data && *num > 1;
            card(&mut cols[i], palette, |ui| {
                ui.set_min_height(185.0);
                ui.horizontal(|ui| {
                    let (cr, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
                    ui.painter().circle_filled(cr.center(), 14.0, *badge_bg);
                    ui.painter().text(
                        cr.center(),
                        egui::Align2::CENTER_CENTER,
                        num.to_string(),
                        egui::FontId::proportional(12.5),
                        *badge_fg,
                    );
                    ui.label(egui::RichText::new(*title).strong().size(14.5).color(palette.foreground));
                });
                ui.add_space(8.0);
                ui.label(egui::RichText::new(*desc).size(13.0).color(palette.muted_foreground));
                ui.add_space(16.0);
                if disabled {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Embed data first")
                                .italics()
                                .size(11.5)
                                .color(palette.muted_foreground),
                        );
                    });
                }
                if primary_button_full(ui, palette, cta, !disabled)
                    .on_disabled_hover_text("Embed your data first -- there's nothing to search or serve yet.")
                    .clicked()
                {
                    nav = Some(*target);
                }
            });
        }
    });

    ui.add_space(18.0);
    ui.label(egui::RichText::new("Overview").size(17.0).strong().color(palette.foreground));
    ui.add_space(8.0);

    if stats.loading {
        card(ui, palette, |ui| {
            ui.label(egui::RichText::new("Loading stats...").color(palette.muted_foreground));
        });
    } else {
        let stat_items = [
            ("Repositories", stats.repos, Page::DataManagement),
            ("Documents", stats.documents, Page::DataManagement),
            ("MCP Servers", stats.servers, Page::McpManage),
            ("MCP Tools", stats.tools, Page::McpManage),
        ];
        ui.columns(4, |cols| {
            for (i, (label, count, target)) in stat_items.iter().enumerate() {
                let mut clicked = false;
                card_inner(&mut cols[i], palette, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new(*label).size(12.0).color(palette.muted_foreground));
                    ui.add_space(4.0);
                    let resp = ui.add(
                        egui::Button::new(
                            egui::RichText::new(count.to_string())
                                .size(24.0)
                                .strong()
                                .color(palette.foreground),
                        )
                        .frame(false),
                    );
                    clicked = resp.clicked();
                });
                if clicked {
                    nav = Some(*target);
                }
            }
        });
    }

    nav
}
