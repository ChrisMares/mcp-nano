pub mod controllers;
pub mod db;
pub mod graph_viewer;
pub mod mcp;
pub mod models;
pub mod qdrant;
pub mod services;
pub mod worker;

use std::sync::Arc;
use std::time::Duration;

use services::{EmbedderState, IngestionService, QdrantService, RagService};
use services::graph::GraphService;
use tauri::{Manager, RunEvent};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use controllers::{data, graph, jobs, mcpconfig, rag, website};
use mcp::{McpAppState, McpState};

const STAGE_PENDING: u8 = 0;
const STAGE_READY: u8 = 1;
const STAGE_FAILED: u8 = 2;

#[derive(Clone)]
struct StartupSignals {
    db: watch::Sender<u8>,
    qdrant: watch::Sender<u8>,
    embedders: watch::Sender<u8>,
}

impl StartupSignals {
    fn new() -> Self {
        let (db, _) = watch::channel(STAGE_PENDING);
        let (qdrant, _) = watch::channel(STAGE_PENDING);
        let (embedders, _) = watch::channel(STAGE_PENDING);
        Self {
            db,
            qdrant,
            embedders,
        }
    }
}

#[derive(Default)]
struct BackgroundTasks {
    worker: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    mcp: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BackgroundTasks {
    fn set_worker(&self, handle: tokio::task::JoinHandle<()>) {
        if let Ok(mut slot) = self.worker.lock() {
            *slot = Some(handle);
        }
    }

    fn set_mcp(&self, handle: tokio::task::JoinHandle<()>) {
        if let Ok(mut slot) = self.mcp.lock() {
            *slot = Some(handle);
        }
    }

    fn shutdown(&self) {
        let worker = self.worker.lock().ok().and_then(|mut slot| slot.take());
        let mcp = self.mcp.lock().ok().and_then(|mut slot| slot.take());
        tauri::async_runtime::block_on(async move {
            if let Some(handle) = mcp {
                let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
            }
            if let Some(handle) = worker {
                let _ = tokio::time::timeout(Duration::from_secs(7), handle).await;
            }
        });
    }
}

fn set_stage(app: &tauri::AppHandle, stage: fn(&StartupSignals) -> &watch::Sender<u8>, value: u8) {
    if let Some(signals) = app.try_state::<StartupSignals>() {
        stage(&signals).send_replace(value);
    }
}

fn db_stage(s: &StartupSignals) -> &watch::Sender<u8> {
    &s.db
}
fn qdrant_stage(s: &StartupSignals) -> &watch::Sender<u8> {
    &s.qdrant
}
fn embedders_stage(s: &StartupSignals) -> &watch::Sender<u8> {
    &s.embedders
}

// ---------------------------------------------------------------------------
// Logging: debug builds → stderr + rotating file under app data `logs/`;
//          release builds → async flexi_logger to file (unchanged).
// ---------------------------------------------------------------------------

/// Directory used for app logs and crash breadcrumbs. Set during `init_logging`.
static LOG_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn log_dir() -> Option<&'static std::path::PathBuf> {
    LOG_DIR.get()
}

pub fn log_directory(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    app.path()
        .app_local_data_dir()
        .map(|path| path.join("logs"))
        .map_err(|error| format!("failed to resolve log directory: {error}"))
}

pub fn log_size_bytes(app: &tauri::AppHandle) -> Option<u64> {
    let entries = std::fs::read_dir(log_directory(app).ok()?).ok()?;
    Some(
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| entry.metadata().ok())
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.len())
            .sum(),
    )
}

