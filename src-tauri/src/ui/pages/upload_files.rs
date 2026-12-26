use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::ui::state::{CodeUploadMode, TrackedJob, UploadCollection, UploadState};
use crate::ui::theme::ThemePalette;
use crate::ui::widgets::badges::{alert_error, status_dot};
use crate::ui::widgets::card::{card, confirm_danger_button, page_heading, primary_button, secondary_button};
use crate::ui::widgets::dropzone::{dropzone, DropzoneAction};
use crate::ui::widgets::modal::modal_overlay;
use crate::ui::widgets::number_stepper::number_stepper;
use crate::ui::widgets::progress_bar::job_progress_bar;
use crate::ui::widgets::step_indicator::step_indicator;

pub enum UploadAction {
    None,
    SelectCollection(UploadCollection),
    BrowseFiles,
    SubmitUpload,
    StartCrawl,
    CancelCrawl,
    EmbedWebsite,
    StartAnother,
    CancelJob(String),
}

pub fn render_upload_files(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    state: &mut UploadState,
    active_jobs: &[TrackedJob],
    completed_jobs: &[TrackedJob],
) -> UploadAction {
    let mut action = UploadAction::None;

    card(ui, palette, |ui| {
        ui.set_min_width(ui.available_width());
        page_heading(ui, palette, "Upload & Embed Files", None);

        let labels: [&str; 3] = if state.collection == UploadCollection::Website {
            ["Embedding Type", "Configure", "Processing"]
        } else {
            ["Embedding Type", "Configure", "Upload Files"]
        };
        if let Some(next_step) = step_indicator(ui, palette, state.step, &labels) {
            state.step = next_step;
        }

        match state.step {
            1 => {
                ui.label(egui::RichText::new("What are you embedding?").size(16.0).strong());
                ui.label(
                    egui::RichText::new("Choose the type of content you're uploading. This determines how your files are processed and indexed.")
                        .size(13.0)
                        .color(palette.muted_foreground),
                );
                ui.add_space(12.0);
                ui.columns(3, |cols| {
                    let options = [
                        (
                            UploadCollection::Codebase,
                            "Code / Code Repository",
                            "Code-aware embedding that understands syntax and file relationships for better codebase search.",
                        ),
                        (
                            UploadCollection::General,
                            "General Documents",
                            "Text embedding for docs, articles, CSVs, and other non-code files.",
                        ),
                        (
                            UploadCollection::Website,
                            "Scrape Website",
                            "Crawl and embed content from any URL - ideal for documentation sites, API references, wiki pages, or Stack Overflow answers.",
                        ),
                    ];
                    for (i, (col, title, desc)) in options.iter().enumerate() {
                        let resp = Frame::NONE
                            .fill(palette.card)
                            .stroke(Stroke::new(2.0, palette.border))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(18))
                            .show(&mut cols[i], |ui| {
                                ui.set_min_height(140.0);
                                ui.set_min_width(ui.available_width());
                                ui.label(egui::RichText::new(*title).strong().size(14.5).color(palette.foreground));
                                ui.add_space(8.0);
                                ui.label(egui::RichText::new(*desc).size(12.5).color(palette.muted_foreground));
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() {
                            action = UploadAction::SelectCollection(*col);
                        }
                    }
                });
            }
            2 if state.collection == UploadCollection::Codebase => {
                ui.label(egui::RichText::new("How are you uploading code?").size(16.0).strong());
                ui.add_space(10.0);
                ui.columns(2, |cols| {
                    let zip_resp = Frame::NONE
                        .fill(palette.card)
                        .stroke(Stroke::new(2.0, palette.border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(18))
                        .show(&mut cols[0], |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(egui::RichText::new("Zip Repository").strong().size(14.5));
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new("Upload a .zip of your repo. The zip filename becomes the repository name.")
                                    .size(12.5)
                                    .color(palette.muted_foreground),
                            );
                        })
                        .response
                        .interact(egui::Sense::click());
                    if zip_resp.clicked() {
                        state.code_mode = CodeUploadMode::Zip;
                        state.repo_name.clear();
                        state.step = 3;
                    }

                    let ind_selected = state.code_mode == CodeUploadMode::Individual;
                    let ind_resp = Frame::NONE
                        .fill(if ind_selected {
                            ThemePalette::with_alpha(palette.primary, 18)
                        } else {
                            palette.card
                        })
                        .stroke(Stroke::new(
                            2.0,
                            if ind_selected { palette.primary } else { palette.border },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(18))
                        .show(&mut cols[1], |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(egui::RichText::new("Individual Files").strong().size(14.5));
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new("Upload individual files and assign them to a repository.")
                                    .size(12.5)
                                    .color(palette.muted_foreground),
                            );
                        })
                        .response
                        .interact(egui::Sense::click());
                    if ind_resp.clicked() {
                        state.code_mode = CodeUploadMode::Individual;
                    }
                });

                if state.code_mode == CodeUploadMode::Individual {
                    ui.add_space(12.0);
                    render_name_picker(
                        ui,
                        palette,
                        "repo_picker",
                        "Repository Name",
                        &state.repo_options,
                        &mut state.repo_name,
                        &mut state.repo_create_new,
                        "-- Create new repo --",
                        "Enter repository name",
                    );
                }

                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Back").clicked() {
                        state.step = 1;
                        state.code_mode = CodeUploadMode::None;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if state.code_mode == CodeUploadMode::Individual
                            && primary_button(ui, palette, "Next", !state.repo_name.trim().is_empty()).clicked()
                        {
                            state.step = 3;
                        }
                    });
                });
            }
            2 if state.collection == UploadCollection::General => {
                ui.label(egui::RichText::new("Organize Your Documents").size(16.0).strong());
                ui.label(
                    egui::RichText::new("Group similar documents together so you can search across them later.")
                        .size(13.0)
                        .color(palette.muted_foreground),
                );
                ui.add_space(12.0);
                render_name_picker(
                    ui,
                    palette,
                    "group_picker",
                    "Group Name",
                    &state.group_options,
                    &mut state.group_name,
                    &mut state.group_create_new,
                    "-- Create new group --",
                    "Enter new group name",
                );
                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Back").clicked() {
                        state.step = 1;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if primary_button(ui, palette, "Next", !state.group_name.trim().is_empty()).clicked() {
                            state.step = 3;
                        }
                    });
                });
            }
            2 if state.collection == UploadCollection::Website => {
                ui.label(egui::RichText::new("Configure Website Crawl").size(16.0).strong());
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Website URL").strong().size(13.0));
                ui.add(
                    egui::TextEdit::singleline(&mut state.website_url)
                        .hint_text("https://docs.example.com")
                        .desired_width(480.0),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Crawl depth:");
                    number_stepper(ui, palette, "crawl_depth", &mut state.website_depth, 0, 5, !state.website_crawling);
                    ui.add_space(12.0);
                    ui.checkbox(&mut state.website_same_domain, "Same domain only");
                    ui.checkbox(&mut state.website_render_js, "Render JavaScript");
                });
                ui.horizontal(|ui| {
                    ui.label("Chunk size:");
                    number_stepper(ui, palette, "chunk_size", &mut state.website_chunk_size, 64, 2048, !state.website_crawling);
                    ui.add_space(12.0);
                    ui.label("Overlap:");
                    number_stepper(ui, palette, "chunk_overlap", &mut state.website_chunk_overlap, 0, 512, !state.website_crawling);
                });
                if state.website_crawling {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let label = match &state.crawl_current_url {
                            Some(u) => format!("Crawling {u} ({} found)", state.crawl_found_count),
                            None => format!("Crawling... ({} found)", state.crawl_found_count),
                        };
                        ui.label(egui::RichText::new(label).size(12.5).color(palette.muted_foreground));
                        if secondary_button(ui, palette, "Cancel").clicked() {
                            action = UploadAction::CancelCrawl;
                        }
                    });
                }
                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Back").clicked() {
                        state.step = 1;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let valid_url = state.website_url.trim().starts_with("http");
                        if primary_button(ui, palette, "Crawl", valid_url && !state.website_crawling).clicked() {
                            action = UploadAction::StartCrawl;
                        }
                    });
                });
            }
            3 if state.collection != UploadCollection::Website => {
                ui.label(egui::RichText::new("Upload Your Files").size(16.0).strong());
                let col_label = match state.collection {
                    UploadCollection::Codebase => "codebase",
                    _ => "general",
                };
                ui.label(egui::RichText::new(format!("Collection: {col_label}")).size(13.0).color(palette.muted_foreground));
                if state.collection == UploadCollection::Codebase && state.code_mode == CodeUploadMode::Zip {
                    ui.label(
                        egui::RichText::new("Upload zip files (zip filename becomes the repo name)")
                            .size(12.5)
                            .color(palette.muted_foreground),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut state.code_files_only, "Code files only");
                        ui.add_space(12.0);
                        ui.checkbox(&mut state.filter_test_files, "Filter out test files");
                    });
                } else if state.collection == UploadCollection::Codebase && !state.repo_name.is_empty() {
                    ui.label(egui::RichText::new(format!("Uploading to repo: \"{}\"", state.repo_name)).size(12.5).color(palette.muted_foreground));
                } else if state.collection == UploadCollection::General && !state.group_name.is_empty() {
                    ui.label(egui::RichText::new(format!("Document group: \"{}\"", state.group_name)).size(12.5).color(palette.muted_foreground));
                }
                ui.add_space(8.0);

                let (disable_upload, disable_reason) = if state.collection == UploadCollection::None {
                    (true, "Select a collection before uploading.")
                } else if state.collection == UploadCollection::Codebase
                    && state.code_mode == CodeUploadMode::Individual
                    && state.repo_name.trim().is_empty()
                {
                    (true, "Enter a repo name before uploading.")
                } else {
                    (false, "")
                };

                let (dz_action, dropped, _) = dropzone(
                    ui,
                    palette,
                    &state.files,
                    state.uploading,
                    state.upload_success,
                    disable_upload,
                    disable_reason,
                    10,
                );
                if let Some(paths) = dropped {
                    state.add_paths(paths);
                }
                match dz_action {
                    DropzoneAction::Browse => action = UploadAction::BrowseFiles,
                    DropzoneAction::Remove(idx) => {
                        if idx < state.files.len() {
                            state.files.remove(idx);
                            state.enforce_no_mix();
                        }
                    }
                    DropzoneAction::Upload => action = UploadAction::SubmitUpload,
                    DropzoneAction::Reset => {
                        state.files.clear();
                        state.upload_success = false;
                        state.mix_warning.clear();
                    }
                    DropzoneAction::None => {}
                }

                if !state.mix_warning.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&state.mix_warning).size(12.5).color(palette.destructive));
                }

                ui.add_space(14.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Back").clicked() {
                        state.step = 2;
                    }
                });
            }
            3 => {
                ui.label(egui::RichText::new("Discovered Pages").size(16.0).strong());
                if state.website_crawl_error {
                    alert_error(ui, palette, "Failed to crawl website.");
                }
                if let Some(err) = &state.website_embed_error {
                    alert_error(ui, palette, err);
                }
                ui.horizontal(|ui| {
                    if ui.button("Select All").clicked() {
                        state.website_selected = state.website_urls.iter().cloned().collect();
                    }
                    if ui.button("Clear").clicked() {
                        state.website_selected.clear();
                    }
                    ui.label(
                        egui::RichText::new(format!("{}/{} selected", state.website_selected.len(), state.website_urls.len()))
                            .size(12.5)
                            .color(palette.muted_foreground),
                    );
                });
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for url in &state.website_urls {
                        let mut checked = state.website_selected.contains(url);
                        if ui.checkbox(&mut checked, url).changed() {
                            if checked {
                                state.website_selected.insert(url.clone());
                            } else {
                                state.website_selected.remove(url);
                            }
                        }
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if secondary_button(ui, palette, "Start Another").clicked() {
                        action = UploadAction::StartAnother;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can_embed = !state.website_selected.is_empty() && state.website_embed_job_id.is_none();
                        if primary_button(ui, palette, "Embed Selected", can_embed).clicked() {
                            action = UploadAction::EmbedWebsite;
                        }
                    });
                });
            }
            _ => {}
        }
    });

    // Job Status Panel
    if state.uploading || !active_jobs.is_empty() || !completed_jobs.is_empty() {
        ui.add_space(14.0);
        card(ui, palette, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(egui::RichText::new("Embedding Status").size(14.5).strong().color(palette.foreground));
            ui.label(
                egui::RichText::new("You may navigate away from this page, or upload more files. Your embedding tasks are queued up.")
                    .size(12.5)
                    .color(palette.muted_foreground),
            );
            ui.add_space(10.0);

            if state.uploading && active_jobs.is_empty() && completed_jobs.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(egui::RichText::new("Submitting files for processing...").size(13.0).color(palette.muted_foreground));
                });
            }

            for job in active_jobs {
                ui.horizontal(|ui| {
                    let dot_color = if job.status == "RUNNING" {
                        palette.info
                    } else {
                        palette.warning
                    };
                    status_dot(ui, dot_color);
                    ui.label(egui::RichText::new(&job.file_name).size(13.0).color(palette.foreground));
                    ui.label(egui::RichText::new(&job.status).size(11.5).color(palette.muted_foreground));
                    if job.status == "PENDING" {
                        if let (Some(pos), Some(tot)) = (job.queue_position, job.total_in_queue) {
                            ui.label(
                                egui::RichText::new(format!("#{pos} of {tot} in queue"))
                                    .size(11.5)
                                    .color(palette.muted_foreground),
                            );
                        }
                    } else if job.status == "RUNNING" {
                        let bar_w = (ui.available_width() - 90.0).max(120.0);
                        job_progress_bar(ui, palette, job.percent, bar_w);
                        ui.label(
                            egui::RichText::new(format!("{}%", job.percent))
                                .size(11.5)
                                .color(palette.muted_foreground),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = ui.add_enabled(
                            !job.cancel_requested,
                            egui::Button::new(egui::RichText::new("x").color(palette.destructive)).frame(false),
                        );
                        if btn.on_hover_text(format!("Cancel {}", job.file_name)).clicked() {
                            state.cancel_modal_job_id = Some(job.job_id.clone());
                        }
                    });
                });
                if job.cancel_requested {
                    ui.label(egui::RichText::new("Cancelling...").size(11.5).color(palette.muted_foreground));
                } else if let Some(msg) = &job.message {
                    ui.label(egui::RichText::new(msg).size(11.5).color(palette.muted_foreground));
                }
                ui.add_space(4.0);
            }

            for job in completed_jobs {
                let (dot_color, label, label_color) = match job.status.as_str() {
                    "FAILED" => (palette.destructive, "Failed", palette.destructive),
                    "CANCELLED" => (palette.warning, "Cancelled", palette.muted_foreground),
                    _ => (palette.success, "Completed", palette.success),
                };
                ui.horizontal(|ui| {
                    status_dot(ui, dot_color);
                    ui.label(egui::RichText::new(&job.file_name).size(13.0).color(palette.foreground));
                    ui.label(egui::RichText::new(label).size(11.5).color(label_color));
                });
                if job.status == "FAILED" || job.status == "CANCELLED" {
                    if let Some(msg) = &job.message {
                        let msg_color = if job.status == "FAILED" {
                            palette.destructive
                        } else {
                            palette.muted_foreground
                        };
                        ui.label(egui::RichText::new(msg).size(11.5).color(msg_color));
                    }
                }
            }
        });
    }

    // Cancel confirmation modal
    if let Some(target_id) = state.cancel_modal_job_id.clone() {
        let target = active_jobs.iter().find(|j| j.job_id == target_id);
        let display = target.map(|j| j.file_name.as_str()).unwrap_or("job");
        let cancel_err = target.and_then(|j| j.cancel_error.as_deref());
        let mut close = false;
        let mut confirm = false;
        let escaped = modal_overlay(ui.ctx(), palette, "cancel_job_modal", |ui| {
            ui.label(egui::RichText::new("Cancel job").size(17.0).strong());
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(format!("Cancel {display}? Anything this run has already embedded will be deleted."))
                    .size(13.0)
                    .color(palette.muted_foreground),
            );
            if let Some(err) = cancel_err {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(err).size(12.0).color(palette.destructive));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if confirm_danger_button(ui, palette, "Cancel job", true).clicked() {
                        confirm = true;
                    }
                    if secondary_button(ui, palette, "Keep running").clicked() {
                        close = true;
                    }
                });
            });
        });
        close |= escaped;
        if confirm {
            state.cancel_modal_job_id = None;
            action = UploadAction::CancelJob(target_id);
        } else if close {
            state.cancel_modal_job_id = None;
        }
    }

    action
}

#[allow(clippy::too_many_arguments)]
fn render_name_picker(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    id: &str,
    label: &str,
    options: &[String],
    value: &mut String,
    create_new: &mut bool,
    create_label: &str,
    placeholder: &str,
) {
    ui.label(egui::RichText::new(format!("{label} *")).strong().size(13.0));
    if options.is_empty() {
        *create_new = true;
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(placeholder)
                .desired_width(360.0),
        );
        return;
    }
    let selected_text = if *create_new {
        create_label
    } else if value.is_empty() {
        "Select..."
    } else {
        value.as_str()
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected_text)
        .width(360.0)
        .show_ui(ui, |ui| {
            for opt in options {
                if ui.selectable_label(!*create_new && value == opt, opt).clicked() {
                    *create_new = false;
                    *value = opt.clone();
                }
            }
            if ui.selectable_label(*create_new, create_label).clicked() {
                *create_new = true;
                value.clear();
            }
        });
    if *create_new {
        ui.add_space(6.0);
        ui.add(
            egui::TextEdit::singleline(value)
                .hint_text(placeholder)
                .desired_width(360.0),
        );
    }
    let _ = palette;
}
