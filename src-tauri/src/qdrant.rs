use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Seek, SeekFrom},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, RwLock},
    time::Duration,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::models::response::{BackendStatusResponse, ModelStatusResponse};
use qdrant_client::qdrant::{
    vectors_config, CreateCollectionBuilder, CreateFieldIndexCollectionBuilder, Distance,
    FieldType, KeywordIndexParamsBuilder, Modifier, PayloadSchemaType, SparseIndexConfig,
    SparseVectorConfig, SparseVectorParams, VectorParams, VectorParamsMap, VectorsConfig,
};
use qdrant_client::Qdrant;
use tauri::{AppHandle, Emitter, Manager};
use tracing::{error, info, warn};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

/// Linux: the kernel sends Qdrant SIGTERM when the app process dies, even
/// when the app is killed or crashes.
#[cfg(target_os = "linux")]
fn set_parent_death_signal(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: prctl is async-signal-safe and touches no parent state.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// Windows: put Qdrant in a job that is killed when its last handle closes.
/// The handle is never closed here, so Windows closes it when the app exits.
#[cfg(windows)]
fn assign_kill_on_close_job(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: plain Win32 calls on a job handle created here and the live
    // child's process handle; `info` outlives the call that reads it.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            warn!(
                "could not create a job object for Qdrant: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let configured = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0;
        if !configured || AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
            warn!(
                "could not tie Qdrant to the app lifetime: {}",
                std::io::Error::last_os_error()
            );
            CloseHandle(job);
        }
    }
}

/// Exclusive lock on the app data folder, held for the app's lifetime.
pub struct InstanceLock(pub File);

pub const ALREADY_RUNNING: &str =
    "MCP Nano is already running. Close the other copy, then start MCP Nano again.";

/// Lock the data folder so a second copy of the app cannot start Qdrant on
/// the same storage or stop the first copy's Qdrant. The OS releases the lock
/// when the process exits, however it exits.
pub fn lock_data_dir(app: &AppHandle) -> Result<InstanceLock, String> {
    let path = data_dir(app)?.join("instance.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| format!("failed to open {}: {error}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(InstanceLock(file)),
        Err(TryLockError::WouldBlock) => Err(ALREADY_RUNNING.to_string()),
        Err(TryLockError::Error(error)) => {
            Err(format!("failed to lock {}: {error}", path.display()))
        }
    }
}

/// Owns the Qdrant sidecar so it is killed on app exit.
pub struct QdrantChild(pub Mutex<Option<Child>>);

/// Frontend-facing readiness (managed state + `backend_status` events).
#[derive(Debug, Clone, Default)]
pub struct BackendStatus {
    pub qdrant_ready: bool,
    pub qdrant_error: Option<String>,
    pub startup_error: Option<String>,
    pub http_port: Option<u16>,
    pub grpc_port: Option<u16>,
    pub db_ready: bool,
    pub embedders_ready: bool,
    pub embedding_device: Option<String>,
    pub model_statuses: Vec<ModelStatusResponse>,
    pub worker_ready: bool,
}

pub struct BackendStatusState(pub RwLock<BackendStatus>);

// Must match the dense embedder output size (Snowflake/snowflake-arctic-embed-xs).
pub const EMBEDDING_DIM: u64 = 384;

/// Prefetch overfetch multiplier for hybrid RRF (docs recommend prefetch > final limit).
pub const PREFETCH_OVERFETCH: u64 = 4;

const COLLECTIONS: [&str; 2] = ["codebase", "general"];

/// Payload indexes. `is_tenant` marks primary partition keys for filtered HNSW.
const PAYLOAD_INDEXES: [(&str, &str, FieldType, bool); 18] = [
    ("codebase", "repo_name", FieldType::Keyword, true),
    ("codebase", "path", FieldType::Keyword, false),
    ("codebase", "symbol", FieldType::Keyword, false),
    ("codebase", "qualified_symbol", FieldType::Keyword, false),
    ("codebase", "node_id", FieldType::Keyword, false),
    ("codebase", "calls", FieldType::Keyword, false),
    ("codebase", "class_name", FieldType::Keyword, false),
    ("codebase", "interface_name", FieldType::Keyword, false),
    ("codebase", "file_name", FieldType::Keyword, false),
    ("codebase", "chunk_index", FieldType::Integer, false),
    ("codebase", "created_at", FieldType::Datetime, false),
    ("general", "file_name", FieldType::Keyword, false),
    ("general", "group", FieldType::Keyword, true),
    ("general", "url", FieldType::Keyword, false),
    ("general", "website_key", FieldType::Keyword, false),
    ("general", "zip_filename", FieldType::Keyword, false),
    ("general", "doc_type", FieldType::Keyword, false),
    ("general", "created_at", FieldType::Datetime, false),
];

