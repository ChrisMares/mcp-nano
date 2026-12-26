use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

use eframe::egui;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;

use crate::models::entities::{McpServer, ToolCodeSearchScope, ToolDefinition};
use crate::models::request::{EmbeddingOptions, RagQueryRequest, ToolPayload};
use crate::models::response::{
    BackendStatusResponse, ConnectionInfo, CrawlResponse, EmbedWebsiteResponse, FileMetadataDto,
    ModelStatusResponse, RagResponse, UploadJobEntry, UploadResponse, UserFilesResponse,
};
use crate::models::{RagResult, RepoItem, WebsiteItem};
use crate::runtime::AppEvent;
use crate::ui::state::{AsyncResult, BackendClient, Page, TrackedJob};
use crate::ui::theme::{ThemeMode, HEADER_HEIGHT, SIDEBAR_WIDTH};
use crate::ui::McpNanoApp;

#[derive(Default)]
struct MockBackendState {
    status: BackendStatusResponse,
    files: UserFilesResponse,
    websites: Vec<WebsiteItem>,
    servers: Vec<McpServer>,
    cancelled_jobs: Vec<String>,
    uploaded_zips: Vec<(Vec<String>, EmbeddingOptions)>,
    deleted_repos: Vec<String>,
    deleted_servers: Vec<String>,
    last_rag: Option<RagQueryRequest>,
}

struct MockBackendClient {
    state: Arc<Mutex<MockBackendState>>,
}

impl MockBackendClient {
    fn populated() -> Self {
        Self {
            state: Arc::new(Mutex::new(MockBackendState {
                status: BackendStatusResponse {
                    qdrant_ready: true,
                    db_ready: true,
                    embedders_ready: true,
                    worker_ready: true,
                    embedding_device: Some("CUDA (GPU)".into()),
                    model_statuses: vec![
                        ModelStatusResponse {
                            role: "Dense".into(),
                            model: "snowflake-arctic-embed-xs".into(),
                            device: "CUDA (GPU)".into(),
                            cpu_reason: None,
                        },
                        ModelStatusResponse {
                            role: "Reranker".into(),
                            model: "ms-marco-MiniLM-L6-v2".into(),
                            device: "CPU".into(),
                            cpu_reason: Some("VRAM limit".into()),
                        },
                    ],
                    qdrant_storage_path: Some("/home/user/.local/share/mcp-nano/qdrant".into()),
                    sqlite_path: Some("/home/user/.local/share/mcp-nano/app.db".into()),
                    logs_path: Some("/home/user/.local/share/mcp-nano/logs".into()),
                    logs_size_bytes: Some(24576),
                    ..Default::default()
                },
                files: UserFilesResponse {
                    repos: vec![
                        RepoItem {
                            repo_name: "alpha-service".into(),
                            created_at: Some("2026-10-15T12:00:00Z".into()),
                            storage_object_id: Some("repo-1".into()),
                        },
                        RepoItem {
                            repo_name: "beta-web".into(),
                            created_at: Some("2026-11-02T09:30:00Z".into()),
                            storage_object_id: Some("repo-2".into()),
                        },
                    ],
                    documents: vec![
                        FileMetadataDto {
                            filename: "11111111-2222-3333-4444-555555555555_architecture.pdf".into(),
                            group: "default".into(),
                            file_type: Some("pdf".into()),
                            size_bytes: Some(1_048_576),
                            created_at: Some("2026-10-20T10:00:00Z".into()),
                            storage_object_id: Some("doc-1".into()),
                        },
                        FileMetadataDto {
                            filename: "roadmap.md".into(),
                            group: "product".into(),
                            file_type: Some("md".into()),
                            size_bytes: Some(8192),
                            created_at: Some("2026-11-10T15:00:00Z".into()),
                            storage_object_id: Some("doc-2".into()),
                        },
                    ],
                },
                websites: vec![WebsiteItem {
                    url: "https://docs.example.com/guide/intro".into(),
                    group: "docs.example.com".into(),
                    chunk_count: 14,
                    embedded_at: "2026-11-20T08:00:00Z".into(),
                }],
                servers: vec![McpServer {
                    id: "srv-1".into(),
                    name: "my_code_server".into(),
                    description: Some("Local workspace search".into()),
                    active: true,
                    created_at: None,
                    updated_at: None,
                    tools: Some(vec![ToolDefinition {
                        id: "tool-1".into(),
                        mcp_server_id: "srv-1".into(),
                        name: "search_alpha".into(),
                        description: Some("Search alpha-service codebase".into()),
                        active: true,
                        max_chunk_limit: Some(10),
                        code_search_scopes: vec![ToolCodeSearchScope {
                            id: "sc-1".into(),
                            tool_definition_id: "tool-1".into(),
                            collection: "codebase".into(),
                            repo_names: vec!["alpha-service".into()],
                        }],
                        ..Default::default()
                    }]),
                }],
                ..Default::default()
            })),
        }
    }
}

