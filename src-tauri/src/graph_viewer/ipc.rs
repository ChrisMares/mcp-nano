use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const GRAPH_VIEWER_FLAG: &str = "--graph-viewer";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ViewerCommand {
    Focus {
        repo: Option<String>,
        node_id: Option<String>,
    },
    SetNodeLimit {
        limit: usize,
    },
    ShowAll {
        hide_unconnected: Option<bool>,
    },
    SetFilters {
        show_files: Option<bool>,
        show_classes: Option<bool>,
        show_functions: Option<bool>,
        show_components: Option<bool>,
        show_calls: Option<bool>,
        show_imports: Option<bool>,
        show_extends: Option<bool>,
        node_limit: Option<usize>,
        hide_unconnected: Option<bool>,
    },
    SelectNode {
        node_id: String,
    },
    Screenshot {
        path: String,
    },
    Status,
    HoverBench {
        samples: usize,
    },
    ZoomBench {
        steps: usize,
    },
    ClickAllFiles {
        max_files: Option<usize>,
        wait_details: Option<bool>,
        wait_connections: Option<bool>,
        screenshot_dir: Option<String>,
        screenshot_every: Option<usize>,
    },
    Quit,
}

impl ViewerCommand {
    pub fn to_json_line(&self) -> Result<String, serde_json::Error> {
        let mut s = serde_json::to_string(self)?;
        s.push('\n');
        Ok(s)
    }

    pub fn from_json_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line.trim())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerLaunchArgs {
    pub db_path: PathBuf,
    pub log_dir: Option<PathBuf>,
    pub qdrant_grpc_port: Option<u16>,
    pub initial_repo: Option<String>,
    pub initial_node_id: Option<String>,
}

pub fn parse_launch_args<I, S>(args: I) -> Option<Result<ViewerLaunchArgs, String>>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let items: Vec<String> = args.into_iter().map(Into::into).collect();
    if !items.iter().any(|a| a == GRAPH_VIEWER_FLAG) {
        return None;
    }

    let mut db_path: Option<PathBuf> = None;
    let mut log_dir: Option<PathBuf> = None;
    let mut qdrant_grpc_port: Option<u16> = None;
    let mut initial_repo: Option<String> = None;
    let mut initial_node_id: Option<String> = None;

    fn next_arg<'a>(items: &'a [String], i: &mut usize) -> Option<&'a str> {
        let value = items.get(*i + 1)?;
        if value.starts_with("--") {
            return None;
        }
        *i += 1;
        Some(value.as_str())
    }

    let mut i = 0;
    while i < items.len() {
        match items[i].as_str() {
            "--db" => {
                if let Some(val) = next_arg(&items, &mut i) {
                    db_path = Some(PathBuf::from(val));
                }
            }
            "--log-dir" => {
                if let Some(val) = next_arg(&items, &mut i) {
                    if !val.trim().is_empty() {
                        log_dir = Some(PathBuf::from(val));
                    }
                }
            }
            "--qdrant-grpc" => {
                if let Some(val) = next_arg(&items, &mut i) {
                    match val.parse::<u16>() {
                        Ok(p) => qdrant_grpc_port = Some(p),
                        Err(_) => {
                            return Some(Err(format!("invalid --qdrant-grpc port: {val}")));
                        }
                    }
                }
            }
            "--repo" => {
                if let Some(val) = next_arg(&items, &mut i) {
                    if !val.trim().is_empty() {
                        initial_repo = Some(val.to_string());
                    }
                }
            }
            "--node" => {
                if let Some(val) = next_arg(&items, &mut i) {
                    if !val.trim().is_empty() {
                        initial_node_id = Some(val.to_string());
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    let Some(db_path) = db_path else {
        return Some(Err("missing required --db <path> argument".to_string()));
    };

    Some(Ok(ViewerLaunchArgs {
        db_path,
        log_dir,
        qdrant_grpc_port,
        initial_repo,
        initial_node_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_invocations_without_graph_viewer_flag() {
        assert!(parse_launch_args(["mcp-nano", "--other"]).is_none());
    }

    #[test]
    fn missing_flag_value_does_not_swallow_next_flag() {
        let parsed =
            parse_launch_args(["mcp-nano", "--graph-viewer", "--db", "--repo", "my-repo"]).unwrap();
        assert!(parsed.is_err());
    }

    #[test]
    fn parses_all_viewer_launch_arguments() {
        let parsed = parse_launch_args([
            "mcp-nano",
            "--graph-viewer",
            "--db",
            "/tmp/app.db",
            "--log-dir",
            "/tmp/logs",
            "--qdrant-grpc",
            "6334",
            "--repo",
            "llama.cpp-master",
            "--node",
            "method:abc",
        ])
        .unwrap()
        .unwrap();

        assert_eq!(parsed.db_path, PathBuf::from("/tmp/app.db"));
        assert_eq!(parsed.log_dir, Some(PathBuf::from("/tmp/logs")));
        assert_eq!(parsed.qdrant_grpc_port, Some(6334));
        assert_eq!(parsed.initial_repo.as_deref(), Some("llama.cpp-master"));
        assert_eq!(parsed.initial_node_id.as_deref(), Some("method:abc"));
    }

    #[test]
    fn rejects_missing_db_or_bad_port() {
        assert!(parse_launch_args(["mcp-nano", "--graph-viewer"])
            .unwrap()
            .is_err());
        assert!(parse_launch_args([
            "mcp-nano",
            "--graph-viewer",
            "--db",
            "/tmp/app.db",
            "--qdrant-grpc",
            "notaport",
        ])
        .unwrap()
        .is_err());
    }

    #[test]
    fn viewer_command_json_line_round_trips() {
        let cmd = ViewerCommand::Focus {
            repo: Some("demo".into()),
            node_id: Some("fn:1".into()),
        };
        let line = cmd.to_json_line().unwrap();
        assert!(line.ends_with('\n'));
        assert_eq!(ViewerCommand::from_json_line(&line).unwrap(), cmd);

        let quit = ViewerCommand::Quit;
        assert_eq!(
            ViewerCommand::from_json_line(&quit.to_json_line().unwrap()).unwrap(),
            quit
        );
    }
}