pub struct QdrantState {
    pub client: Qdrant,
    pub http_port: u16,
    pub grpc_port: u16,
}

/// Shared hybrid collection create config (dense Cosine + sparse BM25 with IDF).
pub fn hybrid_collection_builder(name: &str, dense_dim: u64) -> CreateCollectionBuilder {
    let mut dense_map = HashMap::new();
    dense_map.insert(
        "dense".to_string(),
        VectorParams {
            size: dense_dim,
            distance: Distance::Cosine as i32,
            ..Default::default()
        },
    );

    let mut sparse_map = HashMap::new();
    sparse_map.insert(
        "sparse".to_string(),
        SparseVectorParams {
            index: Some(SparseIndexConfig {
                on_disk: Some(false),
                ..Default::default()
            }),
            modifier: Some(Modifier::Idf as i32),
        },
    );

    CreateCollectionBuilder::new(name)
        .vectors_config(VectorsConfig {
            config: Some(vectors_config::Config::ParamsMap(VectorParamsMap {
                map: dense_map,
            })),
        })
        .sparse_vectors_config(SparseVectorConfig { map: sparse_map })
}

fn available_port() -> Result<u16, String> {
    TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("failed to reserve a Qdrant port: {error}"))?
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("failed to read the reserved Qdrant port: {error}"))
}

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(|error| format!("failed to resolve application data directory: {error}"))?;
    fs::create_dir_all(&dir)
        .map_err(|error| format!("failed to create application data directory: {error}"))?;
    Ok(dir)
}

pub fn storage_path(app: &AppHandle) -> Result<PathBuf, String> {
    let storage = data_dir(app)?.join("qdrant");
    fs::create_dir_all(&storage)
        .map_err(|error| format!("failed to create Qdrant storage directory: {error}"))?;
    Ok(storage)
}

fn pidfile_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(data_dir(app)?.join("qdrant.pid"))
}

fn write_pidfile(app: &AppHandle, pid: u32) -> Result<(), String> {
    let path = pidfile_path(app)?;
    fs::write(&path, pid.to_string()).map_err(|e| format!("failed to write qdrant pidfile: {e}"))
}

fn clear_pidfile(app: &AppHandle) {
    if let Ok(path) = pidfile_path(app) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(windows)]
