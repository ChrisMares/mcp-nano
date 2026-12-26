use eframe::egui;

use crate::models::entities::ToolDefinition;
use crate::models::request::ToolPayload;
use crate::ui::state::{McpManageMode, McpState, Page, ToolFormState};
use crate::ui::theme::{ThemePalette, FORM_MAX_WIDTH};
use crate::ui::widgets::badges::{alert_error, alert_success};
use crate::ui::widgets::card::{card, card_inner, confirm_danger_button, danger_button, page_heading, primary_button, secondary_button};
use crate::ui::widgets::expand_card::expandable_card;
use crate::ui::widgets::modal::modal_overlay;
use crate::ui::widgets::number_stepper::number_stepper;

pub enum McpManageAction {
    None,
    Navigate(Page),
    ToggleTool { server_id: String, tool_id: String, active: bool },
    UpdateMaxChunks { server_id: String, tool_id: String, payload: ToolPayload },
    SaveTool { server_id: String, tool_id: Option<String>, payload: ToolPayload },
    DeleteTool { server_id: String, tool_id: String },
    DeleteServer { server_id: String },
}

fn tool_to_payload(tool: &ToolDefinition, max_chunks: i64) -> ToolPayload {
    ToolPayload {
        name: tool.name.clone(),
        description: tool.description.clone(),
        code_search_scopes: tool
            .code_search_scopes
            .iter()
            .map(|s| crate::models::request::ScopePayload {
                collection: s.collection.clone(),
                repo_names: Some(s.repo_names.clone()),
                group_ids: None,
            })
            .collect(),
        document_search_scopes: tool
            .document_search_scopes
            .iter()
            .map(|s| crate::models::request::ScopePayload {
                collection: s.collection.clone(),
                repo_names: None,
                group_ids: Some(s.group_ids.clone()),
            })
            .collect(),
        max_chunk_limit: Some(max_chunks as i32),
    }
}

