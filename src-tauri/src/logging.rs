use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use flexi_logger::writers::{ArcFileLogWriter, FileLogWriter, FileLogWriterHandle};
use flexi_logger::{Cleanup, Criterion, FileSpec, Naming, WriteMode};
use tauri::{AppHandle, Manager};
use tracing_subscriber::{fmt, EnvFilter};

pub const APP_LOG_BASENAME: &str = "mcp-nano";
pub const GRAPH_VIEWER_LOG_BASENAME: &str = "graph-viewer";
pub const GRAPH_VIEWER_LOG_FILE: &str = "graph-viewer.log";
pub const MAX_LOG_FILE_BYTES: u64 = 5_000_000;
const APP_LOG_KEEP_FILES: usize = 3;

/// Application-level filter. Third-party crates that emit very high-volume
/// informational logs are capped at warnings/errors unless `RUST_LOG` overrides.
const DEFAULT_FILTER: &str = concat!(
    "info,",
    "ort=warn,ort::logging=error,",
    "html5ever=error,",
    "rmcp=warn,",
    "qdrant_client=warn,",
    "wgpu_core=warn,wgpu_hal=warn,naga=warn,egui_wgpu=warn,winit=warn,eframe=warn,",
    "hyper=warn,h2=warn,reqwest=warn,rustls=warn,",
    "tokenizers=warn,scraper=warn"
);

static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOGGER_HANDLE: OnceLock<FileLogWriterHandle> = OnceLock::new();
static LOGGER_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn log_dir() -> Option<&'static PathBuf> {
    LOG_DIR.get()
}

pub fn logging_active() -> bool {
    LOGGER_ACTIVE.load(Ordering::Acquire)
}

pub fn log_directory(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_local_data_dir()
        .map(|path| path.join("logs"))
        .map_err(|error| format!("failed to resolve log directory: {error}"))
}

pub fn log_size_bytes(app: &AppHandle) -> Option<u64> {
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

pub fn graph_viewer_log_path(log_dir: &Path) -> PathBuf {
    log_dir.join(GRAPH_VIEWER_LOG_FILE)
}

/// Rotate the graph viewer log once before a new viewer process starts so the
/// file stays bounded without fighting the child process over rotation.
pub fn prepare_graph_viewer_log(log_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(log_dir).map_err(|error| {
        format!(
            "failed to create log directory {}: {error}",
            log_dir.display()
        )
    })?;
    let path = graph_viewer_log_path(log_dir);
    let rotate = std::fs::metadata(&path)
        .map(|metadata| metadata.len() >= MAX_LOG_FILE_BYTES)
        .unwrap_or(false);
    if rotate {
        let backup = log_dir.join(format!("{GRAPH_VIEWER_LOG_FILE}.1"));
        if backup.exists() {
            std::fs::remove_file(&backup).map_err(|error| {
                format!(
                    "failed to remove old log backup {}: {error}",
                    backup.display()
                )
            })?;
        }
        std::fs::rename(&path, &backup)
            .map_err(|error| format!("failed to rotate log file {}: {error}", path.display()))?;
    }
    Ok(path)
}

fn env_filter() -> EnvFilter {
    if let Ok(spec) = std::env::var("RUST_LOG") {
        if !spec.trim().is_empty() {
            match EnvFilter::try_new(&spec) {
                Ok(filter) => return filter,
                Err(error) => {
                    eprintln!("invalid RUST_LOG filter {spec:?}: {error}; using defaults");
                }
            }
        }
    }
    EnvFilter::new(DEFAULT_FILTER)
}

#[derive(Clone)]
struct TeeWriter {
    file: ArcFileLogWriter,
    stderr: bool,
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.stderr {
            let _ = io::stderr().write_all(buf);
        }
        let _ = self.file.write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.stderr {
            let _ = io::stderr().flush();
        }
        let _ = self.file.flush();
        Ok(())
    }
}

fn build_file_writer(
    log_dir: &Path,
    basename: &str,
    rotate: bool,
) -> Result<ArcFileLogWriter, String> {
    std::fs::create_dir_all(log_dir).map_err(|error| {
        format!(
            "failed to create log directory {}: {error}",
            log_dir.display()
        )
    })?;
    let spec = FileSpec::default()
        .directory(log_dir)
        .basename(basename)
        .suffix("log")
        .suppress_timestamp();
    let write_mode = if rotate {
        WriteMode::Async
    } else {
        WriteMode::Direct
    };
    let mut builder = FileLogWriter::builder(spec)
        .append()
        .write_mode(write_mode);
    if rotate {
        builder = builder.rotate(
            Criterion::Size(MAX_LOG_FILE_BYTES),
            Naming::Numbers,
            Cleanup::KeepLogFiles(APP_LOG_KEEP_FILES),
        );
    }
    let (writer, handle) = builder
        .try_build_with_handle()
        .map_err(|error| format!("failed to open log file in {}: {error}", log_dir.display()))?;
    let _ = LOGGER_HANDLE.set(handle);
    Ok(writer)
}

