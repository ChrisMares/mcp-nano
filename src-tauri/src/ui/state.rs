use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{mpsc, Arc};

use crate::models::entities::McpServer;
use crate::models::request::{EmbeddingOptions, RagQueryRequest, ToolPayload};
use crate::models::response::{
    BackendStatusResponse, ConnectionInfo, CrawlResponse, EmbedWebsiteResponse,
    RagResponse, UploadJobEntry, UploadResponse, UserFilesResponse,
};
use crate::models::WebsiteItem;
use crate::runtime::AppEvent;
use crate::services::graph::GraphService;
use crate::ui::widgets::dropzone::PendingUploadFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Dashboard,
    UploadFiles,
    DataManagement,
    FetchContext,
    McpCreate,
    McpManage,
    McpConnect,
    Settings,
}

#[derive(Debug, Clone)]
pub enum AsyncResult {
    Files(Result<UserFilesResponse, String>),
    Websites(Result<Vec<WebsiteItem>, String>),
    Servers(Result<Vec<McpServer>, String>),
    ServerDetail(Result<McpServer, String>),
    Metadata { key: String, result: Result<Vec<String>, String> },
    Upload { paths: Vec<String>, result: Result<UploadResponse, String> },
    CancelJob { job_id: String, result: Result<(), String> },
    DeleteDone(Result<(), String>),
    RagQuery(Result<RagResponse, String>),
    Crawl(Result<CrawlResponse, String>),
    EmbedWebsite(Result<EmbedWebsiteResponse, String>),
    ConnectionInfo { server_id: String, result: Result<ConnectionInfo, String> },
    McpSave(Result<(), String>),
    McpCreatedAndNav(Result<(), String>),
    McpMutated { server_id: String, result: Result<(), String> },
    OpenGraphError(String),
}

pub trait BackendClient: Send + Sync {
    fn status(&self) -> BackendStatusResponse;
    fn subscribe_events(&self) -> Option<tokio::sync::broadcast::Receiver<AppEvent>> { None }
    fn set_wake(&self, _cb: Arc<dyn Fn() + Send + Sync>) {}
    fn graph_service(&self) -> Option<GraphService> { None }
    fn qdrant_client(&self) -> Option<qdrant_client::Qdrant> { None }
    fn tokio_runtime(&self) -> Option<Arc<tokio::runtime::Runtime>> { None }
    fn shutdown(&self) {}

    fn fetch_files(&self, tx: mpsc::Sender<AsyncResult>);
    fn fetch_websites(&self, tx: mpsc::Sender<AsyncResult>);
    fn fetch_servers(&self, tx: mpsc::Sender<AsyncResult>);
    fn fetch_server_detail(&self, server_id: String, tx: mpsc::Sender<AsyncResult>);
    fn fetch_metadata(&self, collection: String, key: String, tx: mpsc::Sender<AsyncResult>);
    fn fetch_active_jobs(&self, tx: mpsc::Sender<AppEvent>);
    fn upload_repo_zip(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>);
    fn upload_documents(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>);
    fn upload_code_files(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>);
    fn cancel_job(&self, job_id: String, tx: mpsc::Sender<AsyncResult>);
    fn delete_repo(&self, repo_name: String, tx: mpsc::Sender<AsyncResult>);
    fn delete_document(&self, storage_object_id: String, tx: mpsc::Sender<AsyncResult>);
    fn delete_group(&self, group_name: String, tx: mpsc::Sender<AsyncResult>);
    fn clear_collection(&self, collection: String, tx: mpsc::Sender<AsyncResult>);
    fn delete_website(&self, url: String, tx: mpsc::Sender<AsyncResult>);
    fn delete_website_group(&self, group: String, tx: mpsc::Sender<AsyncResult>);
    fn clear_websites(&self, tx: mpsc::Sender<AsyncResult>);
    fn rag_query(&self, req: RagQueryRequest, tx: mpsc::Sender<AsyncResult>);
    fn crawl_website(&self, url: String, depth: usize, same_domain: bool, render_js: bool, tx: mpsc::Sender<AsyncResult>);
    fn cancel_website_crawl(&self);
    fn clear_website_cache(&self);
    fn embed_website(&self, urls: Vec<String>, group: String, render_js: bool, chunk_size: i64, chunk_overlap: i64, tx: mpsc::Sender<AsyncResult>);
    fn create_server_and_tool(&self, server_name: Option<String>, existing_server_id: Option<String>, tool: ToolPayload, tx: mpsc::Sender<AsyncResult>);
    fn create_tool(&self, server_id: String, tool: ToolPayload, tx: mpsc::Sender<AsyncResult>);
    fn update_tool(&self, server_id: String, tool_id: String, tool: ToolPayload, tx: mpsc::Sender<AsyncResult>);
    fn delete_tool(&self, server_id: String, tool_id: String, tx: mpsc::Sender<AsyncResult>);
    fn toggle_tool(&self, server_id: String, tool_id: String, active: bool, tx: mpsc::Sender<AsyncResult>);
    fn delete_server(&self, server_id: String, tx: mpsc::Sender<AsyncResult>);
    fn fetch_connection_info(&self, server_id: String, tx: mpsc::Sender<AsyncResult>);
    fn pick_files(&self, zip_only: bool) -> Option<Vec<PathBuf>> {
        let mut dialog = rfd::FileDialog::new();
        if zip_only {
            dialog = dialog.add_filter("ZIP archives", &["zip"]);
        }
        dialog.pick_files()
    }
}

