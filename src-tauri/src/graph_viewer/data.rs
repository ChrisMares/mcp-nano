use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use qdrant_client::qdrant::{Condition, Filter};
use qdrant_client::Qdrant;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::sync::watch;
use tracing::{error, info, warn};

use crate::graph_viewer::layout::LayoutState;
use crate::services::graph::store::compare_nodes_for_sort;
use crate::services::graph::{
    EdgeKind, GraphEdge, GraphNode, GraphService, NodeDegreeSummary, NodeKind, NodeRichMetadata,
    NodeSortBy, RepoGraphStats, Subgraph, TraversalDirection, TraversalOptions,
};
use crate::services::qdrant_service::QdrantService;

pub const DEFAULT_NODE_LIMIT: usize = 200;
const SEARCH_CANDIDATE_LIMIT: usize = 4000;
pub const NEIGHBORHOOD_NODE_LIMIT: usize = 200;
pub const REPO_SNAPSHOT_MAX_NODES: usize = 250_000;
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
        repo_name: Option<String>,
        file_path: Option<String>,
        kind: Option<NodeKind>,
    },
    LoadNodeConnections {
        node_id: String,
        node_kinds: Vec<NodeKind>,
        edge_kinds: Vec<EdgeKind>,
        excluded_extensions: HashSet<String>,
        depth: usize,
        seq: u64,
    },
    WarmRepoSnapshot {
        repo: String,
    },
    InvalidateSnapshot {
        repo: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct PreparedGraph {
    pub nodes: Vec<GraphNode>,
    pub node_index: HashMap<String, usize>,
    pub edges: Vec<(usize, usize, EdgeKind)>,
    pub edge_pairs: Vec<(usize, usize)>,
    pub degrees: Vec<usize>,
    pub neighbors: Vec<Vec<usize>>,
    pub incident_edges: Vec<Vec<usize>>,
    pub cycle_nodes: Vec<usize>,
    pub nodes_by_degree: Vec<usize>,
    pub layout: LayoutState,
    pub truncated: bool,
}

impl PreparedGraph {
    pub fn from_indexed(
        nodes: Vec<GraphNode>,
        node_index: HashMap<String, usize>,
        edges: Vec<(usize, usize, EdgeKind)>,
        focus_node: Option<&str>,
        truncated: bool,
    ) -> Self {
        let n = nodes.len();
        let mut edge_pairs = Vec::with_capacity(edges.len());
        let mut degrees = vec![0usize; n];
        for &(src, dst, _) in &edges {
            edge_pairs.push((src, dst));
            degrees[src] += 1;
            degrees[dst] += 1;
        }

        let mut neighbors: Vec<Vec<usize>> = degrees.iter().map(|&d| Vec::with_capacity(d)).collect();
        let mut incident_edges: Vec<Vec<usize>> =
            degrees.iter().map(|&d| Vec::with_capacity(d)).collect();

        for (ei, &(src, dst)) in edge_pairs.iter().enumerate() {
            neighbors[src].push(dst);
            neighbors[dst].push(src);
            incident_edges[src].push(ei);
            incident_edges[dst].push(ei);
        }

        for list in &mut neighbors {
            if list.len() > 1 {
                list.sort_unstable();
                list.dedup();
            }
        }

        let cycle_nodes: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.metrics.in_cycle.then_some(i))
            .collect();

        let mut nodes_by_degree: Vec<usize> = (0..nodes.len()).collect();
        nodes_by_degree.sort_by(|&a, &b| {
            degrees[b]
                .cmp(&degrees[a])
                .then_with(|| nodes[a].name.len().cmp(&nodes[b].name.len()))
                .then_with(|| nodes[a].id.cmp(&nodes[b].id))
        });

        let group_keys: Vec<&str> = nodes
            .iter()
            .map(|n| n.file_path.split('/').next().unwrap_or(""))
            .collect();
        let root_idx = focus_node.and_then(|id| node_index.get(id).copied());

        let mut layout = LayoutState::default();
        layout.seed_for_nodes(nodes.len(), &group_keys, &degrees, root_idx);
        let warmup = if nodes.len() > 10_000 {
            0
        } else if nodes.len() > 2500 {
            4
        } else if nodes.len() > 400 {
            10
        } else {
            20
        };
        for _ in 0..warmup {
            if !layout.step(&edge_pairs) {
                break;
            }
        }
        if nodes.len() > 10_000 {
            layout.running = false;
        }

        Self {
            nodes,
            node_index,
            edges,
            edge_pairs,
            degrees,
            neighbors,
            incident_edges,
            cycle_nodes,
            nodes_by_degree,
            layout,
            truncated,
        }
    }

    pub fn from_subgraph(subgraph: Subgraph, focus_node: Option<&str>, truncated: bool) -> Self {
        let mut nodes: Vec<GraphNode> = subgraph.nodes.into_values().collect();
        nodes.sort_by(|a, b| a.id.cmp(&b.id));

        let mut node_index = HashMap::with_capacity(nodes.len());
        for (i, node) in nodes.iter().enumerate() {
            node_index.insert(node.id.clone(), i);
        }

        let mut edges = Vec::with_capacity(subgraph.edges.len());
        let mut edge_pairs = Vec::with_capacity(subgraph.edges.len());
        let mut degrees = vec![0usize; nodes.len()];
        let mut neighbors = vec![Vec::<usize>::new(); nodes.len()];
        let mut incident_edges = vec![Vec::<usize>::new(); nodes.len()];
        let mut seen_pair = HashSet::with_capacity(subgraph.edges.len());

        for edge in subgraph.edges {
            let (Some(&src), Some(&dst)) =
                (node_index.get(&edge.source), node_index.get(&edge.target))
            else {
                continue;
            };
            if src == dst {
                continue;
            }
            if seen_pair.insert((src, dst, edge.kind)) {
                let ei = edges.len();
                edges.push((src, dst, edge.kind));
                edge_pairs.push((src, dst));
                degrees[src] += 1;
                degrees[dst] += 1;
                neighbors[src].push(dst);
                neighbors[dst].push(src);
                incident_edges[src].push(ei);
                incident_edges[dst].push(ei);
            }
        }

        for list in &mut neighbors {
            list.sort_unstable();
            list.dedup();
        }

        let cycle_nodes: Vec<usize> = nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.metrics.in_cycle.then_some(i))
            .collect();

        let mut nodes_by_degree: Vec<usize> = (0..nodes.len()).collect();
        nodes_by_degree.sort_by(|&a, &b| {
            degrees[b]
                .cmp(&degrees[a])
                .then_with(|| nodes[a].name.len().cmp(&nodes[b].name.len()))
                .then_with(|| nodes[a].id.cmp(&nodes[b].id))
        });

        let group_keys: Vec<&str> = nodes
            .iter()
            .map(|n| n.file_path.split('/').next().unwrap_or(""))
            .collect();
        let root_idx = focus_node.and_then(|id| node_index.get(id).copied());

        let mut layout = LayoutState::default();
        layout.seed_for_nodes(nodes.len(), &group_keys, &degrees, root_idx);
        let warmup = if nodes.len() > 10_000 {
            0
        } else if nodes.len() > 2500 {
            4
        } else if nodes.len() > 400 {
            10
        } else {
            20
        };
        for _ in 0..warmup {
            if !layout.step(&edge_pairs) {
                break;
            }
        }
        if nodes.len() > 10_000 {
            layout.running = false;
        }

        Self {
            nodes,
            node_index,
            edges,
            edge_pairs,
            degrees,
            neighbors,
            incident_edges,
            cycle_nodes,
            nodes_by_degree,
            layout,
            truncated,
        }
    }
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
    pub rich_meta: Option<NodeRichMetadata>,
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
        prepared: Box<PreparedGraph>,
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
    SnapshotWarmed {
        repo: String,
        node_count: usize,
        edge_count: usize,
        elapsed_ms: f64,
    },
    Error(String),
}