impl BackendClient for MockBackendClient {
    fn status(&self) -> BackendStatusResponse {
        self.state.lock().unwrap().status.clone()
    }
    fn fetch_files(&self, tx: mpsc::Sender<AsyncResult>) {
        let files = self.state.lock().unwrap().files.clone();
        let _ = tx.send(AsyncResult::Files(Ok(files)));
    }
    fn fetch_websites(&self, tx: mpsc::Sender<AsyncResult>) {
        let sites = self.state.lock().unwrap().websites.clone();
        let _ = tx.send(AsyncResult::Websites(Ok(sites)));
    }
    fn fetch_servers(&self, tx: mpsc::Sender<AsyncResult>) {
        let srvs = self.state.lock().unwrap().servers.clone();
        let _ = tx.send(AsyncResult::Servers(Ok(srvs)));
    }
    fn fetch_server_detail(&self, server_id: String, tx: mpsc::Sender<AsyncResult>) {
        if let Some(s) = self.state.lock().unwrap().servers.iter().find(|s| s.id == server_id).cloned() {
            let _ = tx.send(AsyncResult::ServerDetail(Ok(s)));
        }
    }
    fn fetch_metadata(&self, collection: String, key: String, tx: mpsc::Sender<AsyncResult>) {
        let vals = if collection == "codebase" {
            vec!["alpha-service".into(), "beta-web".into()]
        } else {
            vec!["default".into(), "product".into()]
        };
        let _ = tx.send(AsyncResult::Metadata { key: format!("{collection}:{key}"), result: Ok(vals) });
    }
    fn fetch_active_jobs(&self, _tx: mpsc::Sender<AppEvent>) {}
    fn upload_repo_zip(&self, paths: Vec<String>, opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>) {
        self.state.lock().unwrap().uploaded_zips.push((paths.clone(), opts));
        let jobs = paths
            .iter()
            .enumerate()
            .map(|(i, p)| UploadJobEntry {
                filename: PathBuf::from(p).file_name().unwrap().to_string_lossy().into_owned(),
                job_id: format!("job-{i}"),
                collection: "codebase".into(),
                status: "PENDING".into(),
            })
            .collect();
        let _ = tx.send(AsyncResult::Upload {
            paths,
            result: Ok(UploadResponse { message: "ok".into(), jobs, errors: vec![] }),
        });
    }
    fn upload_documents(&self, paths: Vec<String>, _opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::Upload {
            paths,
            result: Ok(UploadResponse::default()),
        });
    }
    fn upload_code_files(&self, paths: Vec<String>, _opts: EmbeddingOptions, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::Upload {
            paths,
            result: Ok(UploadResponse::default()),
        });
    }
    fn cancel_job(&self, job_id: String, tx: mpsc::Sender<AsyncResult>) {
        self.state.lock().unwrap().cancelled_jobs.push(job_id.clone());
        let _ = tx.send(AsyncResult::CancelJob { job_id, result: Ok(()) });
    }
    fn delete_repo(&self, repo_name: String, tx: mpsc::Sender<AsyncResult>) {
        let mut s = self.state.lock().unwrap();
        s.deleted_repos.push(repo_name.clone());
        s.files.repos.retain(|r| r.repo_name != repo_name);
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn delete_document(&self, _id: String, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn delete_group(&self, _g: String, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn clear_collection(&self, col: String, tx: mpsc::Sender<AsyncResult>) {
        let mut s = self.state.lock().unwrap();
        if col == "codebase" { s.files.repos.clear(); } else { s.files.documents.clear(); }
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn delete_website(&self, _url: String, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn delete_website_group(&self, _g: String, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn clear_websites(&self, tx: mpsc::Sender<AsyncResult>) {
        self.state.lock().unwrap().websites.clear();
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn rag_query(&self, req: RagQueryRequest, tx: mpsc::Sender<AsyncResult>) {
        let query = req.query.clone();
        self.state.lock().unwrap().last_rag = Some(req);
        let _ = tx.send(AsyncResult::RagQuery(Ok(RagResponse {
            results: vec![RagResult {
                id: "1".into(),
                document: "pub fn authenticate() {}".into(),
                metadata: serde_json::json!({
                    "node_id": "alpha-service::src/auth.rs::authenticate",
                    "repo_name": "alpha-service"
                }),
                score: 0.91,
            }],
            related: vec![],
            notes: vec![],
            total_count: 1,
            user_query: query,
        })));
    }
    fn crawl_website(&self, _url: String, _d: usize, _sd: bool, _rj: bool, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::Crawl(Ok(CrawlResponse {
            urls: vec!["https://docs.example.com/".into(), "https://docs.example.com/guide".into()],
            count: 2,
        })));
    }
    fn cancel_website_crawl(&self) {}
    fn clear_website_cache(&self) {}
    fn embed_website(&self, urls: Vec<String>, _g: String, _rj: bool, _cs: i64, _co: i64, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::EmbedWebsite(Ok(EmbedWebsiteResponse {
            job_id: "web-1".into(),
            url_count: urls.len() as i64,
        })));
    }
    fn create_server_and_tool(&self, _n: Option<String>, _id: Option<String>, _t: ToolPayload, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::McpCreatedAndNav(Ok(())));
    }
    fn create_tool(&self, server_id: String, _t: ToolPayload, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::McpMutated { server_id, result: Ok(()) });
    }
    fn update_tool(&self, server_id: String, _tid: String, _t: ToolPayload, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::McpMutated { server_id, result: Ok(()) });
    }
    fn delete_tool(&self, server_id: String, _tid: String, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::McpMutated { server_id, result: Ok(()) });
    }
    fn toggle_tool(&self, server_id: String, tool_id: String, active: bool, tx: mpsc::Sender<AsyncResult>) {
        if let Some(s) = self.state.lock().unwrap().servers.iter_mut().find(|s| s.id == server_id) {
            if let Some(tools) = s.tools.as_mut() {
                if let Some(t) = tools.iter_mut().find(|t| t.id == tool_id) {
                    t.active = active;
                }
            }
        }
        let _ = tx.send(AsyncResult::McpMutated { server_id, result: Ok(()) });
    }
    fn delete_server(&self, server_id: String, tx: mpsc::Sender<AsyncResult>) {
        let mut s = self.state.lock().unwrap();
        s.deleted_servers.push(server_id.clone());
        s.servers.retain(|srv| srv.id != server_id);
        let _ = tx.send(AsyncResult::DeleteDone(Ok(())));
    }
    fn fetch_connection_info(&self, server_id: String, tx: mpsc::Sender<AsyncResult>) {
        let _ = tx.send(AsyncResult::ConnectionInfo {
            server_id: server_id.clone(),
            result: Ok(ConnectionInfo {
                mcp_url: "http://127.0.0.1:18651/mcp".into(),
                server_id: server_id.clone(),
                server_name: "my_code_server".into(),
                full_url: format!("http://127.0.0.1:18651/mcp?server_id={server_id}"),
                config_snippets: serde_json::json!({
                    "claude_desktop": { "mcpServers": { "my_code_server": { "url": "http://127.0.0.1:18651/mcp?server_id=srv-1" } } },
                    "opencode": { "mcp": { "my_code_server": { "url": "http://127.0.0.1:18651/mcp?server_id=srv-1" } } },
                    "vscode": { "servers": { "my_code_server": { "url": "http://127.0.0.1:18651/mcp?server_id=srv-1" } } },
                    "codex": "[mcp_servers.my_code_server]\nurl = \"http://127.0.0.1:18651/mcp?server_id=srv-1\"",
                }),
            }),
        });
    }
}