fn install_subscriber(writer: TeeWriter) -> Result<(), String> {
    let result = fmt()
        .with_env_filter(env_filter())
        .with_timer(fmt::time::SystemTime)
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .try_init();
    match result {
        Ok(()) => {
            LOGGER_ACTIVE.store(true, Ordering::Release);
            Ok(())
        }
        Err(error) => Err(format!("failed to initialize tracing subscriber: {error}")),
    }
}

/// Initialize logging for the Tauri app. Debug builds also mirror to stderr;
/// release builds only mirror when stderr is a terminal.
pub fn init_app_logging(log_dir: &Path) -> Result<(), String> {
    let _ = LOG_DIR.set(log_dir.to_path_buf());
    let stderr = cfg!(debug_assertions) || io::stderr().is_terminal();
    let result = build_file_writer(log_dir, APP_LOG_BASENAME, true)
        .and_then(|file| install_subscriber(TeeWriter { file, stderr }));
    install_app_panic_hook();
    result
}

/// Initialize logging for the graph viewer subprocess. The parent process
/// redirects the child's stderr into the same file, so raw native/panic output
/// and tracing records end up together in `logs/graph-viewer.log`.
pub fn init_graph_viewer_logging(log_dir: &Path) -> Result<(), String> {
    let _ = LOG_DIR.set(log_dir.to_path_buf());
    let result = build_file_writer(log_dir, GRAPH_VIEWER_LOG_BASENAME, false).and_then(|file| {
        install_subscriber(TeeWriter {
            file,
            stderr: false,
        })
    });
    install_graph_viewer_panic_hook();
    result
}

fn now_unix() -> String {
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

fn current_thread_name() -> String {
    let thread = std::thread::current();
    thread.name().unwrap_or("<unnamed>").to_string()
}

fn panic_location(info: &std::panic::PanicHookInfo<'_>) -> String {
    info.location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "unknown".into())
}

/// Write a single-line breadcrumb that survives panics (flushed). Overwrites
/// `logs/ingest-current.txt` so the last in-flight stage is always visible.
pub fn write_ingest_breadcrumb(stage: &str, detail: &str) {
    let Some(dir) = LOG_DIR.get() else {
        return;
    };
    let path = dir.join("ingest-current.txt");
    let line = format!("{}\t{}\t{}\n", now_unix(), stage, detail.replace('\n', " "));
    if let Ok(mut f) = std::fs::File::create(&path) {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

fn append_last_panic(dir: &Path, dump: &str) {
    let path = dir.join("last-panic.log");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{dump}");
        let _ = f.flush();
    }
}

pub fn install_app_panic_hook_fallback() {
    install_app_panic_hook();
}

fn install_app_panic_hook() {
    std::panic::set_hook(Box::new(move |info| {
        let location = panic_location(info);
        let payload = panic_payload_to_string(info.payload());
        let thread_name = current_thread_name();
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
            now_unix()
        );
        if let Some(dir) = LOG_DIR.get() {
            append_last_panic(dir, &dump);
            let panic_crumb = format!(
                "{}\tpanic\tthread={thread_name} loc={location} payload={}\n",
                now_unix(),
                payload.replace('\n', " ")
            );
            if let Ok(mut f) = std::fs::File::create(dir.join("ingest-current.txt")) {
                let _ = f.write_all(panic_crumb.as_bytes());
                let _ = f.flush();
            }
        }
        if LOGGER_ACTIVE.load(Ordering::Acquire) {
            tracing::error!(
                target: "panic",
                "thread={thread_name} location={location} payload={payload}\n{bt}"
            );
        } else {
            let _ = io::stderr().write_all(dump.as_bytes());
        }
    }));
}

fn install_graph_viewer_panic_hook() {
    std::panic::set_hook(Box::new(move |info| {
        let location = panic_location(info);
        let payload = panic_payload_to_string(info.payload());
        let thread_name = current_thread_name();
        let bt = std::backtrace::Backtrace::force_capture();
        if LOGGER_ACTIVE.load(Ordering::Acquire) {
            tracing::error!(
                target: "panic",
                "graph-viewer panic thread={thread_name} location={location} payload={payload}\n{bt}"
            );
        } else {
            let dump = format!(
                "=== graph-viewer panic ===\nthread={thread_name}\nlocation={location}\npayload={payload}\nbacktrace:\n{bt}\n"
            );
            let _ = io::stderr().write_all(dump.as_bytes());
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_log_writer_uses_rotating_current_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut writer = build_file_writer(dir.path(), "mcp-nano-test", true).expect("writer");
        writer.write_all(b"hello\n").expect("write");
        writer.flush().expect("flush");
        std::thread::sleep(std::time::Duration::from_millis(100));
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        assert!(
            names.iter().any(|name| name == "mcp-nano-test_rCURRENT.log"),
            "unexpected log files: {names:?}"
        );
    }

    #[test]
    fn graph_viewer_log_rotates_over_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = graph_viewer_log_path(dir.path());
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(MAX_LOG_FILE_BYTES + 1).expect("set len");
        let prepared = prepare_graph_viewer_log(dir.path()).expect("prepare");
        assert_eq!(prepared, path);
        assert!(!path.exists(), "old log should be moved away");
        assert!(dir.path().join("graph-viewer.log.1").exists());
    }
}