fn kill_from_pidfile(app: &AppHandle, bin: &Path) {
    let Ok(path) = pidfile_path(app) else {
        return;
    };
    let Ok(contents) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(pid) = contents.trim().parse::<u32>() else {
        let _ = fs::remove_file(&path);
        return;
    };
    if pid > 1 {
        warn!("killing Qdrant from pidfile pid={pid}");
        let image = bin.file_name().unwrap_or_default().to_string_lossy();
        let mut command = Command::new("taskkill");
        hide_console(&mut command);
        let _ = command
            .args(["/F", "/PID", &pid.to_string(), "/FI"])
            .arg(format!("IMAGENAME eq {image}"))
            .status();
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = fs::remove_file(&path);
}

/// Resolve the bundled qdrant binary next to the running executable.
fn qdrant_binary() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("failed to resolve current executable: {error}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "current executable has no parent directory".to_string())?;
    let dir = if dir.ends_with("deps") {
        dir.parent().unwrap_or(dir)
    } else {
        dir
    };

    #[cfg(windows)]
    let candidates = [
        dir.join("qdrant.exe"),
        dir.join("qdrant-x86_64-pc-windows-msvc.exe"),
    ];
    #[cfg(not(windows))]
    let candidates = [
        dir.join("qdrant"),
        dir.join("qdrant-x86_64-unknown-linux-gnu"),
        dir.join("../binaries/qdrant-x86_64-unknown-linux-gnu"),
    ];

    for path in candidates {
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(format!(
        "bundled Qdrant binary not found next to {} (run npm run ensure:qdrant)",
        dir.display()
    ))
}

pub fn start(app: &AppHandle) -> Result<(u16, u16, Child), String> {
    let storage = storage_path(app)?;
    let bin = qdrant_binary()?;
    #[cfg(target_os = "linux")]
    {
        recover_orphaned_sidecars(&storage)?;
        clear_pidfile(app);
    }
    #[cfg(windows)]
    kill_from_pidfile(app, &bin);

    let snapshots = storage.join("snapshots");
    fs::create_dir_all(&snapshots)
        .map_err(|error| format!("failed to create Qdrant snapshots directory: {error}"))?;

    let log_path = data_dir(app)?.join("logs").join("qdrant-sidecar.log");
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| format!("failed to open Qdrant log {}: {error}", log_path.display()))?;

    let mut last_err = String::new();
    for attempt in 1..=5 {
        let http_port = available_port()?;
        let grpc_port = available_port()?;

        let stdout = log_file
            .try_clone()
            .map_err(|error| format!("failed to clone Qdrant log handle: {error}"))?;
        let stderr = log_file
            .try_clone()
            .map_err(|error| format!("failed to clone Qdrant log handle: {error}"))?;

        let mut qdrant_command = Command::new(&bin);
        hide_console(&mut qdrant_command);
        #[cfg(target_os = "linux")]
        set_parent_death_signal(&mut qdrant_command);
        let mut spawned = qdrant_command
            .env("QDRANT__SERVICE__HOST", "127.0.0.1")
            .env("QDRANT__SERVICE__HTTP_PORT", http_port.to_string())
            .env("QDRANT__SERVICE__GRPC_PORT", grpc_port.to_string())
            .env(
                "QDRANT__STORAGE__STORAGE_PATH",
                storage.to_string_lossy().as_ref(),
            )
            .env(
                "QDRANT__STORAGE__SNAPSHOTS_PATH",
                snapshots.to_string_lossy().as_ref(),
            )
            .env("QDRANT__LOG_LEVEL", "INFO")
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|error| format!("failed to start Qdrant ({}): {error}", bin.display()))?;
        #[cfg(windows)]
        assign_kill_on_close_job(&spawned);

        let pid = spawned.id();
        if let Err(error) = write_pidfile(app, pid) {
            let _ = spawned.kill();
            let _ = spawned.wait();
            return Err(error);
        }
        info!(
            "Qdrant started (pid {pid}, attempt {attempt}) binary={} http://127.0.0.1:{http_port} grpc={grpc_port}; storage={} log={}",
            bin.display(),
            storage.display(),
            log_path.display()
        );

        std::thread::sleep(Duration::from_millis(500));
        match spawned.try_wait() {
            Ok(Some(status)) => {
                clear_pidfile(app);
                let tail = tail_log(&log_path, 40);
                last_err = format!(
                    "Qdrant exited immediately with {status} (attempt {attempt}). Last log lines:\n{tail}"
                );
                warn!("{last_err}");
            }
            Ok(None) => {
                let watch_pid = pid;
                let watch_log = log_path.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        #[cfg(unix)]
                        let alive = Path::new(&format!("/proc/{watch_pid}")).exists();
                        #[cfg(windows)]
                        let alive = {
                            let mut tasklist = Command::new("tasklist");
                            hide_console(&mut tasklist);
                            tasklist
                                .args(["/FI", &format!("PID eq {watch_pid}"), "/NH"])
                                .output()
                                .map(|o| {
                                    String::from_utf8_lossy(&o.stdout)
                                        .contains(&watch_pid.to_string())
                                })
                                .unwrap_or(false)
                        };
                        #[cfg(not(any(unix, windows)))]
                        let alive = true;
                        if !alive {
                            let tail = tail_log(&watch_log, 20);
                            error!("qdrant process {watch_pid} is gone. Last log lines:\n{tail}");
                            break;
                        }
                    }
                });
                return Ok((http_port, grpc_port, spawned));
            }
            Err(error) => {
                warn!("could not poll Qdrant child status: {error}");
                let _ = spawned.kill();
                let _ = spawned.wait();
                clear_pidfile(app);
            }
        }
    }

    Err(if last_err.is_empty() {
        "failed to start Qdrant after retries".into()
    } else {
        last_err
    })
}