fn node_kind_bit(kind: NodeKind) -> u32 {
    let shift = match kind {
        NodeKind::File => 0,
        NodeKind::Module => 1,
        NodeKind::Class => 2,
        NodeKind::Struct => 3,
        NodeKind::Interface => 4,
        NodeKind::Trait => 5,
        NodeKind::Protocol => 6,
        NodeKind::Function => 7,
        NodeKind::Method => 8,
        NodeKind::Property => 9,
        NodeKind::Field => 10,
        NodeKind::Variable => 11,
        NodeKind::Constant => 12,
        NodeKind::Enum => 13,
        NodeKind::EnumMember => 14,
        NodeKind::TypeAlias => 15,
        NodeKind::Namespace => 16,
        NodeKind::Parameter => 17,
        NodeKind::Import => 18,
        NodeKind::Export => 19,
        NodeKind::Route => 20,
        NodeKind::Component => 21,
    };
    1u32 << shift
}

fn edge_kind_bit(kind: EdgeKind) -> u16 {
    let shift = match kind {
        EdgeKind::Contains => 0,
        EdgeKind::Calls => 1,
        EdgeKind::Imports => 2,
        EdgeKind::Exports => 3,
        EdgeKind::Extends => 4,
        EdgeKind::Implements => 5,
        EdgeKind::References => 6,
        EdgeKind::TypeOf => 7,
        EdgeKind::Returns => 8,
        EdgeKind::Instantiates => 9,
        EdgeKind::Overrides => 10,
        EdgeKind::Decorates => 11,
    };
    1u16 << shift
}

pub struct RepoSnapshot {
    pub repo: String,
    pub nodes: Vec<GraphNode>,
    pub node_exts: Vec<String>,
    pub node_index: HashMap<String, usize>,
    pub edges: Vec<(u32, u32, EdgeKind)>,
    pub incident_edges: Vec<Vec<u32>>,
    pub file_extensions: Vec<(String, usize)>,
}

impl RepoSnapshot {
    pub fn from_raw(
        repo: String,
        nodes: Vec<GraphNode>,
        node_index: HashMap<String, usize>,
        edges: Vec<(u32, u32, EdgeKind)>,
    ) -> Self {
        let n = nodes.len();
        let mut node_exts = Vec::with_capacity(n);
        let mut ext_map: HashMap<String, usize> = HashMap::new();
        for node in &nodes {
            let ext = file_extension_label(&node.file_path);
            if node.kind == NodeKind::File {
                *ext_map.entry(ext.clone()).or_insert(0) += 1;
            }
            node_exts.push(ext);
        }
        let mut file_extensions: Vec<(String, usize)> = ext_map.into_iter().collect();
        file_extensions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut degrees = vec![0usize; n];
        for &(s, t, _) in &edges {
            degrees[s as usize] += 1;
            degrees[t as usize] += 1;
        }
        let mut incident_edges: Vec<Vec<u32>> =
            degrees.iter().map(|&d| Vec::with_capacity(d)).collect();
        for (ei, &(s, t, _)) in edges.iter().enumerate() {
            let ei_u32 = ei as u32;
            incident_edges[s as usize].push(ei_u32);
            incident_edges[t as usize].push(ei_u32);
        }

        Self {
            repo,
            nodes,
            node_exts,
            node_index,
            edges,
            incident_edges,
            file_extensions,
        }
    }

    pub fn category_counts(&self, excluded_extensions: &HashSet<String>) -> RepoCategoryCounts {
        let mut counts = RepoCategoryCounts {
            file_extensions: self.file_extensions.clone(),
            ..Default::default()
        };

        let ext_filter = !excluded_extensions.is_empty();
        let mut allowed: Vec<bool> = if ext_filter {
            vec![false; self.nodes.len()]
        } else {
            Vec::new()
        };

        for (i, node) in self.nodes.iter().enumerate() {
            if ext_filter {
                if excluded_extensions.contains(&self.node_exts[i]) {
                    continue;
                }
                allowed[i] = true;
            }
            match node.kind {
                NodeKind::File => counts.files += 1,
                NodeKind::Class
                | NodeKind::Struct
                | NodeKind::Interface
                | NodeKind::Trait
                | NodeKind::Protocol
                | NodeKind::Enum
                | NodeKind::TypeAlias
                | NodeKind::Module
                | NodeKind::Namespace => counts.classes += 1,
                NodeKind::Component => counts.components += 1,
                _ => counts.functions += 1,
            }
        }

        for &(s, t, kind) in &self.edges {
            if ext_filter && (!allowed[s as usize] || !allowed[t as usize]) {
                continue;
            }
            match kind {
                EdgeKind::Calls
                | EdgeKind::References
                | EdgeKind::Instantiates
                | EdgeKind::Decorates => counts.calls += 1,
                EdgeKind::Imports | EdgeKind::Exports | EdgeKind::Contains => counts.imports += 1,
                EdgeKind::Extends
                | EdgeKind::Implements
                | EdgeKind::Overrides
                | EdgeKind::TypeOf
                | EdgeKind::Returns => counts.extends += 1,
            }
        }

        counts
    }