pub fn render_mcp_manage(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    state: &mut McpState,
) -> McpManageAction {
    let mut action = McpManageAction::None;

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(
            ui,
            palette,
            "Manage MCP Servers",
            Some("Expand a server to view, add, and edit its tools, or delete servers and tools you no longer need."),
        );

        if let Some(err) = &state.error {
            alert_error(ui, palette, err);
            ui.add_space(6.0);
        }
        if let Some(msg) = &state.success {
            alert_success(ui, palette, msg);
            ui.add_space(6.0);
        }

        if state.loading {
            ui.label(egui::RichText::new("Loading servers...").color(palette.muted_foreground));
            return;
        }
        if state.servers.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.label(egui::RichText::new("You haven't created any MCP servers yet.").color(palette.muted_foreground));
                ui.add_space(10.0);
                if primary_button(ui, palette, "Create MCP Server", true).clicked() {
                    action = McpManageAction::Navigate(Page::McpCreate);
                }
            });
            return;
        }

        ui.set_max_width(FORM_MAX_WIDTH);
        let servers = state.servers.clone();
        for server in &servers {
            let expanded = state.expanded_server_id.as_deref() == Some(&server.id);
            let tools = server.tools.as_deref().unwrap_or(&[]);
            let badge_txt = format!("{} tool{}", tools.len(), if tools.len() == 1 { "" } else { "s" });
            let mut toggled = false;
            let mut header_action: Option<McpManageAction> = None;
            expandable_card(
                ui,
                palette,
                &server.name,
                server.description.as_deref(),
                Some(&badge_txt),
                expanded,
                &mut toggled,
                |ui| {
                    if danger_button(ui, palette, "Delete", true).clicked() {
                        state.delete_server_pending = Some((server.id.clone(), server.name.clone()));
                        state.confirm_text.clear();
                    }
                    if secondary_button(ui, palette, "Connect").clicked() {
                        header_action = Some(McpManageAction::Navigate(Page::McpConnect));
                    }
                },
                |ui| match state.manage_mode {
                    McpManageMode::List => {
                        for tool in tools {
                            card_inner(ui, palette, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new(&tool.name).strong().size(13.5));
                                        if let Some(desc) = &tool.description {
                                            ui.label(egui::RichText::new(desc).size(12.0).color(palette.muted_foreground));
                                        }
                                        let status_text = if tool.active { "Active" } else { "Inactive" };
                                        let status_color = if tool.active { palette.success } else { palette.muted_foreground };
                                        ui.label(egui::RichText::new(status_text).size(11.5).color(status_color));
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if danger_button(ui, palette, "Delete", true).clicked() {
                                            state.delete_tool_pending = Some((tool.id.clone(), tool.name.clone()));
                                        }
                                        if secondary_button(ui, palette, "Edit").clicked() {
                                            state.editing_tool_id = Some(tool.id.clone());
                                            state.tool_form = ToolFormState {
                                                name: tool.name.clone(),
                                                description: tool.description.clone().unwrap_or_default(),
                                                max_chunks: tool.max_chunk_limit.unwrap_or(10) as i64,
                                                selected_repos: tool.code_search_scopes.iter().flat_map(|s| s.repo_names.clone()).collect(),
                                                selected_groups: tool.document_search_scopes.iter().flat_map(|s| s.group_ids.clone()).collect(),
                                                selected_websites: Default::default(),
                                            };
                                            state.manage_mode = McpManageMode::Edit;
                                        }
                                        let toggle_lbl = if tool.active { "Disable" } else { "Enable" };
                                        if secondary_button(ui, palette, toggle_lbl).clicked() {
                                            action = McpManageAction::ToggleTool {
                                                server_id: server.id.clone(),
                                                tool_id: tool.id.clone(),
                                                active: !tool.active,
                                            };
                                        }
                                        let mut max_chunks = tool.max_chunk_limit.unwrap_or(10) as i64;
                                        if number_stepper(ui, palette, ("max_chunks", &tool.id), &mut max_chunks, 1, 50, true) {
                                            action = McpManageAction::UpdateMaxChunks {
                                                server_id: server.id.clone(),
                                                tool_id: tool.id.clone(),
                                                payload: tool_to_payload(tool, max_chunks),
                                            };
                                        }
                                        ui.label(egui::RichText::new("Max Chunks").size(11.5).color(palette.muted_foreground));
                                    });
                                });
                            });
                            ui.add_space(6.0);
                        }
                        if primary_button(ui, palette, "+ Add tools to this MCP", true).clicked() {
                            state.tool_form = ToolFormState::default();
                            state.editing_tool_id = None;
                            state.manage_mode = McpManageMode::Add;
                        }
                    }
                    McpManageMode::Add | McpManageMode::Edit => {
                        ui.label(egui::RichText::new("Tool Name *").strong().size(13.0));
                        ui.add(egui::TextEdit::singleline(&mut state.tool_form.name).desired_width(f32::INFINITY));
                        ui.label(egui::RichText::new("Description").strong().size(13.0));
                        ui.add(egui::TextEdit::multiline(&mut state.tool_form.description).desired_rows(2).desired_width(f32::INFINITY));
                        ui.horizontal(|ui| {
                            ui.label("Max Chunks");
                            number_stepper(ui, palette, "edit_max_chunks", &mut state.tool_form.max_chunks, 1, 50, true);
                        });
                        ui.horizontal(|ui| {
                            if secondary_button(ui, palette, "Cancel").clicked() {
                                state.manage_mode = McpManageMode::List;
                                state.editing_tool_id = None;
                            }
                            let label = if state.manage_mode == McpManageMode::Edit { "Save Changes" } else { "Add Tool" };
                            if primary_button(ui, palette, label, !state.tool_form.name.trim().is_empty()).clicked() {
                                action = McpManageAction::SaveTool {
                                    server_id: server.id.clone(),
                                    tool_id: state.editing_tool_id.clone(),
                                    payload: state.tool_form.to_payload(),
                                };
                            }
                        });
                    }
                },
            );
            if let Some(ha) = header_action {
                action = ha;
            }
            if toggled {
                state.expanded_server_id = if expanded { None } else { Some(server.id.clone()) };
                state.manage_mode = McpManageMode::List;
            }
            ui.add_space(8.0);
        }
    });

    if let Some((tool_id, tool_name)) = state.delete_tool_pending.clone() {
        let mut close = false;
        let mut confirm = false;
        let escaped = modal_overlay(ui.ctx(), palette, "delete_tool_modal", |ui| {
            ui.label(egui::RichText::new("Delete Tool").size(17.0).strong());
            ui.add_space(6.0);
            ui.label(format!("Are you sure you want to delete the tool {tool_name}?"));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if confirm_danger_button(ui, palette, "Delete", true).clicked() {
                        confirm = true;
                    }
                    if secondary_button(ui, palette, "Cancel").clicked() {
                        close = true;
                    }
                });
            });
        });
        close |= escaped;
        if confirm {
            if let Some(sid) = state.expanded_server_id.clone() {
                action = McpManageAction::DeleteTool { server_id: sid, tool_id };
            }
            state.delete_tool_pending = None;
        } else if close {
            state.delete_tool_pending = None;
        }
    }

    if let Some((server_id, server_name)) = state.delete_server_pending.clone() {
        let mut close = false;
        let mut confirm = false;
        let escaped = modal_overlay(ui.ctx(), palette, "delete_server_modal", |ui| {
            ui.label(egui::RichText::new("Delete Server").size(17.0).strong());
            ui.add_space(6.0);
            ui.label(format!("You are about to delete the server {server_name} and all its tools. Type 'delete' to confirm."));
            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::singleline(&mut state.confirm_text)
                    .hint_text("Type delete to confirm")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(12.0);
            let enabled = state.confirm_text.eq_ignore_ascii_case("delete");
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if confirm_danger_button(ui, palette, "Delete", enabled).clicked() {
                        confirm = true;
                    }
                    if secondary_button(ui, palette, "Cancel").clicked() {
                        close = true;
                    }
                });
            });
        });
        close |= escaped;
        if confirm {
            state.delete_server_pending = None;
            state.confirm_text.clear();
            action = McpManageAction::DeleteServer { server_id };
        } else if close {
            state.delete_server_pending = None;
            state.confirm_text.clear();
        }
    }

    action
}
