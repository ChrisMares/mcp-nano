use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::models::response::BackendStatusResponse;
use crate::ui::state::Page;
use crate::ui::theme::{ThemeMode, ThemePalette, HEADER_HEIGHT, SIDEBAR_WIDTH};
use crate::ui::widgets::badges::embedding_device_badge;
use crate::ui::widgets::block_logo::paint_block_logo;
use crate::ui::widgets::icons;

pub enum ShellAction {
    Navigate(Page),
    ToggleTheme,
    OpenCodeGraph,
}

pub fn render_sidebar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    current_page: Page,
    graph_error: Option<&str>,
) -> Option<ShellAction> {
    let mut action = None;

    egui::Panel::left("app_sidebar")
        .exact_size(SIDEBAR_WIDTH)
        .resizable(false)
        .frame(
            Frame::NONE
                .fill(palette.sidebar)
                .stroke(Stroke::new(1.0, palette.sidebar_border))
                .inner_margin(Margin::symmetric(14, 14)),
        )
        .show(ui, |ui| {
            // Logo card
            Frame::NONE
                .fill(ThemePalette::with_alpha(palette.primary, 20))
                .stroke(Stroke::new(2.0, ThemePalette::with_alpha(palette.primary, 130)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(10, 18))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        if paint_block_logo(ui, palette, 168.0).clicked() {
                            action = Some(ShellAction::Navigate(Page::Dashboard));
                        }
                    });
                });

            ui.add_space(16.0);

            // Dashboard prominent nav item
            let dash_active = current_page == Page::Dashboard;
            let dash_fill = if dash_active {
                ThemePalette::with_alpha(palette.primary, 36)
            } else {
                ThemePalette::with_alpha(palette.primary, 15)
            };
            let dash_stroke = if dash_active {
                Stroke::new(1.0, ThemePalette::with_alpha(palette.primary, 100))
            } else {
                Stroke::new(1.0, ThemePalette::with_alpha(palette.primary, 40))
            };
            let dash_resp = Frame::NONE
                .fill(dash_fill)
                .stroke(dash_stroke)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let ic_color = if dash_active {
                            palette.primary
                        } else {
                            palette.muted_foreground
                        };
                        icons::icon_dashboard(ui, ic_color, 18.0);
                        ui.add_space(4.0);
                        let text = egui::RichText::new("Dashboard")
                            .strong()
                            .size(13.5)
                            .color(if dash_active {
                                palette.primary
                            } else {
                                palette.sidebar_foreground
                            });
                        ui.add(egui::Button::new(text).frame(false)).clicked()
                    })
                    .inner
                });
            if dash_resp.inner {
                action = Some(ShellAction::Navigate(Page::Dashboard));
            }

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(10.0);

            // Embed group
            nav_group_header(ui, palette, "Embed", icons::icon_folder);
            if nav_sub_item(ui, palette, "Upload Files", current_page == Page::UploadFiles) {
                action = Some(ShellAction::Navigate(Page::UploadFiles));
            }
            if nav_sub_item(ui, palette, "Data Management", current_page == Page::DataManagement) {
                action = Some(ShellAction::Navigate(Page::DataManagement));
            }

            ui.add_space(10.0);

            // Query group
            nav_group_header(ui, palette, "Query", icons::icon_chat);
            if nav_sub_item(ui, palette, "Fetch Context", current_page == Page::FetchContext) {
                action = Some(ShellAction::Navigate(Page::FetchContext));
            }

            ui.add_space(10.0);

            // MCP group
            nav_group_header(ui, palette, "MCP", icons::icon_plug);
            if nav_sub_item(ui, palette, "Create", current_page == Page::McpCreate) {
                action = Some(ShellAction::Navigate(Page::McpCreate));
            }
            if nav_sub_item(ui, palette, "Manage", current_page == Page::McpManage) {
                action = Some(ShellAction::Navigate(Page::McpManage));
            }
            if nav_sub_item(ui, palette, "Connect", current_page == Page::McpConnect) {
                action = Some(ShellAction::Navigate(Page::McpConnect));
            }

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(10.0);

            let graph_clicked = ui
                .horizontal(|ui| {
                    ui.add_space(10.0);
                    icons::icon_graph(ui, palette.muted_foreground, 17.0);
                    ui.add_space(4.0);
                    ui.add(
                        egui::Button::new(
                            egui::RichText::new("Code Graph")
                                .size(13.5)
                                .color(palette.muted_foreground),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Open native GPU Code Graph viewer")
                    .clicked()
                })
                .inner;
            if graph_clicked {
                action = Some(ShellAction::OpenCodeGraph);
            }

            if let Some(err) = graph_error {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(err).size(11.5).color(palette.destructive));
            }
        });

    action
}

