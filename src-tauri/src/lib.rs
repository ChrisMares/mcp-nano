pub mod controllers;
pub mod db;
pub mod graph_viewer;
pub mod mcp;
pub mod models;
pub mod qdrant;
pub mod runtime;
pub mod services;
pub mod ui;
pub mod worker;

use std::path::PathBuf;
use std::sync::OnceLock;

static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn log_dir() -> Option<&'static PathBuf> {
    LOG_DIR.get()
}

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

pub fn panic_payload_to_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

pub fn init_logging(data_dir: &std::path::Path) {
    let log_dir = runtime::paths::logs_dir(data_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    let _ = LOG_DIR.set(log_dir.clone());
    let log_level = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(log_level))
        .with_ansi(false)
        .try_init();
}

pub fn run() {
    if let Ok(data_dir) = runtime::paths::data_dir() {
        init_logging(&data_dir);
    }
    let code = ui::run_native_app();
    std::process::exit(code);
}
