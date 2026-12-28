use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use anyhow::{Context, Result};
use qdrant_client::qdrant::{Condition, Filter};
use qdrant_client::Qdrant;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tracing::{error, info, warn};

use crate::services::graph::{
    EdgeKind, GraphEdge, GraphNode, GraphService, NodeDegreeSummary, NodeKind, NodeSortBy,
    RepoGraphStats, Subgraph, TraversalDirection, TraversalOptions,
};
use crate::services::qdrant_service::QdrantService;

pub const DEFAULT_NODE_LIMIT: usize = 200;
const SEARCH_CANDIDATE_LIMIT: usize = 4000;
pub const NEIGHBORHOOD_NODE_LIMIT: usize = 200;
const CODE_COLLECTION: &str = "codebase";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrillMode {
    Callers,
    Callees,
    Isolate,
}

#[derive(Debug, Clone, Default)]
pub struct RepoCategoryCounts {
    pub files: i64,
    pub classes: i64,
    pub functions: i64,
    pub components: i64,
    pub calls: i64,
    pub imports: i64,
    pub extends: i64,
    pub file_extensions: Vec<(String, usize)>,
}

pub use crate::services::graph::file_extension_label;

#[derive(Debug, Clone)]
pub enum DataRequest {
    LoadRepos,
    LoadRepoCounts {
        repo: String,
        excluded_extensions: HashSet<String>,
        seq: u64,
    },
    LoadFiltered {
        repo: String,
        node_kind_groups: Vec<Vec<NodeKind>>,
        edge_kinds: Vec<EdgeKind>,
        excluded_extensions: HashSet<String>,
        query: String,
        max_nodes: usize,
        sort_by: NodeSortBy,
        seq: u64,
    },
    LoadNeighborhood {
        node_id: String,
        mode: DrillMode,
        depth: usize,
        seq: u64,
    },
    LoadPath {
        from_id: String,
        to_id: String,
        max_depth: usize,
        seq: u64,
    },
    LoadNodeDetails {
        node_id: String,
    },
    LoadNodeConnections {
        node_id: String,
        node_kinds: Vec<NodeKind>,
        edge_kinds: Vec<EdgeKind>,
        excluded_extensions: HashSet<String>,
        depth: usize,
        seq: u64,
    },
}

#[derive(Debug, Clone)]
pub struct NodeDetails {
    pub node_id: String,
    pub degree: NodeDegreeSummary,
    pub code: Option<String>,
    pub file_size_bytes: Option<i64>,
    pub file_symbol_count: Option<i64>,
    pub children: Vec<GraphNode>,
    pub file_imports: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum DataResponse {
    Repos(Vec<RepoGraphStats>),
    RepoCounts {
        repo: String,
        counts: RepoCategoryCounts,
        seq: u64,
    },
    GraphLoaded {
        repo: String,
        title: String,
        subgraph: Subgraph,
        focus_node: Option<String>,
        is_overview: bool,
        seq: u64,
    },
    PathFound {
        from_id: String,
        to_id: String,
        node_ids: Vec<String>,
        edges: Vec<GraphEdge>,
        extra_nodes: Vec<GraphNode>,
        seq: u64,
    },
    NodeDetails(NodeDetails),
    NodeConnections {
        node_id: String,
        nodes: Vec<GraphNode>,
        edges: Vec<GraphEdge>,
        seq: u64,
    },
    Error(String),
}

pub struct DataBridge {
    req_tx: Sender<DataRequest>,
    res_rx: Receiver<DataResponse>,
}

impl DataRequest {
    pub fn label(&self) -> &'static str {
        match self {
            Self::LoadRepos => "load_repos",
            Self::LoadRepoCounts { .. } => "load_repo_counts",
            Self::LoadFiltered { .. } => "load_filtered",
            Self::LoadNeighborhood { .. } => "load_neighborhood",
            Self::LoadPath { .. } => "load_path",
            Self::LoadNodeDetails { .. } => "load_node_details",
            Self::LoadNodeConnections { .. } => "load_node_connections",
        }
    }
}

