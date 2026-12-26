use eframe::egui;

use crate::ui::state::{validate_server_name, McpState};
use crate::ui::theme::{ThemePalette, WIZARD_MAX_WIDTH};
use crate::ui::widgets::badges::alert_error;
use crate::ui::widgets::card::{card, page_heading, primary_button, secondary_button};
use crate::ui::widgets::number_stepper::number_stepper;
use crate::ui::widgets::step_indicator::step_indicator;

pub enum McpCreateAction {
    None,
    Save,
}

pub fn render_mcp_create(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    state: &mut McpState,
) -> McpCreateAction {
    let mut action = McpCreateAction::None;

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(
            ui,
            palette,
            "Create MCP Tool",
            Some("Define a tool name, description, and data scope."),
        );

        if let Some(err) = &state.error {
            alert_error(ui, palette, err);
            ui.add_space(6.0);
        }

        if let Some(next_step) = step_indicator(
            ui,
            palette,
            state.create_step,
            &["MCP Server", "Select Data", "Tool Details"],
        ) {
            state.create_step = next_step;
        }

        ui.set_max_width(WIZARD_MAX_WIDTH);
        match state.create_step {
            1 => {
                ui.label(egui::RichText::new("Choose an MCP Server").size(16.0).strong());
                ui.add_space(8.0);
                if !state.servers.is_empty() && !state.create_new_server {
                    let selected_label = state
                        .create_server_mode_id
                        .as_deref()
                        .and_then(|id| state.servers.iter().find(|s| s.id == id))
                        .map(|s| s.name.as_str())
                        .unwrap_or("Select a server");
                    egui::ComboBox::from_id_salt("mcp_server_select")
                        .selected_text(selected_label)
                        .width(340.0)
                        .show_ui(ui, |ui| {
                            for s in &state.servers {
                                if ui
                                    .selectable_label(state.create_server_mode_id.as_deref() == Some(&s.id), &s.name)
                                    .clicked()
                                {
                                    state.create_server_mode_id = Some(s.id.clone());
                                }
                            }
                        });
                    if secondary_button(ui, palette, "+ Create New Server").clicked() {
                        state.create_new_server = true;
                        state.create_server_name.clear();
                        state.create_server_error = None;
                    }
                } else {
                    ui.label(egui::RichText::new("Server Name").strong().size(13.0));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut state.create_server_name)
                            .hint_text("e.g. MyProjectMcp")
                            .desired_width(340.0),
                    );
                    if resp.changed() {
                        state.create_server_name.retain(|c| !c.is_whitespace());
                        state.create_server_error = validate_server_name(&state.create_server_name, &state.servers);
                    }
                    if let Some(err) = &state.create_server_error {
                        ui.label(egui::RichText::new(err).size(12.0).color(palette.destructive));
                    }
                    ui.label(
                        egui::RichText::new("Alphanumeric and underscores only, no spaces.")
                            .size(11.5)
                            .color(palette.muted_foreground),
                    );
                    if !state.servers.is_empty() && ui.link("Back to server list").clicked() {
                        state.create_new_server = false;
                        state.create_server_mode_id = Some(state.servers[0].id.clone());
                    }
                }
                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can_next = if state.create_new_server {
                            !state.create_server_name.trim().is_empty() && state.create_server_error.is_none()
                        } else {
                            state.create_server_mode_id.is_some()
                        };
                        if primary_button(ui, palette, "Create Tool", can_next).clicked() {
                            state.create_step = 2;
                        }
                    });
                });
            }
            2 => {
                ui.label(egui::RichText::new("Select Data for Your Tool").size(16.0).strong());
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Add Code Repos").strong());
                for r in &state.repo_options {
                    let mut checked = state.tool_form.selected_repos.contains(r);
                    if ui.checkbox(&mut checked, r).changed() {
                        if checked { state.tool_form.selected_repos.insert(r.clone()); }
                        else { state.tool_form.selected_repos.remove(r); }
                    }
                }
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Add Document Groups").strong());
                for g in &state.group_options {
                    let mut checked = state.tool_form.selected_groups.contains(g);
                    if ui.checkbox(&mut checked, g).changed() {
                        if checked { state.tool_form.selected_groups.insert(g.clone()); }
                        else { state.tool_form.selected_groups.remove(g); }
                    }
                }
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Add Websites").strong());
                for w in &state.website_options {
                    let mut checked = state.tool_form.selected_websites.contains(w);
                    if ui.checkbox(&mut checked, w).changed() {
                        if checked { state.tool_form.selected_websites.insert(w.clone()); }
                        else { state.tool_form.selected_websites.remove(w); }
                    }
                }
                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Back").clicked() {
                        state.create_step = 1;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if primary_button(ui, palette, "Next", state.tool_form.has_scope()).clicked() {
                            state.create_step = 3;
                        }
                    });
                });
            }
            3 => {
                ui.label(egui::RichText::new("Tool Details").size(16.0).strong());
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Tool Name *").strong().size(13.0));
                ui.add(egui::TextEdit::singleline(&mut state.tool_form.name).desired_width(f32::INFINITY));
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Description").strong().size(13.0));
                ui.add(egui::TextEdit::multiline(&mut state.tool_form.description).desired_rows(3).desired_width(f32::INFINITY));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Max Chunks").strong().size(13.0));
                    number_stepper(ui, palette, "create_max_chunks", &mut state.tool_form.max_chunks, 1, 50, true);
                });
                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Back").clicked() {
                        state.create_step = 2;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can_save = !state.saving && !state.tool_form.name.trim().is_empty();
                        if primary_button(ui, palette, if state.saving { "Saving..." } else { "Create Tool" }, can_save).clicked() {
                            action = McpCreateAction::Save;
                        }
                    });
                });
            }
            _ => {}
        }
    });

    action
}