fn tail_log(path: &Path, lines: usize) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let want = (lines as u64)
        .saturating_mul(256)
        .clamp(4096, 64 * 1024)
        .min(len);
    let start = len.saturating_sub(want);
    if start > 0 {
        let _ = f.seek(SeekFrom::Start(start));
    }
    let mut bytes = Vec::with_capacity(want as usize);
    let _ = f.read_to_end(&mut bytes);
    let mut content = String::from_utf8_lossy(&bytes);
    if start > 0 {
        if let Some(nl) = content.find('\n') {
            content = std::borrow::Cow::Owned(content[nl + 1..].to_string());
        }
    }
    content
        .lines()
        .rev()
        .take(lines)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn shutdown(app: &AppHandle) {
    if let Some(state) = app.try_state::<QdrantChild>() {
        if let Ok(mut guard) = state.0.lock() {
            if let Some(mut child) = guard.take() {
                let pid = child.id();
                match child.kill() {
                    Ok(()) => {
                        let _ = child.wait();
                        info!("Qdrant sidecar stopped (pid {pid})");
                    }
                    Err(error) => warn!("failed to kill Qdrant sidecar (pid {pid}): {error}"),
                }
                clear_pidfile(app);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn is_orphaned_sidecar(process: &Path, storage: &Path) -> bool {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let Ok(exe) = fs::read_link(process.join("exe")) else {
        return false;
    };
    let Some(name) = exe.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    if !matches!(name, "qdrant" | "qdrant-x86_64-unknown-linux-gnu") {
        return false;
    }
    let Ok(status) = fs::read_to_string(process.join("status")) else {
        return false;
    };
    let Some(parent) = status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:")?.trim().parse::<u32>().ok())
    else {
        return false;
    };
    if fs::read_link(format!("/proc/{parent}/exe")).is_ok_and(|exe| {
        matches!(
            exe.file_name().and_then(OsStr::to_str),
            Some("mcp-nano" | "mcp-nano (deleted)")
        )
    }) {
        return false;
    }
    let Ok(env) = fs::read(process.join("environ")) else {
        return false;
    };
    let value = |key: &[u8]| {
        env.split(|&byte| byte == 0)
            .find_map(|entry| entry.strip_prefix(key))
    };
    let configured_path =
        |key: &[u8]| value(key).and_then(|path| fs::canonicalize(OsStr::from_bytes(path)).ok());
    value(b"QDRANT__SERVICE__HOST=") == Some(b"127.0.0.1")
        && configured_path(b"QDRANT__STORAGE__STORAGE_PATH=").as_deref() == Some(storage)
        && configured_path(b"QDRANT__STORAGE__SNAPSHOTS_PATH=").as_deref()
            == Some(&storage.join("snapshots"))
}

#[cfg(target_os = "linux")]
fn recover_orphaned_sidecars(storage: &Path) -> Result<(), String> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let storage = fs::canonicalize(storage)
        .map_err(|error| format!("Failed to resolve Qdrant storage path: {error}"))?;
    let processes = fs::read_dir("/proc")
        .map_err(|error| format!("Failed to check for orphaned Qdrant processes: {error}"))?;
    for process in processes.flatten() {
        let Ok(pid) = process.file_name().to_string_lossy().parse::<libc::pid_t>() else {
            continue;
        };
        let path = process.path();
        if pid <= 1 || !is_orphaned_sidecar(&path, &storage) {
            continue;
        }
        let raw_fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if raw_fd == -1 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                continue;
            }
            return Err(format!(
                "Could not recover orphaned Qdrant (PID {pid}): {error}"
            ));
        }
        let pidfd = unsafe { OwnedFd::from_raw_fd(raw_fd as _) };
        if !is_orphaned_sidecar(&path, &storage) {
            continue;
        }
        info!("Recovering Qdrant storage: stopping orphaned Qdrant (PID {pid})");
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result == -1 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                continue;
            }
            return Err(format!(
                "Could not stop orphaned Qdrant (PID {pid}): {error}"
            ));
        }
        let mut descriptor = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut descriptor, 1, 10_000) };
        if ready <= 0 || descriptor.revents & libc::POLLIN == 0 {
            return Err(format!(
                "The old Qdrant process (PID {pid}) still has the index open. Restart MCP Nano after it exits."
            ));
        }
    }
    Ok(())
}