impl DataBridge {
    pub fn spawn(
        runtime: Arc<tokio::runtime::Runtime>,
        graph: GraphService,
        qdrant: Option<QdrantService>,
        repaint_callback: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        let (req_tx, req_rx) = mpsc::channel::<DataRequest>();
        let (res_tx, res_rx) = mpsc::channel::<DataResponse>();

        std::thread::Builder::new()
            .name("graph-viewer-data".into())
            .spawn(move || {
                let mut backlog: VecDeque<DataRequest> = VecDeque::new();
                loop {
                    let next_req = if backlog.is_empty() {
                        match req_rx.recv() {
                            Ok(r) => r,
                            Err(_) => {
                                info!("graph-viewer data channel closed; stopping data thread");
                                break;
                            }
                        }
                    } else {
                        match backlog.pop_front() {
                            Some(r) => r,
                            None => continue,
                        }
                    };

                    while let Ok(more) = req_rx.try_recv() {
                        backlog.push_back(more);
                    }

                    let req = if matches!(next_req, DataRequest::LoadFiltered { .. }) {
                        if let Some(last_pos) = backlog
                            .iter()
                            .rposition(|r| matches!(r, DataRequest::LoadFiltered { .. }))
                        {
                            let latest = backlog.remove(last_pos).unwrap();
                            backlog.retain(|r| !matches!(r, DataRequest::LoadFiltered { .. }));
                            latest
                        } else {
                            next_req
                        }
                    } else if matches!(next_req, DataRequest::LoadRepoCounts { .. }) {
                        if let Some(last_pos) = backlog
                            .iter()
                            .rposition(|r| matches!(r, DataRequest::LoadRepoCounts { .. }))
                        {
                            let latest = backlog.remove(last_pos).unwrap();
                            backlog.retain(|r| !matches!(r, DataRequest::LoadRepoCounts { .. }));
                            latest
                        } else {
                            next_req
                        }
                    } else if matches!(next_req, DataRequest::LoadNodeDetails { .. }) {
                        if let Some(last_pos) = backlog
                            .iter()
                            .rposition(|r| matches!(r, DataRequest::LoadNodeDetails { .. }))
                        {
                            let latest = backlog.remove(last_pos).unwrap();
                            backlog.retain(|r| !matches!(r, DataRequest::LoadNodeDetails { .. }));
                            latest
                        } else {
                            next_req
                        }
                    } else {
                        next_req
                    };

                    let label = req.label();
                    let resp = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        runtime.block_on(handle_request(&graph, qdrant.as_ref(), req))
                    })) {
                        Ok(resp) => resp,
                        Err(payload) => {
                            let msg = crate::logging::panic_payload_to_string(&*payload);
                            error!("graph-viewer request {label} panicked: {msg}");
                            DataResponse::Error(format!("Graph request {label} panicked: {msg}"))
                        }
                    };
                    if res_tx.send(resp).is_err() {
                        info!("graph-viewer response receiver closed; stopping data thread");
                        break;
                    }
                    repaint_callback();
                }
            })
            .context("spawning graph-viewer-data thread")?;

        Ok(Self { req_tx, res_rx })
    }

    pub fn request(&self, req: DataRequest) {
        let label = req.label();
        if let Err(error) = self.req_tx.send(req) {
            error!("failed to queue graph request {label}: {error}");
        }
    }

    pub fn try_recv(&self) -> Option<DataResponse> {
        self.res_rx.try_recv().ok()
    }
}

pub async fn open_readonly_graph(db_path: &Path) -> Result<GraphService> {
    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true)
        .busy_timeout(std::time::Duration::from_secs(5))
        .pragma("cache_size", "-32000")
        .pragma("temp_store", "MEMORY")
        .pragma("mmap_size", "268435456");
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .with_context(|| format!("opening SQLite read-only at {}", db_path.display()))?;
    Ok(GraphService::new(pool))
}

pub fn connect_optional_qdrant(grpc_port: Option<u16>) -> Result<Option<QdrantService>> {
    let Some(port) = grpc_port else {
        return Ok(None);
    };
    let url = format!("http://127.0.0.1:{port}");
    let client = Qdrant::from_url(&url)
        .skip_compatibility_check()
        .build()
        .with_context(|| format!("building optional Qdrant client for {url}"))?;
    Ok(Some(QdrantService::new(client)))
}