/// Write a single-line breadcrumb that survives panics (flushed). Overwrites
/// `logs/ingest-current.txt` so the last in-flight stage is always visible.
pub fn write_ingest_breadcrumb(stage: &str, detail: &str) {
    let Some(dir) = LOG_DIR.get() else {
        return;
    };
    let path = dir.join("ingest-current.txt");
    let line = format!(
        "{}\t{}\t{}\n",
        chrono_lite_now(),
        stage,
        detail.replace('\n', " ")
    );
    if let Ok(mut f) = std::fs::File::create(&path) {
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

fn chrono_lite_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

/// Extract a human-readable message from a `catch_unwind` panic payload.
pub fn panic_payload_to_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let payload = panic_payload_to_string(info.payload());
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        let breadcrumb = LOG_DIR
            .get()
            .and_then(|d| std::fs::read_to_string(d.join("ingest-current.txt")).ok())
            .unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture();
        let dump = format!(
            "=== mcp-nano panic ===\n\
             time_unix={}\n\
             thread={thread_name}\n\
             location={location}\n\
             payload={payload}\n\
             ingest_breadcrumb:\n{breadcrumb}\n\
             backtrace:\n{bt}\n",
            chrono_lite_now()
        );
        let _ = std::io::Write::write_all(&mut std::io::stderr(), dump.as_bytes());
        if let Some(dir) = LOG_DIR.get() {
            let path = dir.join("last-panic.log");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                use std::io::Write;
                let _ = writeln!(f, "{dump}");
                let _ = f.flush();
            }
            // Also stamp the live breadcrumb so a paused debugger still leaves
            // a clear "this was a panic" marker even before catch_unwind runs.
            let panic_crumb = format!(
                "{}\tpanic\tthread={thread_name} loc={location} payload={}\n",
                chrono_lite_now(),
                payload.replace('\n', " ")
            );
            if let Ok(mut f) = std::fs::File::create(dir.join("ingest-current.txt")) {
                use std::io::Write;
                let _ = f.write_all(panic_crumb.as_bytes());
                let _ = f.flush();
            }
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("mcp-nano-debug.log"))
            {
                use std::io::Write;
                let _ = writeln!(
                    f,
                    "ERROR panic_hook: {location} | {payload} | crumb={breadcrumb}"
                );
                let _ = f.flush();
            }
        }
        default_hook(info);
    }));
}

#[cfg(debug_assertions)]
fn init_logging(app: &tauri::AppHandle) {
    use std::fs::OpenOptions;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex, OnceLock};
    use tracing_subscriber::{fmt, EnvFilter};

    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let log_level = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());

        let mut file_writer: Option<Arc<Mutex<std::fs::File>>> = None;
        if let Ok(data_dir) = app.path().app_local_data_dir() {
            let log_dir = data_dir.join("logs");
            if std::fs::create_dir_all(&log_dir).is_ok() {
                let _ = LOG_DIR.set(log_dir.clone());
                let log_path = log_dir.join("mcp-nano-debug.log");
                match OpenOptions::new().create(true).append(true).open(&log_path) {
                    Ok(f) => {
                        file_writer = Some(Arc::new(Mutex::new(f)));
                        let _ = writeln!(
                            io::stderr(),
                            "[mcp-nano] debug log file: {} (level={log_level})",
                            log_path.display()
                        );
                    }
                    Err(e) => {
                        let _ = writeln!(
                            io::stderr(),
                            "[mcp-nano] failed to open debug log file: {e}"
                        );
                    }
                }
            }
        }

        install_panic_hook();

        #[derive(Clone)]
        struct TeeWriter {
            file: Option<Arc<Mutex<std::fs::File>>>,
        }

        impl Write for TeeWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let _ = io::stderr().write_all(buf);
                if let Some(f) = &self.file {
                    if let Ok(mut g) = f.lock() {
                        let _ = g.write_all(buf);
                    }
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                let _ = io::stderr().flush();
                if let Some(f) = &self.file {
                    if let Ok(mut g) = f.lock() {
                        let _ = g.flush();
                    }
                }
                Ok(())
            }
        }

        let make = TeeWriter { file: file_writer };
        fmt()
            .with_env_filter(EnvFilter::new(&log_level))
            .with_timer(fmt::time::SystemTime)
            .with_writer(move || make.clone())
            .with_ansi(false)
            .init();
        info!("logging initialized (debug, dual stderr+file)");
    });
}

#[cfg(not(debug_assertions))]
mod prod_logging {
    use std::io::{IsTerminal, Write};
    use std::sync::OnceLock;

    use flexi_logger::{
        Cleanup, Criterion, Duplicate, FileSpec, Logger, LoggerHandle, Naming, WriteMode,
    };
    use tauri::Manager;
    use tracing::info;

    /// Must outlive the process — dropping it shuts down `WriteMode::Async`.
    static LOGGER_HANDLE: OnceLock<LoggerHandle> = OnceLock::new();