fn make_harness(client: Arc<MockBackendClient>, show_splash: bool) -> Harness<'static, McpNanoApp> {
    let app = McpNanoApp::new(client, None, show_splash);
    Harness::builder()
        .with_size(egui::vec2(1100.0, 950.0))
        .build_ui_state(|ui, app: &mut McpNanoApp| app.render_ui(ui), app)
}

#[test]
fn t01_shell_geometry_and_navigation_order() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client, false);
    harness.run_steps(3);

    let logo = harness.get_by_label("mcp nano").rect();
    let dash = harness.get_by_label("Dashboard").rect();
    let upload = harness.get_by_label("Upload Files").rect();
    let data = harness.get_by_label("Data Management").rect();
    let fetch = harness.get_by_role_and_label(egui::Role::Button, "Fetch Context").rect();
    let create = harness.get_by_label("Create").rect();
    let manage = harness.get_by_label("Manage").rect();
    let connect = harness.get_by_label("Connect").rect();
    let graph = harness.get_by_label("Code Graph").rect();

    // All sidebar controls stay strictly inside the 225px left sidebar.
    for r in [logo, dash, upload, data, fetch, create, manage, connect, graph] {
        assert!(r.right() <= SIDEBAR_WIDTH + 2.0, "expected inside sidebar: {r:?}");
    }
    // Vertical ordering matches React AppSidebar.
    assert!(logo.min.y < dash.min.y);
    assert!(dash.min.y < upload.min.y);
    assert!(upload.min.y < data.min.y);
    assert!(data.min.y < fetch.min.y);
    assert!(fetch.min.y < create.min.y);
    assert!(create.min.y < manage.min.y);
    assert!(manage.min.y < connect.min.y);
    assert!(connect.min.y < graph.min.y);
    // Sub-items are indented relative to Dashboard.
    assert!(upload.min.x > dash.min.x);

    // Header right-aligned controls sit inside the 64px top bar.
    let account = harness.get_by_label("Local").rect();
    assert!(account.max.y <= HEADER_HEIGHT + 2.0);
    assert!(account.max.x > 1000.0);
}

