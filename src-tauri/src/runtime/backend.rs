use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex, RwLock};

use futures_util::FutureExt;
use qdrant_client::qdrant::{facet_value::Variant, Condition, FacetCountsBuilder, Filter};
use serde_json::json;
use sqlx::SqlitePool;
use tokio::runtime::Runtime;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};
use uuid::Uuid;

use crate::db;
use crate::mcp::{self, McpAppState, DEFAULT_MCP_PORT};
use crate::models::entities::{FileMetadata, JobStatus};
use crate::models::request::{EmbeddingOptions, RagQueryRequest, ToolPayload};
use crate::models::response::{
    ActiveJobsResponse, BackendStatusResponse, ConnectionInfo, CrawlResponse, DeleteResponse,
    EmbedWebsiteResponse, FileMetadataDto, MessageResponse, MetadataValuesResponse, RagResponse,
    ServerResponse, ServersResponse, ToolResponse, UploadJobEntry, UploadResponse,
    UserFilesResponse, WebsitesResponse,
};
use crate::models::{RepoItem, WebsiteItem};
use crate::qdrant::{self, BackendStatus, InstanceLock, QdrantState};
use crate::services::graph::{GraphService, STANDALONE_REPO};
use crate::services::ingestion;
use crate::services::ingestion::website::CrawlProgressEvent;
use crate::services::job_cleanup::cleanup_cancelled_job;
use crate::services::mcp_config;
use crate::services::qdrant_service::QdrantService;
use crate::services::{EmbedderState, IngestionService, RagService};
use crate::worker;
use crate::worker::progress::{now_iso, JobEventSink, JobProgressEvent, CANCELLED_MESSAGE};
use crate::worker::JobCancellation;

use super::paths;

#[derive(Debug, Clone)]
pub enum AppEvent {
    BackendStatus(BackendStatusResponse),
    JobQueued(JobProgressEvent),
    JobProgress(JobProgressEvent),
    JobFinished(JobProgressEvent),
    JobFailed(JobProgressEvent),
    JobCancelled(JobProgressEvent),
    CrawlProgress(CrawlProgressEvent),
}

pub struct BackendRuntime {
    pub data_dir: PathBuf,
    pub tokio_rt: Arc<Runtime>,
    events_tx: broadcast::Sender<AppEvent>,
    status: Arc<RwLock<BackendStatus>>,
    qdrant_child: Mutex<Option<Child>>,
    qdrant_state: Arc<RwLock<Option<QdrantState>>>,
    db_pool: Arc<RwLock<Option<SqlitePool>>>,
    embedders: Arc<RwLock<Option<Arc<EmbedderState>>>>,
    rag: Arc<RwLock<Option<Arc<RagService>>>>,
    mcp_port: Arc<RwLock<Option<u16>>>,
    cancel: CancellationToken,
    job_cancellations: JobCancellation,
    crawl_cancel: Arc<tokio::sync::Mutex<Option<CancellationToken>>>,
    _instance_lock: Mutex<Option<InstanceLock>>,
    wake_cb: Arc<RwLock<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl BackendRuntime {
    pub fn new(data_dir: PathBuf) -> Result<Arc<Self>, String> {
        let tokio_rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(4)
                .build()
                .map_err(|e| format!("failed to build tokio runtime: {e}"))?,
        );
        let (events_tx, _) = broadcast::channel(512);
        Ok(Arc::new(Self {
            data_dir,
            tokio_rt,
            events_tx,
            status: Arc::new(RwLock::new(BackendStatus::default())),
            qdrant_child: Mutex::new(None),
            qdrant_state: Arc::new(RwLock::new(None)),
            db_pool: Arc::new(RwLock::new(None)),
            embedders: Arc::new(RwLock::new(None)),
            rag: Arc::new(RwLock::new(None)),
            mcp_port: Arc::new(RwLock::new(None)),
            cancel: CancellationToken::new(),
            job_cancellations: JobCancellation::new(),
            crawl_cancel: Arc::new(tokio::sync::Mutex::new(None)),
            _instance_lock: Mutex::new(None),
            wake_cb: Arc::new(RwLock::new(None)),
        }))
    }

    pub fn set_wake_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.wake_cb.write() {
            *guard = Some(cb);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.events_tx.subscribe()
    }

    fn emit(&self, event: AppEvent) {
        let _ = self.events_tx.send(event);
        if let Ok(guard) = self.wake_cb.read() {
            if let Some(cb) = guard.as_ref() {
                cb();
            }
        }
    }

    fn publish_status(&self, update: impl FnOnce(&mut BackendStatus)) {
        let snapshot = {
            let Ok(mut guard) = self.status.write() else {
                return;
            };
            update(&mut guard);
            guard.clone()
        };
        self.emit(AppEvent::BackendStatus(self.build_status_response(&snapshot)));
    }