fn nav_group_header(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    draw_icon: fn(&mut egui::Ui, egui::Color32, f32),
) {
    let resp = Frame::NONE
        .fill(ThemePalette::with_alpha(palette.primary, 24))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                draw_icon(ui, palette.primary, 18.0);
                ui.add_space(4.0);
                ui.label(egui::RichText::new(label).strong().size(13.5).color(palette.primary));
            });
        });
    let bar = egui::Rect::from_min_size(resp.response.rect.min, egui::vec2(3.0, resp.response.rect.height()));
    ui.painter().rect_filled(bar, CornerRadius::same(2), palette.primary);
    ui.add_space(4.0);
}

fn nav_sub_item(ui: &mut egui::Ui, palette: &ThemePalette, label: &str, active: bool) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.add_space(40.0);
        let color = if active {
            palette.primary
        } else {
            palette.muted_foreground
        };
        let fill = if active {
            ThemePalette::with_alpha(palette.primary, 20)
        } else {
            egui::Color32::TRANSPARENT
        };
        Frame::NONE
            .fill(fill)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if ui
                    .with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Button::new(egui::RichText::new(label).size(13.0).color(color))
                                .frame(false),
                        )
                    })
                    .inner
                    .clicked()
                {
                    clicked = true;
                }
            });
    });
    clicked
}

pub fn render_header(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    status: Option<&BackendStatusResponse>,
    account_menu_open: &mut bool,
) -> Option<ShellAction> {
    let mut action = None;
    let ctx = ui.ctx().clone();

    egui::Panel::top("app_header")
        .exact_size(HEADER_HEIGHT)
        .resizable(false)
        .frame(
            Frame::NONE
                .fill(palette.card)
                .stroke(Stroke::new(1.0, palette.border))
                .inner_margin(Margin::symmetric(20, 10)),
        )
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;

                // Account menu (rightmost)
                let menu_btn = ui.add(
                    egui::Button::new(egui::RichText::new("Local").size(13.0).color(palette.foreground))
                        .fill(ThemePalette::with_alpha(palette.primary, 25))
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(18))
                        .min_size(egui::vec2(76.0, 36.0)),
                );
                let menu_btn = menu_btn.on_hover_text("Account menu");
                if menu_btn.clicked() {
                    *account_menu_open = !*account_menu_open;
                }
                if *account_menu_open {
                    let popup_pos = egui::pos2(menu_btn.rect.right() - 180.0, menu_btn.rect.bottom() + 6.0);
                    egui::Area::new(egui::Id::unique("account_menu_popup"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(popup_pos)
                        .show(&ctx, |ui| {
                            Frame::NONE
                                .fill(palette.card)
                                .stroke(Stroke::new(1.0, palette.border))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_min_width(164.0);
                                    ui.label(egui::RichText::new("Local").strong().size(13.0));
                                    ui.separator();
                                    if ui
                                        .add_sized(
                                            egui::vec2(160.0, 30.0),
                                            egui::Button::new("Settings").frame(false),
                                        )
                                        .clicked()
                                    {
                                        *account_menu_open = false;
                                        action = Some(ShellAction::Navigate(Page::Settings));
                                    }
                                });
                        });
                    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                        *account_menu_open = false;
                    }
                }

                // Theme toggle button
                let theme_label = match palette.mode {
                    ThemeMode::Light => "Dark",
                    ThemeMode::Dark => "Light",
                };
                let theme_btn = ui.add(
                    egui::Button::new(egui::RichText::new(theme_label).size(12.5).color(palette.muted_foreground))
                        .fill(palette.card)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(18))
                        .min_size(egui::vec2(52.0, 36.0)),
                );
                if theme_btn.on_hover_text("Toggle theme").clicked() {
                    action = Some(ShellAction::ToggleTheme);
                }

                // Embedding device badge (leftmost of right group)
                embedding_device_badge(ui, palette, status);
            });
        });

    action
}

pub fn render_backend_banner(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    status: Option<&BackendStatusResponse>,
) {
    let Some(s) = status else {
        return;
    };
    if s.qdrant_ready && s.db_ready && s.embedders_ready && s.worker_ready {
        return;
    }

    let (bg, fg, border, text) = if let Some(err) = &s.qdrant_error {
        (
            ThemePalette::with_alpha(palette.destructive, 35),
            palette.destructive,
            ThemePalette::with_alpha(palette.destructive, 90),
            format!("Backend error: {err}"),
        )
    } else {
        let mut parts = Vec::new();
        if !s.qdrant_ready {
            parts.push("Qdrant");
        }
        if !s.db_ready {
            parts.push("SQLite");
        }
        if !s.embedders_ready {
            parts.push("embedders");
        }
        if !s.worker_ready {
            parts.push("worker");
        }
        (
            ThemePalette::with_alpha(palette.warning, 35),
            palette.foreground,
            ThemePalette::with_alpha(palette.warning, 90),
            format!("Starting {}...", parts.join(", ")),
        )
    };

    egui::Panel::top("backend_status_banner")
        .resizable(false)
        .frame(
            Frame::NONE
                .fill(bg)
                .stroke(Stroke::new(1.0, border))
                .inner_margin(Margin::symmetric(16, 8)),
        )
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(13.0).color(fg));
        });
}
