use std::path::PathBuf;

use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

use crate::ui::theme::ThemePalette;

#[derive(Debug, Clone)]
pub struct PendingUploadFile {
    pub name: String,
    pub path: PathBuf,
    pub error: Option<String>,
    pub uploaded: bool,
    pub upload_error: Option<String>,
}

pub enum DropzoneAction {
    None,
    Browse,
    Remove(usize),
    Upload,
    Reset,
}

#[allow(clippy::too_many_arguments)]
pub fn dropzone(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    files: &[PendingUploadFile],
    loading: bool,
    is_success: bool,
    disable_upload: bool,
    disable_reason: &str,
    max_files: usize,
) -> (DropzoneAction, Option<Vec<PathBuf>>, egui::Rect) {
    let mut action = DropzoneAction::None;
    let mut dropped_paths: Option<Vec<PathBuf>> = None;

    let pointer_pos = ui.ctx().input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()));
    let has_hovered = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());

    let prev_rect_id = ui.make_persistent_id("dropzone_last_rect");
    let last_rect: Option<egui::Rect> = ui.ctx().data(|d| d.get_temp(prev_rect_id));
    let drag_over = has_hovered
        && pointer_pos
            .zip(last_rect)
            .map(|(p, r)| r.contains(p))
            .unwrap_or(true);

    let has_invalid = files.iter().any(|f| f.error.is_some());
    let border_color = if has_invalid {
        palette.destructive
    } else if drag_over {
        palette.primary
    } else {
        ThemePalette::with_alpha(palette.primary, 95)
    };
    let bg = if has_invalid {
        ThemePalette::with_alpha(palette.destructive, 20)
    } else if drag_over {
        ThemePalette::with_alpha(palette.primary, 24)
    } else {
        palette.card
    };

    let inner = Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(2.0, border_color))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(28))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if is_success {
                for f in files {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("OK").color(palette.success).strong());
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(&f.name).size(13.0));
                            ui.label(egui::RichText::new("Upload complete").size(11.5).color(palette.success));
                        });
                    });
                    ui.separator();
                }
                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    if ui.button("Upload More").clicked() {
                        action = DropzoneAction::Reset;
                    }
                });
                return;
            }

            if files.is_empty() {
                ui.vertical_centered(|ui| {
                    let (icon_rect, _) = ui.allocate_exact_size(egui::vec2(52.0, 52.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        icon_rect.center(),
                        26.0,
                        ThemePalette::with_alpha(palette.primary, 36),
                    );
                    ui.painter().text(
                        icon_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "^",
                        egui::FontId::proportional(24.0),
                        palette.primary,
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(format!("Upload {max_files} files"))
                            .size(15.0)
                            .strong()
                            .color(palette.foreground),
                    );
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Drag and drop or").size(13.0).color(palette.muted_foreground));
                        if ui
                            .link(egui::RichText::new("select files").size(13.0).color(palette.primary))
                            .clicked()
                        {
                            action = DropzoneAction::Browse;
                        }
                        ui.label(egui::RichText::new("to upload").size(13.0).color(palette.muted_foreground));
                    });
                });
            } else {
                for (idx, f) in files.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let marker = if f.uploaded {
                            ("OK", palette.success)
                        } else if f.error.is_some() || f.upload_error.is_some() {
                            ("!", palette.destructive)
                        } else {
                            ("*", palette.muted_foreground)
                        };
                        ui.label(egui::RichText::new(marker.0).color(marker.1).strong());
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(&f.name).size(13.0));
                            if let Some(err) = &f.error {
                                ui.label(egui::RichText::new(err).size(11.5).color(palette.destructive));
                            } else if loading && !f.uploaded {
                                ui.label(egui::RichText::new("Uploading file...").size(11.5).color(palette.muted_foreground));
                            } else if let Some(err) = &f.upload_error {
                                ui.label(egui::RichText::new(format!("Failed to upload: {err}")).size(11.5).color(palette.destructive));
                            } else if f.uploaded {
                                ui.label(egui::RichText::new("Successfully uploaded file").size(11.5).color(palette.primary));
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !loading && !f.uploaded && ui.button(format!("x##rm-{idx}")).clicked() {
                                action = DropzoneAction::Remove(idx);
                            }
                        });
                    });
                    ui.separator();
                }

                ui.add_space(6.0);
                ui.vertical_centered(|ui| {
                    if disable_upload && !disable_reason.is_empty() {
                        ui.label(egui::RichText::new(disable_reason).size(12.5).color(palette.destructive));
                    }
                    let enabled = !has_invalid && !loading && !disable_upload;
                    let label = if loading { "Uploading..." } else { "Upload files" };
                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                        action = DropzoneAction::Upload;
                    }
                });
            }
        });

    let rect = inner.response.rect;
    ui.ctx().data_mut(|d| d.insert_temp(prev_rect_id, rect));

    let dropped = ui.ctx().input(|i| i.raw.dropped_files.clone());
    if !dropped.is_empty() {
        let inside = pointer_pos.map(|p| rect.contains(p)).unwrap_or(true);
        if inside {
            let paths: Vec<PathBuf> = dropped.into_iter().map(|f| f.path().to_path_buf()).collect();
            if !paths.is_empty() {
                dropped_paths = Some(paths);
            }
        }
    }

    (action, dropped_paths, rect)
}