    fn build_status_response(&self, status: &BackendStatus) -> BackendStatusResponse {
        BackendStatusResponse {
            qdrant_ready: status.qdrant_ready,
            qdrant_error: status.qdrant_error.clone(),
            http_port: status.http_port,
            grpc_port: status.grpc_port,
            db_ready: status.db_ready,
            embedders_ready: status.embedders_ready,
            embedding_device: status.embedding_device.clone(),
            model_statuses: status.model_statuses.clone(),
            qdrant_storage_path: Some(paths::qdrant_storage_path(&self.data_dir).display().to_string()),
            sqlite_path: Some(paths::db_path(&self.data_dir).display().to_string()),
            logs_path: Some(paths::logs_dir(&self.data_dir).display().to_string()),
            logs_size_bytes: paths::logs_size_bytes(&self.data_dir),
            worker_ready: status.worker_ready,
        }
    }

    pub fn get_backend_status(&self) -> BackendStatusResponse {
        let snap = self.status.read().map(|g| g.clone()).unwrap_or_default();
        self.build_status_response(&snap)
    }

    pub fn graph_service(&self) -> Option<GraphService> {
        self.db_pool
            .read()
            .ok()
            .and_then(|g| g.clone())
            .map(GraphService::new)
    }

    pub fn qdrant_client(&self) -> Option<qdrant_client::Qdrant> {
        self.qdrant_state
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|q| q.client.clone()))
    }

    pub fn pool(&self) -> Result<SqlitePool, String> {
        self.db_pool
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "SQLite not initialized yet".to_string())
    }

    fn qdrant_svc(&self) -> Result<QdrantService, String> {
        self.qdrant_client()
            .map(QdrantService::new)
            .ok_or_else(|| "Qdrant not ready".to_string())
    }

    pub fn start_all(self: &Arc<Self>) {
        match qdrant::lock_data_dir_path(&self.data_dir) {
            Ok(lock) => {
                if let Ok(mut guard) = self._instance_lock.lock() {
                    *guard = Some(lock);
                }
            }
            Err(error) => {
                error!("Backend not started: {error}");
                self.publish_status(|s| s.qdrant_error = Some(error));
                return;
            }
        }

        // Start Qdrant sidecar
        match qdrant::start_with_data_dir(&self.data_dir) {
            Ok((http_port, grpc_port, child)) => {
                if let Ok(mut guard) = self.qdrant_child.lock() {
                    *guard = Some(child);
                }
                let rt = Arc::clone(self);
                self.tokio_rt.spawn(async move {
                    let res = async {
                        qdrant::wait_for_readyz(http_port).await?;
                        let client = qdrant::connect_grpc(grpc_port).await?;
                        qdrant::ensure_collections(&client).await?;
                        Ok::<_, String>(client)
                    }
                    .await;
                    match res {
                        Ok(client) => {
                            if let Ok(mut guard) = rt.qdrant_state.write() {
                                *guard = Some(QdrantState {
                                    client,
                                    http_port,
                                    grpc_port,
                                });
                            }
                            rt.publish_status(|s| {
                                s.qdrant_ready = true;
                                s.qdrant_error = None;
                                s.http_port = Some(http_port);
                                s.grpc_port = Some(grpc_port);
                            });
                        }
                        Err(error) => {
                            error!("Qdrant initialization failed: {error}");
                            rt.publish_status(|s| {
                                s.qdrant_ready = false;
                                s.qdrant_error = Some(error);
                            });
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
                self.publish_status(|s| {
                    s.qdrant_error = Some(format!(
                        "Qdrant failed to start: {summary}. See the app logs for details."
                    ));
                });
            }
        }

        // Start SQLite
        {
            let rt = Arc::clone(self);
            let db_file = paths::db_path(&self.data_dir);
            self.tokio_rt.spawn(async move {
                match db::init_at_path(&db_file).await {
                    Ok(pool) => {
                        if let Ok(mut guard) = rt.db_pool.write() {
                            *guard = Some(pool);
                        }
                        rt.publish_status(|s| s.db_ready = true);
                    }
                    Err(error) => error!("SQLite initialization failed: {error}"),
                }
            });
        }

        // Load ONNX embedders
        match EmbedderState::default_models_dir() {
            Ok(model_dir) => {
                let rt = Arc::clone(self);
                self.tokio_rt.spawn(async move {
                    let dir = model_dir.clone();
                    let result = tokio::task::spawn_blocking(move || EmbedderState::load(&dir)).await;
                    match result {
                        Ok(Ok(mut state)) => {
                            let rt_cb = Arc::clone(&rt);
                            state.on_device_change(Arc::new(move || {
                                if let Some(models) = rt_cb.embedders.read().ok().and_then(|g| g.clone()) {
                                    rt_cb.publish_status(|s| {
                                        s.embedding_device = Some(models.device_mode().to_owned());
                                        s.model_statuses = models.model_statuses();
                                    });
                                }
                            }));
                            let device_mode = state.device_mode().to_string();
                            let model_statuses = state.model_statuses();
                            if let Ok(mut guard) = rt.embedders.write() {
                                *guard = Some(Arc::new(state));
                            }
                            rt.publish_status(|s| {
                                s.embedders_ready = true;
                                s.embedding_device = Some(device_mode);
                                s.model_statuses = model_statuses;
                            });
                        }
                        Ok(Err(error)) => {
                            error!("Embedder model load failed from {}: {error:#}", model_dir.display());
                        }
                        Err(error) => {
                            error!("Embedder model loading task failed: {error}");
                        }
                    }
                });
            }
            Err(error) => error!("Embedder models_dir resolution failed: {error}"),
        }

        // Orchestrate MCP + background worker once DB, Qdrant, and embedders are ready
        let rt = Arc::clone(self);
        self.tokio_rt.spawn(async move {
            let Some(pool) = rt.wait_for_pool().await else {
                error!("Worker/MCP not started: SQLite not ready");
                return;
            };
            let Some(qdrant_client) = rt.wait_for_qdrant().await else {
                error!("Worker/MCP not started: Qdrant not ready");
                return;
            };
            let Some(embedders) = rt.wait_for_embedders().await else {
                error!("Worker/MCP not started: EmbedderState not ready");
                return;
            };
            let models_dir = match EmbedderState::default_models_dir() {
                Ok(d) => d,
                Err(e) => {
                    error!("Worker/MCP not started: models_dir failed: {e}");
                    return;
                }
            };
            let qdrant_service = QdrantService::new(qdrant_client);
            let rag = Arc::new(RagService::new(embedders.clone(), qdrant_service.clone()));
            if let Ok(mut guard) = rt.rag.write() {
                *guard = Some(rag.clone());
            }

            let mcp_state = Arc::new(McpAppState::new(pool.clone(), rag));
            match mcp::start(mcp_state, rt.cancel.child_token()).await {
                Ok((port, _handle)) => {
                    if let Ok(mut guard) = rt.mcp_port.write() {
                        *guard = Some(port);
                    }
                    info!("MCP endpoint started on port {port}");
                }
                Err(e) => error!("MCP endpoint failed to start: {e}"),
            }

            let ingestion = match IngestionService::new(
                embedders,
                qdrant_service.clone(),
                pool.clone(),
                &models_dir,
            ) {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    error!("Worker not started: IngestionService init failed: {e:#}");
                    return;
                }
            };
            let registry = ingestion.build_task_registry();
            let rt_ev = Arc::clone(&rt);
            let sink: JobEventSink = Arc::new(move |name, ev| {
                let app_ev = match name {
                    "job_queued" => AppEvent::JobQueued(ev.clone()),
                    "job_finished" => AppEvent::JobFinished(ev.clone()),
                    "job_failed" => AppEvent::JobFailed(ev.clone()),
                    "job_cancelled" => AppEvent::JobCancelled(ev.clone()),
                    _ => AppEvent::JobProgress(ev.clone()),
                };
                rt_ev.emit(app_ev);
            });
            let _join = worker::start_with_sink(
                pool,
                registry,
                rt.cancel.clone(),
                Some(sink),
                Some(qdrant_service),
                rt.job_cancellations.clone(),
            );
            rt.publish_status(|s| s.worker_ready = true);
        });
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
        if let Ok(mut guard) = self.qdrant_child.lock() {
            qdrant::shutdown_child(&mut guard, &self.data_dir);
        }
    }

    pub fn is_data_dir_locked(&self) -> bool {
        self._instance_lock.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    async fn wait_for_pool(&self) -> Option<SqlitePool> {
        for _ in 0..100 {
            if self.cancel.is_cancelled() {
                return None;
            }
            if let Ok(g) = self.db_pool.read() {
                if let Some(p) = g.as_ref() {
                    return Some(p.clone());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        None
    }

    async fn wait_for_qdrant(&self) -> Option<qdrant_client::Qdrant> {
        for _ in 0..300 {
            if self.cancel.is_cancelled() {
                return None;
            }
            if let Ok(g) = self.qdrant_state.read() {
                if let Some(q) = g.as_ref() {
                    return Some(q.client.clone());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        None
    }

    async fn wait_for_embedders(&self) -> Option<Arc<EmbedderState>> {
        for _ in 0..600 {
            if self.cancel.is_cancelled() {
                return None;
            }
            if let Ok(g) = self.embedders.read() {
                if let Some(e) = g.as_ref() {
                    return Some(e.clone());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        None
    }

    pub async fn rag_query(&self, payload: RagQueryRequest) -> Result<RagResponse, String> {
        let rag = self
            .rag
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "rag service not ready".to_string())?;
        rag.run_rag_query(&[payload])
            .await
            .map_err(|e| format!("rag query failed: {e:#}"))
    }

    pub async fn get_metadata_values(
        &self,
        collection_name: &str,
        key: &str,
    ) -> Result<MetadataValuesResponse, String> {
        let svc = self.qdrant_svc()?;
        let values = svc
            .get_metadata_values_by_key(collection_name, key, None)
            .await
            .map_err(|e| format!("metadata values: {e:#}"))?;
        Ok(MetadataValuesResponse {
            values: values
                .into_iter()
                .map(|v| match v {
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                })
                .collect(),
        })
    }

    pub async fn upload_repo_zip(
        &self,
        paths: &[String],
        embedding_options: &EmbeddingOptions,
    ) -> Result<UploadResponse, String> {
        self.enqueue_upload_jobs(
            paths,
            embedding_options,
            "process_zip",
            |orig_name, dest_path, job_id, options| {
                let mut opts = options.clone();
                if opts.collection.as_deref().unwrap_or("codebase") == "codebase" {
                    let needs_default = opts
                        .repo_name
                        .as_ref()
                        .map(|s| s.trim().is_empty())
                        .unwrap_or(true);
                    if needs_default {
                        let default_name =
                            crate::services::ingestion_service::repo_name_from_zip_filename(
                                orig_name,
                            );
                        if !default_name.is_empty() {
                            opts.repo_name = Some(default_name);
                        }
                    }
                }
                json!({
                    "zip_path": dest_path.to_string_lossy(),
                    "zip_filename": orig_name,
                    "storage_object_id": job_id,
                    "embedding_options": opts,
                })
            },
        )
        .await
    }

    pub async fn upload_documents(
        &self,
        paths: &[String],
        embedding_options: &EmbeddingOptions,
    ) -> Result<UploadResponse, String> {
        self.enqueue_upload_jobs(
            paths,
            embedding_options,
            "process_documents_upload",
            |_orig_name, dest_path, job_id, options| {
                json!({
                    "path": dest_path.to_string_lossy(),
                    "storage_object_id": job_id,
                    "collection": options.collection.clone(),
                    "group": options.group.clone(),
                    "metadata": options.metadata.clone(),
                })
            },
        )
        .await
    }

    pub async fn upload_code_files(
        &self,
        paths: &[String],
        embedding_options: &EmbeddingOptions,
    ) -> Result<UploadResponse, String> {
        self.enqueue_upload_jobs(
            paths,
            embedding_options,
            "process_code_file_upload",
            |_orig_name, dest_path, job_id, options| {
                json!({
                    "path": dest_path.to_string_lossy(),
                    "storage_object_id": job_id,
                    "collection": options.collection.clone(),
                    "repo_name": options.repo_name.clone(),
                    "metadata": options.metadata.clone(),
                })
            },
        )
        .await
    }

    async fn enqueue_upload_jobs(
        &self,
        input_paths: &[String],
        embedding_options: &EmbeddingOptions,
        task_name: &str,
        task_params_for: impl Fn(&str, &Path, &str, &EmbeddingOptions) -> serde_json::Value,
    ) -> Result<UploadResponse, String> {
        let pool = self.pool()?;
        let now = now_iso();
        let collection = embedding_options
            .collection
            .clone()
            .unwrap_or_else(|| "general".to_string());
        let mut entries = Vec::with_capacity(input_paths.len());
        let mut errors = Vec::new();

        for p in input_paths {
            let uploads = paths::uploads_dir(&self.data_dir)?;
            let source = PathBuf::from(p);
            let orig_name = source
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload.bin")
                .to_string();
            let job_id = Uuid::new_v4();
            let dest_path = uploads.join(format!("{job_id}_{orig_name}"));
            if let Err(e) = std::fs::copy(&source, &dest_path) {
                errors.push(format!("copy {p} to {}: {e}", dest_path.display()));
                continue;
            }
            let job_id_str = job_id.to_string();
            let task_params =
                task_params_for(&orig_name, &dest_path, &job_id_str, embedding_options);
            let task_params_str =
                serde_json::to_string(&task_params).unwrap_or_else(|_| "{}".to_string());
            if let Err(e) = sqlx::query(
                "INSERT INTO job_status (job_id, status, created_at, updated_at, progress_percentage, task_name, task_params, storage_object_id, file_name) \
                 VALUES (?, 'PENDING', ?, ?, 0, ?, ?, ?, ?)",
            )
            .bind(&job_id_str)
            .bind(&now)
            .bind(&now)
            .bind(task_name)
            .bind(&task_params_str)
            .bind(&job_id_str)
            .bind(&orig_name)
            .execute(&pool)
            .await
            {
                errors.push(format!("insert job_status: {e}"));
                let _ = std::fs::remove_file(&dest_path);
                continue;
            }
            let repo_name = task_params
                .pointer("/embedding_options/repo_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    task_params
                        .get("repo_name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .or_else(|| {
                    if task_name == "process_zip" {
                        Some(crate::services::ingestion_service::repo_name_from_zip_filename(
                            &orig_name,
                        ))
                    } else {
                        embedding_options.repo_name.clone()
                    }
                });
            let size_bytes = std::fs::metadata(&source).ok().map(|m| m.len() as i64);
            let file_type = source
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("bin")
                .to_string();
            let _ = sqlx::query(
                "INSERT INTO file_metadata \
                 (storage_object_id, full_path, file_type, size_bytes, repo_name, group_id, status, created_at, collection) \
                 VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?)",
            )
            .bind(&job_id_str)
            .bind(&orig_name)
            .bind(&file_type)
            .bind(size_bytes)
            .bind(repo_name)
            .bind(embedding_options.group.clone())
            .bind(&now)
            .bind(&collection)
            .execute(&pool)
            .await;

            self.emit(AppEvent::JobQueued(JobProgressEvent::new(
                job_id_str.clone(),
                0,
                "PENDING",
                Some(orig_name.clone()),
                Some("Queued".to_string()),
            )));
            entries.push(UploadJobEntry {
                filename: orig_name,
                job_id: job_id_str,
                collection: collection.clone(),
                status: "PENDING".to_string(),
            });
        }

        let message = if errors.is_empty() {
            format!("Queued {} job(s)", entries.len())
        } else {
            format!(
                "Queued {} job(s); {} error(s): {}",
                entries.len(),
                errors.len(),
                errors.join("; ")
            )
        };
        Ok(UploadResponse {
            message,
            jobs: entries,
            errors,
        })
    }

    pub async fn get_active_jobs(&self) -> Result<ActiveJobsResponse, String> {
        let pool = self.pool()?;
        let rows = sqlx::query_as::<_, JobStatus>(
            "SELECT * FROM job_status WHERE status IN ('PENDING', 'RUNNING') ORDER BY created_at ASC",
        )
        .fetch_all(&pool)
        .await
        .map_err(|e| format!("querying active jobs: {e}"))?;
        let total = rows.len() as i64;
        Ok(ActiveJobsResponse {
            jobs: rows,
            total_count: total,
        })
    }

    pub async fn cancel_job(&self, job_id: &str) -> Result<(), String> {
        let pool = self.pool()?;
        let now = now_iso();
        let pending = sqlx::query(
            "UPDATE job_status SET status = 'CANCELLED', error_message = ?, updated_at = ? \
             WHERE job_id = ? AND status = 'PENDING'",
        )
        .bind(CANCELLED_MESSAGE)
        .bind(&now)
        .bind(job_id)
        .execute(&pool)
        .await
        .map_err(|e| format!("cancelling pending job: {e}"))?;

        let job = sqlx::query_as::<_, JobStatus>("SELECT * FROM job_status WHERE job_id = ?")
            .bind(job_id)
            .fetch_optional(&pool)
            .await
            .map_err(|e| format!("querying job_status: {e}"))?
            .ok_or_else(|| format!("job {job_id} not found"))?;

        if pending.rows_affected() == 1 {
            let params = job
                .task_params
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(serde_json::Value::Null);
            let qdrant = self.qdrant_svc().ok();
            let _ = cleanup_cancelled_job(
                qdrant.as_ref(),
                &pool,
                job.task_name.as_deref().unwrap_or_default(),
                &params,
            )
            .await;
            self.emit(AppEvent::JobCancelled(JobProgressEvent::new(
                job_id,
                100,
                "CANCELLED",
                job.file_name,
                Some(CANCELLED_MESSAGE.to_string()),
            )));
            return Ok(());
        }
        if job.status == "CANCELLED" {
            return Ok(());
        }
        if job.status != "RUNNING" {
            return Err(format!("job {job_id} is not active (status: {})", job.status));
        }
        let running = sqlx::query(
            "UPDATE job_status SET status = 'CANCELLED', error_message = ?, updated_at = ? \
             WHERE job_id = ? AND status = 'RUNNING'",
        )
        .bind(CANCELLED_MESSAGE)
        .bind(&now)
        .bind(job_id)
        .execute(&pool)
        .await
        .map_err(|e| format!("cancelling running job: {e}"))?;
        if running.rows_affected() == 0 {
            let current: Option<String> =
                sqlx::query_scalar("SELECT status FROM job_status WHERE job_id = ?")
                    .bind(job_id)
                    .fetch_optional(&pool)
                    .await
                    .map_err(|e| format!("querying job_status: {e}"))?;
            return match current.as_deref() {
                Some("CANCELLED") => Ok(()),
                Some(status) => Err(format!("job {job_id} already {status}")),
                None => Err(format!("job {job_id} not found")),
            };
        }
        self.job_cancellations.cancel(job_id);
        Ok(())
    }

    pub async fn get_files(&self) -> Result<UserFilesResponse, String> {
        let svc = self.qdrant_svc()?;
        let _ = svc.repair_empty_repo_names_from_zip("codebase").await;
        let mut repo_names: std::collections::BTreeSet<String> = svc
            .get_metadata_values_by_key("codebase", "repo_name", None)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| match v {
                serde_json::Value::String(s) if !s.is_empty() => Some(s),
                _ => None,
            })
            .collect();

        let pool = self.pool()?;
        let completed_codebase = sqlx::query_as::<_, FileMetadata>(
            "SELECT * FROM file_metadata WHERE status = 'completed' AND collection = 'codebase'",
        )
        .fetch_all(&pool)
        .await
        .map_err(|e| format!("querying file_metadata: {e}"))?;
        for f in &completed_codebase {
            if let Some(rn) = f.repo_name.as_ref().filter(|s| !s.is_empty()) {
                repo_names.insert(rn.clone());
            }
        }
        let meta_by_repo: std::collections::HashMap<&str, &FileMetadata> = completed_codebase
            .iter()
            .filter_map(|f| f.repo_name.as_ref().map(|n| (n.as_str(), f)))
            .collect();
        let repos: Vec<RepoItem> = repo_names
            .into_iter()
            .map(|repo_name| {
                let m = meta_by_repo.get(repo_name.as_str());
                RepoItem {
                    repo_name,
                    created_at: m.and_then(|x| x.created_at.clone()),
                    storage_object_id: m.map(|x| x.storage_object_id.clone()),
                }
            })
            .collect();

        let completed_docs = sqlx::query_as::<_, FileMetadata>(
            "SELECT * FROM file_metadata WHERE status = 'completed' AND collection = 'general'",
        )
        .fetch_all(&pool)
        .await
        .map_err(|e| format!("querying file_metadata for docs: {e}"))?;
        let mut documents: Vec<FileMetadataDto> = completed_docs
            .iter()
            .filter(|f| f.filename().is_some())
            .map(FileMetadataDto::from_entity)
            .collect();
        documents.sort_by(|a, b| {
            b.created_at
                .as_deref()
                .unwrap_or("")
                .cmp(a.created_at.as_deref().unwrap_or(""))
        });
        Ok(UserFilesResponse { repos, documents })
    }

    pub async fn delete_repo(&self, repo_name: &str) -> Result<DeleteResponse, String> {
        let filter = Filter::must([Condition::matches("repo_name", repo_name.to_string())]);
        self.qdrant_svc()?
            .delete_items("codebase", None, Some(filter))
            .await
            .map_err(|e| format!("delete repo vectors: {e:#}"))?;
        let pool = self.pool()?;
        sqlx::query("DELETE FROM file_metadata WHERE repo_name = ? AND status = 'completed'")
            .bind(repo_name)
            .execute(&pool)
            .await
            .map_err(|e| format!("deleting file_metadata: {e}"))?;
        GraphService::spawn_delete_repo_background(pool, repo_name.to_string()).await;
        Ok(DeleteResponse { deleted: true })
    }

    pub async fn delete_document(&self, storage_object_id: &str) -> Result<DeleteResponse, String> {
        let pool = self.pool()?;
        let row = sqlx::query_as::<_, FileMetadata>(
            "SELECT * FROM file_metadata WHERE storage_object_id = ?",
        )
        .bind(storage_object_id)
        .fetch_optional(&pool)
        .await
        .map_err(|e| format!("querying file_metadata: {e}"))?;
        let Some(row) = row else {
            return Ok(DeleteResponse { deleted: false });
        };
        if let Some(file_name) = row.filename() {
            let mut name_matches = vec![Condition::matches("file_name", file_name.to_string())];
            if let Ok(job_id) = Uuid::parse_str(&row.storage_object_id) {
                name_matches.push(Condition::matches(
                    "file_name",
                    format!("{}_{file_name}", job_id.simple()),
                ));
            }
            let mut must = vec![Condition::from(Filter::should(name_matches))];
            if let Some(group) = row.group_id.as_deref().filter(|g| !g.is_empty()) {
                must.push(Condition::matches("group", group.to_string()));
            }
            let collection = row.collection.as_deref().unwrap_or("general");
            self.qdrant_svc()?
                .delete_items(collection, None, Some(Filter::must(must)))
                .await
                .map_err(|e| format!("delete document vectors: {e:#}"))?;
            if collection == "codebase" {
                let graph = GraphService::new(pool.clone());
                let repo = row
                    .repo_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(STANDALONE_REPO);
                let resolved_path = graph
                    .resolve_existing_file_path(repo, file_name)
                    .await
                    .unwrap_or_else(|_| file_name.to_string());
                graph
                    .delete_file(repo, &resolved_path)
                    .await
                    .map_err(|e| format!("deleting file graph: {e:#}"))?;
            }
        }
        sqlx::query("DELETE FROM file_metadata WHERE storage_object_id = ?")
            .bind(&row.storage_object_id)
            .execute(&pool)
            .await
            .map_err(|e| format!("deleting file_metadata: {e}"))?;
        Ok(DeleteResponse { deleted: true })
    }

    pub async fn delete_group(&self, group_name: &str) -> Result<DeleteResponse, String> {
        let filter = Filter {
            must: vec![Condition::matches("group", group_name.to_string())],
            must_not: vec![Condition::matches("doc_type", "website".to_string())],
            ..Default::default()
        };
        self.qdrant_svc()?
            .delete_items("general", None, Some(filter))
            .await
            .map_err(|e| format!("delete group vectors: {e:#}"))?;
        let pool = self.pool()?;
        sqlx::query(
            "DELETE FROM file_metadata WHERE group_id = ? AND status = 'completed' AND collection = 'general'",
        )
        .bind(group_name)
        .execute(&pool)
        .await
        .map_err(|e| format!("deleting file_metadata: {e}"))?;
        Ok(DeleteResponse { deleted: true })
    }

    pub async fn clear_user_collection(
        &self,
        collection_name: &str,
    ) -> Result<DeleteResponse, String> {
        if !["codebase", "general"].contains(&collection_name) {
            return Err("collection_name must be 'codebase' or 'general'".to_string());
        }
        if collection_name == "codebase" {
            let client = self
                .qdrant_client()
                .ok_or_else(|| "Qdrant not ready".to_string())?;
            qdrant::recreate_collection(&client, "codebase")
                .await
                .map_err(|e| format!("clear collection vectors: {e}"))?;
        } else {
            let mut filter = Filter::default();
            filter
                .must_not
                .push(Condition::matches("doc_type", "website".to_string()));
            self.qdrant_svc()?
                .delete_items(collection_name, None, Some(filter))
                .await
                .map_err(|e| format!("clear collection vectors: {e:#}"))?;
        }
        let pool = self.pool()?;
        sqlx::query("DELETE FROM file_metadata WHERE collection = ?")
            .bind(collection_name)
            .execute(&pool)
            .await
            .map_err(|e| format!("deleting file_metadata for collection: {e}"))?;
        if collection_name == "codebase" {
            GraphService::spawn_clear_all_background(pool).await;
        }
        Ok(DeleteResponse { deleted: true })
    }

    pub async fn get_websites(&self) -> Result<WebsitesResponse, String> {
        let client = self
            .qdrant_client()
            .ok_or_else(|| "Qdrant not ready".to_string())?;
        let resp = client
            .facet(
                FacetCountsBuilder::new("general", "website_key")
                    .filter(Filter::must([Condition::matches(
                        "doc_type",
                        "website".to_string(),
                    )]))
                    .limit(10_000),
            )
            .await
            .map_err(|e| format!("facet website_key: {e}"))?;
        let mut by_url: std::collections::HashMap<String, (String, String, i64, String)> =
            std::collections::HashMap::new();
        for hit in resp.hits {
            let key_str = match hit.value {
                Some(ref fv) => match fv.variant {
                    Some(Variant::StringValue(ref s)) => s.clone(),
                    _ => continue,
                },
                None => continue,
            };
            if let Ok(parts) = serde_json::from_str::<Vec<String>>(&key_str) {
                if parts.len() >= 3 {
                    let entry = by_url
                        .entry(parts[0].clone())
                        .or_insert_with(|| (parts[0].clone(), parts[1].clone(), 0, parts[2].clone()));
                    entry.2 += hit.count as i64;
                    if parts[2] > entry.3 {
                        entry.1 = parts[1].clone();
                        entry.3 = parts[2].clone();
                    }
                }
            }
        }
        let mut websites: Vec<WebsiteItem> = by_url
            .into_values()
            .map(|(url, group, chunk_count, embedded_at)| WebsiteItem {
                url,
                group,
                chunk_count,
                embedded_at,
            })
            .collect();
        websites.sort_by(|a, b| a.url.cmp(&b.url));
        Ok(WebsitesResponse { websites })
    }

    pub async fn delete_website(&self, url: &str) -> Result<DeleteResponse, String> {
        let filter = Filter::must([
            Condition::matches("doc_type", "website".to_string()),
            Condition::matches("url", url.to_string()),
        ]);
        self.qdrant_svc()?
            .delete_items("general", None, Some(filter))
            .await
            .map_err(|e| format!("delete website vectors: {e:#}"))?;
        Ok(DeleteResponse { deleted: true })
    }

    pub async fn delete_website_group(&self, group_name: &str) -> Result<DeleteResponse, String> {
        let filter = Filter::must([
            Condition::matches("doc_type", "website".to_string()),
            Condition::matches("group", group_name.to_string()),
        ]);
        self.qdrant_svc()?
            .delete_items("general", None, Some(filter))
            .await
            .map_err(|e| format!("delete website group vectors: {e:#}"))?;
        Ok(DeleteResponse { deleted: true })
    }

    pub async fn clear_websites(&self) -> Result<DeleteResponse, String> {
        let filter = Filter::must([Condition::matches("doc_type", "website".to_string())]);
        self.qdrant_svc()?
            .delete_items("general", None, Some(filter))
            .await
            .map_err(|e| format!("clear website vectors: {e:#}"))?;
        Ok(DeleteResponse { deleted: true })
    }

    pub fn mcp_port(&self) -> u16 {
        self.mcp_port
            .read()
            .ok()
            .and_then(|g| *g)
            .unwrap_or(DEFAULT_MCP_PORT)
    }

    pub async fn get_mcp_servers(&self) -> Result<ServersResponse, String> {
        mcp_config::list_servers(&self.pool()?).await
    }

    pub async fn create_mcp_server(
        &self,
        name: String,
        description: Option<String>,
    ) -> Result<ServerResponse, String> {
        mcp_config::create_server(&self.pool()?, name, description).await
    }

    pub async fn get_mcp_server(&self, server_id: &str) -> Result<ServerResponse, String> {
        mcp_config::get_server(&self.pool()?, server_id).await
    }

    pub async fn delete_mcp_server(&self, server_id: &str) -> Result<MessageResponse, String> {
        mcp_config::delete_server(&self.pool()?, server_id).await
    }

    pub async fn create_mcp_tool(
        &self,
        server_id: &str,
        tool_data: ToolPayload,
    ) -> Result<ToolResponse, String> {
        mcp_config::create_tool(&self.pool()?, server_id, tool_data).await
    }

    pub async fn update_mcp_tool(
        &self,
        server_id: &str,
        tool_id: &str,
        tool_data: ToolPayload,
    ) -> Result<ToolResponse, String> {
        mcp_config::update_tool(&self.pool()?, server_id, tool_id, tool_data).await
    }

    pub async fn delete_mcp_tool(
        &self,
        server_id: &str,
        tool_id: &str,
    ) -> Result<MessageResponse, String> {
        mcp_config::delete_tool(&self.pool()?, server_id, tool_id).await
    }

    pub async fn toggle_mcp_tool(
        &self,
        server_id: &str,
        tool_id: &str,
        active: bool,
    ) -> Result<ToolResponse, String> {
        mcp_config::toggle_tool(&self.pool()?, server_id, tool_id, active).await
    }

    pub async fn get_mcp_connection_info(&self, server_id: &str) -> Result<ConnectionInfo, String> {
        mcp_config::connection_info(&self.pool()?, server_id, self.mcp_port()).await
    }

    pub async fn crawl_website(
        self: &Arc<Self>,
        url: String,
        depth: usize,
        same_domain_only: bool,
        render_javascript: bool,
    ) -> Result<CrawlResponse, String> {
        ingestion::website::clear_html_cache();
        let cancellation = CancellationToken::new();
        *self.crawl_cancel.lock().await = Some(cancellation.clone());
        let rt_ev = Arc::clone(self);
        let on_progress: ingestion::website::CrawlProgressCallback =
            Arc::new(move |ev: CrawlProgressEvent| {
                rt_ev.emit(AppEvent::CrawlProgress(ev));
            });
        let result = AssertUnwindSafe(
            ingestion::website::crawl_website_with_options_and_cancellation(
                &url,
                depth,
                same_domain_only,
                render_javascript,
                Some(cancellation),
                Some(on_progress),
            ),
        )
        .catch_unwind()
        .await;
        self.crawl_cancel.lock().await.take();
        let result = match result {
            Ok(r) => r,
            Err(payload) => Err(anyhow::anyhow!(
                "crawl panicked: {}",
                crate::panic_payload_to_string(&payload)
            )),
        };
        let urls = result.map_err(|e| {
            ingestion::website::clear_html_cache();
            format!("crawling {url}: {e:#}")
        })?;
        let count = urls.len() as i64;
        Ok(CrawlResponse { urls, count })
    }

    pub async fn cancel_website_crawl(&self) {
        if let Some(token) = self.crawl_cancel.lock().await.as_ref() {
            token.cancel();
        }
        ingestion::website::clear_html_cache();
    }

    pub fn clear_website_cache(&self) {
        ingestion::website::clear_html_cache();
    }

    pub async fn embed_website(
        &self,
        urls: Vec<String>,
        group: String,
        render_javascript: bool,
        chunk_size: i64,
        chunk_overlap: i64,
    ) -> Result<EmbedWebsiteResponse, String> {
        ingestion::website::validate_chunk_options(chunk_size, chunk_overlap)?;
        let normalized_urls: Vec<String> = urls
            .iter()
            .filter_map(|u| ingestion::website::normalize_website_url(u).ok())
            .collect();
        if normalized_urls.is_empty() {
            return Err("no valid website URLs to embed".to_string());
        }
        let pool = self.pool()?;
        let job_id = Uuid::new_v4().to_string();
        let now = now_iso();
        let display_name = normalized_urls
            .first()
            .cloned()
            .unwrap_or_else(|| "website".to_string());
        let task_params = json!({
            "urls": normalized_urls,
            "group": group,
            "render_javascript": render_javascript,
            "chunk_size": chunk_size,
            "chunk_overlap": chunk_overlap,
        });
        let params_str = serde_json::to_string(&task_params).unwrap_or_else(|_| "{}".to_string());
        sqlx::query(
            "INSERT INTO job_status (job_id, status, created_at, updated_at, progress_percentage, task_name, task_params, file_name) \
             VALUES (?, 'PENDING', ?, ?, 0, ?, ?, ?)",
        )
        .bind(&job_id)
        .bind(&now)
        .bind(&now)
        .bind("process_website_scrape")
        .bind(&params_str)
        .bind(&display_name)
        .execute(&pool)
        .await
        .map_err(|e| format!("inserting job_status: {e}"))?;
        self.emit(AppEvent::JobQueued(JobProgressEvent::new(
            job_id.clone(),
            0,
            "PENDING",
            Some(display_name),
            Some("Queued".to_string()),
        )));
        Ok(EmbedWebsiteResponse {
            job_id,
            url_count: normalized_urls.len() as i64,
        })
    }
}

impl Drop for BackendRuntime {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Ok(mut guard) = self.qdrant_child.lock() {
            qdrant::shutdown_child(&mut guard, &self.data_dir);
        }
    }
}
