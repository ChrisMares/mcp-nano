pub mod pages;
pub mod shell;
pub mod splash;
pub mod state;
pub mod theme;
pub mod widgets;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Frame, Margin};

use crate::graph_viewer::app::GraphViewerApp;
use crate::graph_viewer::data::DataBridge;
use crate::graph_viewer::ipc::ViewerCommand;
use crate::models::request::{EmbeddingOptions, RagQueryRequest};
use crate::models::response::BackendStatusResponse;
use crate::runtime::{paths, AppEvent, BackendRuntime};

use self::pages::dashboard::{render_dashboard, DashboardStatsView};
use self::pages::data_management::{render_data_management, DataMgmtAction};
use self::pages::fetch_context::{render_fetch_context, FetchContextAction};
use self::pages::mcp_connect::{render_mcp_connect, McpConnectAction};
use self::pages::mcp_create::{render_mcp_create, McpCreateAction};
use self::pages::mcp_manage::{render_mcp_manage, McpManageAction};
use self::pages::settings::render_settings;
use self::pages::upload_files::{render_upload_files, UploadAction};
use self::shell::{render_backend_banner, render_header, render_sidebar, ShellAction};
use self::state::{
    AsyncResult, BackendClient, CodeUploadMode, DataMgmtState, DeleteModalTarget,
    FetchContextState, McpManageMode, McpState, Page, RagSearchMode, RealBackendClient,
    TrackedJob, TypeConfirmKind, UploadCollection, UploadState,
};
use self::theme::{ThemeMode, UiPrefs};

pub struct GraphWindowState {
    pub open: bool,
    pub app: Option<Arc<Mutex<GraphViewerApp>>>,
    pub cmd_tx: Option<mpsc::Sender<ViewerCommand>>,
}

impl Default for GraphWindowState {
    fn default() -> Self {
        Self {
            open: false,
            app: None,
            cmd_tx: None,
        }
    }
}

pub struct McpNanoApp {
    client: Arc<dyn BackendClient>,
    prefs_path: Option<PathBuf>,
    pub theme_mode: ThemeMode,
    theme_applied: bool,
    pub show_splash: bool,
    splash_started_at: Instant,
    pub current_page: Page,
    pub account_menu_open: bool,
    pub status: Option<BackendStatusResponse>,
    pub graph_error: Option<String>,
    pub graph_window: GraphWindowState,

    async_tx: mpsc::Sender<AsyncResult>,
    async_rx: mpsc::Receiver<AsyncResult>,
    event_rx: mpsc::Receiver<AppEvent>,

    pub active_jobs: Vec<TrackedJob>,
    pub completed_jobs: Vec<TrackedJob>,
    pub upload: UploadState,
    pub data_mgmt: DataMgmtState,
    pub fetch_ctx: FetchContextState,
    pub mcp: McpState,
    pub dashboard_stats: DashboardStatsView,
    initial_data_loaded: bool,
}

impl McpNanoApp {
    pub fn new(
        client: Arc<dyn BackendClient>,
        prefs_path: Option<PathBuf>,
        show_splash: bool,
    ) -> Self {
        let prefs = prefs_path
            .as_deref()
            .map(UiPrefs::load)
            .unwrap_or_default();
        let (async_tx, async_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let status = Some(client.status());

        if let Some(mut rx) = client.subscribe_events() {
            let tx = event_tx.clone();
            if let Some(rt) = client.tokio_runtime() {
                rt.spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(ev) => {
                                if tx.send(ev).is_err() {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }
        }
        client.fetch_active_jobs(event_tx.clone());

        let mut app = Self {
            client,
            prefs_path,
            theme_mode: prefs.theme,
            theme_applied: false,
            show_splash,
            splash_started_at: Instant::now(),
            current_page: Page::Dashboard,
            account_menu_open: false,
            status,
            graph_error: None,
            graph_window: GraphWindowState::default(),
            async_tx,
            async_rx,
            event_rx,
            active_jobs: Vec::new(),
            completed_jobs: Vec::new(),
            upload: UploadState::new(),
            data_mgmt: DataMgmtState { loading: true, ..Default::default() },
            fetch_ctx: FetchContextState::default(),
            mcp: McpState::default(),
            dashboard_stats: DashboardStatsView {
                repos: 0,
                documents: 0,
                servers: 0,
                tools: 0,
                loading: true,
            },
            initial_data_loaded: false,
        };
        if app.backend_ready() {
            app.load_page_data(Page::Dashboard);
            app.initial_data_loaded = true;
        }
        app
    }

    pub fn backend_ready(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.qdrant_ready && s.db_ready && s.embedders_ready)
    }

    pub fn backend_failed(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.qdrant_error.is_some())
    }

    pub fn navigate(&mut self, page: Page) {
        self.current_page = page;
        self.account_menu_open = false;
        self.load_page_data(page);
    }

    pub fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.theme_mode = self.theme_mode.toggle();
        self.theme_mode.palette().apply_to_ctx(ctx);
        if let Some(p) = &self.prefs_path {
            UiPrefs { theme: self.theme_mode }.save(p);
        }
    }