pub async fn handle_request(
    graph: &GraphService,
    qdrant: Option<&QdrantService>,
    req: DataRequest,
) -> DataResponse {
    match req {
        DataRequest::LoadRepos => match graph.list_repos().await {
            Ok(repos) => DataResponse::Repos(repos),
            Err(e) => {
                error!("graph-viewer: failed to list repositories: {e:#}");
                DataResponse::Error(format!("Failed to list repositories: {e:#}"))
            }
        },
        DataRequest::LoadRepoCounts {
            repo,
            excluded_extensions,
            seq,
        } => match graph
            .get_repo_kind_counts_filtered(&repo, &excluded_extensions)
            .await
        {
            Ok((node_counts, edge_counts)) => {
                let mut counts = RepoCategoryCounts::default();
                for (kind, cnt) in node_counts {
                    match kind {
                        NodeKind::File => counts.files += cnt,
                        NodeKind::Class
                        | NodeKind::Struct
                        | NodeKind::Interface
                        | NodeKind::Trait
                        | NodeKind::Protocol
                        | NodeKind::Enum
                        | NodeKind::TypeAlias
                        | NodeKind::Module
                        | NodeKind::Namespace => counts.classes += cnt,
                        NodeKind::Component => counts.components += cnt,
                        _ => counts.functions += cnt,
                    }
                }
                for (kind, cnt) in edge_counts {
                    match kind {
                        EdgeKind::Calls
                        | EdgeKind::References
                        | EdgeKind::Instantiates
                        | EdgeKind::Decorates => counts.calls += cnt,
                        EdgeKind::Imports | EdgeKind::Exports | EdgeKind::Contains => {
                            counts.imports += cnt
                        }
                        EdgeKind::Extends
                        | EdgeKind::Implements
                        | EdgeKind::Overrides
                        | EdgeKind::TypeOf
                        | EdgeKind::Returns => counts.extends += cnt,
                    }
                }
                match graph.store().get_all_file_paths(&repo).await {
                    Ok(paths) => {
                        let mut ext_map: HashMap<String, usize> = HashMap::new();
                        for p in paths {
                            *ext_map.entry(file_extension_label(&p)).or_insert(0) += 1;
                        }
                        let mut ext_list: Vec<(String, usize)> = ext_map.into_iter().collect();
                        ext_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                        counts.file_extensions = ext_list;
                    }
                    Err(e) => {
                        warn!("graph-viewer: failed to list file extensions repo={repo}: {e:#}");
                    }
                }
                DataResponse::RepoCounts { repo, counts, seq }
            }
            Err(e) => {
                error!("graph-viewer: failed to load category counts repo={repo}: {e:#}");
                DataResponse::Error(format!("Failed to load category counts: {e:#}"))
            }
        },
        DataRequest::LoadFiltered {
            repo,
            node_kind_groups,
            edge_kinds,
            excluded_extensions,
            query,
            max_nodes,
            sort_by,
            seq,
        } => {
            let trimmed = query.trim();
            let res = if max_nodes == 0 {
                Ok(Subgraph::default())
            } else if trimmed.is_empty() {
                graph
                    .load_filtered_graph_with_extensions(
                        &repo,
                        &node_kind_groups,
                        &edge_kinds,
                        &excluded_extensions,
                        max_nodes,
                        sort_by,
                    )
                    .await
            } else {
                load_fuzzy_search_subgraph(
                    graph,
                    &repo,
                    &node_kind_groups,
                    &edge_kinds,
                    &excluded_extensions,
                    trimmed,
                    max_nodes,
                )
                .await
            };

            match res {
                Ok(mut subgraph) => {
                    if let Err(e) = graph
                        .store()
                        .attach_semantics_to_map(&mut subgraph.nodes)
                        .await
                    {
                        warn!("graph-viewer: failed to attach semantics repo={repo}: {e:#}");
                    }
                    let title = if trimmed.is_empty() {
                        repo.clone()
                    } else {
                        format!("{repo} - \"{trimmed}\"")
                    };
                    DataResponse::GraphLoaded {
                        repo,
                        title,
                        subgraph,
                        focus_node: None,
                        is_overview: true,
                        seq,
                    }
                }
                Err(e) => {
                    error!(
                        "graph-viewer: failed to load graph repo={repo} query={trimmed:?}: {e:#}"
                    );
                    DataResponse::Error(format!("Failed to load graph: {e:#}"))
                }
            }
        }
        DataRequest::LoadNeighborhood {
            node_id,
            mode,
            depth,
            seq,
        } => match load_neighborhood(graph, &node_id, mode, depth).await {
            Ok((repo, title, mut subgraph)) => {
                if let Err(e) = graph
                    .store()
                    .attach_semantics_to_map(&mut subgraph.nodes)
                    .await
                {
                    warn!("graph-viewer: failed to attach semantics repo={repo} node={node_id}: {e:#}");
                }
                DataResponse::GraphLoaded {
                    repo,
                    title,
                    subgraph,
                    focus_node: Some(node_id),
                    is_overview: false,
                    seq,
                }
            }
            Err(e) => {
                error!("graph-viewer: failed to traverse node={node_id} mode={mode:?}: {e:#}");
                DataResponse::Error(format!("Failed to traverse node: {e:#}"))
            }
        },
        DataRequest::LoadPath {
            from_id,
            to_id,
            max_depth,
            seq,
        } => match graph.find_path(&from_id, &to_id, &[], max_depth).await {
            Ok(Some(steps)) => {
                let node_ids: Vec<String> = steps.iter().map(|s| s.node.id.clone()).collect();
                let edges: Vec<GraphEdge> = steps.iter().filter_map(|s| s.edge.clone()).collect();
                let extra_nodes: Vec<GraphNode> = steps.into_iter().map(|s| s.node).collect();
                DataResponse::PathFound {
                    from_id,
                    to_id,
                    node_ids,
                    edges,
                    extra_nodes,
                    seq,
                }
            }
            Ok(None) => DataResponse::PathFound {
                from_id,
                to_id,
                node_ids: Vec::new(),
                edges: Vec::new(),
                extra_nodes: Vec::new(),
                seq,
            },
            Err(e) => {
                error!("graph-viewer: shortest path failed from={from_id} to={to_id}: {e:#}");
                DataResponse::Error(format!("Shortest path failed: {e:#}"))
            }
        },
        DataRequest::LoadNodeDetails { node_id } => {
            let degree = match graph.get_node_degree_summary(&node_id).await {
                Ok(degree) => degree,
                Err(e) => {
                    warn!("graph-viewer: failed to load degree summary node={node_id}: {e:#}");
                    NodeDegreeSummary::default()
                }
            };
            let node_opt = match graph.get_node_by_id(&node_id).await {
                Ok(node) => node,
                Err(e) => {
                    warn!("graph-viewer: failed to load node={node_id}: {e:#}");
                    None
                }
            };
            let mut file_size_bytes = None;
            let mut file_symbol_count = None;
            let mut file_imports = Vec::new();
            if let Some(ref node) = node_opt {
                match graph
                    .get_file_record(&node.repo_name, &node.file_path)
                    .await
                {
                    Ok(Some(frec)) => {
                        file_size_bytes = Some(frec.size);
                        file_symbol_count = Some(frec.node_count);
                    }
                    Ok(None) => {}
                    Err(e) => warn!(
                        "graph-viewer: failed to load file record node={node_id} path={}: {e:#}",
                        node.file_path
                    ),
                }
                if matches!(
                    node.kind,
                    NodeKind::File
                        | NodeKind::Class
                        | NodeKind::Struct
                        | NodeKind::Interface
                        | NodeKind::Trait
                        | NodeKind::Enum
                        | NodeKind::TypeAlias
                        | NodeKind::Module
                ) {
                    match graph
                        .get_file_dependencies(&node.repo_name, &node.file_path)
                        .await
                    {
                        Ok(deps) => file_imports = deps.into_iter().take(40).collect(),
                        Err(e) => warn!(
                            "graph-viewer: failed to load file dependencies node={node_id} path={}: {e:#}",
                            node.file_path
                        ),
                    }
                }
            }
            let children: Vec<GraphNode> = match graph.get_children(&node_id).await {
                Ok(children) => children.into_iter().take(40).collect(),
                Err(e) => {
                    warn!("graph-viewer: failed to load children node={node_id}: {e:#}");
                    Vec::new()
                }
            };
            let mut code = fetch_node_code(qdrant, &node_id).await;
            if let Some(ref node) = node_opt {
                if node.kind == NodeKind::File {
                    let is_boilerplate = code.as_deref().is_some_and(
                        crate::services::ingestion::code_chunker::helpers::is_boilerplate_only_remainder,
                    );
                    if code.is_none() || is_boilerplate {
                        let fallback = fetch_file_children_code(qdrant, &children).await;
                        if fallback.is_some() {
                            code = fallback;
                        }
                    }
                } else if code.is_none() {
                    match graph.get_ancestors(&node_id).await {
                        Ok(ancestors) => {
                            for anc in ancestors {
                                if anc.kind == NodeKind::File {
                                    break;
                                }
                                if let Some(parent_code) = fetch_node_code(qdrant, &anc.id).await {
                                    code = Some(format!(
                                        "// Shown from enclosing {} {}\n{}",
                                        anc.kind.as_str(),
                                        anc.name,
                                        parent_code
                                    ));
                                    break;
                                }
                            }
                        }
                        Err(e) => {
                            warn!("graph-viewer: failed to load ancestors node={node_id}: {e:#}")
                        }
                    }
                }
            }
            DataResponse::NodeDetails(NodeDetails {
                node_id,
                degree,
                code,
                file_size_bytes,
                file_symbol_count,
                children,
                file_imports,
            })
        }
        DataRequest::LoadNodeConnections {
            node_id,
            node_kinds,
            edge_kinds,
            excluded_extensions,
            depth,
            seq,
        } => match graph
            .load_direct_connections(&node_id, &node_kinds, &edge_kinds, depth)
            .await
        {
            Ok((nodes, edges)) => {
                if excluded_extensions.is_empty() {
                    DataResponse::NodeConnections {
                        node_id,
                        nodes,
                        edges,
                        seq,
                    }
                } else {
                    let nodes: Vec<GraphNode> = nodes
                        .into_iter()
                        .filter(|n| {
                            n.id == node_id
                                || !excluded_extensions
                                    .contains(&file_extension_label(&n.file_path))
                        })
                        .collect();
                    let kept: HashSet<String> = nodes
                        .iter()
                        .map(|n| n.id.clone())
                        .chain(std::iter::once(node_id.clone()))
                        .collect();
                    let edges: Vec<GraphEdge> = edges
                        .into_iter()
                        .filter(|e| kept.contains(&e.source) && kept.contains(&e.target))
                        .collect();
                    DataResponse::NodeConnections {
                        node_id,
                        nodes,
                        edges,
                        seq,
                    }
                }
            }
            Err(e) => {
                error!("graph-viewer: failed to load connections node={node_id}: {e:#}");
                DataResponse::Error(format!("Failed to load node connections: {e:#}"))
            }
        },
    }
}

