use std::collections::BTreeMap;

use eframe::egui;

use crate::models::response::FileMetadataDto;
use crate::models::WebsiteItem;
use crate::ui::state::{DataMgmtState, DeleteModalTarget, TypeConfirmKind};
use crate::ui::theme::{ThemePalette, DATA_MAX_WIDTH};
use crate::ui::widgets::badges::{alert_error, format_bytes, status_dot};
use crate::ui::widgets::card::{card, card_inner, confirm_danger_button, danger_button, page_heading, secondary_button};
use crate::ui::widgets::modal::modal_overlay;

pub enum DataMgmtAction {
    None,
    ConfirmDelete(DeleteModalTarget),
}

fn strip_guid_prefix(name: &str) -> &str {
    if name.len() > 37
        && name.as_bytes()[8] == b'-'
        && name.as_bytes()[13] == b'-'
        && name.as_bytes()[18] == b'-'
        && name.as_bytes()[23] == b'-'
        && name.as_bytes()[36] == b'_'
        && name[..36].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        &name[37..]
    } else {
        name
    }
}

fn sort_default_first(mut keys: Vec<String>) -> Vec<String> {
    keys.sort_by(|a, b| {
        if a == "default" {
            std::cmp::Ordering::Less
        } else if b == "default" {
            std::cmp::Ordering::Greater
        } else {
            a.cmp(b)
        }
    });
    keys
}