    pub fn load_page_data(&mut self, page: Page) {
        match page {
            Page::Dashboard => {
                self.dashboard_stats.loading = true;
                self.client.fetch_files(self.async_tx.clone());
                self.client.fetch_websites(self.async_tx.clone());
                self.client.fetch_servers(self.async_tx.clone());
            }
            Page::DataManagement => {
                self.data_mgmt.loading = true;
                self.data_mgmt.error = None;
                self.client.fetch_files(self.async_tx.clone());
                self.client.fetch_websites(self.async_tx.clone());
            }
            Page::FetchContext => {
                let key = if self.fetch_ctx.collection == "codebase" {
                    "repo_name"
                } else {
                    "group"
                };
                self.client.fetch_metadata(
                    self.fetch_ctx.collection.clone(),
                    key.to_string(),
                    self.async_tx.clone(),
                );
            }
            Page::McpCreate => {
                self.client.fetch_servers(self.async_tx.clone());
                self.client.fetch_metadata("codebase".into(), "repo_name".into(), self.async_tx.clone());
                self.client.fetch_metadata("general".into(), "group".into(), self.async_tx.clone());
                self.client.fetch_websites(self.async_tx.clone());
            }
            Page::McpManage | Page::McpConnect => {
                self.mcp.loading = true;
                self.mcp.error = None;
                self.client.fetch_servers(self.async_tx.clone());
            }
            Page::UploadFiles => {
                self.client.fetch_metadata("codebase".into(), "repo_name".into(), self.async_tx.clone());
                self.client.fetch_metadata("general".into(), "group".into(), self.async_tx.clone());
            }
            Page::Settings => {}
        }
    }