async fn load_fuzzy_search_subgraph(
    graph: &GraphService,
    repo: &str,
    node_kind_groups: &[Vec<NodeKind>],
    edge_kinds: &[EdgeKind],
    excluded_extensions: &HashSet<String>,
    query: &str,
    max_nodes: usize,
) -> Result<Subgraph> {
    let flat_kinds: Vec<NodeKind> = node_kind_groups
        .iter()
        .flat_map(|g| g.iter().copied())
        .collect();
    if flat_kinds.is_empty() {
        return Ok(Subgraph::default());
    }

    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Ok(Subgraph::default());
    }

    let candidates = graph
        .search_nodes_by_kinds(repo, &flat_kinds, &tokens, SEARCH_CANDIDATE_LIMIT)
        .await?;

    let mut scored: Vec<(i32, GraphNode)> = candidates
        .into_iter()
        .filter(|node| {
            excluded_extensions.is_empty()
                || !excluded_extensions.contains(&file_extension_label(&node.file_path))
        })
        .filter_map(|node| fuzzy_match_node(query, &node).map(|score| (score, node)))
        .collect();

    scored.sort_by(|(sa, na), (sb, nb)| {
        sb.cmp(sa)
            .then_with(|| na.name.len().cmp(&nb.name.len()))
            .then_with(|| na.name.cmp(&nb.name))
    });
    scored.truncate(max_nodes);

    let mut nodes = HashMap::with_capacity(scored.len());
    let mut kept_ids = HashSet::with_capacity(scored.len());
    for (_, node) in scored {
        kept_ids.insert(node.id.clone());
        nodes.insert(node.id.clone(), node);
    }

    let edges = if edge_kinds.is_empty() || kept_ids.is_empty() {
        Vec::new()
    } else {
        graph
            .find_edges_in_repo_between(repo, &kept_ids, edge_kinds)
            .await?
    };

    Ok(Subgraph {
        nodes,
        edges,
        roots: Vec::new(),
    })
}

