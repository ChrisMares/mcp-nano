use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{AppHandle, Manager, State};
use tracing::{error, info, warn};

use crate::db;
use crate::graph_viewer::ipc::{ViewerCommand, GRAPH_VIEWER_FLAG};
use crate::qdrant::QdrantState;

struct ViewerProcess {
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    expected_exit: Arc<AtomicBool>,
    pid: u32,
}

impl ViewerProcess {
    fn is_alive(&mut self) -> bool {
        match self.child.lock() {
            Ok(mut child) => matches!(child.try_wait(), Ok(None)),
            Err(error) => {
                warn!("Native Code Graph viewer child lock poisoned: {error}");
                false
            }
        }
    }

    fn send(&mut self, cmd: &ViewerCommand) -> bool {
        let Some(stdin) = self.stdin.as_mut() else {
            warn!("Native Code Graph viewer stdin is unavailable");
            return false;
        };
        let line = match cmd.to_json_line() {
            Ok(line) => line,
            Err(error) => {
                error!("Failed to serialize graph viewer command: {error}");
                return false;
            }
        };
        match stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
        {
            Ok(()) => true,
            Err(error) => {
                warn!("Failed to send command to Native Code Graph viewer: {error}");
                false
            }
        }
    }

    fn terminate(&mut self) {
        self.expected_exit.store(true, Ordering::SeqCst);
        let _ = self.send(&ViewerCommand::Quit);
        self.stdin = None;
        for _ in 0..10 {
            let status = match self.child.lock() {
                Ok(mut child) => child.try_wait(),
                Err(error) => {
                    warn!("Native Code Graph viewer child lock poisoned: {error}");
                    break;
                }
            };
            match status {
                Ok(Some(_)) => return,
                Ok(None) => {}
                Err(error) => {
                    warn!("Failed to poll Native Code Graph viewer during shutdown: {error}");
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut child = match self.child.lock() {
            Ok(child) => child,
            Err(error) => {
                warn!("Native Code Graph viewer child lock poisoned: {error}");
                return;
            }
        };
        warn!(
            "Native Code Graph viewer did not exit after quit; killing pid {}",
            self.pid
        );
        if let Err(error) = child.kill() {
            warn!("Failed to kill Native Code Graph viewer: {error}");
        }
        if let Err(error) = child.wait() {
            warn!("Failed to reap Native Code Graph viewer: {error}");
        }
    }
}

fn monitor_viewer_process(child: Arc<Mutex<Child>>, expected_exit: Arc<AtomicBool>, pid: u32) {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let mut guard = match child.lock() {
            Ok(guard) => guard,
            Err(error) => {
                warn!("Native Code Graph viewer child lock poisoned: {error}");
                return;
            }
        };
        match guard.try_wait() {
            Ok(Some(status)) => {
                if expected_exit.load(Ordering::SeqCst) {
                    info!("Native Code Graph viewer pid {pid} exited: {status}");
                } else {
                    warn!("Native Code Graph viewer pid {pid} exited unexpectedly: {status}");
                }
                return;
            }
            Ok(None) => {}
            Err(error) => {
                warn!("Failed to observe Native Code Graph viewer pid {pid}: {error}");
                return;
            }
        }
    }
}

#[derive(Default)]
pub struct GraphViewerState(Mutex<Option<ViewerProcess>>);

#[tauri::command]
pub async fn open_graph_viewer(
    app: AppHandle,
    state: State<'_, GraphViewerState>,
    repo: Option<String>,
    node_id: Option<String>,
) -> Result<(), String> {
    let mut guard = state.0.lock().map_err(|error| {
        let message = "graph viewer state lock poisoned".to_string();
        error!("{message}: {error}");
        message
    })?;

    if let Some(proc) = guard.as_mut() {
        if proc.is_alive() {
            if proc.send(&ViewerCommand::Focus {
                repo: repo.clone(),
                node_id: node_id.clone(),
            }) {
                return Ok(());
            }
            proc.terminate();
        }
        *guard = None;
    }

    let db_path = db::db_path(&app).map_err(|error| {
        error!("Failed to resolve database path for graph viewer: {error}");
        error
    })?;
    let exe = std::env::current_exe().map_err(|error| {
        let message = format!("failed to locate mcp-nano executable: {error}");
        error!("{message}");
        message
    })?;
    let log_dir = crate::log_directory(&app).map_err(|error| {
        error!("Failed to resolve log directory for graph viewer: {error}");
        error
    })?;
    let log_path = crate::logging::prepare_graph_viewer_log(&log_dir).map_err(|error| {
        error!("Failed to prepare graph viewer log: {error}");
        error
    })?;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| {
            let message = format!(
                "failed to open graph viewer log {}: {error}",
                log_path.display()
            );
            error!("{message}");
            message
        })?;
    let grpc_port = app.try_state::<QdrantState>().map(|q| q.grpc_port);

    let mut cmd = Command::new(&exe);
    cmd.arg(GRAPH_VIEWER_FLAG)
        .arg("--db")
        .arg(&db_path)
        .arg("--log-dir")
        .arg(&log_dir)
        .env_remove("WEBKIT_DISABLE_DMABUF_RENDERER")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));

    if let Some(port) = grpc_port {
        cmd.arg("--qdrant-grpc").arg(port.to_string());
    }
    if let Some(r) = repo.filter(|s| !s.trim().is_empty()) {
        cmd.arg("--repo").arg(r);
    }
    if let Some(nid) = node_id.filter(|s| !s.trim().is_empty()) {
        cmd.arg("--node").arg(nid);
    }

    let mut child = cmd.spawn().map_err(|error| {
        let message = format!("failed to launch native graph viewer: {error}");
        error!("{message}");
        message
    })?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let child = Arc::new(Mutex::new(child));
    let expected_exit = Arc::new(AtomicBool::new(false));
    let monitor_child = Arc::clone(&child);
    let monitor_expected = Arc::clone(&expected_exit);
    if let Err(error) = std::thread::Builder::new()
        .name("graph-viewer-monitor".into())
        .spawn(move || monitor_viewer_process(monitor_child, monitor_expected, pid))
    {
        warn!("Failed to start graph viewer process monitor thread: {error}");
    }
    info!(
        "Launched native Code Graph viewer (pid {}, db={}, log={})",
        pid,
        db_path.display(),
        log_path.display()
    );
    *guard = Some(ViewerProcess {
        child,
        stdin,
        expected_exit,
        pid,
    });
    Ok(())
}

pub fn shutdown_graph_viewer(app: &AppHandle) {
    let Some(state) = app.try_state::<GraphViewerState>() else {
        return;
    };
    let Ok(mut guard) = state.0.lock() else {
        warn!("GraphViewerState lock poisoned during shutdown");
        return;
    };
    if let Some(mut proc) = guard.take() {
        proc.terminate();
    }
}