/// Full frontend status: the tracked readiness flags plus on-disk locations.
/// Used for both the `get_backend_status` command and `backend_status`
/// events, so both always carry the same shape.
pub fn status_response(app: &AppHandle, status: &BackendStatus) -> BackendStatusResponse {
    BackendStatusResponse {
        qdrant_ready: status.qdrant_ready,
        qdrant_error: status.qdrant_error.clone(),
        startup_error: status.startup_error.clone(),
        http_port: status.http_port,
        grpc_port: status.grpc_port,
        db_ready: status.db_ready,
        embedders_ready: status.embedders_ready,
        embedding_device: status.embedding_device.clone(),
        model_statuses: status.model_statuses.clone(),
        qdrant_storage_path: storage_path(app).ok().map(|p| p.display().to_string()),
        sqlite_path: crate::db::db_path(app)
            .ok()
            .map(|p| p.display().to_string()),
        logs_path: crate::log_directory(app)
            .ok()
            .map(|p| p.display().to_string()),
        logs_size_bytes: crate::log_size_bytes(app),
        worker_ready: status.worker_ready,
    }
}

/// Apply `update` to the shared status and emit the full snapshot as a
/// `backend_status` event.
pub fn publish_status(app: &AppHandle, update: impl FnOnce(&mut BackendStatus)) {
    if let Some(state) = app.try_state::<BackendStatusState>() {
        if let Ok(mut guard) = state.0.write() {
            update(&mut guard);
            let snapshot = guard.clone();
            drop(guard);
            let _ = app.emit("backend_status", status_response(app, &snapshot));
        }
    }
}

/// Connect, wait for HTTP readiness, ensure collections/indexes, register state.
pub async fn init(app: AppHandle, http_port: u16, grpc_port: u16) -> Result<(), String> {
    wait_for_readyz(http_port).await?;
    let client = connect_grpc(grpc_port).await?;
    info!("Qdrant connected on gRPC port {grpc_port} (HTTP {http_port})");

    ensure_collections(&client).await?;

    app.manage(QdrantState {
        client,
        http_port,
        grpc_port,
    });
    publish_status(&app, |s| {
        s.qdrant_ready = true;
        s.qdrant_error = None;
        s.http_port = Some(http_port);
        s.grpc_port = Some(grpc_port);
    });
    info!("Qdrant initialization complete");
    Ok(())
}