pub struct RealBackendClient {
    runtime: Arc<crate::runtime::BackendRuntime>,
}

impl RealBackendClient {
    pub fn new(runtime: Arc<crate::runtime::BackendRuntime>) -> Self {
        Self { runtime }
    }
}

impl BackendClient for RealBackendClient {
    fn status(&self) -> BackendStatusResponse {
        self.runtime.get_backend_status()
    }

    fn subscribe_events(&self) -> Option<tokio::sync::broadcast::Receiver<AppEvent>> {
        Some(self.runtime.subscribe())
    }

    fn set_wake(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.runtime.set_wake_callback(cb);
    }

    fn graph_service(&self) -> Option<GraphService> {
        self.runtime.graph_service()
    }

    fn qdrant_client(&self) -> Option<qdrant_client::Qdrant> {
        self.runtime.qdrant_client()
    }

    fn tokio_runtime(&self) -> Option<Arc<tokio::runtime::Runtime>> {
        Some(Arc::clone(&self.runtime.tokio_rt))
    }

    fn shutdown(&self) {
        self.runtime.shutdown();
    }

    fn fetch_files(&self, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::Files(rt.get_files().await));
        });
    }

    fn fetch_websites(&self, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.get_websites().await.map(|r| r.websites);
            let _ = tx.send(AsyncResult::Websites(res));
        });
    }

    fn fetch_servers(&self, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.get_mcp_servers().await.map(|r| r.servers);
            let _ = tx.send(AsyncResult::Servers(res));
        });
    }

    fn fetch_server_detail(&self, server_id: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.get_mcp_server(&server_id).await.map(|r| r.server);
            let _ = tx.send(AsyncResult::ServerDetail(res));
        });
    }

    fn fetch_metadata(&self, collection: String, key: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.get_metadata_values(&collection, &key).await.map(|r| r.values);
            let _ = tx.send(AsyncResult::Metadata { key: format!("{collection}:{key}"), result: res });
        });
    }

    fn fetch_active_jobs(&self, tx: mpsc::Sender<AppEvent>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            if let Ok(res) = rt.get_active_jobs().await {
                for j in res.jobs {
                    let ev = crate::worker::progress::JobProgressEvent::new(
                        j.job_id,
                        j.progress_percentage as i32,
                        j.status,
                        j.file_name,
                        None,
                    );
                    let _ = tx.send(AppEvent::JobQueued(ev));
                }
            }
        });
    }

    fn upload_repo_zip(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let result = rt.upload_repo_zip(&paths, &opts).await;
            let _ = tx.send(AsyncResult::Upload { paths, result });
        });
    }

    fn upload_documents(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let result = rt.upload_documents(&paths, &opts).await;
            let _ = tx.send(AsyncResult::Upload { paths, result });
        });
    }

    fn upload_code_files(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let result = rt.upload_code_files(&paths, &opts).await;
            let _ = tx.send(AsyncResult::Upload { paths, result });
        });
    }

    fn cancel_job(&self, job_id: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let result = rt.cancel_job(&job_id).await;
            let _ = tx.send(AsyncResult::CancelJob { job_id, result });
        });
    }

    fn delete_repo(&self, repo_name: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.delete_repo(&repo_name).await.map(|_| ())));
        });
    }

    fn delete_document(&self, storage_object_id: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.delete_document(&storage_object_id).await.map(|_| ())));
        });
    }

    fn delete_group(&self, group_name: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.delete_group(&group_name).await.map(|_| ())));
        });
    }

    fn clear_collection(&self, collection: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.clear_user_collection(&collection).await.map(|_| ())));
        });
    }

    fn delete_website(&self, url: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.delete_website(&url).await.map(|_| ())));
        });
    }

    fn delete_website_group(&self, group: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.delete_website_group(&group).await.map(|_| ())));
        });
    }

    fn clear_websites(&self, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::DeleteDone(rt.clear_websites().await.map(|_| ())));
        });
    }

    fn rag_query(&self, req: RagQueryRequest, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::RagQuery(rt.rag_query(req).await));
        });
    }

    fn crawl_website(&self, url: String, depth: usize, same_domain: bool, render_js: bool, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::Crawl(rt.crawl_website(url, depth, same_domain, render_js).await));
        });
    }

    fn cancel_website_crawl(&self) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            rt.cancel_website_crawl().await;
        });
    }

    fn clear_website_cache(&self) {
        self.runtime.clear_website_cache();
    }

    fn embed_website(&self, urls: Vec<String>, group: String, render_js: bool, chunk_size: i64, chunk_overlap: i64, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let _ = tx.send(AsyncResult::EmbedWebsite(
                rt.embed_website(urls, group, render_js, chunk_size, chunk_overlap).await,
            ));
        });
    }

    fn create_server_and_tool(&self, server_name: Option<String>, existing_server_id: Option<String>, tool: ToolPayload, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = async {
                let server_id = if let Some(name) = server_name {
                    rt.create_mcp_server(name, None).await?.server.id
                } else {
                    existing_server_id.ok_or_else(|| "No server selected".to_string())?
                };
                rt.create_mcp_tool(&server_id, tool).await?;
                Ok::<(), String>(())
            }.await;
            let _ = tx.send(AsyncResult::McpCreatedAndNav(res));
        });
    }

    fn create_tool(&self, server_id: String, tool: ToolPayload, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.create_mcp_tool(&server_id, tool).await.map(|_| ());
            let _ = tx.send(AsyncResult::McpMutated { server_id, result: res });
        });
    }

    fn update_tool(&self, server_id: String, tool_id: String, tool: ToolPayload, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.update_mcp_tool(&server_id, &tool_id, tool).await.map(|_| ());
            let _ = tx.send(AsyncResult::McpMutated { server_id, result: res });
        });
    }

    fn delete_tool(&self, server_id: String, tool_id: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.delete_mcp_tool(&server_id, &tool_id).await.map(|_| ());
            let _ = tx.send(AsyncResult::McpMutated { server_id, result: res });
        });
    }

    fn toggle_tool(&self, server_id: String, tool_id: String, active: bool, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.toggle_mcp_tool(&server_id, &tool_id, active).await.map(|_| ());
            let _ = tx.send(AsyncResult::McpMutated { server_id, result: res });
        });
    }

    fn delete_server(&self, server_id: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let res = rt.delete_mcp_server(&server_id).await.map(|_| ());
            let _ = tx.send(AsyncResult::DeleteDone(res));
        });
    }

    fn fetch_connection_info(&self, server_id: String, tx: mpsc::Sender<AsyncResult>) {
        let rt = Arc::clone(&self.runtime);
        self.runtime.tokio_rt.spawn(async move {
            let result = rt.get_mcp_connection_info(&server_id).await;
            let _ = tx.send(AsyncResult::ConnectionInfo { server_id, result });
        });
    }
}

