use std::time::{Duration, Instant};

use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::ui::state::McpState;
use crate::ui::theme::{ThemePalette, FORM_MAX_WIDTH};
use crate::ui::widgets::badges::alert_error;
use crate::ui::widgets::card::{card, page_heading, secondary_button};
use crate::ui::widgets::expand_card::expandable_card;

pub enum McpConnectAction {
    None,
    FetchConnectionInfo(String),
}

pub fn render_mcp_connect(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    state: &mut McpState,
) -> McpConnectAction {
    let mut action = McpConnectAction::None;

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(
            ui,
            palette,
            "MCP Connection",
            Some("Expand a server to see its connection URL and config snippets for your MCP client."),
        );

        if let Some(err) = &state.error {
            alert_error(ui, palette, err);
            ui.add_space(6.0);
        }
        if state.loading {
            ui.label(egui::RichText::new("Loading servers...").color(palette.muted_foreground));
            return;
        }
        if state.servers.is_empty() {
            ui.label(
                egui::RichText::new("No servers found. Create one on the Create page first.")
                    .color(palette.muted_foreground),
            );
            return;
        }

        ui.set_max_width(FORM_MAX_WIDTH);
        let servers = state.servers.clone();
        for server in &servers {
            let expanded = state.expanded_server_id.as_deref() == Some(&server.id);
            let mut toggled = false;
            expandable_card(
                ui,
                palette,
                &server.name,
                server.description.as_deref(),
                None,
                expanded,
                &mut toggled,
                |_| {},
                |ui| {
                    let Some(info) = state.connection_info.get(&server.id) else {
                        ui.label(egui::RichText::new("Loading connection info...").color(palette.muted_foreground));
                        return;
                    };

                    let sections = [
                        ("url", "Server URL", info.full_url.clone()),
                        (
                            "claude_desktop",
                            "Claude Desktop Config",
                            serde_json::to_string_pretty(&info.config_snippets["claude_desktop"]).unwrap_or_default(),
                        ),
                        (
                            "opencode",
                            "OpenCode Config",
                            serde_json::to_string_pretty(&info.config_snippets["opencode"]).unwrap_or_default(),
                        ),
                        (
                            "vscode",
                            "VS Code Config",
                            serde_json::to_string_pretty(&info.config_snippets["vscode"]).unwrap_or_default(),
                        ),
                        (
                            "codex",
                            "OpenAI Codex Config (TOML)",
                            info.config_snippets["codex"].as_str().unwrap_or_default().to_string(),
                        ),
                    ];

                    for (field, label, text) in sections {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(label).strong().size(13.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let is_copied = state
                                    .copied_field
                                    .as_ref()
                                    .is_some_and(|(f, until)| f == field && *until > Instant::now());
                                if secondary_button(ui, palette, if is_copied { "Copied" } else { "Copy" }).clicked() {
                                    ui.ctx().copy_text(text.clone());
                                    state.copied_field = Some((field.to_string(), Instant::now() + Duration::from_secs(2)));
                                }
                            });
                        });
                        Frame::NONE
                            .fill(palette.muted)
                            .stroke(Stroke::new(1.0, palette.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(egui::RichText::new(&text).monospace().size(12.0));
                            });
                        ui.add_space(8.0);
                    }
                },
            );
            if toggled {
                if expanded {
                    state.expanded_server_id = None;
                } else {
                    state.expanded_server_id = Some(server.id.clone());
                    if !state.connection_info.contains_key(&server.id) {
                        action = McpConnectAction::FetchConnectionInfo(server.id.clone());
                    }
                }
            }
            ui.add_space(8.0);
        }
    });

    action
}
