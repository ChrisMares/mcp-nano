pub mod app;
pub mod data;
pub mod flow_layout;
pub mod ipc;
pub mod layout;
pub mod renderer;

use std::io::{self, BufRead};
use std::sync::{mpsc, Arc, Mutex};

use eframe::egui;
use tracing::{error, info, warn};

use self::app::GraphViewerApp;
use self::data::{connect_optional_qdrant, open_readonly_graph, DataBridge};
use self::ipc::{parse_launch_args, ViewerCommand, ViewerLaunchArgs};

pub use self::ipc::GRAPH_VIEWER_FLAG;

fn log_startup_error(args: std::fmt::Arguments<'_>) {
    if crate::logging::logging_active() {
        error!("{args}");
    } else {
        eprintln!("[mcp-nano graph-viewer] {args}");
    }
}

pub fn run_if_requested() -> Option<i32> {
    let parsed = parse_launch_args(std::env::args())?;
    let args = match parsed {
        Ok(a) => a,
        Err(msg) => {
            log_startup_error(format_args!("invalid launch arguments: {msg}"));
            return Some(2);
        }
    };
    if let Some(log_dir) = args.log_dir.as_deref() {
        if let Err(error) = crate::logging::init_graph_viewer_logging(log_dir) {
            eprintln!("[mcp-nano graph-viewer] failed to initialize log file: {error}");
        }
    }
    Some(run_viewer(args))
}

