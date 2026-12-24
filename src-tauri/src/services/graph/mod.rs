pub mod extract;
pub mod ids;
pub mod resolve;
pub mod store;
pub mod traverse;
pub mod types;

use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use sqlx::SqlitePool;
use tokio_util::sync::CancellationToken;
use tracing::info;

pub use extract::extract_file;
pub use ids::{file_node_id, node_id};
pub use resolve::ResolutionSummary;
pub use store::GraphStore;
pub use traverse::GraphTraverser;
pub use types::{
    reference_name_tail, CrossFileIncomingEdge, EdgeKind, EdgeProvenance, FileExtraction,
    GraphEdge, GraphFile, GraphImport, GraphNode, NodeDegreeSummary, NodeKind, PathStep,
    RefStatus, RelatedNode, RepoGraphStats, Subgraph, TraversalDirection, TraversalOptions,
    UnresolvedRef,
};

pub const STANDALONE_REPO: &str = "__standalone__";

#[derive(Clone)]
pub struct GraphService {
    store: GraphStore,
    traverser: GraphTraverser,
}

impl GraphService {
    pub fn new(pool: SqlitePool) -> Self {
        let store = GraphStore::new(pool);
        let traverser = GraphTraverser::new(store.clone());
        Self { store, traverser }
    }

    pub fn store(&self) -> &GraphStore {
        &self.store
    }

    pub fn traverser(&self) -> &GraphTraverser {
        &self.traverser
    }

    pub async fn index_repo_extractions(
        &self,
        repo_name: &str,
        extractions: &[FileExtraction],
    ) -> Result<ResolutionSummary> {
        self.index_repo_extractions_with_cancel(
            repo_name,
            extractions.to_vec(),
            &CancellationToken::new(),
        )
        .await
    }

    pub async fn index_repo_extractions_with_cancel(
        &self,
        repo_name: &str,
        extractions: Vec<FileExtraction>,
        cancel: &CancellationToken,
    ) -> Result<ResolutionSummary> {
        let total_t0 = Instant::now();
        let file_count = extractions.len();
        let node_count: usize = extractions.iter().map(|e| e.nodes.len()).sum();
        let ref_count: usize = extractions.iter().map(|e| e.unresolved_refs.len()).sum();
        info!(
            "graph index_repo start: repo={repo_name} files={file_count} nodes={node_count} refs={ref_count}"
        );

        let exts = Arc::new(extractions);
        let (resolved_edges, failed_refs, summary) =
            resolve::resolve_extractions_in_memory(Arc::clone(&exts)).await?;

        let db_t0 = Instant::now();
        self.store
            .replace_repo_resolved(repo_name, &exts, &resolved_edges, &failed_refs, cancel)
            .await?;
        let db_ms = db_t0.elapsed().as_millis();
        let total_ms = total_t0.elapsed().as_millis();
        info!(
            "graph index_repo complete: repo={repo_name} files={file_count} nodes={node_count} resolved={} failed={} db_ms={db_ms} total_ms={total_ms}",
            summary.resolved,
            summary.failed
        );
        Ok(summary)
    }

    pub async fn index_single_file_extraction(
        &self,
        repo_name: &str,
        file_path: &str,
        extraction: &FileExtraction,
    ) -> Result<ResolutionSummary> {
        let snapshot = self
            .store
            .replace_file_extraction(repo_name, file_path, extraction)
            .await?;
        resolve::resolve_file_incremental(&self.store, repo_name, file_path, &snapshot).await
    }

    pub async fn resolve_existing_file_path(
        &self,
        repo_name: &str,
        file_name: &str,
    ) -> Result<String> {
        let paths = self.store.get_all_file_paths(repo_name).await?;
        if paths.iter().any(|p| p == file_name) {
            return Ok(file_name.to_string());
        }
        let suffix = format!("/{file_name}");
        let matches: Vec<&String> = paths.iter().filter(|p| p.ends_with(&suffix)).collect();
        if matches.len() == 1 {
            return Ok(matches[0].clone());
        }
        Ok(file_name.to_string())
    }

    pub async fn replace_repo_extraction(
        &self,
        repo_name: &str,
        extractions: &[FileExtraction],
    ) -> Result<()> {
        self.store
            .replace_repo_extraction(repo_name, extractions)
            .await
    }