    pub fn slice_filtered(
        &self,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        excluded_extensions: &HashSet<String>,
        max_nodes: usize,
        sort_by: NodeSortBy,
    ) -> PreparedGraph {
        let active_groups: Vec<&[NodeKind]> = node_kind_groups
            .iter()
            .filter(|g| !g.is_empty())
            .map(Vec::as_slice)
            .collect();
        if active_groups.is_empty() || max_nodes == 0 || self.nodes.is_empty() {
            return PreparedGraph::from_indexed(Vec::new(), HashMap::new(), Vec::new(), None, false);
        }

        let mut node_kind_mask: u32 = 0;
        let mut kind_to_group = [u8::MAX; 32];
        for (gi, group) in active_groups.iter().enumerate() {
            for &kind in *group {
                let bit = node_kind_bit(kind);
                if (node_kind_mask & bit) == 0 {
                    node_kind_mask |= bit;
                    kind_to_group[bit.trailing_zeros() as usize] = gi as u8;
                }
            }
        }

        let mut edge_kind_mask: u16 = 0;
        for &kind in edge_kinds {
            edge_kind_mask |= edge_kind_bit(kind);
        }
        let files_only = node_kind_mask == node_kind_bit(NodeKind::File);
        if files_only {
            edge_kind_mask &= !edge_kind_bit(EdgeKind::Contains);
        }

        let ext_filter = !excluded_extensions.is_empty();
        let n = self.nodes.len();
        let mut eligible = vec![false; n];
        let mut eligible_count = 0usize;
        for (i, node) in self.nodes.iter().enumerate() {
            if (node_kind_mask & node_kind_bit(node.kind)) == 0 {
                continue;
            }
            if ext_filter && excluded_extensions.contains(&self.node_exts[i]) {
                continue;
            }
            eligible[i] = true;
            eligible_count += 1;
        }

        if eligible_count == 0 {
            return PreparedGraph::from_indexed(Vec::new(), HashMap::new(), Vec::new(), None, false);
        }

        if eligible_count <= max_nodes {
            let mut remap = vec![usize::MAX; n];
            let mut kept_nodes = Vec::with_capacity(eligible_count);
            let mut kept_index = HashMap::with_capacity(eligible_count);
            for (i, &ok) in eligible.iter().enumerate() {
                if ok {
                    let new_idx = kept_nodes.len();
                    remap[i] = new_idx;
                    kept_index.insert(self.nodes[i].id.clone(), new_idx);
                    kept_nodes.push(self.nodes[i].clone());
                }
            }

            let mut kept_edges = Vec::new();
            if edge_kind_mask != 0 {
                for &(s, t, kind) in &self.edges {
                    if (edge_kind_mask & edge_kind_bit(kind)) == 0 {
                        continue;
                    }
                    let ns = remap[s as usize];
                    let nt = remap[t as usize];
                    if ns != usize::MAX && nt != usize::MAX {
                        kept_edges.push((ns, nt, kind));
                    }
                }
            }

            return PreparedGraph::from_indexed(kept_nodes, kept_index, kept_edges, None, false);
        }

        let mut degrees = vec![0usize; n];
        if edge_kind_mask != 0 {
            for &(s, t, kind) in &self.edges {
                if (edge_kind_mask & edge_kind_bit(kind)) == 0 {
                    continue;
                }
                let si = s as usize;
                let ti = t as usize;
                if eligible[si] && eligible[ti] {
                    degrees[si] += 1;
                    degrees[ti] += 1;
                }
            }
        }

        let mut grouped: Vec<Vec<usize>> = vec![Vec::new(); active_groups.len()];
        for (i, &ok) in eligible.iter().enumerate() {
            if ok {
                let gi = kind_to_group[node_kind_bit(self.nodes[i].kind).trailing_zeros() as usize];
                if (gi as usize) < grouped.len() {
                    grouped[gi as usize].push(i);
                }
            }
        }

        let mut taken = vec![0usize; grouped.len()];
        let mut remaining = max_nodes;
        while remaining > 0 {
            let open: Vec<usize> = (0..grouped.len())
                .filter(|&gi| taken[gi] < grouped[gi].len())
                .collect();
            if open.is_empty() {
                break;
            }
            let share = (remaining / open.len()).max(1);
            let mut progressed = false;
            for gi in open {
                if remaining == 0 {
                    break;
                }
                let avail = grouped[gi].len() - taken[gi];
                let add = avail.min(share).min(remaining);
                if add > 0 {
                    taken[gi] += add;
                    remaining -= add;
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }

        for (gi, bucket) in grouped.iter_mut().enumerate() {
            let count = taken[gi];
            if count > 0 && count < bucket.len() {
                bucket.select_nth_unstable_by(count - 1, |&a, &b| {
                    compare_nodes_for_sort(
                        &self.nodes[a],
                        &self.nodes[b],
                        degrees[a],
                        degrees[b],
                        sort_by,
                    )
                });
            }
        }

        let mut remap = vec![usize::MAX; n];
        for (gi, count) in taken.into_iter().enumerate() {
            for &idx in &grouped[gi][..count] {
                remap[idx] = 1;
            }
        }

        let mut kept_nodes = Vec::with_capacity(max_nodes);
        let mut kept_index = HashMap::with_capacity(max_nodes);
        for (i, r) in remap.iter_mut().enumerate() {
            if *r != usize::MAX {
                let new_idx = kept_nodes.len();
                *r = new_idx;
                kept_index.insert(self.nodes[i].id.clone(), new_idx);
                kept_nodes.push(self.nodes[i].clone());
            }
        }

        let mut kept_edges = Vec::new();
        if edge_kind_mask != 0 {
            for &(s, t, kind) in &self.edges {
                if (edge_kind_mask & edge_kind_bit(kind)) == 0 {
                    continue;
                }
                let ns = remap[s as usize];
                let nt = remap[t as usize];
                if ns != usize::MAX && nt != usize::MAX {
                    kept_edges.push((ns, nt, kind));
                }
            }
        }

        PreparedGraph::from_indexed(kept_nodes, kept_index, kept_edges, None, true)
    }

    pub fn slice_fuzzy_search(
        &self,
        node_kind_groups: &[Vec<NodeKind>],
        edge_kinds: &[EdgeKind],
        excluded_extensions: &HashSet<String>,
        query: &str,
        max_nodes: usize,
    ) -> PreparedGraph {
        if max_nodes == 0 || query.trim().is_empty() || self.nodes.is_empty() {
            return PreparedGraph::from_indexed(Vec::new(), HashMap::new(), Vec::new(), None, false);
        }

        let mut node_kind_mask: u32 = 0;
        for group in node_kind_groups {
            for &kind in group {
                node_kind_mask |= node_kind_bit(kind);
            }
        }
        if node_kind_mask == 0 {
            return PreparedGraph::from_indexed(Vec::new(), HashMap::new(), Vec::new(), None, false);
        }

        let mut edge_kind_mask: u16 = 0;
        for &kind in edge_kinds {
            edge_kind_mask |= edge_kind_bit(kind);
        }

        let ext_filter = !excluded_extensions.is_empty();
        let mut scored: Vec<(i32, usize)> = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            if (node_kind_mask & node_kind_bit(node.kind)) == 0 {
                continue;
            }
            if ext_filter && excluded_extensions.contains(&self.node_exts[i]) {
                continue;
            }
            if let Some(score) = fuzzy_match_node(query, node) {
                scored.push((score, i));
            }
        }

        if scored.is_empty() {
            return PreparedGraph::from_indexed(Vec::new(), HashMap::new(), Vec::new(), None, true);
        }

        if scored.len() > max_nodes {
            scored.select_nth_unstable_by(max_nodes - 1, |&(sa, ia), &(sb, ib)| {
                let na = &self.nodes[ia];
                let nb = &self.nodes[ib];
                sb.cmp(&sa)
                    .then_with(|| na.name.len().cmp(&nb.name.len()))
                    .then_with(|| na.name.cmp(&nb.name))
                    .then_with(|| na.id.cmp(&nb.id))
            });
            scored.truncate(max_nodes);
        }

        let mut remap = vec![usize::MAX; self.nodes.len()];
        for (_, idx) in scored {
            remap[idx] = 1;
        }

        let mut kept_nodes = Vec::with_capacity(max_nodes);
        let mut kept_index = HashMap::with_capacity(max_nodes);
        for (i, r) in remap.iter_mut().enumerate() {
            if *r != usize::MAX {
                let new_idx = kept_nodes.len();
                *r = new_idx;
                kept_index.insert(self.nodes[i].id.clone(), new_idx);
                kept_nodes.push(self.nodes[i].clone());
            }
        }

        let mut kept_edges = Vec::new();
        if edge_kind_mask != 0 {
            for &(s, t, kind) in &self.edges {
                if (edge_kind_mask & edge_kind_bit(kind)) == 0 {
                    continue;
                }
                let ns = remap[s as usize];
                let nt = remap[t as usize];
                if ns != usize::MAX && nt != usize::MAX {
                    kept_edges.push((ns, nt, kind));
                }
            }
        }

        PreparedGraph::from_indexed(kept_nodes, kept_index, kept_edges, None, true)
    }

    pub fn load_connections_bfs(
        &self,
        node_id: &str,
        allowed_node_kinds: &[NodeKind],
        allowed_edge_kinds: &[EdgeKind],
        excluded_extensions: &HashSet<String>,
        depth: usize,
    ) -> Option<(Vec<GraphNode>, Vec<GraphEdge>)> {
        let &start_idx = self.node_index.get(node_id)?;
        if allowed_edge_kinds.is_empty() {
            return Some((Vec::new(), Vec::new()));
        }

        let max_hops = depth.clamp(1, 4);
        let max_extra_nodes = 260usize;
        let mut node_kind_mask: u32 = 0;
        for &kind in allowed_node_kinds {
            node_kind_mask |= node_kind_bit(kind);
        }
        let mut edge_kind_mask: u16 = 0;
        for &kind in allowed_edge_kinds {
            edge_kind_mask |= edge_kind_bit(kind);
        }
        let ext_filter = !excluded_extensions.is_empty();

        let mut visited: HashSet<usize> = HashSet::new();
        let mut checked: HashSet<usize> = HashSet::new();
        visited.insert(start_idx);
        checked.insert(start_idx);

        let mut frontier: Vec<usize> = vec![start_idx];
        let mut collected_nodes: Vec<GraphNode> = Vec::new();
        let mut collected_edges: Vec<GraphEdge> = Vec::new();
        let mut seen_edges: HashSet<u32> = HashSet::new();

        for _hop in 0..max_hops {
            if frontier.is_empty() || collected_nodes.len() >= max_extra_nodes {
                break;
            }
            let mut hop_edge_indices: Vec<u32> = Vec::new();
            let mut candidate_indices: Vec<usize> = Vec::new();
            let mut candidate_seen: HashSet<usize> = HashSet::new();

            for &u in &frontier {
                for &ei in &self.incident_edges[u] {
                    let (s, t, kind) = self.edges[ei as usize];
                    if (edge_kind_mask & edge_kind_bit(kind)) == 0 {
                        continue;
                    }
                    hop_edge_indices.push(ei);
                    let other = if s as usize == u {
                        t as usize
                    } else {
                        s as usize
                    };
                    if !checked.contains(&other) && candidate_seen.insert(other) {
                        candidate_indices.push(other);
                    }
                }
            }

            let mut next_frontier: Vec<usize> = Vec::new();
            for other in candidate_indices {
                if collected_nodes.len() >= max_extra_nodes {
                    break;
                }
                checked.insert(other);
                let node = &self.nodes[other];
                if node_kind_mask != 0 && (node_kind_mask & node_kind_bit(node.kind)) == 0 {
                    continue;
                }
                if ext_filter && excluded_extensions.contains(&self.node_exts[other]) {
                    continue;
                }
                visited.insert(other);
                collected_nodes.push(node.clone());
                next_frontier.push(other);
            }

            for ei in hop_edge_indices {
                if !seen_edges.insert(ei) {
                    continue;
                }
                let (s, t, kind) = self.edges[ei as usize];
                let si = s as usize;
                let ti = t as usize;
                if visited.contains(&si) && visited.contains(&ti) {
                    collected_edges.push(GraphEdge {
                        repo_name: self.repo.clone(),
                        source: self.nodes[si].id.clone(),
                        target: self.nodes[ti].id.clone(),
                        kind,
                        metadata: None,
                        line: None,
                        column: None,
                        provenance: None,
                    });
                }
            }

            frontier = next_frontier;
        }

        Some((collected_nodes, collected_edges))
    }
}

type SnapshotWatchVal = Option<Result<Option<Arc<RepoSnapshot>>, String>>;

enum SnapshotSlot {
    Empty,
    Loading(watch::Receiver<SnapshotWatchVal>),
    Ready(Option<Arc<RepoSnapshot>>),
}

struct SnapshotCacheState {
    repo: Option<String>,
    slot: SnapshotSlot,
}

#[derive(Clone)]
pub(crate) struct SnapshotManager {
    state: Arc<Mutex<SnapshotCacheState>>,
}

impl SnapshotManager {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SnapshotCacheState {
                repo: None,
                slot: SnapshotSlot::Empty,
            })),
        }
    }

    pub(crate) fn invalidate(&self, repo: Option<&str>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches = match repo {
            None => true,
            Some(r) => guard.repo.as_deref() == Some(r),
        };
        if matches {
            guard.repo = None;
            guard.slot = SnapshotSlot::Empty;
        }
    }

    pub(crate) fn get_ready(&self, repo: &str) -> Option<Arc<RepoSnapshot>> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.repo.as_deref() == Some(repo) {
            if let SnapshotSlot::Ready(Some(ref snap)) = guard.slot {
                return Some(Arc::clone(snap));
            }
        }
        None
    }

    pub(crate) fn get_ready_any(&self) -> Option<Arc<RepoSnapshot>> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let SnapshotSlot::Ready(Some(ref snap)) = guard.slot {
            return Some(Arc::clone(snap));
        }
        None
    }

    pub(crate) async fn get_or_wait_if_loading(&self, repo: &str) -> Option<Arc<RepoSnapshot>> {
        let maybe_rx = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.repo.as_deref() != Some(repo) {
                return None;
            }
            match &guard.slot {
                SnapshotSlot::Ready(Some(snap)) => return Some(Arc::clone(snap)),
                SnapshotSlot::Ready(None) | SnapshotSlot::Empty => return None,
                SnapshotSlot::Loading(rx) => rx.clone(),
            }
        };

        let mut rx = maybe_rx;
        if rx.wait_for(|v| v.is_some()).await.is_ok() {
            if let Some(Ok(Some(snap))) = rx.borrow().as_ref() {
                return Some(Arc::clone(snap));
            }
        }
        None
    }

    pub(crate) async fn warm(
        &self,
        graph: &GraphService,
        repo: &str,
    ) -> Result<Option<(Arc<RepoSnapshot>, f64, bool)>> {
        let tx = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.repo.as_deref() == Some(repo) {
                match &guard.slot {
                    SnapshotSlot::Ready(Some(snap)) => {
                        return Ok(Some((Arc::clone(snap), 0.0, false)));
                    }
                    SnapshotSlot::Ready(None) => return Ok(None),
                    SnapshotSlot::Loading(_) => return Ok(None),
                    SnapshotSlot::Empty => {}
                }
            }
            let (tx, rx) = watch::channel::<SnapshotWatchVal>(None);
            guard.repo = Some(repo.to_string());
            guard.slot = SnapshotSlot::Loading(rx);
            tx
        };

        let started = Instant::now();
        let loaded = graph
            .store()
            .load_repo_snapshot_raw(repo, REPO_SNAPSHOT_MAX_NODES)
            .await;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

        match loaded {
            Ok(Some((nodes, node_index, edges))) => {
                let snap = Arc::new(RepoSnapshot::from_raw(
                    repo.to_string(),
                    nodes,
                    node_index,
                    edges,
                ));
                let mut still_current = false;
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.repo.as_deref() == Some(repo)
                        && matches!(guard.slot, SnapshotSlot::Loading(_))
                    {
                        guard.slot = SnapshotSlot::Ready(Some(Arc::clone(&snap)));
                        still_current = true;
                    }
                }
                let _ = tx.send(Some(Ok(Some(Arc::clone(&snap)))));
                if still_current {
                    Ok(Some((snap, elapsed_ms, true)))
                } else {
                    Ok(None)
                }
            }
            Ok(None) => {
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.repo.as_deref() == Some(repo)
                        && matches!(guard.slot, SnapshotSlot::Loading(_))
                    {
                        guard.slot = SnapshotSlot::Ready(None);
                    }
                }
                let _ = tx.send(Some(Ok(None)));
                Ok(None)
            }
            Err(e) => {
                let msg = format!("{e:#}");
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.repo.as_deref() == Some(repo)
                        && matches!(guard.slot, SnapshotSlot::Loading(_))
                    {
                        guard.repo = None;
                        guard.slot = SnapshotSlot::Empty;
                    }
                }
                let _ = tx.send(Some(Err(msg)));
                Err(e)
            }
        }
    }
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
            Self::WarmRepoSnapshot { .. } => "warm_repo_snapshot",
            Self::InvalidateSnapshot { .. } => "invalidate_snapshot",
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
        use std::sync::atomic::{AtomicU64, Ordering};

        let (req_tx, req_rx) = mpsc::channel::<DataRequest>();
        let (res_tx, res_rx) = mpsc::channel::<DataResponse>();
        let qdrant = Arc::new(qdrant);
        let snapshots = SnapshotManager::new();

        let latest_filtered = Arc::new(AtomicU64::new(0));
        let latest_counts = Arc::new(AtomicU64::new(0));
        let latest_details = Arc::new(AtomicU64::new(0));
        let latest_connections = Arc::new(AtomicU64::new(0));

        std::thread::Builder::new()
            .name("graph-viewer-data".into())
            .spawn(move || {
                loop {
                    let first = match req_rx.recv() {
                        Ok(r) => r,
                        Err(_) => {
                            info!("graph-viewer data channel closed; stopping data thread");
                            break;
                        }
                    };
                    let mut batch = vec![first];
                    while let Ok(more) = req_rx.try_recv() {
                        batch.push(more);
                    }

                    let mut coalesced: Vec<DataRequest> = Vec::with_capacity(batch.len());
                    for req in batch {
                        match &req {
                            DataRequest::InvalidateSnapshot { repo } => {
                                snapshots.invalidate(repo.as_deref());
                                coalesced.retain(|r| {
                                    !matches!(r, DataRequest::WarmRepoSnapshot { .. })
                                });
                                continue;
                            }
                            DataRequest::LoadFiltered { .. } => {
                                coalesced.retain(|r| !matches!(r, DataRequest::LoadFiltered { .. }));
                            }
                            DataRequest::LoadRepoCounts { .. } => {
                                coalesced
                                    .retain(|r| !matches!(r, DataRequest::LoadRepoCounts { .. }));
                            }
                            DataRequest::LoadNodeDetails { .. } => {
                                coalesced
                                    .retain(|r| !matches!(r, DataRequest::LoadNodeDetails { .. }));
                            }
                            DataRequest::LoadNodeConnections { .. } => {
                                coalesced.retain(|r| {
                                    !matches!(r, DataRequest::LoadNodeConnections { .. })
                                });
                            }
                            DataRequest::WarmRepoSnapshot { .. } => {
                                coalesced.retain(|r| {
                                    !matches!(r, DataRequest::WarmRepoSnapshot { .. })
                                });
                            }
                            _ => {}
                        }
                        coalesced.push(req);
                    }

                    for req in coalesced {
                        let (gate, expected_gen) = match &req {
                            DataRequest::LoadFiltered { .. } => {
                                let g = latest_filtered.fetch_add(1, Ordering::SeqCst) + 1;
                                (Some(Arc::clone(&latest_filtered)), g)
                            }
                            DataRequest::LoadRepoCounts { .. } => {
                                let g = latest_counts.fetch_add(1, Ordering::SeqCst) + 1;
                                (Some(Arc::clone(&latest_counts)), g)
                            }
                            DataRequest::LoadNodeDetails { .. } => {
                                let g = latest_details.fetch_add(1, Ordering::SeqCst) + 1;
                                (Some(Arc::clone(&latest_details)), g)
                            }
                            DataRequest::LoadNodeConnections { .. } => {
                                let g = latest_connections.fetch_add(1, Ordering::SeqCst) + 1;
                                (Some(Arc::clone(&latest_connections)), g)
                            }
                            _ => (None, 0),
                        };

                        let graph_cl = graph.clone();
                        let qdrant_cl = Arc::clone(&qdrant);
                        let snapshots_cl = snapshots.clone();
                        let res_tx_cl = res_tx.clone();
                        let repaint_cl = Arc::clone(&repaint_callback);

                        runtime.spawn(async move {
                            if let Some(ref counter) = gate {
                                if counter.load(Ordering::SeqCst) != expected_gen {
                                    return;
                                }
                            }
                            let label = req.label();
                            let resp_opt = handle_request(
                                &graph_cl,
                                qdrant_cl.as_ref().as_ref(),
                                &snapshots_cl,
                                req,
                            )
                            .await;
                            let Some(resp) = resp_opt else {
                                return;
                            };
                            if let Some(ref counter) = gate {
                                if counter.load(Ordering::SeqCst) != expected_gen {
                                    return;
                                }
                            }
                            if res_tx_cl.send(resp).is_err() {
                                info!(
                                    "graph-viewer response receiver closed after {label}"
                                );
                                return;
                            }
                            repaint_cl();
                        });
                    }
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
        .max_connections(8)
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

pub(crate) async fn handle_request(
    graph: &GraphService,
    qdrant: Option<&QdrantService>,
    snapshots: &SnapshotManager,
    req: DataRequest,
) -> Option<DataResponse> {
    match req {
        DataRequest::InvalidateSnapshot { repo } => {
            snapshots.invalidate(repo.as_deref());
            None
        }
        DataRequest::WarmRepoSnapshot { repo } => match snapshots.warm(graph, &repo).await {
            Ok(Some((snap, elapsed_ms, freshly_loaded))) => {
                if freshly_loaded {
                    info!(
                        "graph-viewer: warmed repo snapshot repo={repo} nodes={} edges={} elapsed={elapsed_ms:.1}ms",
                        snap.nodes.len(),
                        snap.edges.len(),
                    );
                }
                Some(DataResponse::SnapshotWarmed {
                    repo,
                    node_count: snap.nodes.len(),
                    edge_count: snap.edges.len(),
                    elapsed_ms,
                })
            }
            Ok(None) => None,
            Err(e) => {
                warn!("graph-viewer: failed to warm repo snapshot repo={repo}: {e:#}");
                None
            }
        },
        DataRequest::LoadRepos => Some(match graph.list_repos().await {
            Ok(repos) => DataResponse::Repos(repos),
            Err(e) => {
                error!("graph-viewer: failed to list repositories: {e:#}");
                DataResponse::Error(format!("Failed to list repositories: {e:#}"))
            }
        }),
        DataRequest::LoadRepoCounts {
            repo,
            excluded_extensions,
            seq,
        } => {
            if let Some(snap) = snapshots.get_ready(&repo) {
                let counts = snap.category_counts(&excluded_extensions);
                return Some(DataResponse::RepoCounts { repo, counts, seq });
            }
            let (counts_res, paths_res) = tokio::join!(
                graph.get_repo_kind_counts_filtered(&repo, &excluded_extensions),
                graph.store().get_all_file_paths(&repo),
            );
            Some(match counts_res {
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
                    match paths_res {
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
            })
        }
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
            let res: Result<PreparedGraph> = if max_nodes == 0 {
                Ok(PreparedGraph::from_indexed(
                    Vec::new(),
                    HashMap::new(),
                    Vec::new(),
                    None,
                    false,
                ))
            } else if let Some(snap) = snapshots.get_or_wait_if_loading(&repo).await {
                if trimmed.is_empty() {
                    Ok(snap.slice_filtered(
                        &node_kind_groups,
                        &edge_kinds,
                        &excluded_extensions,
                        max_nodes,
                        sort_by,
                    ))
                } else {
                    Ok(snap.slice_fuzzy_search(
                        &node_kind_groups,
                        &edge_kinds,
                        &excluded_extensions,
                        trimmed,
                        max_nodes,
                    ))
                }
            } else if trimmed.is_empty() {
                match graph
                    .store()
                    .load_viewer_graph(
                        &repo,
                        &node_kind_groups,
                        &edge_kinds,
                        &excluded_extensions,
                        max_nodes,
                        sort_by,
                    )
                    .await
                {
                    Ok((nodes, node_index, edges, truncated)) => Ok(PreparedGraph::from_indexed(
                        nodes, node_index, edges, None, truncated,
                    )),
                    Err(e) => Err(e),
                }
            } else {
                match load_fuzzy_search_subgraph(
                    graph,
                    &repo,
                    &node_kind_groups,
                    &edge_kinds,
                    &excluded_extensions,
                    trimmed,
                    max_nodes,
                )
                .await
                {
                    Ok(mut subgraph) => {
                        if let Err(e) = graph
                            .store()
                            .attach_repo_semantics_to_map(&repo, &mut subgraph.nodes)
                            .await
                        {
                            warn!("graph-viewer: failed to attach semantics repo={repo}: {e:#}");
                        }
                        Ok(PreparedGraph::from_subgraph(subgraph, None, true))
                    }
                    Err(e) => Err(e),
                }
            };

            Some(match res {
                Ok(prepared) => {
                    let title = if trimmed.is_empty() {
                        repo.clone()
                    } else {
                        format!("{repo} - \"{trimmed}\"")
                    };
                    DataResponse::GraphLoaded {
                        repo,
                        title,
                        prepared: Box::new(prepared),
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
            })
        }
        DataRequest::LoadNeighborhood {
            node_id,
            mode,
            depth,
            seq,
        } => Some(match load_neighborhood(graph, &node_id, mode, depth).await {
            Ok((repo, title, mut subgraph)) => {
                if let Err(e) = graph
                    .store()
                    .attach_semantics_to_map(&mut subgraph.nodes)
                    .await
                {
                    warn!("graph-viewer: failed to attach semantics repo={repo} node={node_id}: {e:#}");
                }
                let prepared = PreparedGraph::from_subgraph(subgraph, Some(&node_id), true);
                DataResponse::GraphLoaded {
                    repo,
                    title,
                    prepared: Box::new(prepared),
                    focus_node: Some(node_id),
                    is_overview: false,
                    seq,
                }
            }
            Err(e) => {
                error!("graph-viewer: failed to traverse node={node_id} mode={mode:?}: {e:#}");
                DataResponse::Error(format!("Failed to traverse node: {e:#}"))
            }
        }),
        DataRequest::LoadPath {
            from_id,
            to_id,
            max_depth,
            seq,
        } => Some(match graph.find_path(&from_id, &to_id, &[], max_depth).await {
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
        }),
        DataRequest::LoadNodeDetails {
            node_id,
            repo_name,
            file_path,
            kind,
        } => {
            let (meta_opt, mut code) = match (repo_name, file_path, kind) {
                (Some(r), Some(fp), Some(k)) => {
                    let (details_res, code) = tokio::join!(
                        graph
                            .store()
                            .get_node_details_fast(&node_id, &r, &fp, k, 40, 40),
                        fetch_node_code(qdrant, &node_id),
                    );
                    (Some((k, details_res)), code)
                }
                _ => {
                    let (node_res, code) = tokio::join!(
                        graph.get_node_by_id(&node_id),
                        fetch_node_code(qdrant, &node_id),
                    );
                    match node_res {
                        Ok(Some(n)) => {
                            let details_res = graph
                                .store()
                                .get_node_details_fast(
                                    &node_id,
                                    &n.repo_name,
                                    &n.file_path,
                                    n.kind,
                                    40,
                                    40,
                                )
                                .await;
                            (Some((n.kind, details_res)), code)
                        }
                        Ok(None) => (None, code),
                        Err(e) => {
                            warn!("graph-viewer: failed to load node={node_id}: {e:#}");
                            (None, code)
                        }
                    }
                }
            };

            let (
                degree,
                file_size_bytes,
                file_symbol_count,
                children,
                file_imports,
                rich_meta,
                node_kind,
            ) = match meta_opt {
                Some((k, Ok((degree, frec_opt, children, file_imports, rich_meta)))) => {
                    let (sz, sc) = match frec_opt {
                        Some(f) => (Some(f.size), Some(f.node_count)),
                        None => (None, None),
                    };
                    (degree, sz, sc, children, file_imports, rich_meta, Some(k))
                }
                Some((k, Err(e))) => {
                    warn!("graph-viewer: failed to load node details node={node_id}: {e:#}");
                    (
                        NodeDegreeSummary::default(),
                        None,
                        None,
                        Vec::new(),
                        Vec::new(),
                        None,
                        Some(k),
                    )
                }
                None => (
                    NodeDegreeSummary::default(),
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                    None,
                    None,
                ),
            };

            if qdrant.is_some() {
                if node_kind == Some(NodeKind::File) {
                    let is_boilerplate = code.as_deref().is_some_and(
                        crate::services::ingestion::code_chunker::helpers::is_boilerplate_only_remainder,
                    );
                    if code.is_none() || is_boilerplate {
                        let fallback = fetch_file_children_code(qdrant, &children).await;
                        if fallback.is_some() {
                            code = fallback;
                        }
                    }
                } else if node_kind.is_some() && code.is_none() {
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

            Some(DataResponse::NodeDetails(NodeDetails {
                node_id,
                degree,
                code,
                file_size_bytes,
                file_symbol_count,
                children,
                file_imports,
                rich_meta,
            }))
        }
        DataRequest::LoadNodeConnections {
            node_id,
            node_kinds,
            edge_kinds,
            excluded_extensions,
            depth,
            seq,
        } => {
            if let Some(snap) = snapshots.get_ready_any() {
                if let Some((nodes, edges)) = snap.load_connections_bfs(
                    &node_id,
                    &node_kinds,
                    &edge_kinds,
                    &excluded_extensions,
                    depth,
                ) {
                    return Some(DataResponse::NodeConnections {
                        node_id,
                        nodes,
                        edges,
                        seq,
                    });
                }
            }
            Some(
                match graph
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
            )
        }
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

    async fn build_snapshot_test_service() -> GraphService {
        use crate::services::graph::{
            EdgeProvenance, FileExtraction, GraphEdge, GraphFile,
        };
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let svc = GraphService::new(pool);

        let repo = "snap-repo";
        let make_node = |id: &str,
                         kind: NodeKind,
                         name: &str,
                         fp: &str,
                         lang: &str,
                         doc: Option<&str>,
                         sig: Option<&str>| GraphNode {
            id: id.into(),
            repo_name: repo.into(),
            kind,
            name: name.into(),
            qualified_name: format!("{fp}::{name}"),
            file_path: fp.into(),
            language: lang.into(),
            start_line: 1,
            end_line: 20,
            start_column: 0,
            end_column: 0,
            docstring: doc.map(str::to_string),
            signature: sig.map(str::to_string),
            visibility: Some("pub".into()),
            is_exported: true,
            is_default_export: false,
            is_async: true,
            is_static: false,
            is_abstract: false,
            decorators: vec!["#[inline]".into()],
            type_parameters: vec!["T".into()],
            return_type: Some("Result<()>".into()),
            updated_at: 100,
            metrics: crate::services::graph::NodeMetrics::default(),
            semantic_cluster: None,
            semantic_label: None,
            semantic_x: None,
            semantic_y: None,
        };

        let make_edge = |src: &str, dst: &str, kind: EdgeKind| GraphEdge {
            repo_name: repo.into(),
            source: src.into(),
            target: dst.into(),
            kind,
            metadata: None,
            line: Some(5),
            column: Some(1),
            provenance: Some(EdgeProvenance::TreeSitter),
        };

        let f_cpp = make_node("file:a", NodeKind::File, "engine.cpp", "src/engine.cpp", "cpp", None, None);
        let f_h = make_node("file:b", NodeKind::File, "engine.h", "include/engine.h", "cpp", None, None);
        let f_rs = make_node("file:c", NodeKind::File, "main.rs", "src/main.rs", "rust", None, None);
        let c_eng = make_node("class:eng", NodeKind::Class, "Engine", "src/engine.cpp", "cpp", Some("Core engine"), Some("class Engine"));
        let c_base = make_node("class:base", NodeKind::Class, "BaseEngine", "include/engine.h", "cpp", None, None);
        let fn_run = make_node("fn:run", NodeKind::Function, "run_eval", "src/engine.cpp", "cpp", Some("Runs evaluation"), Some("async fn run_eval<T>() -> Result<()>"));
        let fn_init = make_node("fn:init", NodeKind::Function, "init_engine", "src/main.rs", "rust", None, Some("fn init_engine()"));

        let mut exts = Vec::new();
        for (fp, lang, nodes, edges) in [
            (
                "src/engine.cpp",
                "cpp",
                vec![f_cpp.clone(), c_eng.clone(), fn_run.clone()],
                vec![
                    make_edge("file:a", "class:eng", EdgeKind::Contains),
                    make_edge("file:a", "fn:run", EdgeKind::Contains),
                    make_edge("file:a", "file:b", EdgeKind::Imports),
                    make_edge("class:eng", "class:base", EdgeKind::Extends),
                ],
            ),
            (
                "include/engine.h",
                "cpp",
                vec![f_h.clone(), c_base.clone()],
                vec![make_edge("file:b", "class:base", EdgeKind::Contains)],
            ),
            (
                "src/main.rs",
                "rust",
                vec![f_rs.clone(), fn_init.clone()],
                vec![
                    make_edge("file:c", "fn:init", EdgeKind::Contains),
                    make_edge("file:c", "file:a", EdgeKind::Imports),
                    make_edge("fn:init", "fn:run", EdgeKind::Calls),
                ],
            ),
        ] {
            exts.push(FileExtraction {
                file: Some(GraphFile {
                    repo_name: repo.into(),
                    path: fp.into(),
                    language: lang.into(),
                    size: 512,
                    content_hash: format!("h-{fp}"),
                    node_count: nodes.len() as i64,
                    modified_at: 100,
                    indexed_at: 100,
                    errors: Vec::new(),
                }),
                nodes,
                edges,
                imports: Vec::new(),
                unresolved_refs: Vec::new(),
            });
        }
        svc.index_repo_extractions(repo, &exts).await.unwrap();
        svc
    }

    #[tokio::test]
    async fn repo_snapshot_parity_with_sqlite_and_slim_rich_metadata_hydration() {
        let svc = build_snapshot_test_service().await;
        let repo = "snap-repo";

        // Cap check: 7 nodes exceeds cap of 3 -> returns None.
        assert!(svc
            .store()
            .load_repo_snapshot_raw(repo, 3)
            .await
            .unwrap()
            .is_none());

        let (raw_nodes, raw_index, raw_edges) = svc
            .store()
            .load_repo_snapshot_raw(repo, REPO_SNAPSHOT_MAX_NODES)
            .await
            .unwrap()
            .expect("snapshot within cap");
        assert_eq!(raw_nodes.len(), 7);
        // Slim load strips docstring/signature from bulk viewer nodes.
        let run_slim = &raw_nodes[raw_index["fn:run"]];
        assert!(run_slim.docstring.is_none());
        assert!(run_slim.signature.is_none());

        // Single-node details hydrates full rich metadata cleanly.
        let (_, _, _, _, rich_meta) = svc
            .store()
            .get_node_details_fast("fn:run", repo, "src/engine.cpp", NodeKind::Function, 40, 40)
            .await
            .unwrap();
        let meta = rich_meta.expect("rich metadata returned for fn:run");
        assert_eq!(meta.docstring.as_deref(), Some("Runs evaluation"));
        assert_eq!(
            meta.signature.as_deref(),
            Some("async fn run_eval<T>() -> Result<()>")
        );
        assert_eq!(meta.visibility.as_deref(), Some("pub"));
        assert!(meta.is_exported);
        assert!(meta.is_async);
        assert_eq!(meta.decorators, vec!["#[inline]"]);
        assert_eq!(meta.type_parameters, vec!["T"]);
        assert_eq!(meta.return_type.as_deref(), Some("Result<()>"));

        let mut hydrated = run_slim.clone();
        meta.apply_to(&mut hydrated);
        assert_eq!(hydrated.docstring.as_deref(), Some("Runs evaluation"));
        assert_eq!(hydrated.visibility.as_deref(), Some("pub"));

        let snap = RepoSnapshot::from_raw(repo.into(), raw_nodes, raw_index, raw_edges);

        // Parity across multiple filter/limit/sort/extension combinations.
        let all_node_groups = vec![
            vec![NodeKind::File],
            vec![NodeKind::Class],
            vec![NodeKind::Function],
        ];
        let all_edge_kinds = vec![
            EdgeKind::Imports,
            EdgeKind::Contains,
            EdgeKind::Calls,
            EdgeKind::Extends,
        ];
        let files_only = vec![vec![NodeKind::File]];
        let excl_h: HashSet<String> = [".h".to_string()].into_iter().collect();
        let no_excl: HashSet<String> = HashSet::new();

        for (groups, edges, excl, max_nodes, sort_by) in [
            (&files_only, &all_edge_kinds, &no_excl, 100usize, NodeSortBy::Degree),
            (&files_only, &all_edge_kinds, &no_excl, 2usize, NodeSortBy::Degree),
            (&all_node_groups, &all_edge_kinds, &no_excl, 100usize, NodeSortBy::Degree),
            (&all_node_groups, &all_edge_kinds, &no_excl, 4usize, NodeSortBy::Degree),
            (&all_node_groups, &all_edge_kinds, &no_excl, 4usize, NodeSortBy::Hotspot),
            (&all_node_groups, &all_edge_kinds, &excl_h, 100usize, NodeSortBy::Degree),
        ] {
            let (db_nodes, _, db_edges, db_trunc) = svc
                .store()
                .load_viewer_graph(repo, groups, edges, excl, max_nodes, sort_by)
                .await
                .unwrap();
            let snap_prep = snap.slice_filtered(groups, edges, excl, max_nodes, sort_by);

            let db_ids: Vec<&str> = db_nodes.iter().map(|n| n.id.as_str()).collect();
            let snap_ids: Vec<&str> = snap_prep.nodes.iter().map(|n| n.id.as_str()).collect();
            assert_eq!(db_ids, snap_ids, "node parity mismatch max={max_nodes} sort={sort_by:?}");
            assert_eq!(db_trunc, snap_prep.truncated);

            let mut db_edge_set: Vec<(String, String, EdgeKind)> = db_edges
                .iter()
                .map(|&(s, t, k)| (db_nodes[s].id.clone(), db_nodes[t].id.clone(), k))
                .collect();
            db_edge_set.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.as_str().cmp(b.2.as_str())));
            let mut snap_edge_set: Vec<(String, String, EdgeKind)> = snap_prep
                .edges
                .iter()
                .map(|&(s, t, k)| (snap_prep.nodes[s].id.clone(), snap_prep.nodes[t].id.clone(), k))
                .collect();
            snap_edge_set.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.as_str().cmp(b.2.as_str())));
            assert_eq!(db_edge_set, snap_edge_set, "edge parity mismatch");
        }

        // Category counts parity (unfiltered and excluding .h).
        for excl in [&no_excl, &excl_h] {
            let (db_nc, db_ec) = svc.get_repo_kind_counts_filtered(repo, excl).await.unwrap();
            let snap_counts = snap.category_counts(excl);
            let db_files = *db_nc.get(&NodeKind::File).unwrap_or(&0);
            let db_classes = *db_nc.get(&NodeKind::Class).unwrap_or(&0);
            let db_funcs = *db_nc.get(&NodeKind::Function).unwrap_or(&0);
            assert_eq!(snap_counts.files, db_files);
            assert_eq!(snap_counts.classes, db_classes);
            assert_eq!(snap_counts.functions, db_funcs);
            let db_calls = *db_ec.get(&EdgeKind::Calls).unwrap_or(&0);
            let db_imports = *db_ec.get(&EdgeKind::Imports).unwrap_or(&0)
                + *db_ec.get(&EdgeKind::Contains).unwrap_or(&0);
            let db_extends = *db_ec.get(&EdgeKind::Extends).unwrap_or(&0);
            assert_eq!(snap_counts.calls, db_calls);
            assert_eq!(snap_counts.imports, db_imports);
            assert_eq!(snap_counts.extends, db_extends);
        }

        // Fuzzy search from snapshot finds `run_eval` and `init_engine` + call edge.
        let search_prep = snap.slice_fuzzy_search(
            &all_node_groups,
            &[EdgeKind::Calls],
            &no_excl,
            "eval",
            10,
        );
        assert!(search_prep.nodes.iter().any(|n| n.id == "fn:run"));

        // BFS connections from snapshot respects kind/edge/extension filters.
        let (conn_nodes, conn_edges) = snap
            .load_connections_bfs(
                "fn:init",
                &[NodeKind::Function],
                &[EdgeKind::Calls],
                &no_excl,
                1,
            )
            .expect("node exists in snapshot");
        assert_eq!(conn_nodes.len(), 1);
        assert_eq!(conn_nodes[0].id, "fn:run");
        assert_eq!(conn_edges.len(), 1);
        assert_eq!(conn_edges[0].kind, EdgeKind::Calls);
    }
}
