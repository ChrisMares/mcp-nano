use std::time::{Duration, Instant};

use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::ui::state::{FetchContextState, RagSearchMode};
use crate::ui::theme::{ThemePalette, FORM_MAX_WIDTH};
use crate::ui::widgets::badges::alert_error;
use crate::ui::widgets::card::{card, page_heading, primary_button, secondary_button};
use crate::ui::widgets::json_tree::json_tree;

pub enum FetchContextAction {
    None,
    CollectionChanged(String),
    Submit,
    OpenInGraph { repo: Option<String>, node_id: String },
}

pub fn render_fetch_context(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    state: &mut FetchContextState,
) -> FetchContextAction {
    let mut action = FetchContextAction::None;
    let is_code = state.collection == "codebase";
    let symbol_mode = is_code && state.mode == RagSearchMode::Symbol;

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(
            ui,
            palette,
            "Fetch Context",
            Some("Query your embedded data to retrieve relevant context."),
        );

        ui.set_max_width(FORM_MAX_WIDTH);

        ui.label(egui::RichText::new("Collection").strong().size(13.0));
        ui.horizontal(|ui| {
            for col in ["codebase", "general"] {
                let label = if col == "codebase" { "Codebase" } else { "General" };
                if ui.radio(state.collection == col, label).clicked() && state.collection != col {
                    state.collection = col.to_string();
                    state.selected_filters.clear();
                    if col != "codebase" {
                        state.mode = RagSearchMode::Semantic;
                    }
                    action = FetchContextAction::CollectionChanged(col.to_string());
                }
            }
        });

        if is_code {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.selectable_label(state.mode == RagSearchMode::Semantic, "Semantic search").clicked() {
                    state.mode = RagSearchMode::Semantic;
                }
                if ui.selectable_label(state.mode == RagSearchMode::Symbol, "Symbol lookup").clicked() {
                    state.mode = RagSearchMode::Symbol;
                }
            });
        }

        if !state.filter_options.is_empty() {
            ui.add_space(8.0);
            let label = if is_code { "Repos" } else { "Groups" };
            ui.label(egui::RichText::new(label).strong().size(13.0));
            ui.horizontal_wrapped(|ui| {
                for opt in &state.filter_options {
                    let mut checked = state.selected_filters.contains(opt);
                    if ui.checkbox(&mut checked, opt).changed() {
                        if checked {
                            state.selected_filters.insert(opt.clone());
                        } else {
                            state.selected_filters.remove(opt);
                        }
                    }
                }
            });
        }

        if symbol_mode {
            ui.add_space(8.0);
            ui.columns(2, |cols| {
                cols[0].label(egui::RichText::new("Symbol").strong().size(13.0));
                cols[0].add(
                    egui::TextEdit::singleline(&mut state.symbol)
                        .hint_text("run_rag_query or RagService::run_rag_query")
                        .desired_width(f32::INFINITY),
                );
                cols[1].label(egui::RichText::new("Relation").strong().size(13.0));
                egui::ComboBox::from_id_salt("relation_combo")
                    .selected_text(&state.relation)
                    .show_ui(&mut cols[1], |ui| {
                        for (val, lbl) in [
                            ("definition", "Definition"),
                            ("references", "References (callers)"),
                            ("callees", "Callees"),
                            ("members", "Members (class/interface)"),
                        ] {
                            ui.selectable_value(&mut state.relation, val.to_string(), lbl);
                        }
                    });
            });
        }

        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(if symbol_mode { "Rank by (optional)" } else { "Query" })
                .strong()
                .size(13.0),
        );
        ui.add(
            egui::TextEdit::multiline(&mut state.query)
                .hint_text(if symbol_mode {
                    "Optional text to rank matches..."
                } else {
                    "Enter your query..."
                })
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );

        ui.add_space(8.0);
        ui.columns(2, |cols| {
            cols[0].horizontal(|ui| {
                ui.label(egui::RichText::new(format!("Results Limit: {}", state.limit)).strong().size(13.0));
            });
            cols[0].add(egui::Slider::new(&mut state.limit, 5..=100).step_by(5.0));
            if is_code && !symbol_mode {
                cols[1].add_space(16.0);
                cols[1].checkbox(&mut state.expand, "Expand callees");
            }
        });

        ui.add_space(10.0);
        let can_submit = !state.loading
            && if symbol_mode {
                !state.symbol.trim().is_empty()
            } else {
                !state.query.trim().is_empty()
            };
        let btn_label = if state.loading {
            "Fetching..."
        } else if symbol_mode {
            "Look up"
        } else {
            "Fetch Context"
        };
        if primary_button(ui, palette, btn_label, can_submit).clicked() {
            action = FetchContextAction::Submit;
        }

        if let Some(err) = &state.error {
            ui.add_space(8.0);
            alert_error(ui, palette, err);
        }

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Results").size(16.0).strong());
            if let Some(resp) = &state.response {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let copied = state
                        .copied_until
                        .map(|t| t > Instant::now())
                        .unwrap_or(false);
                    if secondary_button(ui, palette, if copied { "Copied" } else { "Copy" }).clicked() {
                        if let Ok(json) = serde_json::to_string_pretty(resp) {
                            ui.ctx().copy_text(json);
                            state.copied_until = Some(Instant::now() + Duration::from_secs(2));
                        }
                    }
                    let exp_lbl = if state.json_expanded_all { "Collapse" } else { "Expand All" };
                    if secondary_button(ui, palette, exp_lbl).clicked() {
                        state.json_expanded_all = !state.json_expanded_all;
                    }
                    if let Some((repo, node_id)) = resp.results.iter().find_map(|item| {
                        let meta = &item.metadata;
                        let nid = meta.get("node_id")?.as_str()?.to_string();
                        if nid.is_empty() {
                            return None;
                        }
                        let repo = meta.get("repo_name").and_then(|v| v.as_str()).map(|s| s.to_string());
                        Some((repo, nid))
                    }) {
                        if secondary_button(ui, palette, "Open in Graph").clicked() {
                            action = FetchContextAction::OpenInGraph { repo, node_id };
                        }
                    }
                });
            }
        });
        ui.add_space(4.0);

        Frame::NONE
            .fill(ThemePalette::with_alpha(palette.muted, 90))
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if let Some(resp) = &state.response {
                    if let Ok(val) = serde_json::to_value(resp) {
                        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                            json_tree(ui, palette, "rag_json", &val, state.json_expanded_all);
                        });
                    }
                } else {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Enter a query above to fetch relevant context from your embedded data.")
                                .size(13.0)
                                .color(palette.muted_foreground),
                        );
                    });
                }
            });
    });

    action
}