#[derive(Debug, Clone)]
pub struct TrackedJob {
    pub job_id: String,
    pub status: String,
    pub percent: i32,
    pub file_name: String,
    pub message: Option<String>,
    pub queue_position: Option<usize>,
    pub total_in_queue: Option<usize>,
    pub cancel_requested: bool,
    pub cancel_error: Option<String>,
}

impl TrackedJob {
    pub fn apply_progress(&mut self, incoming_pct: i32, status: String, msg: Option<String>) {
        // Monotonic progress bar guard: stale events cannot rewind progress.
        if incoming_pct > self.percent {
            self.percent = incoming_pct.clamp(0, 100);
        }
        self.status = status;
        if msg.is_some() {
            self.message = msg;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UploadCollection {
    #[default]
    None,
    Codebase,
    General,
    Website,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodeUploadMode {
    #[default]
    None,
    Zip,
    Individual,
}

#[derive(Default)]
pub struct UploadState {
    pub step: usize,
    pub collection: UploadCollection,
    pub code_mode: CodeUploadMode,
    pub repo_name: String,
    pub repo_create_new: bool,
    pub repo_options: Vec<String>,
    pub group_name: String,
    pub group_create_new: bool,
    pub group_options: Vec<String>,
    pub code_files_only: bool,
    pub filter_test_files: bool,
    pub website_url: String,
    pub website_depth: i64,
    pub website_same_domain: bool,
    pub website_render_js: bool,
    pub website_chunk_size: i64,
    pub website_chunk_overlap: i64,
    pub website_crawling: bool,
    pub crawl_current_url: Option<String>,
    pub crawl_found_count: usize,
    pub website_urls: Vec<String>,
    pub website_selected: BTreeSet<String>,
    pub website_crawl_error: bool,
    pub website_embed_error: Option<String>,
    pub website_embed_job_id: Option<String>,
    pub files: Vec<PendingUploadFile>,
    pub mix_warning: String,
    pub uploading: bool,
    pub upload_success: bool,
    pub cancel_modal_job_id: Option<String>,
}

impl UploadState {
    pub fn new() -> Self {
        Self {
            step: 1,
            code_files_only: true,
            filter_test_files: true,
            website_depth: 1,
            website_same_domain: true,
            website_chunk_size: 448,
            website_chunk_overlap: 50,
            ..Default::default()
        }
    }

    pub fn add_paths(&mut self, paths: Vec<PathBuf>) {
        let accepts_zip = self.collection == UploadCollection::Codebase && self.code_mode == CodeUploadMode::Zip;
        const MAX_FILES: usize = 10;
        let existing: BTreeSet<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
        let mut available = MAX_FILES.saturating_sub(self.files.len());
        for p in paths {
            if available == 0 || existing.contains(&p) || self.files.iter().any(|f| f.path == p) {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let is_zip = name.to_lowercase().ends_with(".zip");
            let error = if accepts_zip && !is_zip {
                Some("Only .zip files are accepted".to_string())
            } else {
                None
            };
            self.files.push(PendingUploadFile {
                name,
                path: p,
                error,
                uploaded: false,
                upload_error: None,
            });
            available -= 1;
        }
        self.enforce_no_mix();
        self.upload_success = false;
    }

    pub fn enforce_no_mix(&mut self) {
        if self.files.is_empty() {
            self.mix_warning.clear();
            return;
        }
        let has_zip = self.files.iter().any(|f| f.name.to_lowercase().ends_with(".zip"));
        let has_non_zip = self.files.iter().any(|f| !f.name.to_lowercase().ends_with(".zip"));
        if has_zip && has_non_zip {
            let first_is_zip = self.files[0].name.to_lowercase().ends_with(".zip");
            self.files.retain(|f| f.name.to_lowercase().ends_with(".zip") == first_is_zip);
            self.mix_warning = "Cannot mix .zip and non-.zip files in the same upload. Conflicting files were removed.".to_string();
        } else {
            self.mix_warning.clear();
        }
    }

    pub fn track_upload_entries(&mut self, _jobs: &[UploadJobEntry]) {}
}

#[derive(Debug, Clone)]
pub enum DeleteModalTarget {
    Repo(String),
    Document { id: String, name: String },
    Website(String),
    TypeConfirm {
        kind: TypeConfirmKind,
        key: String,
        title: String,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeConfirmKind {
    Collection,
    Group,
    WebsiteGroup,
    McpServer,
}

#[derive(Default)]
pub struct DataMgmtState {
    pub loading: bool,
    pub error: Option<String>,
    pub files: Option<UserFilesResponse>,
    pub websites: Vec<WebsiteItem>,
    pub expanded_groups: BTreeSet<String>,
    pub delete_modal: Option<DeleteModalTarget>,
    pub confirm_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RagSearchMode {
    #[default]
    Semantic,
    Symbol,
}

pub struct FetchContextState {
    pub collection: String,
    pub mode: RagSearchMode,
    pub symbol: String,
    pub relation: String,
    pub query: String,
    pub limit: i64,
    pub expand: bool,
    pub selected_filters: BTreeSet<String>,
    pub filter_options: Vec<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub response: Option<RagResponse>,
    pub json_expanded_all: bool,
    pub copied_until: Option<std::time::Instant>,
}

impl Default for FetchContextState {
    fn default() -> Self {
        Self {
            collection: "codebase".to_string(),
            mode: RagSearchMode::Semantic,
            symbol: String::new(),
            relation: "definition".to_string(),
            query: String::new(),
            limit: 10,
            expand: false,
            selected_filters: BTreeSet::new(),
            filter_options: Vec::new(),
            loading: false,
            error: None,
            response: None,
            json_expanded_all: false,
            copied_until: None,
        }
    }
}

pub struct ToolFormState {
    pub name: String,
    pub description: String,
    pub max_chunks: i64,
    pub selected_repos: BTreeSet<String>,
    pub selected_groups: BTreeSet<String>,
    pub selected_websites: BTreeSet<String>,
}

impl Default for ToolFormState {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            max_chunks: 10,
            selected_repos: BTreeSet::new(),
            selected_groups: BTreeSet::new(),
            selected_websites: BTreeSet::new(),
        }
    }
}

impl ToolFormState {
    pub fn to_payload(&self) -> ToolPayload {
        let mut code_scopes = Vec::new();
        if !self.selected_repos.is_empty() {
            code_scopes.push(crate::models::request::ScopePayload {
                collection: "codebase".to_string(),
                repo_names: Some(self.selected_repos.iter().cloned().collect()),
                group_ids: None,
            });
        }
        let mut doc_scopes = Vec::new();
        let mut group_ids: Vec<String> = self.selected_groups.iter().cloned().collect();
        group_ids.extend(self.selected_websites.iter().cloned());
        if !group_ids.is_empty() {
            doc_scopes.push(crate::models::request::ScopePayload {
                collection: "general".to_string(),
                repo_names: None,
                group_ids: Some(group_ids),
            });
        }
        ToolPayload {
            name: self.name.trim().to_string(),
            description: if self.description.trim().is_empty() {
                None
            } else {
                Some(self.description.trim().to_string())
            },
            code_search_scopes: code_scopes,
            document_search_scopes: doc_scopes,
            max_chunk_limit: Some(self.max_chunks as i32),
        }
    }

    pub fn has_scope(&self) -> bool {
        !self.selected_repos.is_empty()
            || !self.selected_groups.is_empty()
            || !self.selected_websites.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpManageMode {
    #[default]
    List,
    Add,
    Edit,
}

pub struct McpState {
    pub servers: Vec<McpServer>,
    pub loading: bool,
    pub error: Option<String>,
    pub success: Option<String>,
    pub expanded_server_id: Option<String>,
    pub manage_mode: McpManageMode,
    pub editing_tool_id: Option<String>,
    pub delete_tool_pending: Option<(String, String)>,
    pub delete_server_pending: Option<(String, String)>,
    pub confirm_text: String,
    pub connection_info: HashMap<String, ConnectionInfo>,
    pub copied_field: Option<(String, std::time::Instant)>,
    // McpCreate wizard
    pub create_step: usize,
    pub create_new_server: bool,
    pub create_server_mode_id: Option<String>,
    pub create_server_name: String,
    pub create_server_error: Option<String>,
    pub tool_form: ToolFormState,
    pub repo_options: Vec<String>,
    pub group_options: Vec<String>,
    pub website_options: Vec<String>,
    pub saving: bool,
}

impl Default for McpState {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            loading: false,
            error: None,
            success: None,
            expanded_server_id: None,
            manage_mode: McpManageMode::List,
            editing_tool_id: None,
            delete_tool_pending: None,
            delete_server_pending: None,
            confirm_text: String::new(),
            connection_info: HashMap::new(),
            copied_field: None,
            create_step: 1,
            create_new_server: true,
            create_server_mode_id: None,
            create_server_name: String::new(),
            create_server_error: None,
            tool_form: ToolFormState::default(),
            repo_options: Vec::new(),
            group_options: Vec::new(),
            website_options: Vec::new(),
            saving: false,
        }
    }
}

pub fn validate_server_name(name: &str, existing: &[McpServer]) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Some("Server name is required".to_string());
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Some("Only letters, numbers, and underscores allowed".to_string());
    }
    if existing.iter().any(|s| s.name.eq_ignore_ascii_case(trimmed)) {
        return Some("Server name already exists".to_string());
    }
    None
}
