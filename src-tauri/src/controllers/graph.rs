use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;

use tauri::{AppHandle, Manager, State};
use tracing::{info, warn};

use crate::db;
use crate::graph_viewer::ipc::{ViewerCommand, GRAPH_VIEWER_FLAG};
use crate::qdrant::QdrantState;

struct ViewerProcess {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl ViewerProcess {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn send(&mut self, cmd: &ViewerCommand) -> bool {
        let Some(stdin) = self.stdin.as_mut() else {
            return false;
        };
        let Ok(line) = cmd.to_json_line() else {
            return false;
        };
        stdin.write_all(line.as_bytes()).is_ok() && stdin.flush().is_ok()
    }

    fn terminate(&mut self) {
        let _ = self.send(&ViewerCommand::Quit);
        self.stdin = None;
        for _ in 0..10 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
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
    let mut guard = state
        .0
        .lock()
        .map_err(|_| "graph viewer state lock poisoned".to_string())?;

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

    let db_path = db::db_path(&app)?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate mcp-nano executable: {e}"))?;
    let grpc_port = app.try_state::<QdrantState>().map(|q| q.grpc_port);

    let mut cmd = Command::new(&exe);
    cmd.arg(GRAPH_VIEWER_FLAG)
        .arg("--db")
        .arg(&db_path)
        .env_remove("WEBKIT_DISABLE_DMABUF_RENDERER")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    if let Some(port) = grpc_port {
        cmd.arg("--qdrant-grpc").arg(port.to_string());
    }
    if let Some(r) = repo.filter(|s| !s.trim().is_empty()) {
        cmd.arg("--repo").arg(r);
    }
    if let Some(nid) = node_id.filter(|s| !s.trim().is_empty()) {
        cmd.arg("--node").arg(nid);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch native graph viewer: {e}"))?;
    let stdin = child.stdin.take();
    info!(
        "Launched native Code Graph viewer (pid {}, db={})",
        child.id(),
        db_path.display()
    );
    *guard = Some(ViewerProcess { child, stdin });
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