#[test]
fn t02_dashboard_stats_and_empty_disable() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client, false);
    harness.run_steps(3);
    assert!(harness.query_by_label("Welcome to MCP Nano").is_some());
    assert!(harness.query_by_label("Start Embedding").is_some());
    assert!(harness.query_by_label("Try a Search").is_some());
    assert!(harness.query_by_label("Create a Server").is_some());
    assert!(harness.query_by_label("Embed data first").is_none());

    // Empty state disables steps 2 & 3.
    let empty_client = Arc::new(MockBackendClient::populated());
    {
        let mut s = empty_client.state.lock().unwrap();
        s.files.repos.clear();
        s.files.documents.clear();
        s.websites.clear();
        s.servers.clear();
    }
    let mut empty_h = make_harness(empty_client, false);
    empty_h.run_steps(3);
    assert_eq!(empty_h.query_all_by_label("Embed data first").count(), 2);
}

#[test]
fn t03_dropzone_validation_dedup_no_mix_and_max_10() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client.clone(), false);
    harness.run_steps(2);
    harness.state_mut().navigate(Page::UploadFiles);
    harness.run_steps(2);
    harness.get_by_label("Code / Code Repository").click();
    harness.run_steps(2);
    harness.get_by_label("Zip Repository").click();
    harness.run_steps(2);

    // Invalid non-zip file in zip mode
    harness.state_mut().upload.add_paths(vec![PathBuf::from("/tmp/notes.txt")]);
    harness.run_steps(2);
    assert!(harness.query_by_label("Only .zip files are accepted").is_some());

    // Mixing zip and non-zip removes conflicting file and sets warning
    harness.state_mut().upload.add_paths(vec![PathBuf::from("/tmp/repo.zip")]);
    harness.run_steps(2);
    assert!(harness.query_by_label_contains("Cannot mix .zip").is_some());
    assert_eq!(harness.state().upload.files.len(), 1);

    // Reset, test max 10 limit & deduplication
    harness.state_mut().upload.files.clear();
    harness.state_mut().upload.mix_warning.clear();
    let twelve: Vec<PathBuf> = (1..=12).map(|i| PathBuf::from(format!("/tmp/r{i}.zip"))).collect();
    harness.state_mut().upload.add_paths(twelve);
    harness.state_mut().upload.add_paths(vec![PathBuf::from("/tmp/r1.zip")]);
    assert_eq!(harness.state().upload.files.len(), 10);
}