    pub fn init(app: &tauri::AppHandle) {
        if LOGGER_HANDLE.get().is_some() {
            return;
        }
        if let Ok(data_dir) = app.path().app_local_data_dir() {
            let log_dir = data_dir.join("logs");
            if std::fs::create_dir_all(&log_dir).is_ok() {
                let _ = crate::LOG_DIR.set(log_dir.clone());
                crate::install_panic_hook();
                match Logger::try_with_str("info")
                    .unwrap()
                    .panic_if_error_channel_is_broken(false)
                    .log_to_file(
                        FileSpec::default()
                            .directory(&log_dir)
                            .basename("mcp-nano")
                            .suffix("log"),
                    )
                    .append()
                    .rotate(
                        Criterion::Size(5_000_000),
                        Naming::Numbers,
                        Cleanup::KeepLogFiles(3),
                    )
                    .write_mode(WriteMode::Async)
                    .format_for_files(flexi_logger::detailed_format)
                    .format_for_stderr(flexi_logger::detailed_format)
                    .duplicate_to_stderr(if std::io::stderr().is_terminal() {
                        Duplicate::Warn
                    } else {
                        Duplicate::None
                    })
                    .start()
                {
                    Ok(handle) => {
                        let _ = LOGGER_HANDLE.set(handle);
                        info!("Log directory: {}", log_dir.display());
                    }
                    Err(e) => {
                        let _ = writeln!(std::io::stderr(), "Logger init failed: {e}");
                    }
                }
                return;
            }
        }
        crate::install_panic_hook();
        if let Ok(handle) = Logger::try_with_str("info")
            .unwrap()
            .panic_if_error_channel_is_broken(false)
            .format_for_stderr(flexi_logger::detailed_format)
            .duplicate_to_stderr(Duplicate::Info)
            .start()
        {
            let _ = LOGGER_HANDLE.set(handle);
        }
    }
}