pub fn fuzzy_match_node(query: &str, node: &GraphNode) -> Option<i32> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Some(0);
    }

    let name_lower = node.name.to_lowercase();
    let qname_lower = if node.kind != NodeKind::File {
        Some(node.qualified_name.to_lowercase())
    } else {
        None
    };
    let path_lower = node.file_path.to_lowercase();
    let segments: Vec<(&str, String)> = node
        .file_path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| (s, s.to_lowercase()))
        .collect();

    let mut total = 0i32;
    for tok in &tokens {
        let mut best: Option<i32> = None;
        if let Some(s) = fuzzy_score_lower(tok, &node.name, &name_lower) {
            best = Some(best.map_or(s + 220, |cur| cur.max(s + 220)));
        }
        if tok.contains('/') {
            if let Some(s) = fuzzy_score_lower(tok, &node.file_path, &path_lower) {
                best = Some(best.map_or(s + 80, |cur| cur.max(s + 80)));
            }
        } else {
            if let Some(qn_lower) = qname_lower.as_deref() {
                if let Some(s) = fuzzy_score_lower(tok, &node.qualified_name, qn_lower) {
                    best = Some(best.map_or(s + 120, |cur| cur.max(s + 120)));
                }
            }
            for (seg, seg_lower) in &segments {
                if let Some(s) = fuzzy_score_lower(tok, seg, seg_lower) {
                    best = Some(best.map_or(s + 40, |cur| cur.max(s + 40)));
                }
            }
        }
        total += best?;
    }
    Some(total)
}