#[test]
fn t04_progress_bar_monotonic_and_cancel_modal() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client.clone(), false);
    harness.run_steps(2);
    harness.state_mut().navigate(Page::UploadFiles);
    harness.state_mut().active_jobs.push(TrackedJob {
        job_id: "j-1".into(),
        status: "RUNNING".into(),
        percent: 25,
        file_name: "alpha.zip".into(),
        message: Some("Chunking".into()),
        queue_position: None,
        total_in_queue: None,
        cancel_requested: false,
        cancel_error: None,
    });
    harness.run_steps(2);
    assert!(harness.query_by_role_and_label(egui::Role::ProgressIndicator, "25%").is_some());

    // Advance to 60%, then feed stale 30% -> must stay at 60%!
    harness.state_mut().active_jobs[0].apply_progress(60, "RUNNING".into(), Some("Embedding".into()));
    harness.state_mut().active_jobs[0].apply_progress(30, "RUNNING".into(), Some("Stale".into()));
    harness.run_steps(2);
    assert_eq!(harness.state().active_jobs[0].percent, 60);
    assert!(harness.query_by_role_and_label(egui::Role::ProgressIndicator, "60%").is_some());
    assert!(harness.query_by_role_and_label(egui::Role::ProgressIndicator, "30%").is_none());

    // Cancel modal confirmation
    harness.state_mut().upload.cancel_modal_job_id = Some("j-1".into());
    harness.run_steps(2);
    assert!(harness.query_by_role_and_label(egui::Role::Button, "Cancel job").is_some());
    harness.get_by_role_and_label(egui::Role::Button, "Cancel job").click();
    harness.run_steps(3);
    assert_eq!(client.state.lock().unwrap().cancelled_jobs, vec!["j-1".to_string()]);
}

#[test]
fn t05_data_management_guid_strip_and_type_confirm() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client.clone(), false);
    harness.run_steps(2);
    harness.state_mut().navigate(Page::DataManagement);
    harness.run_steps(3);
    assert!(harness.query_by_label("alpha-service").is_some());

    harness.get_by_label(">  default").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("architecture.pdf").is_some());
    assert!(harness.query_by_label("11111111-2222-3333-4444-555555555555_architecture.pdf").is_none());
}

#[test]
fn t06_fetch_context_query_and_graph_handoff() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client, false);
    harness.run_steps(2);
    harness.state_mut().navigate(Page::FetchContext);
    harness.state_mut().fetch_ctx.query = "auth flow".into();
    harness.run_steps(2);
    let submit_btn = harness
        .query_all_by_role_and_label(egui::Role::Button, "Fetch Context")
        .max_by(|a, b| a.rect().min.x.total_cmp(&b.rect().min.x))
        .expect("submit button");
    submit_btn.click();
    harness.run_steps(3);
    assert!(harness.query_by_label("Open in Graph").is_some());
    assert!(harness.query_by_label("Expand All").is_some());
    assert!(harness.query_by_label("Copy").is_some());
}