pub fn render_data_management(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    state: &mut DataMgmtState,
) -> DataMgmtAction {
    let mut action = DataMgmtAction::None;

    ui.set_max_width(DATA_MAX_WIDTH);

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(ui, palette, "Data Management", Some("View and delete your embedded data."));
    });

    if let Some(err) = &state.error {
        ui.add_space(10.0);
        alert_error(ui, palette, err);
    }

    ui.add_space(12.0);
    if state.loading {
        card(ui, palette, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("Loading...").color(palette.muted_foreground));
            });
        });
        return action;
    }

    // Repos card
    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Repos").size(16.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if danger_button(ui, palette, "Delete All", true).clicked() {
                    state.delete_modal = Some(DeleteModalTarget::TypeConfirm {
                        kind: TypeConfirmKind::Collection,
                        key: "codebase".to_string(),
                        title: "Delete All Codebase".to_string(),
                        message: "You are about to delete your entire collection.".to_string(),
                    });
                    state.confirm_text.clear();
                }
            });
        });
        ui.add_space(6.0);
        let repos = state.files.as_ref().map(|f| f.repos.as_slice()).unwrap_or(&[]);
        if repos.is_empty() {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("No repos embedded yet.").color(palette.muted_foreground));
            });
        } else {
            for repo in repos {
                ui.separator();
                ui.horizontal(|ui| {
                    status_dot(ui, palette.info);
                    ui.label(egui::RichText::new(&repo.repo_name).size(13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(egui::RichText::new("Delete").color(palette.destructive).size(12.0)).frame(false))
                            .clicked()
                        {
                            state.delete_modal = Some(DeleteModalTarget::Repo(repo.repo_name.clone()));
                        }
                        if let Some(date) = &repo.created_at {
                            ui.label(egui::RichText::new(date.chars().take(10).collect::<String>()).size(12.0).color(palette.muted_foreground));
                        }
                    });
                });
            }
        }
    });

    ui.add_space(12.0);

    // Documents card
    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Documents").size(16.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if danger_button(ui, palette, "Delete All", true).clicked() {
                    state.delete_modal = Some(DeleteModalTarget::TypeConfirm {
                        kind: TypeConfirmKind::Collection,
                        key: "general".to_string(),
                        title: "Delete All Documents".to_string(),
                        message: "You are about to delete your entire collection.".to_string(),
                    });
                    state.confirm_text.clear();
                }
            });
        });
        ui.add_space(6.0);
        let docs: &[FileMetadataDto] = state.files.as_ref().map(|f| f.documents.as_slice()).unwrap_or(&[]);
        if docs.is_empty() {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("No documents embedded yet.").color(palette.muted_foreground));
            });
        } else {
            let mut by_group: BTreeMap<String, Vec<&FileMetadataDto>> = BTreeMap::new();
            for d in docs {
                let g = if d.group.is_empty() { "default" } else { d.group.as_str() }.to_string();
                by_group.entry(g).or_default().push(d);
            }
            for g in sort_default_first(by_group.keys().cloned().collect()) {
                let is_open = state.expanded_groups.contains(&g);
                card_inner(ui, palette, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let arrow = if is_open { "v" } else { ">" };
                        if ui.add(egui::Button::new(format!("{arrow}  {g}")).frame(false)).clicked() {
                            if is_open {
                                state.expanded_groups.remove(&g);
                            } else {
                                state.expanded_groups.insert(g.clone());
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if danger_button(ui, palette, "Delete Group", true).clicked() {
                                state.delete_modal = Some(DeleteModalTarget::TypeConfirm {
                                    kind: TypeConfirmKind::Group,
                                    key: g.clone(),
                                    title: "Delete Group".to_string(),
                                    message: format!("You are about to delete all documents in group '{g}'."),
                                });
                                state.confirm_text.clear();
                            }
                        });
                    });
                    if is_open {
                        for doc in &by_group[&g] {
                            ui.separator();
                            let name = strip_guid_prefix(&doc.filename).to_string();
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&name).size(13.0));
                                ui.label(
                                    egui::RichText::new(format_bytes(doc.size_bytes.map(|n| n.max(0) as u64), "-"))
                                        .size(12.0)
                                        .color(palette.muted_foreground),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if let Some(id) = &doc.storage_object_id {
                                        if ui
                                            .add(egui::Button::new(egui::RichText::new("Delete").color(palette.destructive).size(12.0)).frame(false))
                                            .clicked()
                                        {
                                            state.delete_modal = Some(DeleteModalTarget::Document {
                                                id: id.clone(),
                                                name: name.clone(),
                                            });
                                        }
                                    }
                                });
                            });
                        }
                    }
                });
                ui.add_space(6.0);
            }
        }
    });

    ui.add_space(12.0);

    // Websites card
    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Websites").size(16.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if danger_button(ui, palette, "Delete All", true).clicked() {
                    state.delete_modal = Some(DeleteModalTarget::TypeConfirm {
                        kind: TypeConfirmKind::WebsiteGroup,
                        key: "__all__".to_string(),
                        title: "Delete All Websites".to_string(),
                        message: "You are about to delete ALL website embeddings.".to_string(),
                    });
                    state.confirm_text.clear();
                }
            });
        });
        ui.add_space(6.0);
        if state.websites.is_empty() {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("No websites embedded yet.").color(palette.muted_foreground));
            });
        } else {
            let mut by_group: BTreeMap<String, Vec<&WebsiteItem>> = BTreeMap::new();
            for w in &state.websites {
                let g = if w.group.is_empty() { "default" } else { &w.group };
                by_group.entry(g.to_string()).or_default().push(w);
            }
            for g in sort_default_first(by_group.keys().cloned().collect()) {
                let key = format!("ws-{g}");
                let is_open = state.expanded_groups.contains(&key);
                card_inner(ui, palette, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let arrow = if is_open { "v" } else { ">" };
                        if ui.add(egui::Button::new(format!("{arrow}  {g} ({})", by_group[&g].len())).frame(false)).clicked() {
                            if is_open {
                                state.expanded_groups.remove(&key);
                            } else {
                                state.expanded_groups.insert(key.clone());
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if danger_button(ui, palette, "Delete Group", true).clicked() {
                                state.delete_modal = Some(DeleteModalTarget::TypeConfirm {
                                    kind: TypeConfirmKind::WebsiteGroup,
                                    key: g.clone(),
                                    title: "Delete Website Group".to_string(),
                                    message: format!("You are about to delete all website embeddings in group '{g}'."),
                                });
                                state.confirm_text.clear();
                            }
                        });
                    });
                    if is_open {
                        for w in &by_group[&g] {
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&w.url).size(12.5));
                                ui.label(egui::RichText::new(format!("{} chunks", w.chunk_count)).size(11.5).color(palette.muted_foreground));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui
                                        .add(egui::Button::new(egui::RichText::new("Delete").color(palette.destructive).size(12.0)).frame(false))
                                        .clicked()
                                    {
                                        state.delete_modal = Some(DeleteModalTarget::Website(w.url.clone()));
                                    }
                                });
                            });
                        }
                    }
                });
                ui.add_space(6.0);
            }
        }
    });

    // Confirmation modals
    if let Some(target) = state.delete_modal.clone() {
        let mut close = false;
        let mut confirm = false;
        let escaped = modal_overlay(ui.ctx(), palette, "data_delete_modal", |ui| {
            match &target {
                DeleteModalTarget::Repo(name) => {
                    ui.label(egui::RichText::new("Delete Repo").size(17.0).strong());
                    ui.add_space(6.0);
                    ui.label(format!("Delete {name}? This will permanently remove associated embeddings."));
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
                }
                DeleteModalTarget::Document { name, .. } => {
                    ui.label(egui::RichText::new("Delete Document").size(17.0).strong());
                    ui.add_space(6.0);
                    ui.label(format!("Delete {name}? This will permanently remove associated embeddings."));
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
                }
                DeleteModalTarget::Website(url) => {
                    ui.label(egui::RichText::new("Delete Website").size(17.0).strong());
                    ui.add_space(6.0);
                    ui.label(format!("Delete {url}?"));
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
                }
                DeleteModalTarget::TypeConfirm { title, message, .. } => {
                    ui.label(egui::RichText::new(title).size(17.0).strong());
                    ui.add_space(6.0);
                    ui.label(format!("{message} If you are sure type 'delete'"));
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
                }
            }
        });
        close |= escaped;
        if confirm {
            state.delete_modal = None;
            state.confirm_text.clear();
            action = DataMgmtAction::ConfirmDelete(target);
        } else if close {
            state.delete_modal = None;
            state.confirm_text.clear();
        }
    }

    action
}