pub fn fuzzy_score_token(token_lower: &str, candidate: &str) -> Option<i32> {
    let cand_lower = candidate.to_lowercase();
    fuzzy_score_lower(token_lower, candidate, &cand_lower)
}

fn fuzzy_score_lower(token_lower: &str, candidate: &str, cand_lower: &str) -> Option<i32> {
    if token_lower.is_empty() {
        return Some(0);
    }
    if cand_lower == token_lower {
        return Some(1000);
    }
    if cand_lower.starts_with(token_lower) {
        let extra = (cand_lower.len() - token_lower.len()).min(200) as i32;
        return Some(760 - extra);
    }
    if let Some(byte_pos) = cand_lower.find(token_lower) {
        let is_boundary = byte_pos == 0
            || cand_lower[..byte_pos]
                .chars()
                .next_back()
                .is_some_and(is_word_sep);
        let base = if is_boundary { 600 } else { 480 };
        return Some(base - (byte_pos.min(180) as i32));
    }

    let q_chars: Vec<char> = token_lower.chars().collect();
    let orig_chars: Vec<char> = candidate.chars().collect();
    let mut c_chars: Vec<char> = Vec::with_capacity(orig_chars.len());
    let mut c_boundaries: Vec<bool> = Vec::with_capacity(orig_chars.len());
    for (orig_idx, &ch) in orig_chars.iter().enumerate() {
        let is_bound = is_boundary_at(&orig_chars, orig_idx);
        for (sub_i, lc) in ch.to_lowercase().enumerate() {
            c_chars.push(lc);
            c_boundaries.push(sub_i == 0 && is_bound);
        }
    }
    if q_chars.len() > c_chars.len() {
        return None;
    }

    let m = q_chars.len();
    let max_single_gap = m.max(4) + 2;
    let max_total_gap = m * 2 + 2;

    let mut best_score: Option<i32> = None;

    for start in 0..c_chars.len() {
        if c_chars[start] != q_chars[0] {
            continue;
        }
        let mut qi = 1usize;
        let mut prev = start;
        let mut consecutive = 0i32;
        let mut boundaries = if c_boundaries[start] { 1 } else { 0 };
        let mut total_gap = 0usize;
        let mut ok = true;

        let mut ci = start + 1;
        while qi < m && ci < c_chars.len() {
            if c_chars[ci] == q_chars[qi] {
                let gap = ci - prev - 1;
                if gap > max_single_gap {
                    ok = false;
                    break;
                }
                total_gap += gap;
                if total_gap > max_total_gap {
                    ok = false;
                    break;
                }
                if gap == 0 {
                    consecutive += 1;
                }
                if c_boundaries[ci] {
                    boundaries += 1;
                }
                prev = ci;
                qi += 1;
            }
            ci += 1;
        }

        if ok && qi == m {
            let score = 340 + consecutive * 24 + boundaries * 18
                - (total_gap as i32) * 12
                - (start.min(60) as i32);
            if score > 0 {
                best_score = Some(best_score.map_or(score, |cur| cur.max(score)));
            }
        }
    }

    best_score
}