#[cfg(not(debug_assertions))]
fn init_logging(app: &tauri::AppHandle) {
    prod_logging::init(app);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = tauri::generate_context!();
    let missing_dev_server = tauri::is_dev()
        && context.config().build.dev_url.as_ref().is_some_and(|url| {
            matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                && !url.socket_addrs(|| None).is_ok_and(|addresses| {
                    addresses.iter().any(|address| {
                        std::net::TcpStream::connect_timeout(
                            address,
                            std::time::Duration::from_millis(300),
                        )
                        .is_ok()
                    })
                })
        });
    if missing_dev_server {
        context.config_mut().app.windows.clear();
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_existing_window(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            init_logging(app.handle());
            if missing_dev_server {
                use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                let message = "This MCP Nano build needs the local development server. \
                               Launch the packaged app from your Apps menu, \
                               or use `npm run tauri dev` in the checkout.";
                error!("{message}");
                let handle = app.handle().clone();
                app.dialog()
                    .message(message)
                    .title("MCP Nano development server unavailable")
                    .kind(MessageDialogKind::Error)
                    .show(move |_| handle.exit(1));
                return Ok(());
            }
            #[cfg(unix)]
            exit_on_signal(app.handle());
            if let Some(window) = app.get_webview_window("main") {
                if let Ok(icon) =
                    tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png"))
                {
                    let _ = window.set_icon(icon);
                }
            }
            app.manage(qdrant::BackendStatusState(std::sync::RwLock::new(
                qdrant::BackendStatus::default(),
            )));
            app.manage(StartupSignals::new());
            app.manage(BackgroundTasks::default());
            app.manage(website::WebsiteCrawlState::default());
            app.manage(graph::GraphViewerState::default());

            match qdrant::lock_data_dir(app.handle()) {
                Ok(lock) => {
                    app.manage(lock);
                }
                Err(error) => {
                    error!("Backend not started: {error}");
                    qdrant::publish_status(app.handle(), |s| s.qdrant_error = Some(error));
                    return Ok(());
                }
            }
            match qdrant::start(app.handle()) {
                Ok((http_port, grpc_port, qdrant_child)) => {
                    app.manage(qdrant::QdrantChild(std::sync::Mutex::new(Some(
                        qdrant_child,
                    ))));
                    let handle = app.handle().clone();
                    tauri::async_runtime::spawn(async move {
                        match qdrant::init(handle.clone(), http_port, grpc_port).await {
                            Ok(()) => set_stage(&handle, qdrant_stage, STAGE_READY),
                            Err(error) => {
                                error!("Qdrant initialization failed: {error}");
                                qdrant::publish_status(&handle, |s| {
                                    s.qdrant_ready = false;
                                    s.qdrant_error = Some(error);
                                });
                                set_stage(&handle, qdrant_stage, STAGE_FAILED);
                            }
                        }
                    });
                }
                Err(error) => {
                    error!("Qdrant failed to start: {error}");
                    let summary = error
                        .lines()
                        .next()
                        .unwrap_or("Unknown error")
                        .trim_end_matches(". Last log lines:");
                    qdrant::publish_status(app.handle(), |s| {
                        s.qdrant_error = Some(format!(
                            "Qdrant failed to start: {summary}. See the app logs for details."
                        ));
                    });
                    set_stage(app.handle(), qdrant_stage, STAGE_FAILED);
                }
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                match db::init(handle.clone()).await {
                    Ok(()) => {
                        qdrant::publish_status(&handle, |s| s.db_ready = true);
                        set_stage(&handle, db_stage, STAGE_READY);
                    }
                    Err(error) => {
                        error!("SQLite initialization failed: {error}");
                        qdrant::publish_status(&handle, |s| {
                            s.startup_error =
                                Some(format!("SQLite initialization failed: {error}"));
                        });
                        set_stage(&handle, db_stage, STAGE_FAILED);
                    }
                }
            });
            match EmbedderState::models_dir(app.handle()) {
                Ok(dir) => {
                    let app_handle = app.handle().clone();
                    tauri::async_runtime::spawn(async move {
                        let model_dir = dir.clone();
                        let result = tauri::async_runtime::spawn_blocking(move || {
                            EmbedderState::load(&model_dir)
                        })
                        .await;

                        match result {
                            Ok(Ok(mut state)) => {
                                let handle = app_handle.clone();
                                state.on_device_change(Arc::new(move || {
                                    if let Some(models) = handle.try_state::<Arc<EmbedderState>>() {
                                        qdrant::publish_status(&handle, |s| {
                                            s.embedding_device =
                                                Some(models.device_mode().to_owned());
                                            s.model_statuses = models.model_statuses();
                                        });
                                    }
                                }));
                                let device_mode = state.device_mode().to_string();
                                let model_statuses = state.model_statuses();
                                info!(
                                    "Embedder models loaded from {} using {device_mode}",
                                    dir.display()
                                );
                                app_handle.manage(Arc::new(state));
                                qdrant::publish_status(&app_handle, |s| {
                                    s.embedders_ready = true;
                                    s.embedding_device = Some(device_mode);
                                    s.model_statuses = model_statuses;
                                });
                                set_stage(&app_handle, embedders_stage, STAGE_READY);
                            }
                            Ok(Err(error)) => {
                                error!(
                                    "Embedder model load failed from {}: {error:#}",
                                    dir.display()
                                );
                                qdrant::publish_status(&app_handle, |s| {
                                    s.startup_error = Some(format!(
                                        "Embedder model load failed from {}: {error:#}",
                                        dir.display()
                                    ));
                                });
                                set_stage(&app_handle, embedders_stage, STAGE_FAILED);
                            }
                            Err(error) => {
                                error!("Embedder model loading task failed: {error}");
                                qdrant::publish_status(&app_handle, |s| {
                                    s.startup_error =
                                        Some(format!("Embedder model loading task failed: {error}"));
                                });
                                set_stage(&app_handle, embedders_stage, STAGE_FAILED);
                            }
                        }
                    });
                }
                Err(error) => {
                    error!("Embedder models_dir resolution failed: {error}");
                    qdrant::publish_status(app.handle(), |s| {
                        s.startup_error =
                            Some(format!("Embedder models_dir resolution failed: {error}"));
                    });
                    set_stage(app.handle(), embedders_stage, STAGE_FAILED);
                }
            }

            let cancel = CancellationToken::new();
            app.manage(cancel.clone());
            let job_cancellations = worker::JobCancellation::new();
            app.manage(job_cancellations.clone());
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let pool = wait_for_pool(&app_handle).await;
                let qdrant_client = wait_for_qdrant_client(&app_handle).await;
                let (pool, qdrant_client) = match (pool, qdrant_client) {
                    (Some(p), Some(q)) => (p, q),
                    _ => {
                        error!("Worker/MCP not started: missing required state (db/qdrant)");
                        qdrant::publish_status(&app_handle, |s| {
                            s.startup_error = Some(
                                "Worker and MCP did not start: database or Qdrant unavailable"
                                    .to_string(),
                            );
                        });
                        return;
                    }
                };
                let embedders = match wait_for_embedders(&app_handle).await {
                    Some(s) => s,
                    None => {
                        error!("Worker/MCP not started: EmbedderState not registered");
                        qdrant::publish_status(&app_handle, |s| {
                            s.startup_error = Some(
                                "Worker and MCP did not start: embedder models unavailable"
                                    .to_string(),
                            );
                        });
                        return;
                    }
                };
                let models_dir = match EmbedderState::models_dir(&app_handle) {
                    Ok(d) => d,
                    Err(e) => {
                        error!("Worker/MCP not started: models_dir resolution failed: {e}");
                        qdrant::publish_status(&app_handle, |s| {
                            s.startup_error = Some(format!(
                                "Worker and MCP did not start: models_dir resolution failed: {e}"
                            ));
                        });
                        return;
                    }
                };
                let qdrant_service = QdrantService::new(qdrant_client);
                // Best-effort one-time backfill for zips uploaded before the
                // default repo_name payload key existed.
                if let Err(e) = qdrant_service.repair_empty_repo_names_from_zip("codebase").await {
                    warn!("startup: repo_name repair failed: {e:#}");
                }
                let rag = Arc::new(
                    RagService::new(embedders.clone(), qdrant_service.clone())
                        .with_graph(GraphService::new(pool.clone())),
                );
                app_handle.manage(rag.clone());

                let mcp_state = Arc::new(McpAppState::new(pool.clone(), rag));
                match mcp::start(mcp_state, cancel.child_token()).await {
                    Ok((port, handle)) => {
                        if let Some(tasks) = app_handle.try_state::<BackgroundTasks>() {
                            tasks.set_mcp(handle);
                        }
                        app_handle.manage(McpState {
                            port,
                            cancel: cancel.child_token(),
                        });
                        info!("MCP endpoint started on port {port}");
                    }
                    Err(e) => {
                        error!("MCP endpoint failed to start: {e}");
                        qdrant::publish_status(&app_handle, |s| {
                            s.startup_error =
                                Some(format!("MCP endpoint failed to start: {e}"));
                        });
                    }
                }

                let ingestion = match IngestionService::new(
                    embedders,
                    qdrant_service,
                    pool.clone(),
                    &models_dir,
                ) {
                    Ok(s) => Arc::new(s),
                    Err(e) => {
                        error!("Worker not started: IngestionService init failed: {e:#}");
                        qdrant::publish_status(&app_handle, |s| {
                            s.startup_error =
                                Some(format!("Worker did not start: {e:#}"));
                        });
                        return;
                    }
                };
                let registry = ingestion.build_task_registry();
                info!(
                    "Starting background worker: tasks={} concurrency=2",
                    registry.names().join(", "),
                );
                let join = worker::start(
                    pool,
                    registry,
                    cancel,
                    Some(app_handle.clone()),
                    job_cancellations,
                );
                if let Some(tasks) = app_handle.try_state::<BackgroundTasks>() {
                    tasks.set_worker(join);
                }
                qdrant::publish_status(&app_handle, |s| s.worker_ready = true);
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            rag::rag_query,
            rag::get_metadata_values,
            rag::get_backend_status,
            jobs::upload_repo_zip,
            jobs::upload_documents,
            jobs::upload_code_files,
            jobs::get_active_jobs,
            jobs::get_job_status,
            jobs::cancel_job,
            data::get_files,
            data::delete_repo,
            data::delete_document,
            data::delete_group,
            data::clear_user_collection,
            data::get_websites,
            data::delete_website,
            data::delete_website_group,
            data::clear_websites,
            mcpconfig::get_mcp_servers,
            mcpconfig::create_mcp_server,
            mcpconfig::get_mcp_server,
            mcpconfig::delete_mcp_server,
            mcpconfig::create_mcp_tool,
            mcpconfig::update_mcp_tool,
            mcpconfig::delete_mcp_tool,
            mcpconfig::toggle_mcp_tool,
            mcpconfig::get_mcp_connection_info,
            website::crawl_website,
            website::cancel_website_crawl,
            website::clear_website_cache,
            website::embed_website,
            graph::open_graph_viewer,
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(move |app, event| {
            match event {
                // Start the splash timer only after Tauri has created and
                // displayed the configured windows, not while setup is blocked.
                RunEvent::Ready if !missing_dev_server => start_splash_watcher(app),
                RunEvent::Exit => {
                    if let Some(cancel) = app.try_state::<CancellationToken>() {
                        cancel.cancel();
                    }
                    if let Some(tasks) = app.try_state::<BackgroundTasks>() {
                        tasks.shutdown();
                    }
                    // The worker resets RUNNING jobs to PENDING before it
                    // cancels per-job tokens; only fire any remaining tokens
                    // after the worker has finished its shutdown sequence so
                    // in-flight jobs are never marked CANCELLED by exit.
                    if let Some(cancellations) = app.try_state::<worker::JobCancellation>() {
                        cancellations.cancel_all();
                    }
                    graph::shutdown_graph_viewer(app);
                    qdrant::shutdown(app);
                }
                _ => {}
            }
        });
}

/// Bring the running copy's window forward when the app is launched again.
fn show_existing_window(app: &tauri::AppHandle) {
    let label = if app.get_webview_window("splashscreen").is_some() {
        "splashscreen"
    } else {
        "main"
    };
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Quit through the normal exit path on SIGTERM, SIGINT or SIGHUP, so
/// Qdrant is stopped and background work is cancelled.
#[cfg(unix)]
fn exit_on_signal(app: &tauri::AppHandle) {
    use tokio::signal::unix::{signal, SignalKind};
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let (Ok(mut term), Ok(mut int), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
            signal(SignalKind::hangup()),
        ) else {
            warn!("could not install shutdown signal handlers");
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
            _ = hup.recv() => {}
        }
        info!("shutdown signal received");
        app.exit(0);
    });
}