pub async fn wait_for_readyz(http_port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{http_port}/readyz");
    const MAX_RETRIES: usize = 30;
    for attempt in 0..MAX_RETRIES {
        match reqwest::get(&url).await {
            Ok(resp) if resp.status().is_success() => {
                info!("Qdrant /readyz ok on port {http_port}");
                return Ok(());
            }
            Ok(resp) => {
                warn!(
                    "Qdrant /readyz status {} (attempt {}/{MAX_RETRIES})",
                    resp.status(),
                    attempt + 1
                );
            }
            Err(error) => {
                warn!(
                    "Qdrant /readyz not ready (attempt {}/{MAX_RETRIES}): {error}",
                    attempt + 1
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(format!(
        "Qdrant /readyz failed after {MAX_RETRIES} attempts on port {http_port}"
    ))
}

pub async fn connect_grpc(grpc_port: u16) -> Result<Qdrant, String> {
    let url = format!("http://127.0.0.1:{grpc_port}");
    Qdrant::from_url(&url)
        .timeout(Duration::from_secs(120))
        .skip_compatibility_check()
        .build()
        .map_err(|error| format!("failed to build Qdrant client: {error}"))
}

pub async fn recreate_collection(client: &Qdrant, name: &str) -> Result<(), String> {
    if !COLLECTIONS.contains(&name) {
        return Err(format!("collection '{name}' cannot be recreated"));
    }
    if client
        .collection_exists(name)
        .await
        .map_err(|error| format!("failed to check collection '{name}': {error}"))?
    {
        client
            .delete_collection(name)
            .await
            .map_err(|error| format!("failed to delete collection '{name}': {error}"))?;
    }
    client
        .create_collection(hybrid_collection_builder(name, EMBEDDING_DIM))
        .await
        .map_err(|error| format!("failed to recreate collection '{name}': {error}"))?;
    ensure_payload_indexes(client, name).await?;
    info!("Recreated collection '{name}' with dimension {EMBEDDING_DIM} (sparse IDF)");
    Ok(())
}

pub async fn ensure_collections(client: &Qdrant) -> Result<(), String> {
    let existing: Vec<String> = client
        .list_collections()
        .await
        .map_err(|error| format!("failed to list collections: {error}"))?
        .collections
        .into_iter()
        .map(|collection| collection.name)
        .collect();
    info!("Qdrant collections found: {existing:?}");

    for name in COLLECTIONS {
        if existing.iter().any(|collection| collection == name) {
            info!("Collection '{name}' exists.");
        } else {
            client
                .create_collection(hybrid_collection_builder(name, EMBEDDING_DIM))
                .await
                .map_err(|error| format!("failed to create collection '{name}': {error}"))?;
            info!("Created collection '{name}' with dimension {EMBEDDING_DIM} (sparse IDF)");
        }
        ensure_payload_indexes(client, name).await?;
    }

    Ok(())
}

/// Create the [`PAYLOAD_INDEXES`] of `collection` that do not exist yet, and
/// fail when an existing index has a different type.
async fn ensure_payload_indexes(client: &Qdrant, collection: &str) -> Result<(), String> {
    let info = client
        .collection_info(collection)
        .await
        .map_err(|error| format!("failed to inspect collection '{collection}': {error}"))?
        .result
        .ok_or_else(|| format!("collection '{collection}' returned no metadata"))?;

    let mut pending = Vec::new();
    for (index_collection, field, field_type, is_tenant) in PAYLOAD_INDEXES {
        if index_collection != collection {
            continue;
        }
        if let Some(existing) = info.payload_schema.get(field) {
            let expected = payload_schema_type(field_type);
            if existing.data_type != expected as i32 {
                return Err(format!(
                    "payload index '{field}' on '{collection}' has type {:?}, expected {:?}",
                    PayloadSchemaType::try_from(existing.data_type).ok(),
                    expected
                ));
            }
            continue;
        }

        let mut builder = CreateFieldIndexCollectionBuilder::new(collection, field, field_type);
        if is_tenant && field_type == FieldType::Keyword {
            builder =
                builder.field_index_params(KeywordIndexParamsBuilder::default().is_tenant(true));
        }
        pending.push((field, is_tenant, client.create_field_index(builder)));
    }

    let results = futures_util::future::join_all(
        pending
            .into_iter()
            .map(|(field, is_tenant, future)| async move { (field, is_tenant, future.await) }),
    )
    .await;
    for (field, is_tenant, result) in results {
        result.map_err(|error| {
            format!("failed to create index '{field}' on '{collection}': {error}")
        })?;
        info!("Created index '{field}' on '{collection}' (tenant={is_tenant})");
    }

    Ok(())
}

fn payload_schema_type(field_type: FieldType) -> PayloadSchemaType {
    match field_type {
        FieldType::Keyword => PayloadSchemaType::Keyword,
        FieldType::Integer => PayloadSchemaType::Integer,
        FieldType::Float => PayloadSchemaType::Float,
        FieldType::Geo => PayloadSchemaType::Geo,
        FieldType::Text => PayloadSchemaType::Text,
        FieldType::Bool => PayloadSchemaType::Bool,
        FieldType::Datetime => PayloadSchemaType::Datetime,
        FieldType::Uuid => PayloadSchemaType::Uuid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_index_types_match_qdrant_schema_types() {
        for (field_type, schema_type) in [
            (FieldType::Keyword, PayloadSchemaType::Keyword),
            (FieldType::Integer, PayloadSchemaType::Integer),
            (FieldType::Float, PayloadSchemaType::Float),
            (FieldType::Geo, PayloadSchemaType::Geo),
            (FieldType::Text, PayloadSchemaType::Text),
            (FieldType::Bool, PayloadSchemaType::Bool),
            (FieldType::Datetime, PayloadSchemaType::Datetime),
            (FieldType::Uuid, PayloadSchemaType::Uuid),
        ] {
            assert_eq!(payload_schema_type(field_type), schema_type);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recovery_matches_storage_even_from_a_different_installation() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("qdrant");
        let snapshots = storage.join("snapshots");
        fs::create_dir_all(&snapshots).unwrap();
        std::os::unix::fs::symlink("/old/installation/qdrant (deleted)", dir.path().join("exe"))
            .unwrap();
        fs::write(dir.path().join("status"), "PPid:\t0\n").unwrap();
        fs::write(
            dir.path().join("environ"),
            format!(
                "QDRANT__SERVICE__HOST=127.0.0.1\0QDRANT__STORAGE__STORAGE_PATH={}\0QDRANT__STORAGE__SNAPSHOTS_PATH={}\0",
                storage.display(),
                snapshots.display()
            ),
        )
        .unwrap();

        assert!(is_orphaned_sidecar(
            dir.path(),
            &storage.canonicalize().unwrap()
        ));
        assert!(!is_orphaned_sidecar(
            dir.path(),
            &dir.path().canonicalize().unwrap()
        ));
    }
}