    pub async fn replace_file_extraction(
        &self,
        repo_name: &str,
        file_path: &str,
        extraction: &FileExtraction,
    ) -> Result<Vec<CrossFileIncomingEdge>> {
        self.store
            .replace_file_extraction(repo_name, file_path, extraction)
            .await
    }

    pub async fn delete_repo(&self, repo_name: &str) -> Result<()> {
        self.store.delete_repo(repo_name).await
    }

    pub async fn delete_file(&self, repo_name: &str, file_path: &str) -> Result<()> {
        self.store.delete_file(repo_name, file_path).await
    }

    pub async fn clear_all(&self) -> Result<()> {
        self.store.clear_all().await
    }

    pub async fn has_repo_graph(&self, repo_name: &str) -> Result<bool> {
        self.store.has_repo_graph(repo_name).await
    }

    pub async fn get_repo_stats(&self, repo_name: &str) -> Result<RepoGraphStats> {
        self.store.get_repo_stats(repo_name).await
    }

    pub async fn get_node_degree_summary(&self, node_id: &str) -> Result<NodeDegreeSummary> {
        self.store.get_node_degree_summary(node_id).await
    }

    pub async fn find_nodes_by_target(
        &self,
        allowed_repos: &[String],
        target: &str,
    ) -> Result<Vec<GraphNode>> {
        self.store.find_nodes_by_target(allowed_repos, target).await
    }

    pub async fn traverse_bfs(
        &self,
        start_id: &str,
        options: &TraversalOptions,
    ) -> Result<Subgraph> {
        self.traverser.traverse_bfs(start_id, options).await
    }

    pub async fn get_callers(&self, node_id: &str, max_depth: usize) -> Result<Vec<RelatedNode>> {
        self.traverser.get_callers(node_id, max_depth).await
    }

    pub async fn get_callees(&self, node_id: &str, max_depth: usize) -> Result<Vec<RelatedNode>> {
        self.traverser.get_callees(node_id, max_depth).await
    }

    pub async fn get_call_graph(&self, node_id: &str, depth: usize) -> Result<Subgraph> {
        self.traverser.get_call_graph(node_id, depth).await
    }

    pub async fn get_type_hierarchy(&self, node_id: &str) -> Result<Subgraph> {
        self.traverser.get_type_hierarchy(node_id).await
    }

    pub async fn find_usages(&self, node_id: &str) -> Result<Vec<RelatedNode>> {
        self.traverser.find_usages(node_id).await
    }

    pub async fn get_impact_radius(&self, node_id: &str, max_depth: usize) -> Result<Subgraph> {
        self.traverser.get_impact_radius(node_id, max_depth).await
    }

    pub async fn find_path(
        &self,
        from_id: &str,
        to_id: &str,
        edge_kinds: &[EdgeKind],
        max_depth: usize,
    ) -> Result<Option<Vec<PathStep>>> {
        self.traverser
            .find_path(from_id, to_id, edge_kinds, max_depth)
            .await
    }

    pub async fn get_ancestors(&self, node_id: &str) -> Result<Vec<GraphNode>> {
        self.traverser.get_ancestors(node_id).await
    }

    pub async fn get_children(&self, node_id: &str) -> Result<Vec<GraphNode>> {
        self.traverser.get_children(node_id).await
    }

    pub async fn get_file_dependencies(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<String>> {
        self.traverser
            .get_file_dependencies(repo_name, file_path)
            .await
    }

    pub async fn get_file_dependents(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Vec<String>> {
        self.traverser
            .get_file_dependents(repo_name, file_path)
            .await
    }
}

pub fn match_chunk_node<'a>(
    extraction: &'a FileExtraction,
    symbol: Option<&str>,
    qualified_symbol: Option<&str>,
    chunk_type: &str,
) -> Option<&'a GraphNode> {
    if matches!(chunk_type, "file_remainder" | "generic") {
        return extraction.nodes.iter().find(|n| n.kind == NodeKind::File);
    }

    if let Some(qs) = qualified_symbol.filter(|s| !s.is_empty()) {
        let alt_qs = if qs.contains("::") {
            qs.replace("::", ".")
        } else {
            qs.replace('.', "::")
        };
        if let Some(hit) = extraction.nodes.iter().find(|n| {
            n.kind != NodeKind::File && (n.qualified_name == qs || n.qualified_name == alt_qs)
        }) {
            return Some(hit);
        }
    }