fn is_word_sep(c: char) -> bool {
    matches!(c, '_' | '-' | '/' | '.' | ':' | ' ')
}

fn is_boundary_at(chars: &[char], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = chars[idx - 1];
    let curr = chars[idx];
    is_word_sep(prev) || (prev.is_lowercase() && curr.is_uppercase())
}

async fn load_neighborhood(
    graph: &GraphService,
    node_id: &str,
    mode: DrillMode,
    depth: usize,
) -> Result<(String, String, Subgraph)> {
    let Some(root) = graph.get_node_by_id(node_id).await? else {
        anyhow::bail!("Node '{node_id}' not found");
    };
    let clamped_depth = depth.clamp(1, 5);
    let edge_kinds = if root.kind == NodeKind::File {
        vec![EdgeKind::Imports, EdgeKind::Calls, EdgeKind::References]
    } else {
        vec![
            EdgeKind::Calls,
            EdgeKind::References,
            EdgeKind::Instantiates,
            EdgeKind::Extends,
            EdgeKind::Implements,
            EdgeKind::Overrides,
            EdgeKind::Imports,
        ]
    };

    let direction = match mode {
        DrillMode::Callers => TraversalDirection::Incoming,
        DrillMode::Callees => TraversalDirection::Outgoing,
        DrillMode::Isolate => TraversalDirection::Both,
    };

    let mut subgraph = graph
        .traverse_bfs(
            node_id,
            &TraversalOptions {
                direction,
                edge_kinds: edge_kinds.clone(),
                node_kinds: Vec::new(),
                max_depth: clamped_depth,
                limit: NEIGHBORHOOD_NODE_LIMIT,
                include_start: true,
            },
        )
        .await?;

    if matches!(mode, DrillMode::Isolate)
        && subgraph.nodes.len() <= 1
        && root.kind == NodeKind::File
    {
        let remaining = NEIGHBORHOOD_NODE_LIMIT.saturating_sub(subgraph.nodes.len());
        let children = graph.get_children(node_id).await?;
        for child in children.into_iter().take(remaining) {
            subgraph.nodes.insert(child.id.clone(), child);
        }
        let ids: Vec<String> = subgraph.nodes.keys().cloned().collect();
        let between = graph.find_edges_between_nodes(&ids, &[]).await?;
        merge_edges(&mut subgraph.edges, between);
    } else if subgraph.nodes.len() > 1 {
        let ids: Vec<String> = subgraph.nodes.keys().cloned().collect();
        let between = graph.find_edges_between_nodes(&ids, &edge_kinds).await?;
        merge_edges(&mut subgraph.edges, between);
    }

    let label = match mode {
        DrillMode::Callers => format!("Callers of {}", root.qualified_name),
        DrillMode::Callees => format!("Callees of {}", root.qualified_name),
        DrillMode::Isolate => format!("{} (depth {})", root.qualified_name, clamped_depth),
    };
    Ok((root.repo_name, label, subgraph))
}