#[test]
fn t07_mcp_pages_and_server_name_validation() {
    assert!(crate::ui::state::validate_server_name("bad-name!", &[]).is_some());
    assert!(crate::ui::state::validate_server_name("good_name_1", &[]).is_none());

    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client, false);
    harness.run_steps(2);
    harness.state_mut().navigate(Page::McpManage);
    harness.run_steps(3);
    assert!(harness.query_by_label_contains("my_code_server").is_some());
    assert!(harness.query_by_label("search_alpha").is_some());

    harness.state_mut().navigate(Page::McpConnect);
    harness.run_steps(3);
    assert!(harness.query_by_label("Claude Desktop Config").is_some());
    assert!(harness.query_by_label("OpenCode Config").is_some());
    assert!(harness.query_by_label("VS Code Config").is_some());
    assert!(harness.query_by_label("OpenAI Codex Config (TOML)").is_some());
}

#[test]
fn t08_settings_shows_models_and_paths() {
    let client = Arc::new(MockBackendClient::populated());
    let mut harness = make_harness(client, false);
    harness.run_steps(2);
    harness.state_mut().navigate(Page::Settings);
    harness.run_steps(2);
    assert!(harness.query_by_label("Application Version").is_some());
    assert!(harness.query_by_label("snowflake-arctic-embed-xs").is_some());
    assert!(harness.query_by_label("VRAM limit").is_some());
    assert!(harness.query_by_label("24.0 KB").is_some());
}

#[test]
fn t09_splash_screen_renders_without_panic() {
    let client = Arc::new(MockBackendClient::populated());
    let app = McpNanoApp::new(client, None, true);
    let mut harness = Harness::builder()
        .with_size(egui::vec2(600.0, 440.0))
        .build_ui_state(|ui, app: &mut McpNanoApp| app.render_ui(ui), app);
    harness.run_steps(2);
    assert!(harness.state().show_splash);
}

#[test]
#[ignore = "renders real wgpu PNG snapshots for side-by-side comparison with Playwright baselines"]
fn render_wgpu_visual_snapshots() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../e2e/baselines");
    std::fs::create_dir_all(base.join("egui_light")).unwrap();
    std::fs::create_dir_all(base.join("egui_dark")).unwrap();

    for (mode, dir_name) in [(ThemeMode::Light, "egui_light"), (ThemeMode::Dark, "egui_dark")] {
        let client = Arc::new(MockBackendClient::populated());
        let mut app = McpNanoApp::new(client, None, false);
        app.theme_mode = mode;
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1100.0, 950.0))
            .wgpu()
            .build_ui_state(|ui, app: &mut McpNanoApp| app.render_ui(ui), app);

        for (name, page) in [
            ("dashboard", Page::Dashboard),
            ("upload_step1", Page::UploadFiles),
            ("data_management", Page::DataManagement),
            ("fetch_context", Page::FetchContext),
            ("mcp_create", Page::McpCreate),
            ("mcp_manage", Page::McpManage),
            ("mcp_connect", Page::McpConnect),
            ("settings", Page::Settings),
        ] {
            harness.state_mut().navigate(page);
            harness.run_steps(4);
            let img = harness.render().expect("wgpu render");
            img.save(base.join(dir_name).join(format!("{name}.png"))).expect("save png");
        }
    }

    let client = Arc::new(MockBackendClient::populated());
    let app = McpNanoApp::new(client, None, true);
    let mut splash = Harness::builder()
        .with_size(egui::vec2(600.0, 440.0))
        .wgpu()
        .build_ui_state(|ui, app: &mut McpNanoApp| app.render_ui(ui), app);
    splash.run_steps(3);
    splash.render().expect("wgpu splash").save(base.join("egui_splashscreen.png")).unwrap();
}