    pub fn open_graph_viewer(&mut self, ctx: &egui::Context, repo: Option<String>, node_id: Option<String>) {
        self.graph_error = None;
        if self.graph_window.open {
            if let Some(tx) = &self.graph_window.cmd_tx {
                let _ = tx.send(ViewerCommand::Focus { repo, node_id });
                ctx.send_viewport_cmd_to(
                    egui::ViewportId::from_hash_of("code_graph_window"),
                    egui::ViewportCommand::Focus,
                );
                return;
            }
        }
        let Some(graph_svc) = self.client.graph_service() else {
            self.graph_error = Some("Database not ready for Code Graph viewer.".to_string());
            return;
        };
        let Some(rt) = self.client.tokio_runtime() else {
            self.graph_error = Some("Async runtime unavailable.".to_string());
            return;
        };
        let qdrant = self
            .client
            .qdrant_client()
            .map(crate::services::qdrant_service::QdrantService::new);
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            ctx_clone.request_repaint_of(egui::ViewportId::from_hash_of("code_graph_window"));
        });
        let bridge = DataBridge::spawn(rt, graph_svc, qdrant, wake);
        let viewer = GraphViewerApp::new(bridge, Some(cmd_rx), repo, node_id, false);
        self.graph_window.app = Some(Arc::new(Mutex::new(viewer)));
        self.graph_window.cmd_tx = Some(cmd_tx);
        self.graph_window.open = true;
    }

    pub fn drain_events(&mut self) {
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                AppEvent::BackendStatus(s) => {
                    self.status = Some(s);
                    if !self.initial_data_loaded && (self.backend_ready() || self.backend_failed()) {
                        self.initial_data_loaded = true;
                        self.load_page_data(self.current_page);
                    }
                }
                AppEvent::JobQueued(j) => {
                    if let Some(existing) = self.active_jobs.iter_mut().find(|x| x.job_id == j.job_id) {
                        if existing.status != "RUNNING" {
                            existing.status = j.status;
                        }
                    } else {
                        self.active_jobs.push(TrackedJob {
                            job_id: j.job_id,
                            status: j.status,
                            percent: j.percentage,
                            file_name: j.file_name.unwrap_or_else(|| "Untitled".to_string()),
                            message: j.message,
                            queue_position: None,
                            total_in_queue: None,
                            cancel_requested: false,
                            cancel_error: None,
                        });
                    }
                }
                AppEvent::JobProgress(j) => {
                    if let Some(existing) = self.active_jobs.iter_mut().find(|x| x.job_id == j.job_id) {
                        existing.apply_progress(j.percentage, j.status, j.message);
                    } else {
                        self.active_jobs.push(TrackedJob {
                            job_id: j.job_id,
                            status: j.status,
                            percent: j.percentage,
                            file_name: j.file_name.unwrap_or_else(|| "Untitled".to_string()),
                            message: j.message,
                            queue_position: None,
                            total_in_queue: None,
                            cancel_requested: false,
                            cancel_error: None,
                        });
                    }
                }
                AppEvent::JobFinished(j) | AppEvent::JobFailed(j) | AppEvent::JobCancelled(j) => {
                    let prev = self
                        .active_jobs
                        .iter()
                        .position(|x| x.job_id == j.job_id)
                        .map(|idx| self.active_jobs.remove(idx));
                    let status_str = match j.status.as_str() {
                        "FAILED" => "FAILED",
                        "CANCELLED" => "CANCELLED",
                        _ => "COMPLETED",
                    }
                    .to_string();
                    if !self.completed_jobs.iter().any(|x| x.job_id == j.job_id) {
                        self.completed_jobs.push(TrackedJob {
                            job_id: j.job_id,
                            status: status_str,
                            percent: 100,
                            file_name: j
                                .file_name
                                .or_else(|| prev.map(|p| p.file_name))
                                .unwrap_or_else(|| "Untitled".to_string()),
                            message: j.message,
                            queue_position: None,
                            total_in_queue: None,
                            cancel_requested: false,
                            cancel_error: None,
                        });
                    }
                }
                AppEvent::CrawlProgress(cp) => {
                    self.upload.crawl_found_count = cp.found_count;
                    if cp.phase == "done" {
                        self.upload.crawl_current_url = None;
                    } else if !cp.url.is_empty() {
                        self.upload.crawl_current_url = Some(cp.url);
                    }
                }
            }
        }

        while let Ok(res) = self.async_rx.try_recv() {
            match res {
                AsyncResult::Files(Ok(files)) => {
                    self.dashboard_stats.repos = files.repos.len();
                    self.dashboard_stats.documents = files.documents.len() + self.data_mgmt.websites.len();
                    self.dashboard_stats.loading = false;
                    self.data_mgmt.files = Some(files);
                    self.data_mgmt.loading = false;
                }
                AsyncResult::Files(Err(err)) => {
                    self.dashboard_stats.loading = false;
                    self.data_mgmt.loading = false;
                    self.data_mgmt.error = Some(format!("Failed to load files: {err}"));
                }
                AsyncResult::Websites(Ok(sites)) => {
                    let mut groups = BTreeSet::new();
                    for w in &sites {
                        if !w.group.is_empty() {
                            groups.insert(w.group.clone());
                        }
                    }
                    self.mcp.website_options = groups.into_iter().collect();
                    let docs_len = self.data_mgmt.files.as_ref().map(|f| f.documents.len()).unwrap_or(0);
                    self.dashboard_stats.documents = docs_len + sites.len();
                    self.data_mgmt.websites = sites;
                }
                AsyncResult::Websites(Err(err)) => {
                    self.data_mgmt.error = Some(format!("Failed to load websites: {err}"));
                }
                AsyncResult::Servers(Ok(servers)) => {
                    let tool_count: usize = servers
                        .iter()
                        .map(|s| s.tools.as_deref().map(|t| t.len()).unwrap_or(0))
                        .sum();
                    self.dashboard_stats.servers = servers.len();
                    self.dashboard_stats.tools = tool_count;
                    if servers.len() == 1 {
                        let only_id = servers[0].id.clone();
                        self.mcp.expanded_server_id = Some(only_id.clone());
                        if self.current_page == Page::McpConnect
                            && !self.mcp.connection_info.contains_key(&only_id)
                        {
                            self.client.fetch_connection_info(only_id, self.async_tx.clone());
                        }
                    }
                    if !servers.is_empty() && self.mcp.create_server_mode_id.is_none() {
                        self.mcp.create_server_mode_id = Some(servers[0].id.clone());
                        self.mcp.create_new_server = false;
                    }
                    self.mcp.servers = servers;
                    self.mcp.loading = false;
                }
                AsyncResult::Servers(Err(err)) => {
                    self.mcp.loading = false;
                    self.mcp.error = Some(err);
                }
                AsyncResult::ServerDetail(Ok(server)) => {
                    if let Some(slot) = self.mcp.servers.iter_mut().find(|s| s.id == server.id) {
                        *slot = server;
                    }
                }
                AsyncResult::ServerDetail(Err(_)) => {}
                AsyncResult::Metadata { key, result: Ok(vals) } => {
                    if key == "codebase:repo_name" {
                        self.upload.repo_options = vals.clone();
                        self.mcp.repo_options = vals.clone();
                        if self.fetch_ctx.collection == "codebase" {
                            self.fetch_ctx.filter_options = vals;
                        }
                    } else if key == "general:group" {
                        let mut list = vals.clone();
                        if !list.iter().any(|x| x == "default") {
                            list.insert(0, "default".to_string());
                        }
                        self.upload.group_options = list.clone();
                        self.mcp.group_options = list.clone();
                        if self.fetch_ctx.collection == "general" {
                            self.fetch_ctx.filter_options = list;
                        }
                    }
                }
                AsyncResult::Metadata { .. } => {}
                AsyncResult::Upload { result: Ok(resp), .. } => {
                    self.upload.uploading = false;
                    let queued_names: BTreeSet<&str> = resp.jobs.iter().map(|j| j.filename.as_str()).collect();
                    let err_msg = resp.errors.join("; ");
                    let mut all_ok = !self.upload.files.is_empty();
                    for f in &mut self.upload.files {
                        if queued_names.contains(f.name.as_str()) {
                            f.uploaded = true;
                            f.upload_error = None;
                        } else if !resp.errors.is_empty() {
                            f.upload_error = Some(err_msg.clone());
                            all_ok = false;
                        }
                    }
                    self.upload.upload_success = all_ok && resp.errors.is_empty();
                    for j in resp.jobs {
                        if !self.active_jobs.iter().any(|x| x.job_id == j.job_id) {
                            self.active_jobs.push(TrackedJob {
                                job_id: j.job_id,
                                status: "PENDING".to_string(),
                                percent: 0,
                                file_name: j.filename,
                                message: Some("Queued".to_string()),
                                queue_position: None,
                                total_in_queue: None,
                                cancel_requested: false,
                                cancel_error: None,
                            });
                        }
                    }
                }
                AsyncResult::Upload { result: Err(err), .. } => {
                    self.upload.uploading = false;
                    self.upload.upload_success = false;
                    for f in &mut self.upload.files {
                        f.upload_error = Some(err.clone());
                    }
                }
                AsyncResult::CancelJob { job_id, result } => {
                    if let Some(job) = self.active_jobs.iter_mut().find(|j| j.job_id == job_id) {
                        if let Err(err) = result {
                            job.cancel_requested = false;
                            job.cancel_error = Some(err);
                        }
                    }
                }
                AsyncResult::DeleteDone(Ok(())) => {
                    self.client.fetch_files(self.async_tx.clone());
                    self.client.fetch_websites(self.async_tx.clone());
                    self.client.fetch_servers(self.async_tx.clone());
                }
                AsyncResult::DeleteDone(Err(err)) => {
                    self.data_mgmt.error = Some(format!("Delete failed: {err}"));
                    self.mcp.error = Some(err);
                }
                AsyncResult::RagQuery(Ok(resp)) => {
                    self.fetch_ctx.loading = false;
                    self.fetch_ctx.response = Some(resp);
                    self.fetch_ctx.error = None;
                }
                AsyncResult::RagQuery(Err(err)) => {
                    self.fetch_ctx.loading = false;
                    self.fetch_ctx.error = Some(err);
                }
                AsyncResult::Crawl(Ok(resp)) => {
                    self.upload.website_crawling = false;
                    self.upload.website_selected = resp.urls.iter().cloned().collect();
                    self.upload.website_urls = resp.urls;
                    self.upload.website_crawl_error = false;
                    if self.upload.step == 2 {
                        self.upload.step = 3;
                    }
                }
                AsyncResult::Crawl(Err(err)) => {
                    self.upload.website_crawling = false;
                    if !err.contains("cancelled") {
                        self.upload.website_crawl_error = true;
                    }
                }
                AsyncResult::EmbedWebsite(Ok(resp)) => {
                    self.upload.website_embed_job_id = Some(resp.job_id.clone());
                    self.upload.website_embed_error = None;
                    if !self.active_jobs.iter().any(|j| j.job_id == resp.job_id) {
                        self.active_jobs.push(TrackedJob {
                            job_id: resp.job_id,
                            status: "PENDING".to_string(),
                            percent: 0,
                            file_name: self.upload.website_urls.first().cloned().unwrap_or_else(|| "website".to_string()),
                            message: Some("Queued".to_string()),
                            queue_position: None,
                            total_in_queue: None,
                            cancel_requested: false,
                            cancel_error: None,
                        });
                    }
                }
                AsyncResult::EmbedWebsite(Err(err)) => {
                    self.upload.website_embed_error = Some(err);
                }
                AsyncResult::ConnectionInfo { server_id, result: Ok(info) } => {
                    self.mcp.connection_info.insert(server_id, info);
                }
                AsyncResult::ConnectionInfo { result: Err(err), .. } => {
                    self.mcp.error = Some(err);
                }
                AsyncResult::McpCreatedAndNav(Ok(())) => {
                    self.mcp.saving = false;
                    self.mcp.create_step = 1;
                    self.mcp.tool_form = Default::default();
                    self.navigate(Page::McpManage);
                }
                AsyncResult::McpCreatedAndNav(Err(err)) => {
                    self.mcp.saving = false;
                    self.mcp.error = Some(err);
                }
                AsyncResult::McpSave(res) => {
                    self.mcp.saving = false;
                    if let Err(err) = res {
                        self.mcp.error = Some(err);
                    }
                }
                AsyncResult::McpMutated { server_id, result } => {
                    match result {
                        Ok(()) => {
                            self.mcp.manage_mode = McpManageMode::List;
                            self.mcp.editing_tool_id = None;
                            self.mcp.success = Some("Tool saved!".to_string());
                            self.client.fetch_server_detail(server_id, self.async_tx.clone());
                        }
                        Err(err) => {
                            self.mcp.error = Some(err);
                        }
                    }
                }
                AsyncResult::OpenGraphError(err) => {
                    self.graph_error = Some(err);
                }
            }
        }
    }

    pub fn render_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if !self.theme_applied {
            self.theme_mode.palette().apply_to_ctx(&ctx);
            self.theme_applied = true;
        }
        self.drain_events();

        if self.show_splash {
            let min_done = self.splash_started_at.elapsed() >= Duration::from_millis(3500);
            let timed_out = self.splash_started_at.elapsed() >= Duration::from_secs(10);
            if ((self.backend_ready() || self.backend_failed()) && min_done) || timed_out {
                self.show_splash = false;
            } else {
                egui::CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ui, |ui| splash::render_splash(ui, self.splash_started_at));
                return;
            }
        }

        let palette = self.theme_mode.palette();

        // Sidebar
        if let Some(shell_action) = render_sidebar(ui, &palette, self.current_page, self.graph_error.as_deref()) {
            self.handle_shell_action(&ctx, shell_action);
        }

        // Header
        if let Some(shell_action) = render_header(ui, &palette, self.status.as_ref(), &mut self.account_menu_open) {
            self.handle_shell_action(&ctx, shell_action);
        }

        // Conditional Backend Status Banner
        render_backend_banner(ui, &palette, self.status.as_ref());

        // Central scrollable content area
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(palette.background).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    match self.current_page {
                        Page::Dashboard => {
                            if let Some(target) = render_dashboard(ui, &palette, &self.dashboard_stats) {
                                self.navigate(target);
                            }
                        }
                        Page::Settings => {
                            render_settings(ui, &palette, self.status.as_ref());
                        }
                        Page::UploadFiles => {
                            let act = render_upload_files(
                                ui,
                                &palette,
                                &mut self.upload,
                                &self.active_jobs,
                                &self.completed_jobs,
                            );
                            self.handle_upload_action(act);
                        }
                        Page::DataManagement => {
                            if let DataMgmtAction::ConfirmDelete(target) =
                                render_data_management(ui, &palette, &mut self.data_mgmt)
                            {
                                self.handle_delete_target(target);
                            }
                        }
                        Page::FetchContext => {
                            match render_fetch_context(ui, &palette, &mut self.fetch_ctx) {
                                FetchContextAction::None => {}
                                FetchContextAction::CollectionChanged(col) => {
                                    let key = if col == "codebase" { "repo_name" } else { "group" };
                                    self.client.fetch_metadata(col, key.into(), self.async_tx.clone());
                                }
                                FetchContextAction::Submit => self.submit_rag_query(),
                                FetchContextAction::OpenInGraph { repo, node_id } => {
                                    self.open_graph_viewer(&ctx, repo, Some(node_id));
                                }
                            }
                        }
                        Page::McpCreate => {
                            if matches!(render_mcp_create(ui, &palette, &mut self.mcp), McpCreateAction::Save) {
                                self.mcp.saving = true;
                                let new_name = if self.mcp.create_new_server {
                                    Some(self.mcp.create_server_name.clone())
                                } else {
                                    None
                                };
                                let existing_id = if self.mcp.create_new_server {
                                    None
                                } else {
                                    self.mcp.create_server_mode_id.clone()
                                };
                                self.client.create_server_and_tool(
                                    new_name,
                                    existing_id,
                                    self.mcp.tool_form.to_payload(),
                                    self.async_tx.clone(),
                                );
                            }
                        }
                        Page::McpManage => {
                            match render_mcp_manage(ui, &palette, &mut self.mcp) {
                                McpManageAction::None => {}
                                McpManageAction::Navigate(p) => self.navigate(p),
                                McpManageAction::ToggleTool { server_id, tool_id, active } => {
                                    self.client.toggle_tool(server_id, tool_id, active, self.async_tx.clone());
                                }
                                McpManageAction::UpdateMaxChunks { server_id, tool_id, payload } => {
                                    self.client.update_tool(server_id, tool_id, payload, self.async_tx.clone());
                                }
                                McpManageAction::SaveTool { server_id, tool_id: Some(tid), payload } => {
                                    self.client.update_tool(server_id, tid, payload, self.async_tx.clone());
                                }
                                McpManageAction::SaveTool { server_id, tool_id: None, payload } => {
                                    self.client.create_tool(server_id, payload, self.async_tx.clone());
                                }
                                McpManageAction::DeleteTool { server_id, tool_id } => {
                                    self.client.delete_tool(server_id, tool_id, self.async_tx.clone());
                                }
                                McpManageAction::DeleteServer { server_id } => {
                                    self.client.delete_server(server_id, self.async_tx.clone());
                                }
                            }
                        }
                        Page::McpConnect => {
                            if let McpConnectAction::FetchConnectionInfo(sid) =
                                render_mcp_connect(ui, &palette, &mut self.mcp)
                            {
                                self.client.fetch_connection_info(sid, self.async_tx.clone());
                            }
                        }
                    }
                });
            });

        // Separate native OS window for the Code Graph viewer
        if self.graph_window.open {
            if let Some(app_arc) = self.graph_window.app.clone() {
                let close_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let close_inner = Arc::clone(&close_flag);
                ctx.show_viewport_deferred(
                    egui::ViewportId::from_hash_of("code_graph_window"),
                    egui::ViewportBuilder::default()
                        .with_title("MCP Nano - Code Graph")
                        .with_inner_size([1280.0, 820.0])
                        .with_min_inner_size([760.0, 520.0]),
                    move |ui, _class| {
                        let ctx = ui.ctx().clone();
                        if ctx.input(|i| i.viewport().close_requested()) {
                            close_inner.store(true, std::sync::atomic::Ordering::Relaxed);
                            return;
                        }
                        if let Ok(mut viewer) = app_arc.lock() {
                            viewer.render_ui(ui);
                        }
                    },
                );
                if close_flag.load(std::sync::atomic::Ordering::Relaxed) {
                    self.graph_window.open = false;
                    self.graph_window.app = None;
                    self.graph_window.cmd_tx = None;
                }
            }
        }
    }

    fn handle_shell_action(&mut self, ctx: &egui::Context, action: ShellAction) {
        match action {
            ShellAction::Navigate(p) => self.navigate(p),
            ShellAction::ToggleTheme => self.toggle_theme(ctx),
            ShellAction::OpenCodeGraph => self.open_graph_viewer(ctx, None, None),
        }
    }

    fn handle_upload_action(&mut self, action: UploadAction) {
        match action {
            UploadAction::None => {}
            UploadAction::SelectCollection(col) => {
                self.upload.collection = col;
                self.upload.code_mode = CodeUploadMode::None;
                self.upload.code_files_only = true;
                self.upload.filter_test_files = true;
                self.upload.step = 2;
            }
            UploadAction::BrowseFiles => {
                let zip_only = self.upload.collection == UploadCollection::Codebase
                    && self.upload.code_mode == CodeUploadMode::Zip;
                if let Some(paths) = self.client.pick_files(zip_only) {
                    self.upload.add_paths(paths);
                }
            }
            UploadAction::SubmitUpload => {
                let valid_paths: Vec<String> = self
                    .upload
                    .files
                    .iter()
                    .filter(|f| f.error.is_none())
                    .map(|f| f.path.to_string_lossy().to_string())
                    .collect();
                if valid_paths.is_empty() {
                    return;
                }
                self.upload.uploading = true;
                match self.upload.collection {
                    UploadCollection::Codebase if self.upload.code_mode == CodeUploadMode::Zip => {
                        let opts = EmbeddingOptions {
                            collection: Some("codebase".to_string()),
                            repo_name: None,
                            group: None,
                            filter_test_files: Some(self.upload.filter_test_files),
                            code_files_only: Some(self.upload.code_files_only),
                            metadata: None,
                        };
                        self.client.upload_repo_zip(valid_paths, opts, self.async_tx.clone());
                    }
                    UploadCollection::Codebase => {
                        let opts = EmbeddingOptions {
                            collection: Some("codebase".to_string()),
                            repo_name: Some(self.upload.repo_name.trim().to_string()),
                            group: None,
                            filter_test_files: None,
                            code_files_only: None,
                            metadata: None,
                        };
                        self.client.upload_code_files(valid_paths, opts, self.async_tx.clone());
                    }
                    _ => {
                        let group = if self.upload.group_name.trim().is_empty() {
                            "default".to_string()
                        } else {
                            self.upload.group_name.trim().to_string()
                        };
                        let opts = EmbeddingOptions {
                            collection: Some("general".to_string()),
                            repo_name: None,
                            group: Some(group),
                            filter_test_files: None,
                            code_files_only: None,
                            metadata: None,
                        };
                        self.client.upload_documents(valid_paths, opts, self.async_tx.clone());
                    }
                }
            }
            UploadAction::StartCrawl => {
                self.upload.website_crawling = true;
                self.upload.website_crawl_error = false;
                self.upload.crawl_found_count = 0;
                self.upload.crawl_current_url = Some(self.upload.website_url.clone());
                self.client.crawl_website(
                    self.upload.website_url.clone(),
                    self.upload.website_depth.max(0) as usize,
                    self.upload.website_same_domain,
                    self.upload.website_render_js,
                    self.async_tx.clone(),
                );
            }
            UploadAction::CancelCrawl => self.client.cancel_website_crawl(),
            UploadAction::EmbedWebsite => {
                let urls: Vec<String> = self.upload.website_selected.iter().cloned().collect();
                let group = url::Url::parse(&self.upload.website_url)
                    .ok()
                    .and_then(|u| u.host_str().map(|h| format!("{h}{}", u.path().trim_end_matches('/'))))
                    .unwrap_or_else(|| "website".to_string());
                self.client.embed_website(
                    urls,
                    group,
                    self.upload.website_render_js,
                    self.upload.website_chunk_size,
                    self.upload.website_chunk_overlap,
                    self.async_tx.clone(),
                );
            }
            UploadAction::StartAnother => {
                self.client.clear_website_cache();
                self.upload = UploadState::new();
            }
            UploadAction::CancelJob(job_id) => {
                if let Some(j) = self.active_jobs.iter_mut().find(|x| x.job_id == job_id) {
                    j.cancel_requested = true;
                    j.cancel_error = None;
                }
                self.client.cancel_job(job_id, self.async_tx.clone());
            }
        }
    }

    fn handle_delete_target(&mut self, target: DeleteModalTarget) {
        match target {
            DeleteModalTarget::Repo(name) => self.client.delete_repo(name, self.async_tx.clone()),
            DeleteModalTarget::Document { id, .. } => self.client.delete_document(id, self.async_tx.clone()),
            DeleteModalTarget::Website(url) => self.client.delete_website(url, self.async_tx.clone()),
            DeleteModalTarget::TypeConfirm { kind, key, .. } => match kind {
                TypeConfirmKind::Collection => self.client.clear_collection(key, self.async_tx.clone()),
                TypeConfirmKind::Group => self.client.delete_group(key, self.async_tx.clone()),
                TypeConfirmKind::WebsiteGroup => {
                    if key == "__all__" {
                        self.client.clear_websites(self.async_tx.clone());
                    } else {
                        self.client.delete_website_group(key, self.async_tx.clone());
                    }
                }
                TypeConfirmKind::McpServer => self.client.delete_server(key, self.async_tx.clone()),
            },
        }
    }

    fn submit_rag_query(&mut self) {
        let is_code = self.fetch_ctx.collection == "codebase";
        let symbol_mode = is_code && self.fetch_ctx.mode == RagSearchMode::Symbol;
        let filters: Vec<String> = self.fetch_ctx.selected_filters.iter().cloned().collect();
        let metadata_filter = if filters.is_empty() {
            None
        } else if is_code {
            Some(serde_json::json!({ "repo_name": filters }))
        } else {
            Some(serde_json::json!({ "group": filters }))
        };
        let relation = match self.fetch_ctx.relation.as_str() {
            "references" => crate::models::request::SymbolRelation::References,
            "callees" => crate::models::request::SymbolRelation::Callees,
            "members" => crate::models::request::SymbolRelation::Members,
            _ => crate::models::request::SymbolRelation::Definition,
        };
        let req = RagQueryRequest {
            collection: self.fetch_ctx.collection.clone(),
            query: self.fetch_ctx.query.clone(),
            limit: Some(self.fetch_ctx.limit),
            show_documents: Some(true),
            where_clause: metadata_filter,
            symbol: if symbol_mode {
                Some(self.fetch_ctx.symbol.trim().to_string())
            } else {
                None
            },
            relation: if symbol_mode { Some(relation) } else { None },
            expand: Some(self.fetch_ctx.expand && is_code && !symbol_mode),
        };
        self.fetch_ctx.loading = true;
        self.fetch_ctx.error = None;
        self.client.rag_query(req, self.async_tx.clone());
    }
}