    if let Some(sym) = symbol.filter(|s| !s.is_empty()) {
        if let Some(hit) = extraction
            .nodes
            .iter()
            .find(|n| n.kind != NodeKind::File && n.name == sym)
        {
            return Some(hit);
        }
    }

    extraction.nodes.iter().find(|n| n.kind == NodeKind::File)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn test_service() -> (tempfile::TempDir, GraphService) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("test.db");
        let opts = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("connect sqlite");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("run migrations");
        (dir, GraphService::new(pool))
    }

    fn make_node(
        repo: &str,
        file: &str,
        kind: NodeKind,
        name: &str,
        qualified_name: &str,
        line: i64,
    ) -> GraphNode {
        let id = if kind == NodeKind::File {
            file_node_id(repo, file)
        } else {
            node_id(repo, file, kind, name, line)
        };
        GraphNode {
            id,
            repo_name: repo.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: qualified_name.to_string(),
            file_path: file.to_string(),
            language: "tsx".to_string(),
            start_line: line,
            end_line: line + 10,
            start_column: 0,
            end_column: 1,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: true,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 1_700_000_000,
        }
    }

    fn make_edge(
        repo: &str,
        source: &str,
        target: &str,
        kind: EdgeKind,
        line: Option<i64>,
        provenance: Option<EdgeProvenance>,
    ) -> GraphEdge {
        GraphEdge {
            repo_name: repo.to_string(),
            source: source.to_string(),
            target: target.to_string(),
            kind,
            metadata: None,
            line,
            column: None,
            provenance,
        }
    }

    #[tokio::test]
    async fn callers_callees_path_and_react_render_chain() {
        let (_dir, svc) = test_service().await;
        let repo = "web-app";

        let app = make_node(repo, "src/App.tsx", NodeKind::Component, "App", "App", 1);
        let header = make_node(
            repo,
            "src/Header.tsx",
            NodeKind::Component,
            "Header",
            "Header",
            1,
        );
        let user_menu = make_node(
            repo,
            "src/UserMenu.tsx",
            NodeKind::Component,
            "UserMenu",
            "UserMenu",
            1,
        );
        let use_auth = make_node(
            repo,
            "src/hooks/useAuth.ts",
            NodeKind::Function,
            "useAuth",
            "useAuth",
            5,
        );

        let mut jsx_edge = make_edge(
            repo,
            &app.id,
            &header.id,
            EdgeKind::Calls,
            Some(12),
            Some(EdgeProvenance::Heuristic),
        );
        jsx_edge.metadata = Some(serde_json::json!({"synthesizedBy": "jsx-render", "via": "Header"}));

        let edges = vec![
            jsx_edge,
            make_edge(
                repo,
                &header.id,
                &user_menu.id,
                EdgeKind::Calls,
                Some(20),
                Some(EdgeProvenance::Heuristic),
            ),
            make_edge(
                repo,
                &user_menu.id,
                &use_auth.id,
                EdgeKind::Calls,
                Some(8),
                Some(EdgeProvenance::Import),
            ),
            make_edge(
                repo,
                &user_menu.id,
                &use_auth.id,
                EdgeKind::Calls,
                Some(8),
                Some(EdgeProvenance::Import),
            ),
        ];

        svc.store()
            .upsert_nodes(&[app.clone(), header.clone(), user_menu.clone(), use_auth.clone()])
            .await
            .unwrap();
        svc.store().insert_edges(&edges).await.unwrap();

        let stats = svc.get_repo_stats(repo).await.unwrap();
        assert_eq!(stats.nodes, 4);
        assert_eq!(stats.edges, 3);

        let callers = svc.get_callers(&use_auth.id, 3).await.unwrap();
        let caller_names: Vec<&str> = callers.iter().map(|r| r.node.name.as_str()).collect();
        assert_eq!(caller_names, vec!["UserMenu", "Header", "App"]);
        assert_eq!(callers[0].depth, 1);
        assert_eq!(callers[1].depth, 2);
        assert_eq!(callers[2].depth, 3);

        let callees = svc.get_callees(&app.id, 3).await.unwrap();
        let callee_names: Vec<&str> = callees.iter().map(|r| r.node.name.as_str()).collect();
        assert_eq!(callee_names, vec!["Header", "UserMenu", "useAuth"]);

        let path = svc
            .find_path(&app.id, &use_auth.id, &[EdgeKind::Calls], 5)
            .await
            .unwrap()
            .expect("path exists");
        let path_names: Vec<&str> = path.iter().map(|s| s.node.name.as_str()).collect();
        assert_eq!(path_names, vec!["App", "Header", "UserMenu", "useAuth"]);

        let summary = svc.get_node_degree_summary(&use_auth.id).await.unwrap();
        assert_eq!(summary.callers, 1);
        assert_eq!(summary.callees, 0);
        assert_eq!(summary.importers, 1);
    }

    #[tokio::test]
    async fn impact_radius_expands_containers_without_climbing_contains() {
        let (_dir, svc) = test_service().await;
        let repo = "svc";

        let cls = make_node(repo, "src/svc.rs", NodeKind::Struct, "AuthService", "AuthService", 1);
        let login = make_node(repo, "src/svc.rs", NodeKind::Method, "login", "AuthService::login", 10);
        let logout = make_node(repo, "src/svc.rs", NodeKind::Method, "logout", "AuthService::logout", 25);
        let handler = make_node(repo, "src/http.rs", NodeKind::Function, "handle_login", "handle_login", 5);
        let other = make_node(repo, "src/http.rs", NodeKind::Function, "handle_logout", "handle_logout", 20);

        svc.store()
            .upsert_nodes(&[cls.clone(), login.clone(), logout.clone(), handler.clone(), other.clone()])
            .await
            .unwrap();
        svc.store()
            .insert_edges(&[
                make_edge(repo, &cls.id, &login.id, EdgeKind::Contains, None, Some(EdgeProvenance::TreeSitter)),
                make_edge(repo, &cls.id, &logout.id, EdgeKind::Contains, None, Some(EdgeProvenance::TreeSitter)),
                make_edge(repo, &handler.id, &login.id, EdgeKind::Calls, Some(9), Some(EdgeProvenance::Import)),
                make_edge(repo, &other.id, &logout.id, EdgeKind::Calls, Some(24), Some(EdgeProvenance::Import)),
            ])
            .await
            .unwrap();

        let struct_impact = svc.get_impact_radius(&cls.id, 2).await.unwrap();
        assert!(struct_impact.nodes.contains_key(&login.id));
        assert!(struct_impact.nodes.contains_key(&logout.id));
        assert!(struct_impact.nodes.contains_key(&handler.id));
        assert!(struct_impact.nodes.contains_key(&other.id));

        let method_impact = svc.get_impact_radius(&login.id, 3).await.unwrap();
        assert!(method_impact.nodes.contains_key(&handler.id));
        assert!(!method_impact.nodes.contains_key(&cls.id));
        assert!(!method_impact.nodes.contains_key(&logout.id));
        assert!(!method_impact.nodes.contains_key(&other.id));
    }

    #[tokio::test]
    async fn delete_repo_and_single_file_replace_snapshot_and_retry() {
        let (_dir, svc) = test_service().await;
        let repo = "app";

        let caller = make_node(repo, "src/a.ts", NodeKind::Function, "run", "run", 1);
        let callee = make_node(repo, "src/b.ts", NodeKind::Function, "helper", "helper", 1);

        let ext_a = FileExtraction {
            file: Some(GraphFile {
                repo_name: repo.to_string(),
                path: "src/a.ts".to_string(),
                content_hash: "h1".to_string(),
                language: "typescript".to_string(),
                size: 100,
                modified_at: 1,
                indexed_at: 1,
                node_count: 1,
                errors: Vec::new(),
            }),
            nodes: vec![caller.clone()],
            edges: Vec::new(),
            imports: Vec::new(),
            unresolved_refs: vec![UnresolvedRef {
                id: None,
                repo_name: repo.to_string(),
                from_node_id: caller.id.clone(),
                reference_name: "util.missingFn".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 4,
                column: 2,
                candidates: Vec::new(),
                file_path: "src/a.ts".to_string(),
                language: "typescript".to_string(),
                status: RefStatus::Pending,
                name_tail: String::new(),
            }],
        };
        let ext_b = FileExtraction {
            file: Some(GraphFile {
                repo_name: repo.to_string(),
                path: "src/b.ts".to_string(),
                content_hash: "h2".to_string(),
                language: "typescript".to_string(),
                size: 50,
                modified_at: 1,
                indexed_at: 1,
                node_count: 1,
                errors: Vec::new(),
            }),
            nodes: vec![callee.clone()],
            edges: vec![make_edge(
                repo,
                &caller.id,
                &callee.id,
                EdgeKind::Calls,
                Some(3),
                Some(EdgeProvenance::Import),
            )],
            imports: Vec::new(),
            unresolved_refs: Vec::new(),
        };

        svc.replace_repo_extraction(repo, &[ext_a, ext_b])
            .await
            .unwrap();

        let pending = svc
            .store()
            .get_pending_unresolved_refs(repo, None)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].name_tail, "missingFn");

        svc.store()
            .mark_unresolved_failed(&[pending[0].id.unwrap()])
            .await
            .unwrap();

        let retryable = svc
            .store()
            .get_retryable_failed_refs(repo, &["missingFn".to_string()], 500)
            .await
            .unwrap();
        assert_eq!(retryable.len(), 1);

        let updated_callee = make_node(repo, "src/b.ts", NodeKind::Function, "helper", "helper", 10);
        let snapshot = svc
            .replace_file_extraction(
                repo,
                "src/b.ts",
                &FileExtraction {
                    file: None,
                    nodes: vec![updated_callee],
                    edges: Vec::new(),
                    imports: Vec::new(),
                    unresolved_refs: Vec::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].target_name, "helper");
        assert_eq!(snapshot[0].source_file_path, "src/a.ts");

        svc.delete_repo(repo).await.unwrap();
        assert!(!svc.has_repo_graph(repo).await.unwrap());
        let stats = svc.get_repo_stats(repo).await.unwrap();
        assert_eq!(stats.nodes, 0);
        assert_eq!(stats.edges, 0);
        assert_eq!(stats.files, 0);
    }

    #[tokio::test]
    async fn bfs_respects_limit_priority_and_parallel_edges() {
        let (_dir, svc) = test_service().await;
        let repo = "r";
        let root = make_node(repo, "src/r.rs", NodeKind::Struct, "Root", "Root", 1);
        let child = make_node(repo, "src/r.rs", NodeKind::Method, "child", "Root::child", 5);
        let ext = make_node(repo, "src/e.rs", NodeKind::Function, "ext", "ext", 1);

        svc.store()
            .upsert_nodes(&[root.clone(), child.clone(), ext.clone()])
            .await
            .unwrap();
        svc.store()
            .insert_edges(&[
                make_edge(repo, &root.id, &ext.id, EdgeKind::References, Some(2), Some(EdgeProvenance::Heuristic)),
                make_edge(repo, &root.id, &child.id, EdgeKind::Contains, None, Some(EdgeProvenance::TreeSitter)),
                make_edge(repo, &root.id, &child.id, EdgeKind::Calls, Some(3), Some(EdgeProvenance::TreeSitter)),
            ])
            .await
            .unwrap();

        let sub = svc
            .traverse_bfs(
                &root.id,
                &TraversalOptions {
                    max_depth: 1,
                    limit: 2,
                    direction: TraversalDirection::Outgoing,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(sub.nodes.len(), 2);
        assert!(sub.nodes.contains_key(&root.id));
        assert!(sub.nodes.contains_key(&child.id));
        assert!(!sub.nodes.contains_key(&ext.id));
        assert_eq!(sub.edges.len(), 2);
    }

    #[tokio::test]
    async fn end_to_end_react_tsx_extraction_resolution_and_traversal() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;
        let repo = "react-demo";

        let use_auth_src = r#"
export function useAuth() {
    return { user: "chris" };
}
"#;
        let user_menu_src = r#"
import { useAuth } from "../hooks/useAuth";
export const UserMenu = () => {
    const auth = useAuth();
    return <div>{auth.user}</div>;
};
"#;
        let header_src = r#"
import { UserMenu } from "./UserMenu";
export function Header() {
    return <header><UserMenu /></header>;
}
"#;
        let app_src = r#"
import { Header } from "./components/Header";
export function App() {
    return <main><Header /></main>;
}
"#;

        let exts = vec![
            extract_file(repo, "src/hooks/useAuth.ts", Language::TypeScript, use_auth_src),
            extract_file(repo, "src/components/UserMenu.tsx", Language::TypeScriptTsx, user_menu_src),
            extract_file(repo, "src/components/Header.tsx", Language::TypeScriptTsx, header_src),
            extract_file(repo, "src/App.tsx", Language::TypeScriptTsx, app_src),
        ];

        let summary = svc.index_repo_extractions(repo, &exts).await.unwrap();
        assert!(summary.resolved >= 6);

        let use_auth_nodes = svc.store().get_nodes_by_name(repo, "useAuth").await.unwrap();
        assert_eq!(use_auth_nodes.len(), 1);

        let callers = svc.get_callers(&use_auth_nodes[0].id, 3).await.unwrap();
        let names: Vec<&str> = callers.iter().map(|c| c.node.name.as_str()).collect();
        assert_eq!(names, vec!["UserMenu", "Header", "App"]);

        let app_nodes = svc.store().get_nodes_by_name(repo, "App").await.unwrap();
        let path = svc
            .find_path(&app_nodes[0].id, &use_auth_nodes[0].id, &[EdgeKind::Calls], 5)
            .await
            .unwrap()
            .expect("path from App to useAuth");
        let path_names: Vec<&str> = path.iter().map(|s| s.node.name.as_str()).collect();
        assert_eq!(path_names, vec!["App", "Header", "UserMenu", "useAuth"]);
    }

    #[tokio::test]
    async fn end_to_end_rust_and_single_file_incremental_retry() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;
        let repo = "rust-demo";

        let main_src = r#"
use crate::engine::Engine;
fn run_app() {
    Engine::execute();
}
"#;
        let ext_main = extract_file(repo, "src/main.rs", Language::Rust, main_src);
        svc.index_single_file_extraction(repo, "src/main.rs", &ext_main)
            .await
            .unwrap();

        let engine_src = r#"
pub struct Engine;
impl Engine {
    pub fn execute() {}
}
"#;
        let ext_engine = extract_file(repo, "src/engine.rs", Language::Rust, engine_src);
        let inc = svc
            .index_single_file_extraction(repo, "src/engine.rs", &ext_engine)
            .await
            .unwrap();
        assert!(inc.retried_resolved >= 1);

        let exec_nodes = svc
            .store()
            .get_nodes_by_qualified_name(repo, "Engine::execute")
            .await
            .unwrap();
        assert_eq!(exec_nodes.len(), 1);
        let callers = svc.get_callers(&exec_nodes[0].id, 2).await.unwrap();
        assert_eq!(callers.len(), 1);
        assert_eq!(callers[0].node.name, "run_app");
    }

    #[tokio::test]
    async fn end_to_end_python_java_csharp_and_cpp_extraction_and_resolution() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;

        let py_repo = "py-demo";
        let py_exts = vec![
            extract_file(
                py_repo,
                "app/auth.py",
                Language::Python,
                "class BaseAuth:\n    pass\n\ndef verify_token(tok):\n    return bool(tok)\n",
            ),
            extract_file(
                py_repo,
                "app/views.py",
                Language::Python,
                "from app.auth import BaseAuth, verify_token\n\nclass OAuth(BaseAuth):\n    def check(self, tok):\n        return verify_token(tok)\n",
            ),
        ];
        svc.index_repo_extractions(py_repo, &py_exts).await.unwrap();
        let verify = &svc.store().get_nodes_by_name(py_repo, "verify_token").await.unwrap()[0];
        let py_callers = svc.get_callers(&verify.id, 2).await.unwrap();
        assert!(py_callers.iter().any(|c| c.node.name == "check"));
        let oauth = &svc.store().get_nodes_by_name(py_repo, "OAuth").await.unwrap()[0];
        let py_hierarchy = svc.get_type_hierarchy(&oauth.id).await.unwrap();
        assert!(py_hierarchy.nodes.values().any(|n| n.name == "BaseAuth"));

        let java_repo = "java-demo";
        let java_exts = vec![
            extract_file(
                java_repo,
                "src/RunnableTask.java",
                Language::Java,
                "public interface RunnableTask { void run(); }",
            ),
            extract_file(
                java_repo,
                "src/Worker.java",
                Language::Java,
                "public class Worker implements RunnableTask { public void run() { execute(); } void execute() {} }",
            ),
        ];
        svc.index_repo_extractions(java_repo, &java_exts).await.unwrap();
        let worker = &svc.store().get_nodes_by_name(java_repo, "Worker").await.unwrap()[0];
        let java_hierarchy = svc.get_type_hierarchy(&worker.id).await.unwrap();
        assert!(java_hierarchy.nodes.values().any(|n| n.name == "RunnableTask"));
        let exec = &svc.store().get_nodes_by_name(java_repo, "execute").await.unwrap()[0];
        assert!(svc
            .get_callers(&exec.id, 2)
            .await
            .unwrap()
            .iter()
            .any(|c| c.node.name == "run"));

        let cs_repo = "cs-demo";
        let cs_exts = vec![
            extract_file(
                cs_repo,
                "Services/Repo.cs",
                Language::CSharp,
                "public interface IRepo {}\npublic class UserRepo : IRepo { public void Save() {} }",
            ),
            extract_file(
                cs_repo,
                "Controllers/UserController.cs",
                Language::CSharp,
                "public class UserController { public void Create() { var r = new UserRepo(); r.Save(); } }",
            ),
        ];
        svc.index_repo_extractions(cs_repo, &cs_exts).await.unwrap();
        let user_repo = &svc.store().get_nodes_by_name(cs_repo, "UserRepo").await.unwrap()[0];
        assert!(svc
            .get_type_hierarchy(&user_repo.id)
            .await
            .unwrap()
            .nodes
            .values()
            .any(|n| n.name == "IRepo"));
        let save = &svc.store().get_nodes_by_name(cs_repo, "Save").await.unwrap()[0];
        assert!(svc
            .get_callers(&save.id, 2)
            .await
            .unwrap()
            .iter()
            .any(|c| c.node.name == "Create"));

        let cpp_repo = "cpp-demo";
        let cpp_exts = vec![
            extract_file(
                cpp_repo,
                "src/math.h",
                Language::Cpp,
                "int compute(int x) { return x + 1; }",
            ),
            extract_file(
                cpp_repo,
                "src/main.cpp",
                Language::Cpp,
                "#include \"math.h\"\nint main() { return compute(41); }",
            ),
        ];
        svc.index_repo_extractions(cpp_repo, &cpp_exts).await.unwrap();
        let deps = svc.get_file_dependencies(cpp_repo, "src/main.cpp").await.unwrap();
        assert_eq!(deps, vec!["src/math.h"]);
        let compute = &svc.store().get_nodes_by_name(cpp_repo, "compute").await.unwrap()[0];
        assert!(svc
            .get_callers(&compute.id, 2)
            .await
            .unwrap()
            .iter()
            .any(|c| c.node.name == "main"));
    }

    #[test]
    fn match_chunk_node_prefers_qualified_symbol_then_symbol_then_file() {
        use crate::services::ingestion::code_chunker::Language;

        let ext = extract_file(
            "demo",
            "src/auth.rs",
            Language::Rust,
            "pub struct Auth;\nimpl Auth {\n    pub fn login(&self) {}\n}\npub fn login() {}\n",
        );

        let method = match_chunk_node(&ext, Some("login"), Some("Auth::login"), "function")
            .expect("matches qualified method");
        assert_eq!(method.qualified_name, "Auth::login");

        let container = match_chunk_node(&ext, Some("Auth"), None, "struct")
            .expect("matches struct container");
        assert_eq!(container.kind, NodeKind::Struct);

        let fallback = match_chunk_node(&ext, None, None, "file_remainder")
            .expect("falls back to file node");
        assert_eq!(fallback.kind, NodeKind::File);
    }

    #[tokio::test]
    async fn cpp_many_stdlib_includes_and_calls_resolve_quickly() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;
        let repo = "cpp-scale";
        let mut exts = Vec::with_capacity(151);
        exts.push(extract_file(
            repo,
            "include/core.h",
            Language::Cpp,
            "int core_eval(int x) { return x * 2; }\n",
        ));

        let std_includes = "\
#include <vector>\n#include <string>\n#include <cstdio>\n#include <cmath>\n\
#include <algorithm>\n#include <memory>\n#include <cstdint>\n#include <map>\n\
#include <unordered_map>\n#include <functional>\n#include \"core.h\"\n";

        for i in 0..150 {
            let mut src = String::from(std_includes);
            src.push_str(&format!("int worker_{i}(int n) {{\n"));
            for k in 0..25 {
                src.push_str(&format!("  n += unknown_std_{k}(n);\n"));
            }
            src.push_str("  return core_eval(n);\n}\n");
            exts.push(extract_file(
                repo,
                &format!("src/mod_{i}.cpp"),
                Language::Cpp,
                &src,
            ));
        }

        let start = Instant::now();
        let summary = svc.index_repo_extractions(repo, &exts).await.unwrap();
        let elapsed = start.elapsed();

        assert!(summary.resolved >= 300, "expected >= 300 resolved edges, got {}", summary.resolved);
        assert!(
            elapsed.as_secs() < 5,
            "C++ scale resolution took too long: {elapsed:?}"
        );
    }
}