fn merge_edges(existing: &mut Vec<GraphEdge>, extra: Vec<GraphEdge>) {
    let mut seen: HashSet<_> = existing.iter().map(GraphEdge::identity_key).collect();
    for edge in extra {
        if seen.insert(edge.identity_key()) {
            existing.push(edge);
        }
    }
}

async fn fetch_node_code(qdrant: Option<&QdrantService>, node_id: &str) -> Option<String> {
    let qdrant = qdrant?;
    let filter = Filter::must([Condition::matches("node_id", node_id.to_string())]);
    let raw = match qdrant
        .scroll_items_ordered(CODE_COLLECTION, filter, 6, "chunk_index")
        .await
    {
        Ok(raw) => raw,
        Err(e) => {
            warn!("graph-viewer: code lookup failed node={node_id}: {e:#}");
            return None;
        }
    };
    let docs = raw.documents.first()?;
    let metas = raw.metadatas.first()?;
    let mut chunks: Vec<(i64, String)> = Vec::new();
    for (doc, meta) in docs.iter().zip(metas.iter()) {
        let idx = meta
            .get("chunk_index")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let text = if !doc.is_empty() {
            doc.clone()
        } else {
            meta.get("code")
                .or_else(|| meta.get("content"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        if !text.is_empty() {
            chunks.push((idx, text));
        }
    }
    if chunks.is_empty() {
        return None;
    }
    chunks.sort_by_key(|(idx, _)| *idx);
    let joined = chunks
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(joined)
}

async fn fetch_file_children_code(
    qdrant: Option<&QdrantService>,
    children: &[GraphNode],
) -> Option<String> {
    let qdrant = qdrant?;
    let mut ordered: Vec<&GraphNode> = children.iter().collect();
    ordered.sort_by_key(|n| (n.start_line, n.name.as_str()));
    let mut sections: Vec<String> = Vec::new();
    for child in ordered.into_iter().take(8) {
        if let Some(snippet) = fetch_node_code(Some(qdrant), &child.id).await {
            sections.push(snippet);
        }
    }
    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::graph::GraphNode;

    fn sample_node(kind: NodeKind, name: &str, qualified_name: &str, file_path: &str) -> GraphNode {
        GraphNode {
            id: format!("{}:{name}", kind.as_str()),
            repo_name: "llama.cpp-master".into(),
            kind,
            name: name.into(),
            qualified_name: qualified_name.into(),
            file_path: file_path.into(),
            language: "cpp".into(),
            start_line: 1,
            end_line: 10,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_default_export: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
            metrics: crate::services::graph::NodeMetrics::default(),
            semantic_cluster: None,
            semantic_label: None,
            semantic_x: None,
            semantic_y: None,
        }
    }

    #[test]
    fn fuzzy_match_handles_prefix_subsequence_and_rejects_cross_segment_noise() {
        let llama_file = sample_node(
            NodeKind::File,
            "llama.cpp",
            "src/llama.cpp",
            "src/llama.cpp",
        );
        let llama_model = sample_node(
            NodeKind::Class,
            "LlamaModel",
            "LlamaModel",
            "convert_hf_to_gguf.py",
        );
        let parallel_main = sample_node(
            NodeKind::File,
            "main.cpp",
            "examples/parallel/main.cpp",
            "examples/parallel/main.cpp",
        );

        let s_prefix = fuzzy_match_node("llam", &llama_file).expect("llam matches llama.cpp");
        let s_subseq = fuzzy_match_node("llma", &llama_file).expect("llma fuzzy-matches llama.cpp");
        assert!(s_prefix > s_subseq);
        assert!(fuzzy_match_node("llma", &llama_model).is_some());
        assert!(
            fuzzy_match_node("llma", &parallel_main).is_none(),
            "should not match scattered letters across path segments"
        );
        assert!(fuzzy_match_node("llama model", &llama_model).is_some());

        // Turkish dotted capital I (`İ`) expands to two chars on `.to_lowercase()`;
        // must not panic when computing camelCase/separator boundaries.
        let unicode_node = sample_node(
            NodeKind::Class,
            "İstanbulService",
            "İstanbulService",
            "src/İstanbul.ts",
        );
        let _ = fuzzy_match_node("service", &unicode_node);
        assert!(fuzzy_match_node("istanbul", &unicode_node).is_some());
    }
}