fn start_splash_watcher(app: &tauri::AppHandle) {
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        const MIN_SPLASH_DURATION: std::time::Duration = std::time::Duration::from_millis(3500);
        const SPLASH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);
        let started_at = tokio::time::Instant::now();
        let deadline = started_at + SPLASH_TIMEOUT;

        loop {
            let ready = app_handle
                .try_state::<qdrant::BackendStatusState>()
                .and_then(|state| {
                    state.0.read().ok().map(|s| {
                        (s.qdrant_ready && s.db_ready && s.embedders_ready)
                            || s.qdrant_error.is_some()
                            || s.startup_error.is_some()
                    })
                })
                .unwrap_or(false);

            let timed_out = tokio::time::Instant::now() >= deadline;
            let minimum_duration_elapsed = started_at.elapsed() >= MIN_SPLASH_DURATION;
            if (ready && minimum_duration_elapsed) || timed_out {
                if timed_out && !ready {
                    warn!("Splashscreen timeout reached before backend was ready; showing main window anyway");
                }
                if let Some(splash) = app_handle.get_webview_window("splashscreen") {
                    let _ = splash.close();
                }
                if let Some(main) = app_handle.get_webview_window("main") {
                    let _ = main.show();
                    let _ = main.set_focus();
                }
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

async fn wait_for_stage(
    app: &tauri::AppHandle,
    stage: fn(&StartupSignals) -> &watch::Sender<u8>,
    timeout: Duration,
    label: &str,
) -> bool {
    let Some(signals) = app.try_state::<StartupSignals>() else {
        return false;
    };
    let mut rx = stage(&signals).subscribe();
    let current = *rx.borrow_and_update();
    if current != STAGE_PENDING {
        return current == STAGE_READY;
    }
    let waited = tokio::time::timeout(timeout, async {
        loop {
            if rx.changed().await.is_err() {
                return false;
            }
            let value = *rx.borrow_and_update();
            if value != STAGE_PENDING {
                return value == STAGE_READY;
            }
        }
    })
    .await;
    match waited {
        Ok(true) => true,
        Ok(false) => false,
        Err(_) => {
            warn!("Timed out waiting for {label} during startup");
            false
        }
    }
}

/// Wait up to 6 seconds for DB init, returning the pool once ready.
async fn wait_for_pool(app: &tauri::AppHandle) -> Option<sqlx::SqlitePool> {
    if !wait_for_stage(app, db_stage, Duration::from_secs(6), "SQLite").await {
        return None;
    }
    app.try_state::<db::DbState>().map(|state| state.pool.clone())
}

/// Wait up to 30 seconds for Qdrant init, returning the client once ready.
async fn wait_for_qdrant_client(app: &tauri::AppHandle) -> Option<qdrant_client::Qdrant> {
    if !wait_for_stage(app, qdrant_stage, Duration::from_secs(30), "Qdrant").await {
        return None;
    }
    app.try_state::<qdrant::QdrantState>()
        .map(|state| state.client.clone())
}

async fn wait_for_embedders(app: &tauri::AppHandle) -> Option<Arc<EmbedderState>> {
    if !wait_for_stage(app, embedders_stage, Duration::from_secs(60), "embedders").await {
        return None;
    }
    app.try_state::<Arc<EmbedderState>>()
        .map(|state| state.inner().clone())
}