impl eframe::App for McpNanoApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }

    fn on_exit(&mut self) {
        self.graph_window.open = false;
        self.graph_window.app = None;
        self.client.shutdown();
    }
}

pub fn run_native_app() -> i32 {
    let data_dir = match paths::data_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[mcp-nano] {e}");
            return 1;
        }
    };
    let runtime = match BackendRuntime::new(data_dir.clone()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[mcp-nano] {e}");
            return 1;
        }
    };
    runtime.start_all();
    let prefs_path = paths::ui_prefs_path(&data_dir);
    let client: Arc<dyn BackendClient> = Arc::new(RealBackendClient::new(Arc::clone(&runtime)));

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("mcp-nano")
            .with_inner_size([1100.0, 950.0])
            .with_min_inner_size([860.0, 620.0]),
        ..Default::default()
    };

    let wake_client = Arc::clone(&client);
    match eframe::run_native(
        "mcp-nano",
        native_options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            wake_client.set_wake(Arc::new(move || ctx.request_repaint()));
            Ok(Box::new(McpNanoApp::new(client, Some(prefs_path), true)))
        }),
    ) {
        Ok(()) => 0,
        Err(e) => {
            runtime.shutdown();
            eprintln!("[mcp-nano] eframe error: {e}");
            1
        }
    }
}
