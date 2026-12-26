pub mod extract;
pub mod ids;
pub mod metrics;
pub mod resolve;
pub mod store;
pub mod traverse;
pub mod types;

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use anyhow::Result;
use sqlx::SqlitePool;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

pub use extract::extract_file;
pub use ids::{file_node_id, node_id};
pub use metrics::compute_repo_metrics;
pub use resolve::ResolutionSummary;
pub use store::{file_extension_label, GraphStore};
pub use traverse::GraphTraverser;
pub use types::{
    reference_name_tail, CrossFileIncomingEdge, EdgeKind, EdgeProvenance, FileExtraction,
    GraphEdge, GraphFile, GraphImport, GraphNode, NodeDegreeSummary, NodeKind, NodeMetrics,
    NodeSortBy, PathStep, RefStatus, RelatedNode, RepoGraphStats, Subgraph, TraversalDirection,
    TraversalOptions, UnresolvedRef,
};

pub const STANDALONE_REPO: &str = "__standalone__";

#[derive(Clone)]
pub struct GraphService {
    store: GraphStore,
    traverser: GraphTraverser,
}

impl GraphService {
    pub fn write_lock() -> &'static Arc<Mutex<()>> {
        static GRAPH_WRITE_LOCK: OnceLock<Arc<Mutex<()>>> = OnceLock::new();
        GRAPH_WRITE_LOCK.get_or_init(|| Arc::new(Mutex::new(())))
    }

    pub async fn spawn_delete_repo_background(pool: SqlitePool, repo_name: String) {
        let guard = Arc::clone(Self::write_lock()).lock_owned().await;
        tokio::spawn(async move {
            let _guard = guard;
            let store = GraphStore::new(pool);
            if let Err(e) = store.delete_repo(&repo_name).await {
                error!("background graph delete_repo({repo_name}) failed: {e:#}");
            } else {
                info!("background graph delete_repo({repo_name}) complete");
            }
        });
    }

    pub async fn spawn_clear_all_background(pool: SqlitePool) {
        let guard = Arc::clone(Self::write_lock()).lock_owned().await;
        tokio::spawn(async move {
            let _guard = guard;
            let store = GraphStore::new(pool);
            if let Err(e) = store.clear_all().await {
                error!("background graph clear_all failed: {e:#}");
            } else {
                info!("background graph clear_all complete");
            }
        });
    }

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

        let metrics_exts = Arc::clone(&exts);
        let resolved_arc = Arc::new(resolved_edges);
        let metrics_edges = Arc::clone(&resolved_arc);
        let metrics_map = tokio::task::spawn_blocking(move || {
            let all_nodes: Vec<GraphNode> = metrics_exts
                .iter()
                .flat_map(|e| e.nodes.iter().cloned())
                .collect();
            let all_edges: Vec<GraphEdge> = metrics_exts
                .iter()
                .flat_map(|e| e.edges.iter().cloned())
                .chain(metrics_edges.iter().cloned())
                .collect();
            metrics::compute_repo_metrics(&all_nodes, &all_edges)
        })
        .await?;

        let db_t0 = Instant::now();
        let _write_guard = Self::write_lock().lock().await;
        self.store
            .replace_repo_resolved_with_metrics(
                repo_name,
                &exts,
                &resolved_arc,
                &failed_refs,
                Some(&metrics_map),
                cancel,
            )
            .await?;
        drop(_write_guard);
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
        let _write_guard = Self::write_lock().lock().await;
        let snapshot = self
            .store
            .replace_file_extraction(repo_name, file_path, extraction)
            .await?;
        let summary =
            resolve::resolve_file_incremental(&self.store, repo_name, file_path, &snapshot).await?;
        self.recompute_repo_metrics_unlocked(repo_name).await?;
        Ok(summary)
    }

    pub async fn recompute_repo_metrics(&self, repo_name: &str) -> Result<()> {
        let _write_guard = Self::write_lock().lock().await;
        self.recompute_repo_metrics_unlocked(repo_name).await
    }

    async fn recompute_repo_metrics_unlocked(&self, repo_name: &str) -> Result<()> {
        let nodes = self.store.get_all_nodes_by_repo(repo_name).await?;
        if nodes.is_empty() {
            return Ok(());
        }
        let edges = self.store.get_all_edges_by_repo(repo_name).await?;
        let computed = tokio::task::spawn_blocking(move || {
            metrics::compute_repo_metrics(&nodes, &edges)
        })
        .await?;
        self.store.replace_repo_metrics(repo_name, &computed).await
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
        let _write_guard = Self::write_lock().lock().await;
        self.store.delete_repo(repo_name).await
    }

    pub async fn delete_file(&self, repo_name: &str, file_path: &str) -> Result<()> {
        let _write_guard = Self::write_lock().lock().await;
        self.store.delete_file(repo_name, file_path).await
    }

    pub async fn clear_all(&self) -> Result<()> {
        let _write_guard = Self::write_lock().lock().await;
        self.store.clear_all().await
    }

    pub async fn has_repo_graph(&self, repo_name: &str) -> Result<bool> {
        self.store.has_repo_graph(repo_name).await
    }

    pub async fn list_repos(&self) -> Result<Vec<RepoGraphStats>> {
        self.store.list_repos().await
    }

    pub async fn load_file_graph(&self, repo_name: &str, max_nodes: usize) -> Result<Subgraph> {
        self.store.load_file_graph(repo_name, max_nodes).await
    }

    pub async fn load_symbol_graph(&self, repo_name: &str, max_nodes: usize) -> Result<Subgraph> {
        self.store.load_symbol_graph(repo_name, max_nodes).await
    }

    pub async fn search_nodes(
        &self,
        repo_name: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<GraphNode>> {
        self.store.search_nodes(repo_name, query, limit).await
    }

    pub async fn get_repo_kind_counts(
        &self,
        repo_name: &str,
    ) -> Result<(
        std::collections::HashMap<NodeKind, i64>,
        std::collections::HashMap<EdgeKind, i64>,
    )> {
        self.store.get_repo_kind_counts(repo_name).await
    }

    pub async fn get_repo_kind_counts_filtered(
        &self,
        repo_name: &str,
        excluded_extensions: &std::collections::HashSet<String>,
    ) -> Result<(
        std::collections::HashMap<NodeKind, i64>,
        std::collections::HashMap<EdgeKind, i64>,
    )> {
        self.store
            .get_repo_kind_counts_filtered(repo_name, excluded_extensions)
            .await
    }

    pub async fn find_edges_in_repo_between(
        &self,
        repo_name: &str,
        node_ids: &std::collections::HashSet<String>,
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        self.store
            .find_edges_in_repo_between(repo_name, node_ids, kinds)
            .await
    }

    pub async fn load_direct_connections(
        &self,
        node_id: &str,
        allowed_node_kinds: &[NodeKind],
        allowed_edge_kinds: &[EdgeKind],
        depth: usize,
    ) -> Result<(Vec<GraphNode>, Vec<GraphEdge>)> {
        self.store
            .load_direct_connections(node_id, allowed_node_kinds, allowed_edge_kinds, depth)
            .await
    }

    pub async fn load_filtered_graph(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        max_nodes: usize,
    ) -> Result<Subgraph> {
        self.store
            .load_filtered_graph(repo_name, node_kind_groups, edge_kinds, max_nodes)
            .await
    }

    pub async fn load_filtered_graph_sorted(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        max_nodes: usize,
        sort_by: NodeSortBy,
    ) -> Result<Subgraph> {
        self.store
            .load_filtered_graph_sorted(repo_name, node_kind_groups, edge_kinds, max_nodes, sort_by)
            .await
    }

    pub async fn load_filtered_graph_with_extensions(
        &self,
        repo_name: &str,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        excluded_extensions: &std::collections::HashSet<String>,
        max_nodes: usize,
        sort_by: NodeSortBy,
    ) -> Result<Subgraph> {
        self.store
            .load_filtered_graph_with_extensions(
                repo_name,
                node_kind_groups,
                edge_kinds,
                excluded_extensions,
                max_nodes,
                sort_by,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_repo_hotspots(
        &self,
        allowed_repos: &[String],
        repo_filter: Option<&str>,
        kinds: &[NodeKind],
        sort_by: NodeSortBy,
        min_cognitive: Option<i64>,
        min_cyclomatic: Option<i64>,
        min_fan_in: Option<i64>,
        cycles_only: bool,
        limit: usize,
    ) -> Result<(Vec<GraphNode>, usize, usize)> {
        self.store
            .get_repo_hotspots(
                allowed_repos,
                repo_filter,
                kinds,
                sort_by,
                min_cognitive,
                min_cyclomatic,
                min_fan_in,
                cycles_only,
                limit,
            )
            .await
    }

    pub async fn search_nodes_by_kinds(
        &self,
        repo_name: &str,
        node_kinds: &[NodeKind],
        tokens: &[String],
        limit: usize,
    ) -> Result<Vec<GraphNode>> {
        self.store
            .search_nodes_by_kinds(repo_name, node_kinds, tokens, limit)
            .await
    }

    pub async fn get_node_by_id(&self, node_id: &str) -> Result<Option<GraphNode>> {
        self.store.get_node_by_id(node_id).await
    }

    pub async fn find_edges_between_nodes(
        &self,
        node_ids: &[String],
        kinds: &[EdgeKind],
    ) -> Result<Vec<GraphEdge>> {
        self.store.find_edges_between_nodes(node_ids, kinds).await
    }

    pub async fn get_file_record(
        &self,
        repo_name: &str,
        file_path: &str,
    ) -> Result<Option<GraphFile>> {
        self.store.get_file_record(repo_name, file_path).await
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

fn strip_generics_in_qualified_symbol(qs: &str) -> String {
    let mut out = String::with_capacity(qs.len());
    let mut depth = 0usize;
    for ch in qs.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn chunk_type_matches_node_kind(chunk_type: &str, kind: NodeKind) -> bool {
    match chunk_type {
        "class_definition" | "class_declaration" | "class_specifier" | "record_declaration" => {
            matches!(kind, NodeKind::Class | NodeKind::Component)
        }
        "struct_item" | "struct_specifier" | "struct_declaration" => kind == NodeKind::Struct,
        "enum_item" | "enum_declaration" => kind == NodeKind::Enum,
        "interface_declaration" => kind == NodeKind::Interface,
        "trait_item" => kind == NodeKind::Trait,
        "type_alias_declaration" | "type_item" => kind == NodeKind::TypeAlias,
        "functional_component" | "class_component" => kind == NodeKind::Component,
        "method_declaration" | "method_definition" | "constructor_declaration" => {
            matches!(kind, NodeKind::Method | NodeKind::Function)
        }
        "function_definition" | "function_declaration" | "function_item" | "hook" => {
            matches!(kind, NodeKind::Function | NodeKind::Method | NodeKind::Component)
        }
        _ => true,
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
        let stripped = strip_generics_in_qualified_symbol(qs);
        let candidates = [
            qs.to_string(),
            stripped.clone(),
            if stripped.contains("::") {
                stripped.replace("::", ".")
            } else {
                stripped.replace('.', "::")
            },
        ];
        if let Some(hit) = extraction.nodes.iter().find(|n| {
            n.kind != NodeKind::File
                && chunk_type_matches_node_kind(chunk_type, n.kind)
                && candidates.contains(&n.qualified_name)
        }) {
            return Some(hit);
        }
        if let Some(hit) = extraction.nodes.iter().find(|n| {
            n.kind != NodeKind::File && candidates.contains(&n.qualified_name)
        }) {
            return Some(hit);
        }
        // Suffix match for nested C++/Java/Rust scopes (e.g. chunker `B::foo` vs extractor `A::B::foo`).
        let suffix_colon = format!("::{stripped}");
        let suffix_dot = format!(".{stripped}");
        if let Some(hit) = extraction.nodes.iter().find(|n| {
            n.kind != NodeKind::File
                && chunk_type_matches_node_kind(chunk_type, n.kind)
                && (n.qualified_name.ends_with(&suffix_colon)
                    || n.qualified_name.ends_with(&suffix_dot))
        }) {
            return Some(hit);
        }
    }

    if let Some(sym) = symbol.filter(|s| !s.is_empty()) {
        let stripped_sym = strip_generics_in_qualified_symbol(sym);
        if let Some(hit) = extraction.nodes.iter().find(|n| {
            n.kind != NodeKind::File
                && chunk_type_matches_node_kind(chunk_type, n.kind)
                && (n.name == sym || n.name == stripped_sym)
        }) {
            return Some(hit);
        }
        if let Some(hit) = extraction
            .nodes
            .iter()
            .find(|n| n.kind != NodeKind::File && (n.name == sym || n.name == stripped_sym))
        {
            return Some(hit);
        }
    }

    let has_symbol_hint = qualified_symbol.is_some_and(|s| !s.is_empty())
        || symbol.is_some_and(|s| !s.is_empty());
    if has_symbol_hint {
        return None;
    }

    extraction.nodes.iter().find(|n| n.kind == NodeKind::File)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::ingestion::code_chunker::Language;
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
            is_default_export: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 1_700_000_000,
            metrics: NodeMetrics::default(),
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

    #[tokio::test]
    async fn csharp_interfaces_di_generics_and_file_edges_resolve_across_namespaces() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;
        let repo = "bfg-demo";

        let exts = vec![
            extract_file(
                repo,
                "src/BFG/BFG.Business.Core/Products/Interfaces/IPimCoreManager.cs",
                Language::CSharp,
                "namespace BFG.Business.Core.Products.Interfaces;\n\
                 public interface IPimCoreManager {\n\
                     string Get(int id);\n\
                 }\n",
            ),
            extract_file(
                repo,
                "src/BFG/BFG.Business.Core/Products/PimCoreManager.cs",
                Language::CSharp,
                "using BFG.Business.Core.Products.Interfaces;\n\
                 public class PimCoreManager : IPimCoreManager {\n\
                     public string Get(int id) { return \"ok\"; }\n\
                 }\n",
            ),
            extract_file(
                repo,
                "src/BFG/BFG.App.ProductApi/Controllers/ProductController.cs",
                Language::CSharp,
                "using BFG.Business.Core.Products.Interfaces;\n\
                 public class ProductController {\n\
                     private readonly IPimCoreManager _mgr;\n\
                     public ProductController(IPimCoreManager mgr) { _mgr = mgr; }\n\
                 }\n",
            ),
            extract_file(
                repo,
                "src/BFG/BFG.Business.Core/ECommerce/ShoppingCartManager.cs",
                Language::CSharp,
                "using BFG.Business.Core.Products.Interfaces;\n\
                 public class ShoppingCartManager(IPimCoreManager _pimMgr) {\n\
                     public string Check() { return _pimMgr.Get(1); }\n\
                 }\n",
            ),
            extract_file(
                repo,
                "src/BFG/BFG.Web/Configuration/BFGServicesConfig.cs",
                Language::CSharp,
                "using BFG.Business.Core.Products.Interfaces;\n\
                 using BFG.Business.Core.Products;\n\
                 public class BFGServicesConfig {\n\
                     public void Configure(IServiceCollection services) {\n\
                         services.AddScoped<IPimCoreManager, PimCoreManager>();\n\
                     }\n\
                 }\n",
            ),
        ];

        svc.index_repo_extractions(repo, &exts).await.unwrap();

        let iface = &svc
            .store()
            .get_nodes_by_name(repo, "IPimCoreManager")
            .await
            .unwrap()[0];
        assert_eq!(iface.kind, NodeKind::Interface);

        let incoming = svc
            .store()
            .get_incoming_edges(&iface.id, &[])
            .await
            .unwrap();
        assert!(
            incoming.iter().any(|e| e.kind == EdgeKind::Implements),
            "expected PimCoreManager --implements--> IPimCoreManager, got {incoming:?}"
        );
        let ref_sources: Vec<String> = incoming
            .iter()
            .filter(|e| e.kind == EdgeKind::References)
            .map(|e| e.source.clone())
            .collect();
        assert!(
            ref_sources.len() >= 3,
            "expected ProductController, ShoppingCartManager (C# 12 primary ctor), and Configure to reference IPimCoreManager, got {incoming:?}"
        );

        // File-level roll-up: IPimCoreManager.cs must have incoming file-to-file Imports edges from ALL 4 consumers!
        let iface_file_id = ids::file_node_id(
            repo,
            "src/BFG/BFG.Business.Core/Products/Interfaces/IPimCoreManager.cs",
        );
        let file_incoming = svc
            .store()
            .get_incoming_edges(&iface_file_id, &[EdgeKind::Imports])
            .await
            .unwrap();
        assert_eq!(
            file_incoming.len(),
            4,
            "expected PimCoreManager.cs, ProductController.cs, ShoppingCartManager.cs, and BFGServicesConfig.cs to link to IPimCoreManager.cs, got {file_incoming:?}"
        );
    }

    #[tokio::test]
    async fn typescript_and_rust_interfaces_and_traits_resolve_type_references() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;

        let ts_repo = "ts-iface-demo";
        let ts_exts = vec![
            extract_file(
                ts_repo,
                "src/types.ts",
                Language::TypeScript,
                "export interface AuthClient { token(): string; }\n",
            ),
            extract_file(
                ts_repo,
                "src/service.ts",
                Language::TypeScript,
                "import { AuthClient } from './types';\n\
                 export class UserService {\n\
                     client: AuthClient;\n\
                     constructor(c: AuthClient) { this.client = c; }\n\
                 }\n",
            ),
        ];
        svc.index_repo_extractions(ts_repo, &ts_exts).await.unwrap();
        let auth_iface = &svc
            .store()
            .get_nodes_by_name(ts_repo, "AuthClient")
            .await
            .unwrap()[0];
        let ts_in = svc
            .store()
            .get_incoming_edges(&auth_iface.id, &[EdgeKind::References])
            .await
            .unwrap();
        assert!(
            !ts_in.is_empty(),
            "expected UserService to reference AuthClient interface"
        );

        let rs_repo = "rs-trait-demo";
        let rs_exts = vec![
            extract_file(
                rs_repo,
                "src/store.rs",
                Language::Rust,
                "pub trait Storage { fn save(&self); }\n",
            ),
            extract_file(
                rs_repo,
                "src/app.rs",
                Language::Rust,
                "use crate::store::Storage;\n\
                 pub fn persist<S: Storage>(s: &S) { s.save(); }\n",
            ),
        ];
        svc.index_repo_extractions(rs_repo, &rs_exts).await.unwrap();
        let storage_trait = &svc
            .store()
            .get_nodes_by_name(rs_repo, "Storage")
            .await
            .unwrap()[0];
        let rs_in = svc
            .store()
            .get_incoming_edges(&storage_trait.id, &[EdgeKind::References])
            .await
            .unwrap();
        assert!(
            !rs_in.is_empty(),
            "expected persist<S: Storage> to reference Storage trait"
        );
    }

    #[tokio::test]
    async fn react_nested_src_imports_prop_components_barrels_dynamic_lazy_and_default_exports() {
        use crate::services::ingestion::code_chunker::Language;

        let (_dir, svc) = test_service().await;
        let repo = "sfa-react-demo";

        let exts = vec![
            extract_file(
                repo,
                "react/src/hooks/useOrder.ts",
                Language::TypeScript,
                "export const useOrder = (sel: any) => sel({});\n",
            ),
            extract_file(
                repo,
                "react/src/components/SplashScreen.tsx",
                Language::TypeScriptTsx,
                "const SlashScreen = () => <div>Loading...</div>;\n\
                 export default SlashScreen;\n",
            ),
            extract_file(
                repo,
                "react/src/components/Snackbar.tsx",
                Language::TypeScriptTsx,
                "const Snackbar = () => <div>Unused local snackbar</div>;\n\
                 export default Snackbar;\n",
            ),
            extract_file(
                repo,
                "react/src/components/grid/DateCell.tsx",
                Language::TypeScriptTsx,
                "const DateCell = () => <td />;\n\
                 export default DateCell;\n",
            ),
            extract_file(
                repo,
                "react/src/components/grid/NumberCell.tsx",
                Language::TypeScriptTsx,
                "const NumberCell = () => <td />;\n\
                 export default NumberCell;\n",
            ),
            extract_file(
                repo,
                "react/src/components/grid/ColumnMenu.tsx",
                Language::TypeScriptTsx,
                "const ColumnMenu = () => <div />;\n\
                 export default ColumnMenu;\n",
            ),
            extract_file(
                repo,
                "react/src/components/order/OrderitemGridHeader.tsx",
                Language::TypeScriptTsx,
                "const OrderItemGridHeader = () => <header />;\n\
                 export default OrderItemGridHeader;\n",
            ),
            extract_file(
                repo,
                "react/src/icons/Search.tsx",
                Language::TypeScriptTsx,
                "import { createSvgIcon } from '@mui/material';\n\
                 export default createSvgIcon(<svg><path d=\"M0 0\" /></svg>, 'Search');\n",
            ),
            extract_file(
                repo,
                "react/src/components/auth/LoginJWT.tsx",
                Language::TypeScriptTsx,
                "const LoginJWT = () => <form />;\n\
                 export default LoginJWT;\n",
            ),
            extract_file(
                repo,
                "react/src/components/auth/index.tsx",
                Language::TypeScriptTsx,
                "export { default as LoginJWT } from './LoginJWT';\n",
            ),
            extract_file(
                repo,
                "react/src/pages/NotFound.tsx",
                Language::TypeScriptTsx,
                "const NotFound = () => <h1>404</h1>;\n\
                 export default NotFound;\n",
            ),
            extract_file(
                repo,
                "react/src/components/order/ActivityGrid.tsx",
                Language::TypeScriptTsx,
                "import { useMemo } from 'react';\n\
                 import { Snackbar } from '@mui/material';\n\
                 import DateCell from 'src/components/grid/DateCell';\n\
                 import NumberCell from 'src/components/grid/NumberCell';\n\
                 import ColumnMenu from '@/components/grid/ColumnMenu';\n\
                 import { useOrder } from 'src/hooks/useOrder';\n\
                 import SearchIcon from 'src/icons/Search';\n\
                 import OrderItemGridHeader from './OrderItemGridHeader';\n\
                 import { LoginJWT } from '../auth';\n\
                 const PopperComponent = () => <div />;\n\
                 const ActivityGrid = () => {\n\
                     const deleteItem = useOrder((s: any) => s.deleteItem);\n\
                     const dateCell = useMemo(() => (p: any) => <DateCell {...p} />, []);\n\
                     const cells = { data: NumberCell };\n\
                     return (\n\
                         <div>\n\
                             <OrderItemGridHeader />\n\
                             <LoginJWT />\n\
                             <SearchIcon />\n\
                             <Snackbar />\n\
                             <Grid columnMenu={ColumnMenu} PopperComponent={PopperComponent} cells={cells} cell={dateCell} />\n\
                         </div>\n\
                     );\n\
                 };\n\
                 export default ActivityGrid;\n",
            ),
            extract_file(
                repo,
                "react/src/routes.tsx",
                Language::TypeScriptTsx,
                "import { lazy } from 'react';\n\
                 const NotFound = Loadable(lazy(() => import('./pages/NotFound')));\n\
                 const routes = [{ path: '*', element: <NotFound /> }];\n\
                 export default routes;\n",
            ),
            extract_file(
                repo,
                "react/src/App.tsx",
                Language::TypeScriptTsx,
                "import SplashScreen from './components/SplashScreen';\n\
                 import ActivityGrid from './components/order/ActivityGrid';\n\
                 const App = () => <main><SplashScreen /><ActivityGrid /></main>;\n\
                 export default App;\n",
            ),
        ];

        svc.index_repo_extractions(repo, &exts).await.unwrap();

        let grid = &svc
            .store()
            .get_nodes_by_name(repo, "ActivityGrid")
            .await
            .unwrap()[0];
        let grid_out = svc.store().get_outgoing_edges(&grid.id, &[]).await.unwrap();
        let mut target_names: Vec<String> = Vec::new();
        for e in &grid_out {
            if let Some(n) = svc.store().get_node_by_id(&e.target).await.unwrap() {
                target_names.push(n.name);
            }
        }
        for expected in [
            "DateCell",
            "NumberCell",
            "ColumnMenu",
            "PopperComponent",
            "OrderItemGridHeader",
            "LoginJWT",
            "Search",
            "useOrder",
        ] {
            assert!(
                target_names.iter().any(|n| n == expected),
                "expected ActivityGrid to connect to {expected}, got {target_names:?}"
            );
        }
        assert!(
            !target_names.iter().any(|n| n == "Snackbar"),
            "external @mui/material Snackbar must NOT link to unused local Snackbar.tsx, got {target_names:?}"
        );

        // Local closures inside ActivityGrid must NOT be extracted as standalone Function nodes.
        assert!(
            svc.store()
                .get_nodes_by_name(repo, "deleteItem")
                .await
                .unwrap()
                .is_empty(),
            "deleteItem selector must not become a standalone Function node"
        );
        assert!(
            svc.store()
                .get_nodes_by_name(repo, "dateCell")
                .await
                .unwrap()
                .is_empty(),
            "dateCell render helper must not become a standalone Function node"
        );

        // Default export with mismatched internal name (SplashScreen -> SlashScreen).
        let slash = &svc
            .store()
            .get_nodes_by_name(repo, "SlashScreen")
            .await
            .unwrap()[0];
        assert!(slash.is_exported, "export default SlashScreen must set is_exported");
        let slash_in = svc
            .store()
            .get_incoming_edges(&slash.id, &[EdgeKind::Calls])
            .await
            .unwrap();
        assert_eq!(
            slash_in.len(),
            1,
            "expected App -> SlashScreen via default import, got {slash_in:?}"
        );

        // Dynamic lazy import in routes.tsx connects both file-to-file Imports and Calls -> NotFound.
        let routes_file_id = ids::file_node_id(repo, "react/src/routes.tsx");
        let not_found_file_id = ids::file_node_id(repo, "react/src/pages/NotFound.tsx");
        let routes_imports = svc
            .store()
            .get_outgoing_edges(&routes_file_id, &[EdgeKind::Imports])
            .await
            .unwrap();
        assert!(
            routes_imports.iter().any(|e| e.target == not_found_file_id),
            "expected routes.tsx --imports--> NotFound.tsx via dynamic import(), got {routes_imports:?}"
        );
        let not_found = &svc
            .store()
            .get_nodes_by_name(repo, "NotFound")
            .await
            .unwrap()[0];
        let nf_in = svc
            .store()
            .get_incoming_edges(&not_found.id, &[EdgeKind::Calls])
            .await
            .unwrap();
        assert_eq!(
            nf_in.len(),
            1,
            "expected routes.tsx --calls--> NotFound, got {nf_in:?}"
        );
    }

    #[tokio::test]
    async fn incremental_lifecycle_delete_restore_failed_import_and_disambiguation() {
        let (_dir, svc) = test_service().await;
        let repo = "inc_lifecycle";

        // 1. Upload a.ts before b.ts exists (failed import + failed call).
        let a_src = "import { helper } from './b';\nexport function run() { return helper(); }\n";
        let ext_a = extract_file(repo, "src/a.ts", Language::TypeScript, a_src);
        svc.index_single_file_extraction(repo, "src/a.ts", &ext_a)
            .await
            .unwrap();

        // 2. Upload b.ts later -> both failed import and failed call should resolve!
        let b_src = "export function helper() { return 42; }\n";
        let ext_b = extract_file(repo, "src/b.ts", Language::TypeScript, b_src);
        svc.index_single_file_extraction(repo, "src/b.ts", &ext_b)
            .await
            .unwrap();

        let helper_nodes = svc.store().get_nodes_by_name(repo, "helper").await.unwrap();
        assert_eq!(helper_nodes.len(), 1);
        let callers = svc.get_callers(&helper_nodes[0].id, 1).await.unwrap();
        assert_eq!(callers.len(), 1, "expected a.run -> b.helper after b.ts arrives");

        // 3. Replace b.ts with helper removed, then restore helper -> call edge must come back!
        let b_empty = "export function other() { return 0; }\n";
        let ext_b_empty = extract_file(repo, "src/b.ts", Language::TypeScript, b_empty);
        svc.index_single_file_extraction(repo, "src/b.ts", &ext_b_empty)
            .await
            .unwrap();
        svc.index_single_file_extraction(repo, "src/b.ts", &ext_b)
            .await
            .unwrap();
        let helper_nodes = svc.store().get_nodes_by_name(repo, "helper").await.unwrap();
        let callers = svc.get_callers(&helper_nodes[0].id, 1).await.unwrap();
        assert_eq!(callers.len(), 1, "expected a.run -> b.helper restored after symbol removal/restore");

        // 4. Delete b.ts via delete_file, then re-upload b.ts -> incoming call must still restore!
        svc.delete_file(repo, "src/b.ts").await.unwrap();
        svc.index_single_file_extraction(repo, "src/b.ts", &ext_b)
            .await
            .unwrap();
        let helper_nodes = svc.store().get_nodes_by_name(repo, "helper").await.unwrap();
        let callers = svc.get_callers(&helper_nodes[0].id, 1).await.unwrap();
        assert_eq!(callers.len(), 1, "expected a.run -> b.helper restored after delete_file + re-upload");
    }

    #[tokio::test]
    async fn resolver_guards_reexports_default_imports_external_imports_and_scoped_npm() {
        let (_dir, svc) = test_service().await;
        let repo = "resolver_guards";

        let files = [
            // Non-reexported import in b.ts should NOT be followed from c.ts
            ("src/a.ts", Language::TypeScript, "export function secret() { return 1; }\n"),
            ("src/b.ts", Language::TypeScript, "import { secret } from './a';\nexport function wrapper() { return secret(); }\n"),
            ("src/c.ts", Language::TypeScript, "import { secret } from './b';\nexport function consumer() { return secret(); }\n"),
            // Default export should bind to `beta`, NOT first named export `alpha`
            ("src/mod.ts", Language::TypeScript, "export function alpha() {}\nexport default function beta() {}\n"),
            ("src/caller.ts", Language::TypeScript, "import gamma from './mod';\nexport function go() { gamma(); }\n"),
            // Scoped npm `@mui/material` must NOT match local `src/mui/material.ts`
            ("src/mui/material.ts", Language::TypeScript, "export function Button() {}\n"),
            ("src/page.ts", Language::TypeScript, "import { Button } from '@mui/material';\nexport function render() { Button(); }\n"),
            // Python external import `from requests import get` must NOT match unrelated `local.py::get`
            ("py/local.py", Language::Python, "def get(url):\n    return url\n"),
            ("py/client.py", Language::Python, "from requests import get\ndef fetch():\n    return get('u')\n"),
        ];

        let extractions: Vec<FileExtraction> = files
            .iter()
            .map(|(p, l, s)| extract_file(repo, p, *l, s))
            .collect();
        svc.index_repo_extractions(repo, &extractions).await.unwrap();

        let beta = &svc.store().get_nodes_by_name(repo, "beta").await.unwrap()[0];
        let alpha = &svc.store().get_nodes_by_name(repo, "alpha").await.unwrap()[0];
        assert_eq!(svc.get_callers(&beta.id, 1).await.unwrap().len(), 1, "default import gamma must resolve to beta");
        assert_eq!(svc.get_callers(&alpha.id, 1).await.unwrap().len(), 0, "default import gamma must not resolve to alpha");

        let mui_btn = &svc.store().get_nodes_by_name(repo, "Button").await.unwrap()[0];
        assert_eq!(svc.get_callers(&mui_btn.id, 1).await.unwrap().len(), 0, "@mui/material must not resolve to src/mui/material.ts");

        let py_get = &svc.store().get_nodes_by_name(repo, "get").await.unwrap()[0];
        assert_eq!(svc.get_callers(&py_get.id, 1).await.unwrap().len(), 0, "from requests import get must not bind to py/local.py::get");

        let consumer = &svc.store().get_nodes_by_name(repo, "consumer").await.unwrap()[0];
        let consumer_calls = svc.store().get_outgoing_edges(&consumer.id, &[EdgeKind::Calls]).await.unwrap();
        assert!(
            consumer_calls.iter().all(|e| e.provenance != Some(EdgeProvenance::Import)),
            "non-reexported import in b.ts must not produce Import-provenance edge from c.ts"
        );
    }

    #[tokio::test]
    async fn extractors_handle_turbofish_traits_js_extends_java_static_cpp_refs_and_python_scopes() {
        // Rust: turbofish `Foo::<T>::bar()`, trait method signature, nested fn not Method
        let rs = extract_file(
            "r",
            "src/lib.rs",
            Language::Rust,
            "pub trait Storage { fn save(&self); }\n\
             pub struct Foo;\n\
             impl Foo {\n\
                 pub fn bar() {\n\
                     fn inner() {}\n\
                     inner();\n\
                 }\n\
             }\n\
             pub fn run() { Foo::<u32>::bar(); }\n",
        );
        assert!(rs.nodes.iter().any(|n| n.qualified_name == "Storage::save" && n.kind == NodeKind::Method));
        assert!(rs.nodes.iter().any(|n| n.name == "inner" && n.kind == NodeKind::Function));
        assert!(rs.unresolved_refs.iter().any(|u| u.reference_name == "Foo::bar" && u.reference_kind == EdgeKind::Calls));

        // JS: `class Child extends Base {}`
        let js = extract_file(
            "r",
            "src/child.js",
            Language::JavaScript,
            "class Child extends Base { run() {} }\n",
        );
        assert!(js.unresolved_refs.iter().any(|u| u.reference_name == "Base" && u.reference_kind == EdgeKind::Extends));

        // Java: `import static` must strip `static ` cleanly
        let java = extract_file(
            "r",
            "src/App.java",
            Language::Java,
            "import static com.example.Utils.helper;\nclass App { void run() { helper(); } }\n",
        );
        assert!(java.imports.iter().any(|i| i.source_specifier == "com.example.Utils.helper"));

        // C++: reference return + inline destructor + operator
        let cpp = extract_file(
            "r",
            "src/box.hpp",
            Language::Cpp,
            "namespace ns {\n\
             struct Box {\n\
                 const Box& selfRef() { return *this; }\n\
                 ~Box() {}\n\
                 bool operator==(const Box& o) const { return true; }\n\
             };\n\
             }\n",
        );
        assert!(cpp.nodes.iter().any(|n| n.name == "selfRef" && n.qualified_name == "ns::Box::selfRef"));
        assert!(cpp.nodes.iter().any(|n| n.name == "~Box"));
        assert!(cpp.nodes.iter().any(|n| n.name == "operator=="));

        // Python: nested def is Function (not exported Method), metaclass=Meta is References not Extends
        let py = extract_file(
            "r",
            "src/m.py",
            Language::Python,
            "class A(Base, Generic[T], metaclass=Meta):\n    def outer(self):\n        def inner():\n            pass\n",
        );
        let inner = py.nodes.iter().find(|n| n.name == "inner").expect("inner fn");
        assert_eq!(inner.kind, NodeKind::Function);
        assert!(!inner.is_exported);
        assert!(py.unresolved_refs.iter().any(|u| u.reference_name == "Meta" && u.reference_kind == EdgeKind::References));
        assert!(py.unresolved_refs.iter().any(|u| u.reference_name == "Generic" && u.reference_kind == EdgeKind::Extends));
        assert!(!py.unresolved_refs.iter().any(|u| u.reference_name.contains("metaclass=")));
    }

    #[tokio::test]
    async fn traverse_bfs_frontier_edges_limit_zero_include_start_false_and_impact_contains() {
        let (_dir, svc) = test_service().await;
        let repo = "trav_edge_cases";
        let a = make_node(repo, "a.ts", NodeKind::Function, "a", "a", 1);
        let b = make_node(repo, "b.ts", NodeKind::Function, "b", "b", 1);
        let c = make_node(repo, "c.ts", NodeKind::Function, "c", "c", 1);
        svc.store().upsert_nodes(&[a.clone(), b.clone(), c.clone()]).await.unwrap();
        svc.store()
            .insert_edges(&[
                GraphEdge {
                    repo_name: repo.into(),
                    source: a.id.clone(),
                    target: b.id.clone(),
                    kind: EdgeKind::Calls,
                    metadata: None,
                    line: Some(1),
                    column: Some(0),
                    provenance: Some(EdgeProvenance::Import),
                },
                GraphEdge {
                    repo_name: repo.into(),
                    source: b.id.clone(),
                    target: a.id.clone(),
                    kind: EdgeKind::Calls,
                    metadata: None,
                    line: Some(2),
                    column: Some(0),
                    provenance: Some(EdgeProvenance::Import),
                },
                GraphEdge {
                    repo_name: repo.into(),
                    source: a.id.clone(),
                    target: c.id.clone(),
                    kind: EdgeKind::Calls,
                    metadata: None,
                    line: Some(3),
                    column: Some(0),
                    provenance: Some(EdgeProvenance::Import),
                },
                GraphEdge {
                    repo_name: repo.into(),
                    source: b.id.clone(),
                    target: c.id.clone(),
                    kind: EdgeKind::Calls,
                    metadata: None,
                    line: Some(4),
                    column: Some(0),
                    provenance: Some(EdgeProvenance::Import),
                },
            ])
            .await
            .unwrap();

        // limit = 0 returns empty
        let empty = svc
            .traverse_bfs(
                &a.id,
                &TraversalOptions {
                    limit: 0,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(empty.nodes.is_empty());

        // max_depth = 1 still collects frontier edge B -> A and B -> C
        let sub = svc
            .traverse_bfs(
                &a.id,
                &TraversalOptions {
                    max_depth: 1,
                    direction: TraversalDirection::Outgoing,
                    limit: 3,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(sub.nodes.len(), 3);
        assert!(sub.edges.iter().any(|e| e.source == b.id && e.target == a.id));
        assert!(sub.edges.iter().any(|e| e.source == b.id && e.target == c.id));

        // include_start = false must NOT emit dangling edges referencing start node A
        let no_start = svc
            .traverse_bfs(
                &a.id,
                &TraversalOptions {
                    max_depth: 1,
                    direction: TraversalDirection::Outgoing,
                    include_start: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!no_start.nodes.contains_key(&a.id));
        assert!(no_start
            .edges
            .iter()
            .all(|e| no_start.nodes.contains_key(&e.source) && no_start.nodes.contains_key(&e.target)));

        // Impact radius preserves Contains edge even when member was already discovered in wave 1
        let iface = make_node(repo, "i.ts", NodeKind::Interface, "IFoo", "IFoo", 1);
        let cls = make_node(repo, "cls.ts", NodeKind::Class, "Foo", "Foo", 1);
        let meth = make_node(repo, "cls.ts", NodeKind::Method, "bar", "Foo.bar", 2);
        svc.store()
            .upsert_nodes(&[iface.clone(), cls.clone(), meth.clone()])
            .await
            .unwrap();
        svc.store()
            .insert_edges(&[
                GraphEdge {
                    repo_name: repo.into(),
                    source: cls.id.clone(),
                    target: iface.id.clone(),
                    kind: EdgeKind::Implements,
                    metadata: None,
                    line: Some(1),
                    column: Some(0),
                    provenance: Some(EdgeProvenance::Import),
                },
                GraphEdge {
                    repo_name: repo.into(),
                    source: meth.id.clone(),
                    target: iface.id.clone(),
                    kind: EdgeKind::Overrides,
                    metadata: None,
                    line: Some(2),
                    column: Some(0),
                    provenance: Some(EdgeProvenance::Import),
                },
                GraphEdge {
                    repo_name: repo.into(),
                    source: cls.id.clone(),
                    target: meth.id.clone(),
                    kind: EdgeKind::Contains,
                    metadata: None,
                    line: None,
                    column: None,
                    provenance: Some(EdgeProvenance::TreeSitter),
                },
            ])
            .await
            .unwrap();
        let impact = svc.get_impact_radius(&iface.id, 2).await.unwrap();
        assert!(
            impact
                .edges
                .iter()
                .any(|e| e.kind == EdgeKind::Contains && e.source == cls.id && e.target == meth.id),
            "impact radius should keep Contains edge when child is already in wave"
        );
    }

    #[tokio::test]
    async fn round2_qualified_tail_guard_default_alias_retry_lossless_edges_and_extractors() {
        let (_dir, svc) = test_service().await;

        // 1. Vec::new() / std::sort() must NOT resolve to unrelated Foo::new / sort
        let r_repo = "r2_qual_guard";
        let r_exts = vec![
            extract_file(
                r_repo,
                "src/foo.rs",
                Language::Rust,
                "impl Foo { pub fn new() -> Self { Self } pub fn get(&self) -> usize { 1 } }\npub struct Foo;\n",
            ),
            extract_file(
                r_repo,
                "src/main.rs",
                Language::Rust,
                "pub fn run() { let _ = Vec::new(); let f = Foo; f.get(); }\n",
            ),
        ];
        svc.index_repo_extractions(r_repo, &r_exts).await.unwrap();
        let foo_new = &svc
            .store()
            .get_nodes_by_qualified_name(r_repo, "Foo::new")
            .await
            .unwrap()[0];
        assert_eq!(
            svc.get_callers(&foo_new.id, 1).await.unwrap().len(),
            0,
            "Vec::new() must not falsely resolve to Foo::new"
        );
        // impl Foo before struct Foo still attaches Foo::get under Foo
        let foo_struct = &svc.store().get_nodes_by_name(r_repo, "Foo").await.unwrap()[0];
        let foo_children = svc.get_children(&foo_struct.id).await.unwrap();
        assert!(
            foo_children.iter().any(|c| c.name == "new")
                && foo_children.iter().any(|c| c.name == "get"),
            "impl Foo before struct Foo must attach methods to Foo"
        );
        // f.get() must NOT be dropped by RUST_COMMON_CALLS
        let foo_get = &svc
            .store()
            .get_nodes_by_qualified_name(r_repo, "Foo::get")
            .await
            .unwrap()[0];
        assert_eq!(svc.get_callers(&foo_get.id, 1).await.unwrap().len(), 1);

        // 2. Incremental default-export JSX retry + lossless find_edges_in_repo_between
        let jsx_repo = "r2_jsx_inc";
        let app_ext = extract_file(
            jsx_repo,
            "src/App.tsx",
            Language::TypeScriptTsx,
            "import Widget from './Widget';\nexport function App() { return <Widget />; }\n",
        );
        svc.index_single_file_extraction(jsx_repo, "src/App.tsx", &app_ext)
            .await
            .unwrap();
        let widget_ext = extract_file(
            jsx_repo,
            "src/Widget.tsx",
            Language::TypeScriptTsx,
            "function InternalWidget() { return <div />; }\nexport { InternalWidget as default };\n",
        );
        svc.index_single_file_extraction(jsx_repo, "src/Widget.tsx", &widget_ext)
            .await
            .unwrap();
        let internal = &svc
            .store()
            .get_nodes_by_name(jsx_repo, "InternalWidget")
            .await
            .unwrap()[0];
        let widget_callers = svc.get_callers(&internal.id, 1).await.unwrap();
        assert_eq!(
            widget_callers.len(),
            1,
            "App -> InternalWidget JSX call must resolve via default alias retry"
        );
        let app_node = &svc.store().get_nodes_by_name(jsx_repo, "App").await.unwrap()[0];
        let mut id_set = std::collections::HashSet::new();
        id_set.insert(app_node.id.clone());
        id_set.insert(internal.id.clone());
        let between = svc
            .store()
            .find_edges_in_repo_between(jsx_repo, &id_set, &[EdgeKind::Calls])
            .await
            .unwrap();
        assert_eq!(between.len(), 1);
        assert!(
            between[0].metadata.is_some() && between[0].line.is_some(),
            "find_edges_in_repo_between must preserve metadata and line"
        );

        // 3. match_chunk_node returns None for unmatched symbol instead of File node
        assert!(
            match_chunk_node(&widget_ext, Some("NonExistent"), None, "function").is_none(),
            "unmatched symbol chunk must not fall back to File node"
        );

        // 4. Python obj.get(), nested qname, async\tdef; Java nested qname; C++ base + ns free fn
        let py = extract_file(
            "r2_ext",
            "app/m.py",
            Language::Python,
            "async\tdef outer():\n    def inner():\n        return cache.get('k')\n",
        );
        let outer = py.nodes.iter().find(|n| n.name == "outer").unwrap();
        assert!(outer.is_async);
        let inner = py.nodes.iter().find(|n| n.name == "inner").unwrap();
        assert_eq!(inner.qualified_name, "outer.inner");
        assert!(py.unresolved_refs.iter().any(|r| r.reference_name == "cache.get"));

        let java = extract_file(
            "r2_ext",
            "Outer.java",
            Language::Java,
            "class Outer { class Inner { void m() {} } }\n",
        );
        assert!(java.nodes.iter().any(|n| n.qualified_name == "Outer.Inner.m"));

        let cpp = extract_file(
            "r2_ext",
            "derived.hpp",
            Language::Cpp,
            "namespace util { void helper() {} }\nvoid util::helper() {}\nstruct Derived : Base { int x; };\n",
        );
        assert!(cpp
            .unresolved_refs
            .iter()
            .any(|r| r.reference_name == "Base" && r.reference_kind == EdgeKind::Extends));
        assert!(cpp
            .nodes
            .iter()
            .filter(|n| n.qualified_name == "util::helper")
            .all(|n| n.kind == NodeKind::Function));
    }
}