fn run_viewer(args: ViewerLaunchArgs) -> i32 {
    info!(
        "graph-viewer starting db={} qdrant_grpc={:?} repo={:?} node={:?}",
        args.db_path.display(),
        args.qdrant_grpc_port,
        args.initial_repo,
        args.initial_node_id
    );
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .build()
    {
        Ok(rt) => Arc::new(rt),
        Err(e) => {
            log_startup_error(format_args!("failed to start tokio runtime: {e}"));
            return 1;
        }
    };

    let graph = match runtime.block_on(open_readonly_graph(&args.db_path)) {
        Ok(g) => g,
        Err(e) => {
            log_startup_error(format_args!(
                "failed to open graph database {}: {e:#}",
                args.db_path.display()
            ));
            return 1;
        }
    };

    let qdrant = {
        let _guard = runtime.enter();
        match connect_optional_qdrant(args.qdrant_grpc_port) {
            Ok(qdrant) => qdrant,
            Err(error) => {
                warn!("optional Qdrant connection unavailable; code snippets may be missing: {error:#}");
                None
            }
        }
    };
    let (cmd_tx, cmd_rx) = mpsc::channel::<ViewerCommand>();
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

    let wake_ctx = Arc::clone(&ctx_slot);
    let wake_ui: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if let Ok(guard) = wake_ctx.lock() {
            if let Some(ctx) = guard.as_ref() {
                ctx.request_repaint();
            }
        }
    });

    let stdin_wake = Arc::clone(&wake_ui);
    if let Err(error) = std::thread::Builder::new()
        .name("graph-viewer-stdin".into())
        .spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                let line = match line {
                    Ok(line) => line,
                    Err(error) => {
                        warn!("failed to read viewer command from stdin: {error}");
                        break;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                let cmd = match ViewerCommand::from_json_line(&line) {
                    Ok(cmd) => cmd,
                    Err(error) => {
                        warn!("ignoring invalid viewer command: {error}");
                        continue;
                    }
                };
                let is_quit = matches!(cmd, ViewerCommand::Quit);
                if cmd_tx.send(cmd).is_err() {
                    info!("viewer command receiver closed; stopping stdin reader");
                    break;
                }
                stdin_wake();
                if is_quit {
                    break;
                }
            }
        })
    {
        warn!("failed to start graph-viewer stdin reader thread: {error}");
    }

    let bridge = match DataBridge::spawn(runtime, graph, qdrant, wake_ui) {
        Ok(bridge) => bridge,
        Err(error) => {
            log_startup_error(format_args!("failed to start data bridge: {error:#}"));
            return 1;
        }
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MCP Nano - Code Graph")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };

    let initial_repo = args.initial_repo;
    let initial_node = args.initial_node_id;

    match eframe::run_native(
        "MCP Nano Code Graph",
        native_options,
        Box::new(move |cc| {
            if let Ok(mut guard) = ctx_slot.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            let use_gpu = if let Some(rs) = cc.wgpu_render_state.as_ref() {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    renderer::init_wgpu_renderer(rs);
                })) {
                    Ok(()) => {
                        info!("graph-viewer using wgpu renderer");
                        true
                    }
                    Err(payload) => {
                        let msg = crate::logging::panic_payload_to_string(&*payload);
                        error!(
                            "wgpu renderer initialization failed; using egui fallback renderer: {msg}"
                        );
                        false
                    }
                }
            } else {
                warn!("wgpu render state unavailable; using egui fallback renderer");
                false
            };
            Ok(Box::new(GraphViewerApp::new(
                bridge,
                Some(cmd_rx),
                initial_repo,
                initial_node,
                use_gpu,
            )))
        }),
    ) {
        Ok(()) => {
            info!("graph-viewer exited normally");
            0
        }
        Err(e) => {
            log_startup_error(format_args!("eframe error: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::app::{FilterState, GraphViewerApp};
    use super::data::DataBridge;
    use crate::services::graph::{extract_file, EdgeKind, GraphService};
    use crate::services::ingestion::code_chunker::Language;
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use sqlx::sqlite::SqlitePoolOptions;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    async fn build_sample_graph() -> GraphService {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let svc = GraphService::new(pool);

        let exts = vec![
            extract_file(
                "demo-repo",
                "src/auth.ts",
                Language::TypeScript,
                "export class BaseService {}\nexport class AuthService extends BaseService { login() { return useAuth(); } }\nexport function useAuth() { return 1; }",
            ),
            extract_file(
                "demo-repo",
                "src/Header.tsx",
                Language::TypeScriptTsx,
                "import { useAuth } from './auth';\nexport function Header() { useAuth(); return <div />; }",
            ),
            extract_file(
                "demo-repo",
                "src/App.tsx",
                Language::TypeScriptTsx,
                "import { Header } from './Header';\nexport function App() { return <main><Header /></main>; }",
            ),
        ];
        svc.index_repo_extractions("demo-repo", &exts).await.unwrap();
        svc
    }

    async fn build_cyclic_graph() -> GraphService {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let svc = GraphService::new(pool);

        let exts = vec![
            extract_file(
                "cyclic-repo",
                "src/a.ts",
                Language::TypeScript,
                "import { b } from './b';\nexport function a() { return b(); }",
            ),
            extract_file(
                "cyclic-repo",
                "src/b.ts",
                Language::TypeScript,
                "import { c } from './c';\nexport function b() { return c(); }",
            ),
            extract_file(
                "cyclic-repo",
                "src/c.ts",
                Language::TypeScript,
                "import { a } from './a';\nexport function c() { return a(); }",
            ),
        ];
        svc.index_repo_extractions("cyclic-repo", &exts)
            .await
            .unwrap();
        svc
    }

    fn wait_for_idle(harness: &mut Harness<'_, GraphViewerApp>) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while harness.state().loading && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        harness.run_steps(2);
    }

    #[test]
    fn graph_viewer_defaults_to_files_and_imports_filters_fuzzy_search_and_reset_all() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_sample_graph());
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc.clone(), None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, None, None, None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1200.0, 800.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);

        // Default filters: Files + Imports only, Hide unconnected = true, depth = 1, node_limit clamped to max (3).
        assert!(harness.state().filters.show_files);
        assert!(harness.state().filters.show_imports);
        assert!(!harness.state().filters.show_classes);
        assert!(!harness.state().filters.show_functions);
        assert!(!harness.state().filters.show_components);
        assert!(!harness.state().filters.show_calls);
        assert!(!harness.state().filters.show_extends);
        assert!(harness.state().filters.hide_unconnected);
        assert_eq!(harness.state().filters.depth, 1);
        assert_eq!(harness.state().filters.node_limit, 3);
        assert_eq!(harness.state().repos.len(), 1);
        assert_eq!(harness.state().selected_repo.as_deref(), Some("demo-repo"));
        assert_eq!(harness.state().node_count(), 3);
        assert!(harness.state().edge_count() >= 2);

        // Live fuzzy search on Files filter: "Hder" fuzzy-matches Header.tsx only.
        harness.state_mut().search_query = "Hder".into();
        harness.step();
        wait_for_idle(&mut harness);
        let visible_after_file_search = harness.state().visible_node_names();
        assert!(
            visible_after_file_search.iter().any(|n| n == "Header.tsx"),
            "expected Header.tsx in fuzzy search results: {visible_after_file_search:?}"
        );
        assert!(
            !visible_after_file_search.iter().any(|n| n == "auth.ts"),
            "did not expect auth.ts for 'Hder': {visible_after_file_search:?}"
        );

        // Clear search, uncheck Files, check Classes -> loads classes (BaseService, AuthService) with Extends!
        harness.state_mut().search_query.clear();
        harness.step();
        wait_for_idle(&mut harness);

        let files_label = format!(
            "Files ({})",
            harness.state().category_counts.as_ref().unwrap().files
        );
        let classes_label = format!(
            "Classes ({})",
            harness.state().category_counts.as_ref().unwrap().classes
        );
        let functions_label = format!(
            "Functions ({})",
            harness.state().category_counts.as_ref().unwrap().functions
        );

        harness.get_by_label(&files_label).click();
        harness.step();
        wait_for_idle(&mut harness);

        harness.get_by_label(&classes_label).click();
        harness.step();
        wait_for_idle(&mut harness);

        assert!(!harness.state().filters.show_files);
        assert!(harness.state().filters.show_classes);
        assert!(harness.state().filters.show_extends);
        let class_names = harness.state().visible_node_names();
        assert!(
            class_names.iter().any(|n| n == "AuthService"),
            "expected AuthService when Classes is selected: {class_names:?}"
        );

        // Switch from Classes to Functions -> loads functions & calls, then live fuzzy-search "uAth" -> useAuth.
        harness.get_by_label(&classes_label).click();
        harness.step();
        wait_for_idle(&mut harness);

        harness.get_by_label(&functions_label).click();
        harness.step();
        wait_for_idle(&mut harness);

        assert!(harness.state().filters.show_functions);
        assert!(harness.state().filters.show_calls);
        harness.state_mut().search_query = "uAth".into();
        harness.step();
        wait_for_idle(&mut harness);
        let fn_search_names = harness.state().visible_node_names();
        assert!(
            fn_search_names.iter().any(|n| n == "useAuth"),
            "expected useAuth in fuzzy function search: {fn_search_names:?}"
        );

        // Select useAuth and drill into Callers.
        let use_auth_id = rt
            .block_on(svc.search_nodes("demo-repo", "useAuth", 5))
            .unwrap()
            .into_iter()
            .find(|n| n.name == "useAuth")
            .unwrap()
            .id;
        assert!(harness.state_mut().select_node_by_id(&use_auth_id));
        harness.step();
        std::thread::sleep(Duration::from_millis(60));
        harness.step();

        assert_eq!(harness.state().selected_node_id(), Some(use_auth_id.as_str()));
        harness.get_by_label("Callers").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert!(harness.state().view_title.contains("Callers of useAuth"));

        // Click Back to return to previous filtered search view.
        harness.get_by_label("Back").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().search_query, "uAth");

        // Collapse filters panel, then click Reset All at top-left -> restores defaults!
        harness.get_by_label("<").click();
        harness.run_steps(2);
        assert!(!harness.state().filters_open);

        harness.get_by_label("Reset All").click();
        harness.step();
        wait_for_idle(&mut harness);

        assert!(harness.state().filters.show_files);
        assert!(harness.state().filters.show_imports);
        assert!(!harness.state().filters.show_classes);
        assert!(!harness.state().filters.show_functions);
        assert!(!harness.state().filters.show_components);
        assert!(!harness.state().filters.show_calls);
        assert!(!harness.state().filters.show_extends);
        assert!(harness.state().filters.hide_unconnected);
        assert_eq!(harness.state().filters.node_limit, 3);
        assert!(harness.state().filters_open);
        assert!(harness.state().search_query.is_empty());
        assert!(harness.state().selected_node_id().is_none());
        assert_eq!(harness.state().node_count(), 3);
    }

    #[test]
    fn graph_viewer_handles_ipc_commands_and_shortest_path() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_sample_graph());
        let app_id = rt
            .block_on(svc.search_nodes("demo-repo", "App", 5))
            .unwrap()
            .into_iter()
            .find(|n| n.name == "App")
            .unwrap()
            .id;
        let use_auth_id = rt
            .block_on(svc.search_nodes("demo-repo", "useAuth", 5))
            .unwrap()
            .into_iter()
            .find(|n| n.name == "useAuth")
            .unwrap()
            .id;

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let bridge = DataBridge::spawn(rt, svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, Some(cmd_rx), None, None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1200.0, 800.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);

        // Send Focus over the IPC channel (same path Tauri uses over stdin).
        cmd_tx
            .send(super::ipc::ViewerCommand::Focus {
                repo: Some("demo-repo".into()),
                node_id: Some(app_id.clone()),
            })
            .unwrap();
        harness.step();
        wait_for_idle(&mut harness);

        assert_eq!(harness.state().selected_node_id(), Some(app_id.as_str()));

        // Trigger Find Path... from App -> useAuth via button + direct request verification.
        harness.get_by_label("Find Path...").click();
        harness.step();
        assert_eq!(
            harness.state().picking_path_from.as_deref(),
            Some(app_id.as_str())
        );
        harness.state_mut().request_path_for_test(app_id, use_auth_id);
        let deadline = Instant::now() + Duration::from_secs(2);
        while harness.state().active_path_nodes.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        harness.run_steps(2);
        assert!(harness.state().active_path_nodes.len() >= 2);
        assert!(harness
            .state()
            .active_path_summary
            .as_deref()
            .is_some_and(|s| s.contains("hop")));
        harness.get_by_label("Clear").click();
        harness.run_steps(2);
        assert!(harness.state().active_path_nodes.is_empty());
    }

    #[test]
    fn graph_store_overview_and_search_queries_work_on_sample_repo() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let svc = build_sample_graph().await;
            let repos = svc.list_repos().await.unwrap();
            assert_eq!(repos.len(), 1);
            assert_eq!(repos[0].repo_name, "demo-repo");
            assert_eq!(repos[0].files, 3);

            let files = svc.load_file_graph("demo-repo", 100).await.unwrap();
            assert_eq!(files.nodes.len(), 3);
            assert!(files.edges.iter().all(|e| e.kind == EdgeKind::Imports));

            let syms = svc.load_symbol_graph("demo-repo", 100).await.unwrap();
            assert!(syms.nodes.values().any(|n| n.name == "useAuth"));

            let hits = svc.search_nodes("demo-repo", "useAuth", 10).await.unwrap();
            assert_eq!(hits[0].name, "useAuth");
        });
    }

    #[test]
    fn graph_viewer_slider_and_all_categories_match_exact_counts() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_sample_graph());
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, None, None, None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1200.0, 800.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);

        // 1. Default Files + Imports (hide_unconnected = true): 3 connected files, 2 import edges.
        assert!(harness.state().filters.hide_unconnected);
        assert_eq!(harness.state().visible_node_count(), 3);
        assert_eq!(harness.state().visible_edge_count(), 2);

        // Verify Hottest Nodes click selects node without expanding; only the caret expands it.
        let hottest_file = harness.state().top_degree_node_id().unwrap();
        harness.get_by_label("Header.tsx").click();
        harness.run_steps(2);
        assert_eq!(harness.state().selected_node_id(), Some(hottest_file.as_str()));
        assert!(harness.state().expanded_hot_node.is_none());
        assert_eq!(harness.state().filters.depth, 1);

        harness
            .get_all_by_role_and_label(eframe::egui::accesskit::Role::Button, ">")
            .next()
            .unwrap()
            .click();
        harness.run_steps(2);
        assert!(harness.state().expanded_hot_node.is_some());

        harness
            .get_by_role_and_label(eframe::egui::accesskit::Role::Button, "v")
            .click();
        harness.run_steps(2);
        assert!(harness.state().expanded_hot_node.is_none());

        // Verify Copy Info button at top of right inspector works without panicking.
        harness.get_by_label("Copy Info").click();
        harness.run_steps(2);

        // Spread Depth lives in the right inspector now: clicking depth button "2" updates depth live!
        harness
            .get_by_role_and_label(eframe::egui::accesskit::Role::Button, "2")
            .click();
        harness.run_steps(2);
        assert_eq!(harness.state().filters.depth, 2);
        harness
            .get_by_role_and_label(eframe::egui::accesskit::Role::Button, "1")
            .click();
        harness.run_steps(2);
        assert_eq!(harness.state().filters.depth, 1);

        harness.state_mut().deselect_node();
        harness.run_steps(2);

        // 2. Slider = 0 -> 0 nodes, 0 edges.
        harness.get_by_label("0").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 0);
        assert_eq!(harness.state().visible_node_count(), 0);
        assert_eq!(harness.state().visible_edge_count(), 0);

        // Verify 500 and 2000 presets clamp cleanly to max (3) on this small repo.
        harness.get_by_label("500").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 3);
        harness.get_by_label("2000").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 3);

        // Uncheck Hide unconnected to verify exact slider counts even with 1 isolated node.
        harness.state_mut().filters.hide_unconnected = false;
        harness.step();

        // 3. Slider = 1 -> only top 1 file loaded; selecting it uncovers its hidden connections!
        harness.state_mut().set_node_limit(1);
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().visible_node_count(), 1);
        assert_eq!(harness.state().visible_edge_count(), 0);

        let top_id = harness.state().top_degree_node_id().unwrap();
        assert!(harness.state_mut().select_node_by_id(&top_id));
        let deadline = Instant::now() + Duration::from_secs(2);
        while harness.state().uncovered_count == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        harness.run_steps(2);
        assert!(
            harness.state().uncovered_count >= 1,
            "expected selecting top file at slider=1 to uncover hidden neighbors"
        );
        assert!(harness.state().visible_node_count() >= 2);
        assert!(harness.state().visible_edge_count() >= 1);

        // Deselecting cleanly collapses uncovered nodes back to the exact slider count (1).
        harness.state_mut().deselect_node();
        harness.run_steps(2);
        assert_eq!(harness.state().uncovered_count, 0);
        assert_eq!(harness.state().visible_node_count(), 1);

        // 3b. Slider = 2 -> top 2 most-connected files.
        harness.state_mut().set_node_limit(2);
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().visible_node_count(), 2);
        assert!(harness.state().visible_edge_count() >= 1);

        // 4. Slider = All -> back to all 3 files.
        harness.get_by_label("All").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().visible_node_count(), 3);
        assert_eq!(harness.state().visible_edge_count(), 2);

        // 5. Enable ALL 4 node categories (Files + Classes + Functions + Components) and ALL 3 edge categories.
        let counts = harness.state().category_counts.clone().unwrap();
        let total_all = (counts.files + counts.classes + counts.functions + counts.components) as usize;
        assert!(counts.files > 0);
        assert!(counts.classes > 0);
        assert!(counts.functions > 0);
        assert!(counts.components > 0);

        harness
            .get_by_label(&format!("Classes ({})", counts.classes))
            .click();
        harness.step();
        wait_for_idle(&mut harness);
        harness
            .get_by_label(&format!("Functions ({})", counts.functions))
            .click();
        harness.step();
        wait_for_idle(&mut harness);
        harness
            .get_by_label(&format!("Components ({})", counts.components))
            .click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label("All").click();
        harness.step();
        wait_for_idle(&mut harness);

        assert_eq!(harness.state().max_available_nodes(), total_all);
        assert_eq!(harness.state().visible_node_count(), total_all);

        let (vis_f, vis_c, vis_fn, vis_comp) = harness.state().visible_category_counts();
        assert_eq!(vis_f, counts.files as usize);
        assert_eq!(vis_c, counts.classes as usize);
        assert_eq!(vis_fn, counts.functions as usize);
        assert_eq!(vis_comp, counts.components as usize);

        let (e_calls, e_imports, e_extends) = harness.state().visible_edge_category_counts();
        assert!(e_calls > 0, "expected Calls edges when all categories active");
        assert!(e_imports > 0, "expected Imports/Contains edges when all categories active");
        assert!(e_extends > 0, "expected Extends edges when all categories active");

        // 6. Slider = 4 across all 4 categories -> balanced representation across all 4 colors!
        harness.state_mut().set_node_limit(4);
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().visible_node_count(), 4);
        let (bf, bc, bfn, bcomp) = harness.state().visible_category_counts();
        assert_eq!((bf, bc, bfn, bcomp), (1, 1, 1, 1));

        // 7. Path merge while uncovered nodes exist followed by deselect must never panic!
        harness.state_mut().filters.hide_unconnected = false;
        harness.state_mut().set_node_limit(1);
        harness.step();
        wait_for_idle(&mut harness);
        let top_id = harness.state().top_degree_node_id().unwrap();
        assert!(harness.state_mut().select_node_by_id(&top_id));
        let deadline = Instant::now() + Duration::from_secs(2);
        while harness.state().uncovered_count == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        let target_id = crate::services::graph::ids::file_node_id("sample_ui", "src/App.tsx");
        if top_id != target_id {
            harness.state_mut().request_path_for_test(top_id, target_id);
        } else {
            let alt_id = crate::services::graph::ids::file_node_id("sample_ui", "src/utils.ts");
            harness.state_mut().request_path_for_test(top_id, alt_id);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while harness.state().active_path_summary.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        harness.state_mut().deselect_node();
        harness.run_steps(2);

        // 8. Reset All restores default Files + Imports.
        let _ = FilterState::default();
        harness.get_by_label("Reset All").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert!(harness.state().filters.show_files);
        assert!(harness.state().filters.show_imports);
        assert!(!harness.state().filters.show_classes);
        assert!(!harness.state().filters.show_functions);
        assert!(!harness.state().filters.show_components);
        assert_eq!(harness.state().visible_node_count(), 3);
    }

    #[test]
    fn signature_param_extractor_handles_templates_and_void() {
        use super::app::extract_signature_params;
        assert_eq!(
            extract_signature_params(
                "static bool matches(std::map<std::string, int> items, const command & cmd) {"
            ),
            vec![
                "std::map<std::string, int> items".to_string(),
                "const command & cmd".to_string()
            ]
        );
        assert!(extract_signature_params("void init(void)").is_empty());
        assert!(extract_signature_params("fn empty() -> usize").is_empty());
    }

    #[test]
    fn client_side_checkbox_toggle_and_background_snapshot_work_without_reload() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_sample_graph());
        let bridge =
            DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn bridge");
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let app = GraphViewerApp::new(
            bridge,
            Some(cmd_rx),
            Some("demo-repo".into()),
            None,
            false,
        );

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1200.0, 800.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);

        // Wait briefly for the background RepoSnapshot warmup to complete.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            harness.step();
            if harness.state().has_warm_snapshot() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            harness.state().has_warm_snapshot(),
            "background snapshot should warm after initial graph load"
        );

        // Load all categories (non-truncated).
        cmd_tx
            .send(super::ipc::ViewerCommand::ShowAll {
                hide_unconnected: Some(false),
            })
            .unwrap();
        harness.step();
        wait_for_idle(&mut harness);
        let all_node_count = harness.state().node_count();
        assert!(all_node_count >= 7, "expected full sample graph loaded, got {all_node_count}");

        // Unchecking Functions via SetFilters must apply client-side (no loading reload, same base node buffer).
        cmd_tx
            .send(super::ipc::ViewerCommand::SetFilters {
                show_files: None,
                show_classes: None,
                show_functions: Some(false),
                show_components: None,
                show_calls: None,
                show_imports: None,
                show_extends: None,
                node_limit: None,
                hide_unconnected: None,
            })
            .unwrap();
        harness.step();
        assert!(
            !harness.state().loading,
            "unchecking a loaded non-truncated category should filter client-side without DB reload"
        );
        assert_eq!(harness.state().node_count(), all_node_count);
        assert!(harness.state().visible_node_count() < all_node_count);

        // Re-checking Functions must also apply client-side immediately.
        cmd_tx
            .send(super::ipc::ViewerCommand::SetFilters {
                show_files: None,
                show_classes: None,
                show_functions: Some(true),
                show_components: None,
                show_calls: None,
                show_imports: None,
                show_extends: None,
                node_limit: None,
                hide_unconnected: None,
            })
            .unwrap();
        harness.step();
        assert!(
            !harness.state().loading,
            "re-checking a previously loaded category should filter client-side without reload"
        );
        assert_eq!(harness.state().visible_node_count(), all_node_count);
    }

    #[test]
    #[ignore = "verifies exact live counts against local ~/.local/share/com.mcpquick.mcp-nano/app.db"]
    fn verify_live_llama_cpp_slider_and_combinations() {
        let home = std::env::var("HOME").unwrap();
        let db_path = std::path::PathBuf::from(home)
            .join(".local/share/com.mcpquick.mcp-nano/app.db");
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(super::data::open_readonly_graph(&db_path)).unwrap();
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(
            bridge,
            None,
            Some("llama.cpp-master".into()),
            None,
            false,
        );

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1280.0, 820.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);

        // 1. Default: Files + Imports, Hide unconnected = true, slider = 200.
        assert!(harness.state().filters.show_files);
        assert!(harness.state().filters.show_imports);
        assert!(harness.state().filters.hide_unconnected);
        assert_eq!(harness.state().filters.node_limit, 200);
        let counts = harness.state().category_counts.clone().unwrap();
        assert_eq!(counts.files, 2256);
        assert_eq!(counts.classes, 5092);
        assert_eq!(counts.functions, 28082);
        let default_vis = harness.state().visible_node_count();
        assert!((180..=200).contains(&default_vis));
        let edges_200 = harness.state().visible_edge_count();
        println!("Files+Imports @ 200 (hide_unconnected=true): nodes={default_vis}, edges={edges_200}");
        assert!(edges_200 > 500);

        // Uncheck Hide unconnected to verify exact slider counts across 0, 50, 1000, All.
        harness.state_mut().filters.hide_unconnected = false;
        harness.step();

        // 2. Files + Imports at slider = 0, 50, 1000, All (2256).
        for (limit, expect_nodes) in [(0usize, 0usize), (50, 50), (1000, 1000), (2256, 2256)] {
            harness.state_mut().set_node_limit(limit);
            harness.step();
            wait_for_idle(&mut harness);
            let vn = harness.state().visible_node_count();
            let ve = harness.state().visible_edge_count();
            println!("Files+Imports @ {limit}: nodes={vn}, edges={ve}");
            assert_eq!(vn, expect_nodes);
            if limit == 0 {
                assert_eq!(ve, 0);
            } else if limit == 2256 {
                assert!(ve >= 5000, "expected ~5087 file import edges, got {ve}");
            }
        }

        // 3. Classes ONLY (uncheck Files, check Classes) at 200 and All (5092).
        harness.state_mut().filters.show_files = false;
        harness.state_mut().filters.show_classes = true;
        harness.state_mut().filters.show_imports = false;
        harness.state_mut().filters.show_extends = true;
        harness.state_mut().set_node_limit(200);
        harness.step();
        wait_for_idle(&mut harness);
        let cls_200_n = harness.state().visible_node_count();
        let cls_200_e = harness.state().visible_edge_count();
        println!("Classes+Extends @ 200: nodes={cls_200_n}, edges={cls_200_e}");
        assert_eq!(cls_200_n, 200);
        assert!(cls_200_e >= 150, "expected rich class-to-class edges, got {cls_200_e}");

        harness.state_mut().set_node_limit(5092);
        harness.step();
        wait_for_idle(&mut harness);
        let cls_all_n = harness.state().visible_node_count();
        let cls_all_e = harness.state().visible_edge_count();
        println!("Classes+Extends @ 5092: nodes={cls_all_n}, edges={cls_all_e}");
        assert_eq!(cls_all_n, 5092);
        assert!(cls_all_e >= 400);

        // 4. ALL categories (Files + Classes + Functions + Components) + ALL edges at 200, 1000, and ALL (35430).
        harness.state_mut().filters.show_files = true;
        harness.state_mut().filters.show_classes = true;
        harness.state_mut().filters.show_functions = true;
        harness.state_mut().filters.show_components = true;
        harness.state_mut().filters.show_calls = true;
        harness.state_mut().filters.show_imports = true;
        harness.state_mut().filters.show_extends = true;

        harness.state_mut().set_node_limit(200);
        harness.step();
        wait_for_idle(&mut harness);
        let all_200_cats = harness.state().visible_category_counts();
        let all_200_edges = harness.state().visible_edge_category_counts();
        println!("ALL @ 200: total={}, cats(F,C,Fn,Comp)={all_200_cats:?}, edges(Calls,Imp,Ext)={all_200_edges:?}", harness.state().visible_node_count());
        assert_eq!(harness.state().visible_node_count(), 200);
        assert!(all_200_cats.0 >= 60 && all_200_cats.1 >= 60 && all_200_cats.2 >= 60);
        assert!(all_200_edges.0 > 0 && all_200_edges.1 > 0 && all_200_edges.2 > 0);

        harness.state_mut().set_node_limit(35430);
        harness.step();
        wait_for_idle(&mut harness);
        let all_max_cats = harness.state().visible_category_counts();
        let all_max_edges = harness.state().visible_edge_category_counts();
        println!("ALL @ 35430: total={}, cats(F,C,Fn,Comp)={all_max_cats:?}, edges(Calls,Imp,Ext)={all_max_edges:?}", harness.state().visible_node_count());
        assert_eq!(harness.state().visible_node_count(), 35430);
        assert_eq!(all_max_cats, (2256, 5092, 28082, 0));
        assert!(all_max_edges.0 > 80_000 && all_max_edges.1 > 30_000 && all_max_edges.2 > 400);

        // 4b. Verify zoomed-out non-overlapping importance labels on ALL 35,430 nodes, and more labels when zoomed in!
        let canvas_rect = eframe::egui::Rect::from_min_size(
            eframe::egui::Pos2::ZERO,
            eframe::egui::Vec2::new(1050.0, 760.0),
        );
        let zoomed_out_labels = harness.state().compute_labels_for_test(canvas_rect);
        println!(
            "ALL @ 35430 zoomed-out (zoom={:.4}): {} labels, sample={:?}",
            harness.state().camera.zoom,
            zoomed_out_labels.len(),
            zoomed_out_labels.iter().take(8).map(|(s, _)| s.as_str()).collect::<Vec<_>>()
        );
        assert!(
            zoomed_out_labels.len() >= 12 && zoomed_out_labels.len() <= 35,
            "expected ~20-30 zoomed-out importance labels, got {}",
            zoomed_out_labels.len()
        );
        for i in 0..zoomed_out_labels.len() {
            for j in (i + 1)..zoomed_out_labels.len() {
                assert!(
                    !zoomed_out_labels[i].1.intersects(zoomed_out_labels[j].1),
                    "labels {:?} and {:?} overlapped!",
                    zoomed_out_labels[i].0,
                    zoomed_out_labels[j].0
                );
            }
        }
        harness.state_mut().camera.zoom = 1.2;
        let zoomed_in_labels = harness.state().compute_labels_for_test(canvas_rect);
        println!("ALL @ 35430 zoomed-in (zoom=1.2): {} labels", zoomed_in_labels.len());
        assert!(zoomed_in_labels.len() >= zoomed_out_labels.len());

        // 5. Reset All returns cleanly to Files + Imports @ 200 with hide_unconnected=true, and selecting top file uncovers hidden connections!
        harness.get_by_label("Reset All").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 200);
        assert!(harness.state().filters.hide_unconnected);
        let reset_vis = harness.state().visible_node_count();
        assert!((180..=200).contains(&reset_vis));
        assert_eq!(harness.state().visible_category_counts(), (reset_vis, 0, 0, 0));

        let top_file_id = harness.state().top_degree_node_id().unwrap();
        assert!(harness.state_mut().select_node_by_id(&top_file_id));
        let deadline = Instant::now() + Duration::from_secs(3);
        while harness.state().uncovered_count == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        harness.run_steps(2);
        println!(
            "Files @ 200 selecting top hub uncovered +{} hidden nodes (visible={})",
            harness.state().uncovered_count,
            harness.state().visible_node_count()
        );
        assert!(harness.state().uncovered_count > 0);
        assert!(harness.state().visible_node_count() > reset_vis);
        harness.state_mut().deselect_node();
        harness.run_steps(2);
        assert_eq!(harness.state().visible_node_count(), reset_vis);
    }

    fn count_painted_canvas_dots(harness: &Harness<'_, GraphViewerApp>) -> usize {
        use eframe::egui::{Color32, Pos2, Rect, Shape};
        let canvas_rect = Rect::from_min_max(Pos2::new(236.0, 38.0), Pos2::new(1280.0, 820.0));
        fn walk(shape: &Shape, rect: Rect, count: &mut usize) {
            match shape {
                Shape::Circle(c) => {
                    if c.fill != Color32::TRANSPARENT && rect.contains(c.center) {
                        *count += 1;
                    }
                }
                Shape::Vec(v) => {
                    for s in v {
                        walk(s, rect, count);
                    }
                }
                _ => {}
            }
        }
        let mut count = 0usize;
        for cs in &harness.output().shapes {
            walk(&cs.shape, canvas_rect, &mut count);
        }
        count
    }

    #[test]
    fn graph_viewer_keeps_all_dots_on_screen_across_physics_hide_toggle_and_all_preset() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(async {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            sqlx::migrate!("./migrations").run(&pool).await.unwrap();
            let svc = GraphService::new(pool);

            let mut exts = Vec::new();
            let mut body = String::from("export function hub() { return 1; }\nexport function caller() { hub(); hub(); hub(); }\n");
            for i in 0..40 {
                body.push_str(&format!("export function iso_{i}() {{ return {i}; }}\n"));
            }
            exts.push(extract_file("vis-repo", "src/main.ts", Language::TypeScript, &body));
            for i in 0..10 {
                let src = format!("import {{ hub }} from './main';\nexport class C{i} {{ run() {{ hub(); }} }}\n");
                exts.push(extract_file("vis-repo", &format!("src/c{i}.ts"), Language::TypeScript, &src));
            }
            svc.index_repo_extractions("vis-repo", &exts).await.unwrap();
            svc
        });

        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, None, Some("vis-repo".into()), None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1280.0, 820.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);
        let counts = harness.state().category_counts.clone().unwrap();
        let files_lbl = format!("Files ({})", counts.files);
        let classes_lbl = format!("Classes ({})", counts.classes);
        let fns_lbl = format!("Functions ({})", counts.functions);

        // Click Functions, uncheck Files -> limit must NOT stay clamped at 11 (files count)
        harness.get_by_label(&fns_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&files_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, counts.functions as usize);

        // Click All, then add Classes -> limit stays at All (functions + classes)
        harness.get_by_label("All").click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&classes_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(
            harness.state().filters.node_limit,
            (counts.functions + counts.classes) as usize
        );

        // Uncheck Classes so we have connected + 40 isolated functions, let physics run, then toggle Hide unconnected
        harness.get_by_label(&classes_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        for _ in 0..80 {
            harness.step();
        }
        assert_eq!(
            count_painted_canvas_dots(&harness),
            harness.state().visible_node_count(),
            "all connected dots must remain inside canvas while physics settles"
        );

        // Uncheck Hide unconnected -> camera immediately re-fits so ALL functions (including 40 outer-ring isolated) are on screen!
        harness.get_by_label("Hide unconnected").click();
        harness.step();
        assert_eq!(harness.state().visible_node_count(), counts.functions as usize);
        assert_eq!(
            count_painted_canvas_dots(&harness),
            counts.functions as usize,
            "unchecking Hide unconnected must immediately fit all outer-ring dots onto canvas"
        );

        // Deduplicated edge count in sidebar matches actual rendered edges when all categories are enabled
        harness.get_by_label(&files_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&classes_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        let calls_lbl = format!("Calls ({})", counts.calls);
        let imports_lbl = format!("Imports ({})", counts.imports);
        let extends_lbl = format!("Extends ({})", counts.extends);
        if !harness.state().filters.show_calls {
            harness.get_by_label(&calls_lbl).click();
            harness.step();
            wait_for_idle(&mut harness);
        }
        if !harness.state().filters.show_imports {
            harness.get_by_label(&imports_lbl).click();
            harness.step();
            wait_for_idle(&mut harness);
        }
        if !harness.state().filters.show_extends {
            harness.get_by_label(&extends_lbl).click();
            harness.step();
            wait_for_idle(&mut harness);
        }
        let expected_edges = (counts.calls + counts.imports + counts.extends) as usize;
        assert_eq!(harness.state().visible_edge_count(), expected_edges);

        assert!((harness.state().expand_slider - 0.0).abs() < 1e-6);
        for _ in 0..90 {
            harness.step();
            if !harness.state().layout.running {
                break;
            }
        }
        assert!(
            !harness.state().layout.running,
            "initial overdamped layout should settle quickly"
        );
        let zoom_before = harness.state().camera.zoom;
        let mean_dist = |positions: &[eframe::egui::Vec2]| -> f32 {
            let n = positions.len().min(20);
            let mut sum = 0.0_f32;
            let mut cnt = 0usize;
            for i in 0..n {
                for j in (i + 1)..n {
                    sum += (positions[i] - positions[j]).length();
                    cnt += 1;
                }
            }
            sum / (cnt.max(1) as f32)
        };
        let base_positions = harness.state().layout.positions.clone();
        let base_dist = mean_dist(&base_positions);
        assert!(base_dist > 1.0);

        harness.state_mut().set_expand_slider(0.8);
        assert!(!harness.state().layout.running);
        let expanded_positions = harness.state().layout.positions.clone();
        let expanded_dist = mean_dist(&expanded_positions);
        assert!(
            expanded_dist > base_dist * 1.4,
            "sliding Expand right should instantaneously push nodes apart: base={base_dist}, expanded={expanded_dist}"
        );
        assert!((harness.state().camera.zoom - zoom_before).abs() < 1e-5);
        for _ in 0..10 {
            harness.step();
        }
        assert_eq!(harness.state().layout.positions, expanded_positions);

        harness.state_mut().set_expand_slider(-0.8);
        assert!(!harness.state().layout.running);
        let contracted_dist = mean_dist(&harness.state().layout.positions);
        assert!(
            contracted_dist < base_dist * 0.85,
            "sliding Expand left should instantaneously pull nodes closer: base={base_dist}, contracted={contracted_dist}"
        );
        assert!((harness.state().camera.zoom - zoom_before).abs() < 1e-5);

        harness.get_by_label("Expand").click();
        harness.step();
        assert!((harness.state().expand_slider - 0.0).abs() < 1e-6);
        assert!(!harness.state().layout.running);
        for (after, before) in harness
            .state()
            .layout
            .positions
            .iter()
            .zip(base_positions.iter())
        {
            assert!((*after - *before).length() < 1e-2);
        }

        // Middle-mouse drag pans the canvas cleanly even when starting directly on a node.
        let cam_before = harness.state().camera.center;
        let node0_before = harness.state().layout.positions[0];
        let canvas_rect = eframe::egui::Rect::from_min_max(
            eframe::egui::Pos2::new(236.0, 38.0),
            eframe::egui::Pos2::new(1280.0, 820.0),
        );
        let start_pos = harness
            .state()
            .camera
            .world_to_screen(node0_before, canvas_rect)
            .clamp(
                canvas_rect.min + eframe::egui::vec2(20.0, 20.0),
                canvas_rect.max - eframe::egui::vec2(20.0, 20.0),
            );
        let drag_delta = eframe::egui::vec2(60.0, -40.0);
        harness.input_mut().events.push(eframe::egui::Event::PointerMoved(start_pos));
        harness.input_mut().events.push(eframe::egui::Event::PointerButton {
            pos: start_pos,
            button: eframe::egui::PointerButton::Middle,
            pressed: true,
            modifiers: eframe::egui::Modifiers::NONE,
        });
        harness.step();
        harness
            .input_mut()
            .events
            .push(eframe::egui::Event::PointerMoved(start_pos + drag_delta));
        harness.step();
        harness.input_mut().events.push(eframe::egui::Event::PointerButton {
            pos: start_pos + drag_delta,
            button: eframe::egui::PointerButton::Middle,
            pressed: false,
            modifiers: eframe::egui::Modifiers::NONE,
        });
        harness.step();
        let cam_after = harness.state().camera.center;
        let expected_cam = cam_before - drag_delta / zoom_before;
        assert!(
            (cam_after - expected_cam).length() < 1.0,
            "middle-mouse drag should pan camera: before={cam_before:?} after={cam_after:?} expected={expected_cam:?}"
        );

        // Focus presets, Heatmap ColorModes, Threshold filters, Risk Map overlay, and Inspector metrics.
        harness
            .state_mut()
            .set_focus_preset(super::app::FocusPreset::Hotspots);
        assert_eq!(harness.state().color_mode, super::app::ColorMode::Hotspot);
        assert_eq!(harness.state().hot_list_sort, super::app::HotListSort::Risk);
        wait_for_idle(&mut harness);
        harness.step();

        harness.state_mut().risk_map_open = true;
        harness.step();
        harness.step();

        harness
            .state_mut()
            .set_color_mode(super::app::ColorMode::Cycles);
        harness.step();

        harness.state_mut().thresholds.min_cognitive = 999;
        harness.step();
        assert_eq!(harness.state().visible_node_count(), 0);
        harness.state_mut().thresholds.min_cognitive = 0;
        harness.step();
        assert!(harness.state().visible_node_count() > 0);

        harness.state_mut().reset_all();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().color_mode, super::app::ColorMode::Kind);
        assert_eq!(harness.state().focus_preset, super::app::FocusPreset::All);
        assert!(!harness.state().thresholds.is_active());
    }

    #[test]
    fn file_type_accordion_lists_repo_extensions_and_filters_in_real_time() {
        use super::data::file_extension_label;

        assert_eq!(file_extension_label("src/App.TSX"), ".tsx");
        assert_eq!(file_extension_label("dir\\auth.ts"), ".ts");
        assert_eq!(file_extension_label("Makefile"), "(no ext)");
        assert_eq!(file_extension_label(".gitignore"), "(no ext)");

        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_sample_graph());
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, None, Some("demo-repo".into()), None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1200.0, 800.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);

        let initial_counts = harness.state().category_counts.clone().unwrap();
        assert_eq!(
            initial_counts.file_extensions,
            vec![(".tsx".to_string(), 2), (".ts".to_string(), 1)]
        );
        assert_eq!(initial_counts.files, 3);
        assert!(initial_counts.classes >= 2);
        assert!(initial_counts.components >= 2);
        assert!(initial_counts.extends >= 1);
        assert!(harness.state().excluded_extensions.is_empty());
        assert!(!harness.state().file_types_open);
        assert_eq!(harness.state().filters.node_limit, 3);
        assert_eq!(harness.state().visible_node_count(), 3);

        harness.get_by_label("> File Types (2)").click();
        harness.step();
        assert!(harness.state().file_types_open);

        // Uncheck .tsx -> recalculates every count, clamps Max Nodes, reloads only .ts nodes.
        harness.get_by_label(".tsx (2)").click();
        harness.step();
        wait_for_idle(&mut harness);
        let ts_only_counts = harness.state().category_counts.clone().unwrap();
        assert_eq!(
            ts_only_counts.file_extensions,
            vec![(".tsx".to_string(), 2), (".ts".to_string(), 1)]
        );
        assert_eq!(ts_only_counts.files, 1);
        assert_eq!(ts_only_counts.classes, initial_counts.classes);
        assert_eq!(ts_only_counts.components, 0);
        assert_eq!(ts_only_counts.extends, initial_counts.extends);
        assert_eq!(harness.state().filters.node_limit, 1);
        assert_eq!(harness.state().node_count(), 1);
        assert_eq!(harness.state().visible_edge_count(), 0);

        // Select None -> every count drops to 0 and canvas clears.
        harness.get_by_label("Select None").click();
        harness.step();
        wait_for_idle(&mut harness);
        let zero_counts = harness.state().category_counts.clone().unwrap();
        assert_eq!(zero_counts.files, 0);
        assert_eq!(zero_counts.classes, 0);
        assert_eq!(zero_counts.functions, 0);
        assert_eq!(zero_counts.components, 0);
        assert_eq!(zero_counts.calls, 0);
        assert_eq!(zero_counts.imports, 0);
        assert_eq!(zero_counts.extends, 0);
        assert_eq!(harness.state().filters.node_limit, 0);
        assert_eq!(harness.state().node_count(), 0);
        assert_eq!(harness.state().visible_node_count(), 0);

        // Select All -> restores full counts, Max Nodes, and all 3 files + edges.
        harness.get_by_label("Select All").click();
        harness.step();
        wait_for_idle(&mut harness);
        let restored_counts = harness.state().category_counts.clone().unwrap();
        assert_eq!(restored_counts.files, initial_counts.files);
        assert_eq!(restored_counts.classes, initial_counts.classes);
        assert_eq!(restored_counts.components, initial_counts.components);
        assert_eq!(harness.state().filters.node_limit, 3);
        assert_eq!(harness.state().visible_node_count(), 3);
        assert!(harness.state().visible_edge_count() >= 2);

        // Uncheck .ts -> leaves only .tsx (2 files, 0 classes, 0 extends, 1 import edge App->Header).
        harness.get_by_label(".ts (1)").click();
        harness.step();
        wait_for_idle(&mut harness);
        let tsx_counts = harness.state().category_counts.clone().unwrap();
        assert_eq!(tsx_counts.files, 2);
        assert_eq!(tsx_counts.classes, 0);
        assert_eq!(tsx_counts.extends, 0);
        assert_eq!(tsx_counts.components, initial_counts.components);
        assert_eq!(harness.state().filters.node_limit, 2);
        assert_eq!(harness.state().node_count(), 2);
        let tsx_only = harness.state().visible_node_names();
        assert_eq!(tsx_only.len(), 2);
        assert!(tsx_only.iter().any(|n| n == "App.tsx"));
        assert!(tsx_only.iter().any(|n| n == "Header.tsx"));
        assert_eq!(harness.state().visible_edge_count(), 1);

        // Reset re-checks all extensions and recalculates full counts & graph.
        harness.get_by_label("Reset").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert!(harness.state().excluded_extensions.is_empty());
        assert_eq!(harness.state().category_counts.as_ref().unwrap().files, 3);
        assert_eq!(harness.state().filters.node_limit, 3);
        assert_eq!(harness.state().visible_node_count(), 3);
    }

    #[test]
    #[ignore = "verifies exact live dot counts on NASA.NSC.SAIL.Rosetta-develop in local app.db"]
    fn verify_live_rosetta_all_dots_on_screen() {
        let home = std::env::var("HOME").unwrap();
        let db_path = std::path::PathBuf::from(home)
            .join(".local/share/com.mcpquick.mcp-nano/app.db");
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(super::data::open_readonly_graph(&db_path)).unwrap();
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(
            bridge,
            None,
            Some("NASA.NSC.SAIL.Rosetta-develop".into()),
            None,
            false,
        );

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1280.0, 820.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);
        let counts = harness.state().category_counts.clone().unwrap();
        println!(
            "Rosetta RepoCounts: Files={} Classes={} Functions={} | Calls={} Imports={} Extends={}",
            counts.files, counts.classes, counts.functions, counts.calls, counts.imports, counts.extends
        );

        // 1. Initial load: all 175 connected files are on screen (0 clipped!)
        assert_eq!(harness.state().visible_node_count(), 175);
        assert_eq!(count_painted_canvas_dots(&harness), 175);

        let files_lbl = format!("Files ({})", counts.files);
        let classes_lbl = format!("Classes ({})", counts.classes);
        let fns_lbl = format!("Functions ({})", counts.functions);
        let calls_lbl = format!("Calls ({})", counts.calls);
        let imports_lbl = format!("Imports ({})", counts.imports);

        // 2. Switch to Functions, uncheck Files & all edges -> default limit restores to 200 (not stuck at 185!)
        harness.get_by_label(&fns_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&files_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&calls_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&imports_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 200);
        assert_eq!(count_painted_canvas_dots(&harness), 200);

        // 3. Click All -> 1,705 dots immediately AND after 220 physics frames!
        harness.get_by_label("All").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().visible_node_count(), 1705);
        assert_eq!(count_painted_canvas_dots(&harness), 1705);
        for _ in 0..220 {
            harness.step();
            if !harness.state().layout.running {
                break;
            }
        }
        assert_eq!(count_painted_canvas_dots(&harness), 1705);

        // 4. Functions + Calls (Hide unconn=true, after 220 physics frames -> all 1523 on screen)
        harness.get_by_label(&calls_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        for _ in 0..220 {
            harness.step();
            if !harness.state().layout.running {
                break;
            }
        }
        assert_eq!(harness.state().visible_node_count(), 1523);
        assert_eq!(count_painted_canvas_dots(&harness), 1523);

        // 5. Uncheck Hide unconnected (WITHOUT Fit View) -> immediately all 1705 on screen!
        harness.get_by_label("Hide unconnected").click();
        harness.step();
        assert_eq!(harness.state().visible_node_count(), 1705);
        assert_eq!(count_painted_canvas_dots(&harness), 1705);

        // 6. Functions + Imports: re-check Hide unconnected -> 209 on screen, then uncheck -> immediately 1705 on screen!
        harness.get_by_label("Hide unconnected").click();
        harness.step();
        harness.get_by_label(&calls_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&imports_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().visible_node_count(), 209);
        assert_eq!(count_painted_canvas_dots(&harness), 209);
        harness.get_by_label("Hide unconnected").click();
        harness.step();
        assert_eq!(harness.state().visible_node_count(), 1705);
        assert_eq!(count_painted_canvas_dots(&harness), 1705);

        // 7. Add Files + Classes + Calls while All is active -> auto-expands to 2,123 without clicking All again, and matches exact deduplicated edge total!
        harness.get_by_label("Hide unconnected").click();
        harness.step();
        harness.get_by_label(&files_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 1890);
        assert_eq!(harness.state().visible_node_count(), 1313);
        assert_eq!(count_painted_canvas_dots(&harness), 1313);

        harness.get_by_label(&classes_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        harness.get_by_label(&calls_lbl).click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().filters.node_limit, 2123);
        assert_eq!(harness.state().visible_node_count(), 2116);
        assert_eq!(
            harness.state().visible_edge_count(),
            (counts.calls + counts.imports + counts.extends) as usize
        );
        for _ in 0..220 {
            harness.step();
            if !harness.state().layout.running {
                break;
            }
        }
        assert_eq!(count_painted_canvas_dots(&harness), 2116);
    }

    #[test]
    fn graph_viewer_flow_mode_toggles_centers_and_resets() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_sample_graph());
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, None, Some("demo-repo".into()), None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1280.0, 820.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);
        assert_eq!(harness.state().canvas_mode, super::app::CanvasMode::Graph);

        harness.get_by_label("Flow").click();
        harness.run_steps(3);
        assert_eq!(harness.state().canvas_mode, super::app::CanvasMode::Flow);
        assert!(harness.state().flow_root.is_none());

        harness.get_by_label("Header.tsx").click();
        harness.run_steps(3);
        assert!(harness
            .state()
            .flow_root
            .as_deref()
            .is_some_and(|id| id.ends_with("Header.tsx")));

        harness
            .get_by_role_and_label(eframe::egui::accesskit::Role::Button, "Overview")
            .click();
        harness.run_steps(2);
        assert!(harness.state().flow_root.is_none());

        harness.get_by_label("Reset All").click();
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().canvas_mode, super::app::CanvasMode::Graph);
    }

    #[test]
    fn graph_viewer_flow_mode_with_cycle_and_uncovered_selection_is_safe() {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .unwrap(),
        );
        let svc = rt.block_on(build_cyclic_graph());
        let bridge = DataBridge::spawn(Arc::clone(&rt), svc, None, Arc::new(|| {})).expect("spawn data bridge");
        let app = GraphViewerApp::new(bridge, None, Some("cyclic-repo".into()), None, false);

        let mut harness = Harness::builder()
            .with_size(eframe::egui::vec2(1280.0, 820.0))
            .build_ui_state(|ui, app: &mut GraphViewerApp| app.render_ui(ui), app);

        wait_for_idle(&mut harness);
        harness.state_mut().filters.hide_unconnected = false;
        harness.step();
        harness.state_mut().set_node_limit(1);
        harness.step();
        wait_for_idle(&mut harness);
        assert_eq!(harness.state().node_count(), 1);
        assert_eq!(harness.state().visible_node_count(), 1);

        let top_id = harness.state().top_degree_node_id().unwrap();
        assert!(harness.state_mut().select_node_by_id(&top_id));
        let deadline = Instant::now() + Duration::from_secs(2);
        while harness.state().uncovered_count == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
            harness.step();
        }
        harness.run_steps(2);
        assert!(harness.state().uncovered_count >= 1);

        harness.get_by_label("Flow").click();
        harness.run_steps(4);
        assert_eq!(harness.state().canvas_mode, super::app::CanvasMode::Flow);

        let click_pos = eframe::egui::Pos2::new(880.0, 760.0);
        harness
            .input_mut()
            .events
            .push(eframe::egui::Event::PointerMoved(click_pos));
        harness.input_mut().events.push(eframe::egui::Event::PointerButton {
            pos: click_pos,
            button: eframe::egui::PointerButton::Primary,
            pressed: true,
            modifiers: eframe::egui::Modifiers::NONE,
        });
        harness.step();
        harness.input_mut().events.push(eframe::egui::Event::PointerButton {
            pos: click_pos,
            button: eframe::egui::PointerButton::Primary,
            pressed: false,
            modifiers: eframe::egui::Modifiers::NONE,
        });
        harness.step();
        harness.run_steps(3);
        assert!(harness.state().selected_node_id().is_none());
        assert_eq!(harness.state().uncovered_count, 0);
    }
}
