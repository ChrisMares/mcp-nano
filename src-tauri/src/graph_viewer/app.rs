use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Layout, Margin,
    Order, PointerButton, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};

use super::data::{
    fuzzy_match_node, DataBridge, DataRequest, DataResponse, DrillMode, NodeDetails,
    RepoCategoryCounts, DEFAULT_NODE_LIMIT,
};
use super::ipc::ViewerCommand;
use super::layout::{hit_test_node, Camera, LayoutState};
use super::renderer::{make_paint_callback, GraphGpuPayload};
use crate::services::graph::{EdgeKind, GraphEdge, GraphNode, NodeKind, RepoGraphStats, Subgraph};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeCategory {
    Files,
    Classes,
    Functions,
    Components,
}

impl NodeCategory {
    pub fn from_kind(kind: NodeKind) -> Self {
        match kind {
            NodeKind::File => Self::Files,
            NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::Protocol
            | NodeKind::Enum
            | NodeKind::TypeAlias
            | NodeKind::Module
            | NodeKind::Namespace => Self::Classes,
            NodeKind::Component => Self::Components,
            _ => Self::Functions,
        }
    }

    pub fn node_kinds(self) -> Vec<NodeKind> {
        match self {
            Self::Files => vec![NodeKind::File],
            Self::Classes => vec![
                NodeKind::Class,
                NodeKind::Struct,
                NodeKind::Interface,
                NodeKind::Trait,
                NodeKind::Protocol,
                NodeKind::Enum,
                NodeKind::TypeAlias,
                NodeKind::Module,
                NodeKind::Namespace,
            ],
            Self::Functions => vec![
                NodeKind::Function,
                NodeKind::Method,
                NodeKind::Property,
                NodeKind::Field,
                NodeKind::Variable,
                NodeKind::Constant,
                NodeKind::EnumMember,
                NodeKind::Parameter,
                NodeKind::Import,
                NodeKind::Export,
                NodeKind::Route,
            ],
            Self::Components => vec![NodeKind::Component],
        }
    }

    pub fn color(self) -> Color32 {
        match self {
            Self::Files => Color32::from_rgb(56, 196, 255),
            Self::Classes => Color32::from_rgb(184, 150, 255),
            Self::Functions => Color32::from_rgb(52, 226, 160),
            Self::Components => Color32::from_rgb(255, 160, 68),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeCategory {
    Calls,
    Imports,
    Extends,
}

impl EdgeCategory {
    pub fn from_kind(kind: EdgeKind) -> Self {
        match kind {
            EdgeKind::Calls
            | EdgeKind::References
            | EdgeKind::Instantiates
            | EdgeKind::Decorates => Self::Calls,
            EdgeKind::Imports | EdgeKind::Exports | EdgeKind::Contains => Self::Imports,
            EdgeKind::Extends
            | EdgeKind::Implements
            | EdgeKind::Overrides
            | EdgeKind::TypeOf
            | EdgeKind::Returns => Self::Extends,
        }
    }

    pub fn edge_kinds(self) -> Vec<EdgeKind> {
        match self {
            Self::Calls => vec![
                EdgeKind::Calls,
                EdgeKind::References,
                EdgeKind::Instantiates,
                EdgeKind::Decorates,
            ],
            Self::Imports => vec![EdgeKind::Imports, EdgeKind::Exports, EdgeKind::Contains],
            Self::Extends => vec![
                EdgeKind::Extends,
                EdgeKind::Implements,
                EdgeKind::Overrides,
                EdgeKind::TypeOf,
                EdgeKind::Returns,
            ],
        }
    }

    pub fn swatch_color(self) -> Color32 {
        match self {
            Self::Calls => Color32::from_rgb(96, 232, 255),
            Self::Imports => Color32::from_rgb(203, 178, 125),
            Self::Extends => Color32::from_rgb(244, 114, 235),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterState {
    pub show_files: bool,
    pub show_classes: bool,
    pub show_functions: bool,
    pub show_components: bool,
    pub show_calls: bool,
    pub show_imports: bool,
    pub show_extends: bool,
    pub hide_unconnected: bool,
    pub depth: usize,
    pub node_limit: usize,
}

impl Default for FilterState {
    fn default() -> Self {
        Self {
            show_files: true,
            show_classes: false,
            show_functions: false,
            show_components: false,
            show_calls: false,
            show_imports: true,
            show_extends: false,
            hide_unconnected: true,
            depth: 1,
            node_limit: DEFAULT_NODE_LIMIT,
        }
    }
}

impl FilterState {
    pub fn allows_node(&self, kind: NodeKind) -> bool {
        match NodeCategory::from_kind(kind) {
            NodeCategory::Files => self.show_files,
            NodeCategory::Classes => self.show_classes,
            NodeCategory::Functions => self.show_functions,
            NodeCategory::Components => self.show_components,
        }
    }

    pub fn allows_edge(&self, kind: EdgeKind) -> bool {
        match EdgeCategory::from_kind(kind) {
            EdgeCategory::Calls => self.show_calls,
            EdgeCategory::Imports => self.show_imports,
            EdgeCategory::Extends => self.show_extends,
        }
    }

    pub fn has_any_edge_filter(&self) -> bool {
        self.show_calls || self.show_imports || self.show_extends
    }

    pub fn selected_node_kind_groups(&self) -> Vec<Vec<NodeKind>> {
        let mut groups = Vec::new();
        if self.show_files {
            groups.push(NodeCategory::Files.node_kinds());
        }
        if self.show_classes {
            groups.push(NodeCategory::Classes.node_kinds());
        }
        if self.show_functions {
            groups.push(NodeCategory::Functions.node_kinds());
        }
        if self.show_components {
            groups.push(NodeCategory::Components.node_kinds());
        }
        groups
    }

    pub fn selected_node_kinds_flat(&self) -> Vec<NodeKind> {
        self.selected_node_kind_groups()
            .into_iter()
            .flatten()
            .collect()
    }

    pub fn selected_edge_kinds(&self) -> Vec<EdgeKind> {
        let mut kinds = Vec::new();
        if self.show_calls {
            kinds.extend(EdgeCategory::Calls.edge_kinds());
        }
        if self.show_imports {
            kinds.extend(EdgeCategory::Imports.edge_kinds());
        }
        if self.show_extends {
            kinds.extend(EdgeCategory::Extends.edge_kinds());
        }
        kinds
    }

    pub fn enable_for_subgraph(&mut self, subgraph: &Subgraph) {
        for node in subgraph.nodes.values() {
            match NodeCategory::from_kind(node.kind) {
                NodeCategory::Files => self.show_files = true,
                NodeCategory::Classes => self.show_classes = true,
                NodeCategory::Functions => self.show_functions = true,
                NodeCategory::Components => self.show_components = true,
            }
        }
        for edge in &subgraph.edges {
            match EdgeCategory::from_kind(edge.kind) {
                EdgeCategory::Calls => self.show_calls = true,
                EdgeCategory::Imports => self.show_imports = true,
                EdgeCategory::Extends => self.show_extends = true,
            }
        }
    }
}

#[derive(Debug, Clone)]
enum ViewRequest {
    Filtered {
        repo: String,
        filters: FilterState,
        query: String,
    },
    Neighborhood {
        node_id: String,
        mode: DrillMode,
        depth: usize,
    },
}

#[derive(Debug, Clone)]
struct GraphEdgeIndexed {
    src: usize,
    dst: usize,
    kind: EdgeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GpuBuildSig {
    geometry_rev: u64,
    hovered: Option<usize>,
    selected: Option<usize>,
    depth: usize,
    path_nodes: usize,
    vis_nodes: usize,
    vis_edges: usize,
    vis_hash: u64,
}

pub struct GraphViewerApp {
    bridge: DataBridge,
    cmd_rx: Option<Receiver<ViewerCommand>>,
    use_gpu_renderer: bool,
    theme_applied: bool,

    pub repos: Vec<RepoGraphStats>,
    pub selected_repo: Option<String>,
    pub category_counts: Option<RepoCategoryCounts>,
    current_view: Option<ViewRequest>,
    history: Vec<ViewRequest>,
    pending_initial_repo: Option<String>,
    pending_initial_node: Option<String>,
    request_seq: u64,
    selection_seq: u64,

    pub view_title: String,
    pub loading: bool,
    pub status_error: Option<String>,

    pub filters_open: bool,
    pub filters: FilterState,
    desired_node_limit: usize,
    last_loaded_limit: usize,

    pub search_query: String,
    last_searched_query: String,

    nodes: Vec<GraphNode>,
    node_index: HashMap<String, usize>,
    edges: Vec<GraphEdgeIndexed>,
    edge_pairs: Vec<(usize, usize)>,
    degrees: Vec<usize>,
    radii: Vec<f32>,
    neighbors: Vec<Vec<usize>>,
    nodes_by_degree: Vec<usize>,
    base_degrees: Vec<usize>,
    base_hottest_order: Vec<usize>,
    base_node_count: usize,
    base_edge_count: usize,
    pub uncovered_count: usize,
    pub expanded_hot_node: Option<usize>,

    pub layout: LayoutState,
    pub camera: Camera,
    pub expand_slider: f32,
    needs_fit: bool,
    auto_fit_layout: bool,
    last_canvas_rect: Rect,
    is_interacting: bool,

    geometry_rev: u64,
    gpu_version: u64,
    gpu_last_sig: Option<GpuBuildSig>,
    gpu_payload: Option<Arc<GraphGpuPayload>>,

    pub hovered_node: Option<usize>,
    pub selected_node: Option<usize>,
    dragging_node: Option<usize>,
    pub node_details: Option<NodeDetails>,
    details_loading_for: Option<String>,
    copied_at: Option<Instant>,
    copied_info_at: Option<Instant>,
    copied_code_at: Option<Instant>,

    pub picking_path_from: Option<String>,
    pub active_path_nodes: HashSet<String>,
    pub active_path_edges: HashSet<(usize, usize)>,
    pub active_path_summary: Option<String>,
}

impl GraphViewerApp {
    pub fn new(
        bridge: DataBridge,
        cmd_rx: Option<Receiver<ViewerCommand>>,
        initial_repo: Option<String>,
        initial_node: Option<String>,
        use_gpu_renderer: bool,
    ) -> Self {
        bridge.request(DataRequest::LoadRepos);
        Self {
            bridge,
            cmd_rx,
            use_gpu_renderer,
            theme_applied: false,
            repos: Vec::new(),
            selected_repo: None,
            category_counts: None,
            current_view: None,
            history: Vec::new(),
            pending_initial_repo: initial_repo,
            pending_initial_node: initial_node,
            request_seq: 0,
            selection_seq: 0,
            view_title: "Code Graph".into(),
            loading: true,
            status_error: None,
            filters_open: true,
            filters: FilterState::default(),
            desired_node_limit: DEFAULT_NODE_LIMIT,
            last_loaded_limit: DEFAULT_NODE_LIMIT,
            search_query: String::new(),
            last_searched_query: String::new(),
            nodes: Vec::new(),
            node_index: HashMap::new(),
            edges: Vec::new(),
            edge_pairs: Vec::new(),
            degrees: Vec::new(),
            radii: Vec::new(),
            neighbors: Vec::new(),
            nodes_by_degree: Vec::new(),
            base_degrees: Vec::new(),
            base_hottest_order: Vec::new(),
            base_node_count: 0,
            base_edge_count: 0,
            uncovered_count: 0,
            expanded_hot_node: None,
            layout: LayoutState::default(),
            camera: Camera::default(),
            expand_slider: 0.0,
            needs_fit: false,
            auto_fit_layout: false,
            last_canvas_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0)),
            is_interacting: false,
            geometry_rev: 1,
            gpu_version: 0,
            gpu_last_sig: None,
            gpu_payload: None,
            hovered_node: None,
            selected_node: None,
            dragging_node: None,
            node_details: None,
            details_loading_for: None,
            copied_at: None,
            copied_info_at: None,
            copied_code_at: None,
            picking_path_from: None,
            active_path_nodes: HashSet::new(),
            active_path_edges: HashSet::new(),
            active_path_summary: None,
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn max_available_nodes(&self) -> usize {
        if let Some(c) = &self.category_counts {
            let mut sum = 0i64;
            if self.filters.show_files {
                sum += c.files;
            }
            if self.filters.show_classes {
                sum += c.classes;
            }
            if self.filters.show_functions {
                sum += c.functions;
            }
            if self.filters.show_components {
                sum += c.components;
            }
            sum.max(0) as usize
        } else {
            self.nodes.len().max(DEFAULT_NODE_LIMIT)
        }
    }

    pub fn visible_node_count(&self) -> usize {
        let (vis, _) = self.compute_visibility();
        vis.into_iter().filter(|&v| v).count()
    }

    pub fn visible_edge_count(&self) -> usize {
        let (node_vis, edge_vis) = self.compute_visibility();
        self.edges
            .iter()
            .enumerate()
            .filter(|(ei, e)| edge_vis[*ei] && node_vis[e.src] && node_vis[e.dst])
            .count()
    }

    pub fn visible_node_names(&self) -> Vec<String> {
        let (vis, _) = self.compute_visibility();
        self.nodes
            .iter()
            .enumerate()
            .filter(|(i, _)| vis[*i])
            .map(|(_, n)| n.name.clone())
            .collect()
    }

    pub fn visible_category_counts(&self) -> (usize, usize, usize, usize) {
        let (vis, _) = self.compute_visibility();
        let (mut f, mut c, mut fn_cnt, mut comp) = (0, 0, 0, 0);
        for (i, node) in self.nodes.iter().enumerate() {
            if !vis[i] {
                continue;
            }
            match NodeCategory::from_kind(node.kind) {
                NodeCategory::Files => f += 1,
                NodeCategory::Classes => c += 1,
                NodeCategory::Functions => fn_cnt += 1,
                NodeCategory::Components => comp += 1,
            }
        }
        (f, c, fn_cnt, comp)
    }

    pub fn visible_edge_category_counts(&self) -> (usize, usize, usize) {
        let (node_vis, edge_vis) = self.compute_visibility();
        let (mut calls, mut imports, mut extends) = (0, 0, 0);
        for (ei, edge) in self.edges.iter().enumerate() {
            if !edge_vis[ei] || !node_vis[edge.src] || !node_vis[edge.dst] {
                continue;
            }
            match EdgeCategory::from_kind(edge.kind) {
                EdgeCategory::Calls => calls += 1,
                EdgeCategory::Imports => imports += 1,
                EdgeCategory::Extends => extends += 1,
            }
        }
        (calls, imports, extends)
    }

    pub fn top_degree_node_id(&self) -> Option<String> {
        self.nodes_by_degree
            .first()
            .and_then(|&idx| self.nodes.get(idx))
            .map(|n| n.id.clone())
    }

    pub fn set_node_limit(&mut self, limit: usize) {
        let max_avail = self.max_available_nodes();
        self.desired_node_limit = limit;
        self.filters.node_limit = limit.min(max_avail);
        if !self.is_in_neighborhood() {
            self.request_filtered_graph(false);
        }
    }

    pub fn expand_spacing_factor(&self) -> f32 {
        3.0_f32.powf(self.expand_slider.clamp(-1.0, 1.0))
    }

    pub fn set_expand_slider(&mut self, value: f32) {
        let clamped = value.clamp(-1.0, 1.0);
        if (clamped - self.expand_slider).abs() > f32::EPSILON {
            self.expand_slider = clamped;
            self.apply_expand_change();
        }
    }

    fn apply_expand_change(&mut self) {
        self.auto_fit_layout = false;
        self.needs_fit = false;
        self.layout.reheat_gentle();
        self.bump_geometry();
    }

    pub fn selected_node_id(&self) -> Option<&str> {
        self.selected_node
            .and_then(|idx| self.nodes.get(idx))
            .map(|n| n.id.as_str())
    }

    pub fn select_node_by_id(&mut self, node_id: &str) -> bool {
        if let Some(&idx) = self.node_index.get(node_id) {
            self.select_node_index(idx);
            true
        } else {
            false
        }
    }

    pub fn deselect_node(&mut self) {
        self.clear_uncovered();
        self.selected_node = None;
        self.expanded_hot_node = None;
        self.node_details = None;
        self.details_loading_for = None;
        self.picking_path_from = None;
        self.bump_geometry();
    }

    #[cfg(test)]
    pub fn request_path_for_test(&mut self, from_id: String, to_id: String) {
        self.bridge.request(DataRequest::LoadPath {
            from_id,
            to_id,
            max_depth: 6,
            seq: self.request_seq,
        });
    }

    #[cfg(test)]
    pub fn compute_labels_for_test(&self, rect: Rect) -> Vec<(String, Rect)> {
        let (node_vis, _) = self.compute_visibility();
        let vis_nodes = node_vis.iter().filter(|&&v| v).count();
        let min_node_px = min_node_radius_px(vis_nodes);
        let spotlight = self.hovered_node.or(self.selected_node);
        let candidates = self.select_label_candidates(rect, &node_vis, spotlight, min_node_px);
        let budget =
            label_budget_for_zoom(self.camera.zoom * self.expand_spacing_factor().max(1.0));

        let mut placed: Vec<Rect> = Vec::new();
        let mut out: Vec<(String, Rect)> = Vec::new();
        let mut general_drawn = 0usize;

        for (idx, pos, radius, is_priority) in candidates {
            if !is_priority && general_drawn >= budget {
                break;
            }
            let text = node_label_text(&self.nodes[idx]);
            let est_w = (text.len() as f32) * 6.8 + 10.0;
            let est_h = 16.0_f32;
            let text_pos = Pos2::new(pos.x, pos.y + radius + 3.0);
            let bg_rect = Rect::from_center_size(
                Pos2::new(text_pos.x, text_pos.y + est_h * 0.5),
                Vec2::new(est_w, est_h),
            );
            let padded = bg_rect.expand2(Vec2::new(7.0, 5.0));
            let force_draw = self.selected_node == Some(idx) || self.hovered_node == Some(idx);
            if !force_draw && placed.iter().any(|r| r.intersects(padded)) {
                continue;
            }
            placed.push(padded);
            if !is_priority {
                general_drawn += 1;
            }
            out.push((text.to_string(), bg_rect));
        }
        out
    }

    fn next_seq(&mut self) -> u64 {
        self.request_seq += 1;
        self.request_seq
    }

    fn bump_geometry(&mut self) {
        self.geometry_rev = self.geometry_rev.wrapping_add(1);
    }

    fn rebuild_nodes_by_degree(&mut self) {
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by(|&a, &b| {
            self.degrees[b]
                .cmp(&self.degrees[a])
                .then_with(|| self.nodes[a].name.len().cmp(&self.nodes[b].name.len()))
                .then_with(|| self.nodes[a].id.cmp(&self.nodes[b].id))
        });
        self.nodes_by_degree = order;
    }

    pub fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.cmd_rx {
            let mut commands = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                commands.push(cmd);
            }
            for cmd in commands {
                match cmd {
                    ViewerCommand::Focus { repo, node_id } => {
                        if let Some(nid) = node_id {
                            if let Some(r) = repo {
                                self.selected_repo = Some(r.clone());
                                self.bridge.request(DataRequest::LoadRepoCounts { repo: r });
                            }
                            self.drill_into_node(nid, DrillMode::Isolate, true);
                        } else if let Some(r) = repo {
                            self.switch_repo(r);
                        }
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    ViewerCommand::Quit => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }

        while let Some(resp) = self.bridge.try_recv() {
            self.handle_response(resp);
        }
    }

    fn handle_response(&mut self, resp: DataResponse) {
        match resp {
            DataResponse::Repos(repos) => {
                self.repos = repos;
                self.status_error = None;
                let chosen_repo = self
                    .pending_initial_repo
                    .take()
                    .filter(|r| self.repos.iter().any(|item| &item.repo_name == r))
                    .or_else(|| self.selected_repo.clone())
                    .or_else(|| self.repos.first().map(|r| r.repo_name.clone()));

                if let Some(repo) = chosen_repo.clone() {
                    self.selected_repo = Some(repo.clone());
                    self.bridge.request(DataRequest::LoadRepoCounts { repo });
                }

                if let Some(initial_node) = self.pending_initial_node.take() {
                    self.drill_into_node(initial_node, DrillMode::Isolate, false);
                } else if chosen_repo.is_some() {
                    self.request_filtered_graph(false);
                } else {
                    self.loading = false;
                }
            }
            DataResponse::RepoCounts { repo, counts } => {
                if self.selected_repo.as_deref() == Some(repo.as_str()) {
                    self.category_counts = Some(counts);
                    let max_avail = self.max_available_nodes();
                    let clamped = self.desired_node_limit.min(max_avail);
                    if self.filters.node_limit > max_avail {
                        self.filters.node_limit = clamped;
                        self.last_loaded_limit = clamped;
                    }
                }
            }
            DataResponse::GraphLoaded {
                repo,
                title,
                subgraph,
                focus_node,
                is_overview,
                seq,
            } => {
                if seq != self.request_seq {
                    return;
                }
                self.loading = false;
                self.status_error = None;
                if self.selected_repo.as_deref() != Some(repo.as_str()) {
                    self.selected_repo = Some(repo.clone());
                    self.bridge.request(DataRequest::LoadRepoCounts { repo });
                }
                self.view_title = title;
                self.clear_path();
                self.picking_path_from = None;
                if !is_overview {
                    self.filters.enable_for_subgraph(&subgraph);
                }
                self.load_subgraph(subgraph, focus_node.as_deref());
                if is_overview {
                    self.selected_node = None;
                    self.node_details = None;
                } else if let Some(fid) = focus_node {
                    if let Some(&idx) = self.node_index.get(&fid) {
                        self.select_node_index(idx);
                    }
                }
            }
            DataResponse::PathFound {
                from_id,
                to_id,
                node_ids,
                edges,
                extra_nodes,
                seq,
            } => {
                if seq != self.request_seq {
                    return;
                }
                self.picking_path_from = None;
                if node_ids.is_empty() {
                    self.clear_path();
                    self.active_path_summary = Some("No path found within 6 hops.".into());
                } else {
                    self.merge_path_into_graph(extra_nodes, &edges);
                    self.active_path_nodes = node_ids.iter().cloned().collect();
                    self.active_path_edges.clear();
                    for edge in &edges {
                        if let (Some(&u), Some(&v)) = (
                            self.node_index.get(&edge.source),
                            self.node_index.get(&edge.target),
                        ) {
                            self.active_path_edges.insert((u, v));
                        }
                    }
                    let hops = node_ids.len().saturating_sub(1);
                    let from_name = self
                        .node_index
                        .get(&from_id)
                        .and_then(|&i| self.nodes.get(i))
                        .map(|n| n.name.as_str())
                        .unwrap_or(&from_id);
                    let to_name = self
                        .node_index
                        .get(&to_id)
                        .and_then(|&i| self.nodes.get(i))
                        .map(|n| n.name.as_str())
                        .unwrap_or(&to_id);
                    self.active_path_summary = Some(format!(
                        "Path ({hops} hop{}): {from_name} -> {to_name}",
                        if hops == 1 { "" } else { "s" }
                    ));
                    self.bump_geometry();
                }
            }
            DataResponse::NodeDetails(details) => {
                if self.selected_node_id() == Some(details.node_id.as_str()) {
                    self.details_loading_for = None;
                    self.node_details = Some(details);
                }
            }
            DataResponse::NodeConnections {
                node_id,
                nodes,
                edges,
                seq,
            } => {
                if seq != self.selection_seq || self.selected_node_id() != Some(node_id.as_str()) {
                    return;
                }
                self.merge_uncovered_connections(nodes, edges);
            }
            DataResponse::Error(msg) => {
                self.loading = false;
                self.status_error = Some(msg);
            }
        }
    }

    fn load_subgraph(&mut self, subgraph: Subgraph, focus_node: Option<&str>) {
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
        let mut seen_pair = HashSet::new();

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
                edges.push(GraphEdgeIndexed {
                    src,
                    dst,
                    kind: edge.kind,
                });
                edge_pairs.push((src, dst));
                degrees[src] += 1;
                degrees[dst] += 1;
                neighbors[src].push(dst);
                neighbors[dst].push(src);
            }
        }

        for list in &mut neighbors {
            list.sort_unstable();
            list.dedup();
        }

        let radii: Vec<f32> = degrees
            .iter()
            .map(|&d| 7.0 + (d as f32).sqrt().min(9.0) * 1.45)
            .collect();

        let group_keys: Vec<&str> = nodes
            .iter()
            .map(|n| n.file_path.split('/').next().unwrap_or(""))
            .collect();
        let root_idx = focus_node.and_then(|id| node_index.get(id).copied());

        self.layout
            .seed_for_nodes(nodes.len(), &group_keys, &degrees, root_idx);
        let warmup = if nodes.len() > 8000 {
            5
        } else if nodes.len() > 2500 {
            16
        } else if nodes.len() > 400 {
            40
        } else {
            90
        };
        for _ in 0..warmup {
            if !self.layout.step(&edge_pairs) {
                break;
            }
        }
        if nodes.len() > 10_000 {
            self.layout.running = false;
        }

        self.base_node_count = nodes.len();
        self.base_edge_count = edges.len();
        self.base_degrees = degrees.clone();
        self.uncovered_count = 0;
        self.expanded_hot_node = None;

        self.nodes = nodes;
        self.node_index = node_index;
        self.edges = edges;
        self.edge_pairs = edge_pairs;
        self.degrees = degrees;
        self.radii = radii;
        self.neighbors = neighbors;
        self.rebuild_nodes_by_degree();
        self.base_hottest_order = self.nodes_by_degree.clone();
        self.selected_node = None;
        self.node_details = None;
        self.details_loading_for = None;
        self.hovered_node = None;
        self.dragging_node = None;
        self.expand_slider = 0.0;
        self.needs_fit = true;
        self.auto_fit_layout = true;
        self.bump_geometry();
    }

    fn clear_uncovered(&mut self) {
        if self.nodes.len() == self.base_node_count && self.edges.len() == self.base_edge_count {
            self.uncovered_count = 0;
            return;
        }

        let keep_nodes = self.base_node_count.min(self.nodes.len());
        let keep_edges = self.base_edge_count.min(self.edges.len());
        self.nodes.truncate(keep_nodes);
        self.layout.positions.truncate(keep_nodes);
        self.layout.velocities.truncate(keep_nodes);
        self.layout.pinned.truncate(keep_nodes);
        self.edges.truncate(keep_edges);
        self.edges.retain(|e| e.src < keep_nodes && e.dst < keep_nodes);
        self.edge_pairs = self.edges.iter().map(|e| (e.src, e.dst)).collect();
        self.base_node_count = self.nodes.len();
        self.base_edge_count = self.edges.len();

        self.node_index.clear();
        for (i, n) in self.nodes.iter().enumerate() {
            self.node_index.insert(n.id.clone(), i);
        }

        self.degrees = vec![0usize; self.nodes.len()];
        self.neighbors = vec![Vec::new(); self.nodes.len()];
        for e in &self.edges {
            self.degrees[e.src] += 1;
            self.degrees[e.dst] += 1;
            self.neighbors[e.src].push(e.dst);
            self.neighbors[e.dst].push(e.src);
        }
        for list in &mut self.neighbors {
            list.sort_unstable();
            list.dedup();
        }
        self.radii = self
            .degrees
            .iter()
            .map(|&d| 7.0 + (d as f32).sqrt().min(9.0) * 1.45)
            .collect();
        self.rebuild_nodes_by_degree();
        self.uncovered_count = 0;
        if self.hovered_node.is_some_and(|h| h >= self.nodes.len()) {
            self.hovered_node = None;
        }
        if self.selected_node.is_some_and(|s| s >= self.nodes.len()) {
            self.selected_node = None;
        }
        self.bump_geometry();
    }

    fn merge_uncovered_connections(
        &mut self,
        extra_nodes: Vec<GraphNode>,
        extra_edges: Vec<GraphEdge>,
    ) {
        let Some(sel_idx) = self.selected_node else {
            return;
        };
        let anchor = self
            .layout
            .positions
            .get(sel_idx)
            .copied()
            .unwrap_or(Vec2::ZERO);

        let mut new_nodes: Vec<GraphNode> = extra_nodes
            .into_iter()
            .filter(|n| !self.node_index.contains_key(&n.id))
            .collect();
        new_nodes.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

        let added_nodes = new_nodes.len();
        let spread = self.expand_spacing_factor().max(1.0);
        let mut ring_idx = 0usize;
        let mut slot_in_ring = 0usize;
        let mut ring_cap = 16usize;
        let mut ring_radius = 185.0_f32 * spread;

        for node in new_nodes {
            if slot_in_ring >= ring_cap {
                ring_idx += 1;
                slot_in_ring = 0;
                ring_cap = 16 + ring_idx * 12;
                ring_radius = (185.0 + (ring_idx as f32) * 120.0) * spread;
            }
            let angle = (slot_in_ring as f32 / ring_cap as f32) * std::f32::consts::TAU
                + (ring_idx as f32) * 0.27;
            let pos = anchor + Vec2::new(angle.cos() * ring_radius, angle.sin() * ring_radius);
            slot_in_ring += 1;

            let idx = self.nodes.len();
            self.node_index.insert(node.id.clone(), idx);
            self.nodes.push(node);
            self.degrees.push(0);
            self.radii.push(7.5);
            self.neighbors.push(Vec::new());
            self.layout.positions.push(pos);
            self.layout.velocities.push(Vec2::ZERO);
            self.layout.pinned.push(true);
        }

        let mut existing_edges: HashSet<(usize, usize, EdgeKind)> = self
            .edges
            .iter()
            .map(|e| (e.src, e.dst, e.kind))
            .collect();

        let mut added_edges = 0usize;
        for edge in extra_edges {
            let (Some(&u), Some(&v)) = (
                self.node_index.get(&edge.source),
                self.node_index.get(&edge.target),
            ) else {
                continue;
            };
            if u == v || !existing_edges.insert((u, v, edge.kind)) {
                continue;
            }
            self.edges.push(GraphEdgeIndexed {
                src: u,
                dst: v,
                kind: edge.kind,
            });
            self.edge_pairs.push((u, v));
            self.degrees[u] += 1;
            self.degrees[v] += 1;
            self.radii[u] = 7.0 + (self.degrees[u] as f32).sqrt().min(9.0) * 1.45;
            self.radii[v] = 7.0 + (self.degrees[v] as f32).sqrt().min(9.0) * 1.45;
            if !self.neighbors[u].contains(&v) {
                self.neighbors[u].push(v);
            }
            if !self.neighbors[v].contains(&u) {
                self.neighbors[v].push(u);
            }
            added_edges += 1;
        }

        if added_nodes > 0 || added_edges > 0 {
            self.uncovered_count = self.nodes.len().saturating_sub(self.base_node_count);
            self.rebuild_nodes_by_degree();
            self.bump_geometry();
        }
    }

    fn merge_path_into_graph(&mut self, extra_nodes: Vec<GraphNode>, path_edges: &[GraphEdge]) {
        let prev_selected_id = self.selected_node_id().map(str::to_string);
        self.clear_uncovered();

        let anchor = extra_nodes
            .iter()
            .find_map(|n| self.node_index.get(&n.id).and_then(|&i| self.layout.positions.get(i).copied()))
            .unwrap_or(self.camera.center);

        let mut added_any = false;
        let mut added_count = 0usize;
        for node in extra_nodes {
            if !self.node_index.contains_key(&node.id) {
                let idx = self.nodes.len();
                let angle = (added_count as f32) * 1.1;
                let radius = 96.0 + (added_count as f32) * 24.0;
                added_count += 1;
                self.node_index.insert(node.id.clone(), idx);
                self.nodes.push(node);
                self.degrees.push(0);
                self.radii.push(7.0);
                self.neighbors.push(Vec::new());
                self.layout
                    .positions
                    .push(anchor + Vec2::new(angle.cos() * radius, angle.sin() * radius));
                self.layout.velocities.push(Vec2::ZERO);
                self.layout.pinned.push(false);
                added_any = true;
            }
        }
        for edge in path_edges {
            if let (Some(&u), Some(&v)) = (
                self.node_index.get(&edge.source),
                self.node_index.get(&edge.target),
            ) {
                if u != v
                    && !self
                        .edges
                        .iter()
                        .any(|e| e.src == u && e.dst == v && e.kind == edge.kind)
                {
                    self.edges.push(GraphEdgeIndexed {
                        src: u,
                        dst: v,
                        kind: edge.kind,
                    });
                    self.edge_pairs.push((u, v));
                    self.degrees[u] += 1;
                    self.degrees[v] += 1;
                    if !self.neighbors[u].contains(&v) {
                        self.neighbors[u].push(v);
                    }
                    if !self.neighbors[v].contains(&u) {
                        self.neighbors[v].push(u);
                    }
                    added_any = true;
                }
            }
        }
        if added_any {
            self.base_node_count = self.nodes.len();
            self.base_edge_count = self.edges.len();
            self.radii = self
                .degrees
                .iter()
                .map(|&d| 7.0 + (d as f32).sqrt().min(9.0) * 1.45)
                .collect();
            self.base_degrees = self.degrees.clone();
            self.rebuild_nodes_by_degree();
            self.base_hottest_order = self.nodes_by_degree.clone();
            self.layout.reheat();
            self.bump_geometry();
        }
        if let Some(sel_id) = prev_selected_id {
            self.selected_node = self.node_index.get(&sel_id).copied();
        }
    }

    fn clear_path(&mut self) {
        self.active_path_nodes.clear();
        self.active_path_edges.clear();
        self.active_path_summary = None;
        self.bump_geometry();
    }

    pub fn reset_all(&mut self) {
        self.filters = FilterState::default();
        self.desired_node_limit = DEFAULT_NODE_LIMIT;
        self.expand_slider = 0.0;
        self.filters_open = true;
        self.search_query.clear();
        self.last_searched_query.clear();
        self.history.clear();
        self.selected_node = None;
        self.hovered_node = None;
        self.dragging_node = None;
        self.node_details = None;
        self.details_loading_for = None;
        self.picking_path_from = None;
        self.status_error = None;
        self.clear_uncovered();
        self.clear_path();

        if self.selected_repo.is_none() {
            self.selected_repo = self.repos.first().map(|r| r.repo_name.clone());
        }
        if let Some(repo) = self.selected_repo.clone() {
            let max_avail = self.max_available_nodes();
            if self.category_counts.is_some() {
                self.filters.node_limit = DEFAULT_NODE_LIMIT.min(max_avail);
            }
            self.bridge.request(DataRequest::LoadRepoCounts { repo });
            self.request_filtered_graph(false);
        }
    }

    fn switch_repo(&mut self, repo: String) {
        self.selected_repo = Some(repo.clone());
        self.category_counts = None;
        self.history.clear();
        self.search_query.clear();
        self.last_searched_query.clear();
        self.selected_node = None;
        self.node_details = None;
        self.clear_uncovered();
        self.desired_node_limit = DEFAULT_NODE_LIMIT;
        self.expand_slider = 0.0;
        self.filters.node_limit = DEFAULT_NODE_LIMIT;
        self.clear_path();
        self.bridge.request(DataRequest::LoadRepoCounts { repo });
        self.request_filtered_graph(false);
    }

    fn request_filtered_graph(&mut self, push_history: bool) {
        let Some(repo) = self.selected_repo.clone() else {
            return;
        };
        if push_history {
            if let Some(prev) = self.current_view.take() {
                self.history.push(prev);
            }
        }
        let query = self.search_query.trim().to_string();
        let node_kind_groups = self.filters.selected_node_kind_groups();
        let edge_kinds = self.filters.selected_edge_kinds();
        let max_nodes = self.filters.node_limit;
        self.last_loaded_limit = max_nodes;
        let seq = self.next_seq();
        self.current_view = Some(ViewRequest::Filtered {
            repo: repo.clone(),
            filters: self.filters.clone(),
            query: query.clone(),
        });
        self.loading = true;
        self.bridge.request(DataRequest::LoadFiltered {
            repo,
            node_kind_groups,
            edge_kinds,
            query,
            max_nodes,
            seq,
        });
    }

    fn drill_into_node(&mut self, node_id: String, mode: DrillMode, push_history: bool) {
        if push_history {
            if let Some(prev) = self.current_view.take() {
                self.history.push(prev);
            }
        }
        let depth = self.filters.depth;
        let seq = self.next_seq();
        self.current_view = Some(ViewRequest::Neighborhood {
            node_id: node_id.clone(),
            mode,
            depth,
        });
        self.loading = true;
        self.bridge.request(DataRequest::LoadNeighborhood {
            node_id,
            mode,
            depth,
            seq,
        });
    }

    fn navigate_back(&mut self) {
        let Some(prev) = self.history.pop() else {
            return;
        };
        let seq = self.next_seq();
        self.current_view = Some(prev.clone());
        self.loading = true;
        match prev {
            ViewRequest::Filtered {
                repo,
                filters,
                query,
            } => {
                self.selected_repo = Some(repo.clone());
                self.last_loaded_limit = filters.node_limit;
                self.desired_node_limit = filters.node_limit;
                self.filters = filters;
                self.search_query = query.clone();
                self.last_searched_query = query.clone();
                let node_kind_groups = self.filters.selected_node_kind_groups();
                let edge_kinds = self.filters.selected_edge_kinds();
                let max_nodes = self.filters.node_limit;
                self.bridge.request(DataRequest::LoadFiltered {
                    repo,
                    node_kind_groups,
                    edge_kinds,
                    query,
                    max_nodes,
                    seq,
                });
            }
            ViewRequest::Neighborhood {
                node_id,
                mode,
                depth,
            } => {
                self.filters.depth = depth;
                self.bridge.request(DataRequest::LoadNeighborhood {
                    node_id,
                    mode,
                    depth,
                    seq,
                });
            }
        }
    }

    fn select_node_index(&mut self, idx: usize) {
        if self.selected_node == Some(idx) {
            return;
        }

        let target_idx = if idx >= self.base_node_count {
            let promoted_node = self.nodes[idx].clone();
            let promoted_pos = self.layout.positions[idx];
            self.clear_uncovered();
            if let Some(&existing) = self.node_index.get(&promoted_node.id) {
                existing
            } else {
                let new_idx = self.nodes.len();
                self.node_index.insert(promoted_node.id.clone(), new_idx);
                self.nodes.push(promoted_node);
                self.degrees.push(0);
                self.radii.push(8.0);
                self.neighbors.push(Vec::new());
                self.layout.positions.push(promoted_pos);
                self.layout.velocities.push(Vec2::ZERO);
                self.layout.pinned.push(true);
                self.base_node_count = self.nodes.len();
                self.rebuild_nodes_by_degree();
                new_idx
            }
        } else {
            self.clear_uncovered();
            idx
        };

        self.selected_node = Some(target_idx);
        self.bump_geometry();

        if let Some(node) = self.nodes.get(target_idx) {
            let id = node.id.clone();
            if self.node_details.as_ref().map(|d| d.node_id.as_str()) != Some(id.as_str()) {
                self.node_details = None;
                self.details_loading_for = Some(id.clone());
                self.bridge
                    .request(DataRequest::LoadNodeDetails { node_id: id.clone() });
            }

            if !self.is_in_neighborhood() {
                let edge_kinds = self.filters.selected_edge_kinds();
                if !edge_kinds.is_empty() {
                    self.selection_seq += 1;
                    let node_kinds = self.filters.selected_node_kinds_flat();
                    self.bridge.request(DataRequest::LoadNodeConnections {
                        node_id: id,
                        node_kinds,
                        edge_kinds,
                        depth: self.filters.depth,
                        seq: self.selection_seq,
                    });
                }
            }
        }
    }

    fn is_in_neighborhood(&self) -> bool {
        matches!(self.current_view, Some(ViewRequest::Neighborhood { .. }))
    }

    fn compute_visibility(&self) -> (Vec<bool>, Vec<bool>) {
        let trimmed_query = self.search_query.trim();
        let search_active = !trimmed_query.is_empty();

        let mut node_matches = vec![false; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            let is_uncovered = i >= self.base_node_count;
            let pinned_visible = self.selected_node == Some(i)
                || self.active_path_nodes.contains(&node.id)
                || is_uncovered;
            if pinned_visible {
                node_matches[i] = true;
            } else if self.filters.allows_node(node.kind) {
                node_matches[i] =
                    !search_active || fuzzy_match_node(trimmed_query, node).is_some();
            }
        }

        let mut edge_visible = vec![false; self.edges.len()];
        let mut connected_visible = vec![false; self.nodes.len()];

        for (ei, edge) in self.edges.iter().enumerate() {
            let in_path = self.active_path_edges.contains(&(edge.src, edge.dst));
            let is_uncovered_edge = ei >= self.base_edge_count;
            let allow = in_path
                || is_uncovered_edge
                || (self.filters.allows_edge(edge.kind)
                    && node_matches[edge.src]
                    && node_matches[edge.dst]);
            if allow {
                edge_visible[ei] = true;
                connected_visible[edge.src] = true;
                connected_visible[edge.dst] = true;
            }
        }

        let enforce_connected =
            self.filters.hide_unconnected && self.filters.has_any_edge_filter() && !search_active;

        let mut node_visible = vec![false; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            let is_uncovered = i >= self.base_node_count;
            let pinned_visible = self.selected_node == Some(i)
                || self.active_path_nodes.contains(&node.id)
                || is_uncovered;
            if pinned_visible {
                node_visible[i] = true;
            } else if node_matches[i] {
                node_visible[i] = !enforce_connected || connected_visible[i];
            }
        }

        (node_visible, edge_visible)
    }

    fn fit_visible(&mut self, visible: &[bool], rect: Rect) {
        let pts: Vec<Vec2> = self
            .layout
            .positions
            .iter()
            .enumerate()
            .filter(|(i, _)| visible.get(*i).copied().unwrap_or(false))
            .map(|(_, &p)| p)
            .collect();
        if pts.is_empty() {
            self.camera.fit_points(&self.layout.positions, rect);
        } else {
            self.camera.fit_points(&pts, rect);
        }
    }

    fn apply_dark_theme_once(&mut self, ctx: &egui::Context) {
        if self.theme_applied {
            return;
        }
        self.theme_applied = true;
        let mut v = egui::Visuals::dark();
        v.panel_fill = Color32::from_rgb(17, 24, 39);
        v.window_fill = Color32::from_rgb(17, 24, 39);
        v.extreme_bg_color = Color32::from_rgb(15, 23, 42);
        v.faint_bg_color = Color32::from_rgb(30, 41, 59);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(30, 41, 59));
        v.selection.bg_fill = Color32::from_rgb(14, 116, 144);
        v.window_corner_radius = CornerRadius::same(8);
        ctx.set_visuals(v);
    }

    pub fn render_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.apply_dark_theme_once(&ctx);
        self.poll_background(&ctx);

        if !self.is_interacting
            && self
                .layout
                .step_with_expand(&self.edge_pairs, self.expand_slider)
        {
            self.bump_geometry();
            ctx.request_repaint();
        }
        self.is_interacting = false;

        let (mut node_visible, mut edge_visible) = self.compute_visibility();

        self.render_top_bar(ui, &node_visible);
        if self.render_left_filters(ui, &node_visible) {
            let (nv, ev) = self.compute_visibility();
            node_visible = nv;
            edge_visible = ev;
        }
        if self.selected_node.is_some() {
            self.render_right_inspector(ui);
        }
        self.render_canvas(ui, &node_visible, &edge_visible);
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, node_visible: &[bool]) {
        let bar_frame =
            Frame::side_top_panel(ui.style()).inner_margin(Margin::symmetric(12, 8));

        egui::Panel::top("graph_top_bar")
            .frame(bar_frame)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    if ui
                        .button("Reset All")
                        .on_hover_text("Reset filters, slider, search, and view to defaults")
                        .clicked()
                    {
                        self.reset_all();
                    }

                    ui.separator();

                    let current_label = self
                        .selected_repo
                        .as_deref()
                        .unwrap_or("No repositories")
                        .to_string();
                    let mut next_repo: Option<String> = None;
                    egui::ComboBox::from_id_salt("repo_selector")
                        .selected_text(RichText::new(&current_label).strong())
                        .width(190.0)
                        .show_ui(ui, |ui| {
                            for repo in &self.repos {
                                let label = format!("{} ({} files)", repo.repo_name, repo.files);
                                if ui
                                    .selectable_label(
                                        self.selected_repo.as_deref()
                                            == Some(repo.repo_name.as_str()),
                                        label,
                                    )
                                    .clicked()
                                {
                                    next_repo = Some(repo.repo_name.clone());
                                }
                            }
                        });
                    if let Some(r) = next_repo {
                        self.switch_repo(r);
                    }

                    let search_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Fuzzy search visible filters...")
                            .desired_width(210.0),
                    );
                    if !self.search_query.is_empty()
                        && ui
                            .small_button("x")
                            .on_hover_text("Clear search")
                            .clicked()
                    {
                        self.search_query.clear();
                    }
                    if search_resp.has_focus() {
                        if ui.input(|i| i.key_pressed(egui::Key::Escape))
                            && !self.search_query.is_empty()
                        {
                            self.search_query.clear();
                        } else if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.fit_visible(node_visible, self.last_canvas_rect);
                        }
                    }

                    let trimmed = self.search_query.trim().to_string();
                    if trimmed != self.last_searched_query {
                        self.last_searched_query = trimmed;
                        self.bump_geometry();
                        self.request_filtered_graph(false);
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Fit View").clicked() {
                            self.fit_visible(node_visible, self.last_canvas_rect);
                            self.auto_fit_layout = self.layout.running;
                        }
                        let can_back = !self.history.is_empty();
                        if ui
                            .add_enabled(can_back, egui::Button::new("Back"))
                            .clicked()
                        {
                            self.navigate_back();
                        }
                        ui.separator();
                        let prev_expand = self.expand_slider;
                        let mut expand_dragged = false;
                        ui.scope(|ui| {
                            ui.spacing_mut().slider_width = 110.0;
                            let slider = ui
                                .add(
                                    egui::Slider::new(&mut self.expand_slider, -1.0..=1.0)
                                        .show_value(false)
                                        .clamping(egui::SliderClamping::Always),
                                )
                                .on_hover_text(
                                    "Slide right to push nodes apart, left to pull them closer (double-click to center)",
                                );
                            expand_dragged = slider.dragged();
                            if slider.double_clicked() {
                                self.expand_slider = 0.0;
                            }
                        });
                        let expand_lbl = ui
                            .add(
                                egui::Label::new(RichText::new("Expand").weak().size(11.5))
                                    .sense(Sense::click()),
                            )
                            .on_hover_text("Click to reset Expand to center");
                        if expand_lbl.clicked() {
                            self.expand_slider = 0.0;
                        }
                        if (self.expand_slider - prev_expand).abs() > f32::EPSILON {
                            self.apply_expand_change();
                        } else if expand_dragged && !self.layout.running {
                            self.layout.reheat_gentle();
                        }
                    });
                });
            });
    }

    fn render_left_filters(&mut self, ui: &mut egui::Ui, node_visible: &[bool]) -> bool {
        if !self.filters_open {
            egui::Panel::left("graph_filters_collapsed")
                .exact_size(34.0)
                .frame(Frame::side_top_panel(ui.style()).inner_margin(Margin::same(4)))
                .show(ui, |ui| {
                    if ui.button(">").on_hover_text("Show Filters").clicked() {
                        self.filters_open = true;
                    }
                });
            return false;
        }

        let prev = self.filters.clone();
        let prev_max_avail = self.max_available_nodes();
        let counts = self.category_counts.clone();

        let files_label = format_count_label("Files", counts.as_ref().map(|c| c.files));
        let classes_label = format_count_label("Classes", counts.as_ref().map(|c| c.classes));
        let functions_label = format_count_label("Functions", counts.as_ref().map(|c| c.functions));
        let components_label =
            format_count_label("Components", counts.as_ref().map(|c| c.components));

        let calls_label = format_count_label("Calls", counts.as_ref().map(|c| c.calls));
        let imports_label = format_count_label("Imports", counts.as_ref().map(|c| c.imports));
        let extends_label = format_count_label("Extends", counts.as_ref().map(|c| c.extends));

        let hottest: Vec<(usize, String, String, Color32, usize)> = self
            .base_hottest_order
            .iter()
            .copied()
            .filter(|&idx| {
                idx < self.base_node_count
                    && node_visible.get(idx).copied().unwrap_or(false)
            })
            .take(25)
            .map(|idx| {
                let n = &self.nodes[idx];
                let deg = self.base_degrees.get(idx).copied().unwrap_or(0);
                (
                    idx,
                    node_label_text(n).to_string(),
                    format!("{} ({})", n.qualified_name, n.file_path),
                    NodeCategory::from_kind(n.kind).color(),
                    deg,
                )
            })
            .collect();

        let expanded_connections: Vec<(usize, String, String, Color32, &'static str)> =
            if let Some(exp_idx) = self.expanded_hot_node {
                if self.selected_node == Some(exp_idx) {
                    let mut edge_kind_by_nbr: HashMap<usize, EdgeKind> = HashMap::new();
                    for e in &self.edges {
                        if e.src == exp_idx {
                            edge_kind_by_nbr.entry(e.dst).or_insert(e.kind);
                        } else if e.dst == exp_idx {
                            edge_kind_by_nbr.entry(e.src).or_insert(e.kind);
                        }
                    }
                    let mut list: Vec<(usize, String, String, Color32, &'static str)> = self
                        .neighbors
                        .get(exp_idx)
                        .map(|adj| {
                            adj.iter()
                                .copied()
                                .filter(|&nidx| nidx < self.nodes.len())
                                .map(|nidx| {
                                    let n = &self.nodes[nidx];
                                    let tag = edge_kind_by_nbr
                                        .get(&nidx)
                                        .map(|k| short_edge_tag(*k))
                                        .unwrap_or("link");
                                    (
                                        nidx,
                                        node_label_text(n).to_string(),
                                        format!("{} ({})", n.qualified_name, n.file_path),
                                        NodeCategory::from_kind(n.kind).color(),
                                        tag,
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    list.sort_by(|a, b| a.1.cmp(&b.1));
                    list
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };

        let mut slider_dragging = false;
        let mut clicked_hot_idx: Option<usize> = None;
        let mut clicked_conn_idx: Option<usize> = None;

        egui::Panel::left("graph_filters")
            .exact_size(236.0)
            .frame(Frame::side_top_panel(ui.style()).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("FILTERS").strong().size(12.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("<").on_hover_text("Hide Filters").clicked() {
                            self.filters_open = false;
                        }
                    });
                });
                ui.add_space(10.0);

                ui.label(RichText::new("Show Nodes").weak().size(11.5));
                ui.add_space(4.0);
                color_checkbox(
                    ui,
                    &mut self.filters.show_files,
                    &files_label,
                    NodeCategory::Files.color(),
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_classes,
                    &classes_label,
                    NodeCategory::Classes.color(),
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_functions,
                    &functions_label,
                    NodeCategory::Functions.color(),
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_components,
                    &components_label,
                    NodeCategory::Components.color(),
                );

                ui.add_space(10.0);
                let slider_max = self.max_available_nodes();
                if self.filters.node_limit > slider_max {
                    self.filters.node_limit = slider_max;
                }

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Max Nodes").weak().size(11.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} / {}", self.filters.node_limit, slider_max))
                                .strong()
                                .size(11.5),
                        );
                    });
                });
                ui.add_space(2.0);
                let slider_resp = ui.add_enabled(
                    slider_max > 0,
                    egui::Slider::new(&mut self.filters.node_limit, 0..=slider_max)
                        .show_value(false)
                        .clamping(egui::SliderClamping::Always),
                );
                if slider_resp.changed() {
                    self.desired_node_limit = self.filters.node_limit;
                }
                slider_dragging = slider_resp.dragged();

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if ui.small_button("0").clicked() {
                        self.desired_node_limit = 0;
                        self.filters.node_limit = 0;
                    }
                    for preset in [200usize, 500, 2000] {
                        let target = preset.min(slider_max);
                        if ui
                            .add_enabled(
                                slider_max > 0,
                                egui::Button::new(format!("{preset}")).small(),
                            )
                            .clicked()
                        {
                            self.desired_node_limit = preset;
                            self.filters.node_limit = target;
                        }
                    }
                    if ui
                        .add_enabled(slider_max > 0, egui::Button::new("All").small())
                        .clicked()
                    {
                        self.desired_node_limit = usize::MAX;
                        self.filters.node_limit = slider_max;
                    }
                });

                ui.add_space(10.0);
                ui.label(RichText::new("Show Edges").weak().size(11.5));
                ui.add_space(4.0);
                color_checkbox(
                    ui,
                    &mut self.filters.show_calls,
                    &calls_label,
                    EdgeCategory::Calls.swatch_color(),
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_imports,
                    &imports_label,
                    EdgeCategory::Imports.swatch_color(),
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_extends,
                    &extends_label,
                    EdgeCategory::Extends.swatch_color(),
                );

                ui.add_space(10.0);
                ui.checkbox(&mut self.filters.hide_unconnected, "Hide unconnected");

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(RichText::new("HOTTEST NODES").strong().size(11.5));
                ui.add_space(4.0);

                if hottest.is_empty() {
                    ui.label(RichText::new("No visible nodes").weak().size(11.0));
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("hottest_nodes_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (idx, name, tooltip, color, deg) in &hottest {
                                let is_sel = self.selected_node == Some(*idx);
                                let is_expanded =
                                    is_sel && self.expanded_hot_node == Some(*idx);
                                ui.horizontal(|ui| {
                                    let arrow = if is_expanded { "v" } else { ">" };
                                    ui.label(RichText::new(arrow).weak().size(10.0));
                                    let (dot_rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                    ui.painter()
                                        .circle_filled(dot_rect.center(), 3.5, *color);

                                    let short_name = truncate_chars(name, 18);
                                    let resp = ui
                                        .selectable_label(
                                            is_sel,
                                            RichText::new(short_name).size(11.5),
                                        )
                                        .on_hover_text(tooltip);
                                    if resp.clicked() {
                                        clicked_hot_idx = Some(*idx);
                                    }

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!("{deg}")).weak().size(10.5),
                                        );
                                    });
                                });

                                if is_expanded {
                                    ui.indent(Id::unique(("hot_acc", *idx)), |ui| {
                                        if expanded_connections.is_empty() {
                                            ui.label(
                                                RichText::new("No connections").weak().size(10.5),
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Connections ({})",
                                                    expanded_connections.len()
                                                ))
                                                .weak()
                                                .size(10.5),
                                            );
                                            for (cidx, cname, ctip, ccolor, ctag) in
                                                expanded_connections.iter().take(40)
                                            {
                                                ui.horizontal(|ui| {
                                                    let (dr, _) = ui.allocate_exact_size(
                                                        Vec2::splat(7.0),
                                                        Sense::hover(),
                                                    );
                                                    ui.painter()
                                                        .circle_filled(dr.center(), 3.0, *ccolor);
                                                    let resp = ui
                                                        .selectable_label(
                                                            false,
                                                            RichText::new(truncate_chars(
                                                                cname, 15,
                                                            ))
                                                            .size(11.0),
                                                        )
                                                        .on_hover_text(ctip);
                                                    if resp.clicked() {
                                                        clicked_conn_idx = Some(*cidx);
                                                    }
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(*ctag)
                                                                    .weak()
                                                                    .size(9.5),
                                                            );
                                                        },
                                                    );
                                                });
                                            }
                                            if expanded_connections.len() > 40 {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "... +{} more",
                                                        expanded_connections.len() - 40
                                                    ))
                                                    .weak()
                                                    .size(10.0),
                                                );
                                            }
                                        }
                                    });
                                }
                            }
                        });
                }
            });

        if let Some(idx) = clicked_hot_idx {
            if self.selected_node == Some(idx) && self.expanded_hot_node == Some(idx) {
                self.expanded_hot_node = None;
            } else {
                self.expanded_hot_node = Some(idx);
                self.select_node_index(idx);
                if let Some(&pos) = self.layout.positions.get(idx) {
                    self.camera.center = pos;
                    self.camera.zoom = self.camera.zoom.max(0.35);
                    self.auto_fit_layout = false;
                }
            }
        } else if let Some(cidx) = clicked_conn_idx {
            self.select_node_index(cidx);
            self.expanded_hot_node = self.selected_node;
            if let Some(sel) = self.selected_node {
                if let Some(&pos) = self.layout.positions.get(sel) {
                    self.camera.center = pos;
                    self.camera.zoom = self.camera.zoom.max(0.45);
                    self.auto_fit_layout = false;
                }
            }
        }

        if !prev.show_files && self.filters.show_files && !self.filters.show_imports {
            self.filters.show_imports = true;
        }
        if !prev.show_classes
            && self.filters.show_classes
            && !self.filters.show_extends
            && !self.filters.show_calls
        {
            self.filters.show_extends = true;
        }
        if !prev.show_functions && self.filters.show_functions && !self.filters.show_calls {
            self.filters.show_calls = true;
        }
        if !prev.show_components && self.filters.show_components && !self.filters.show_calls {
            self.filters.show_calls = true;
        }

        let new_max_avail = self.max_available_nodes();
        if new_max_avail != prev_max_avail {
            self.filters.node_limit = self.desired_node_limit.min(new_max_avail);
        } else if self.filters.node_limit > new_max_avail {
            self.filters.node_limit = new_max_avail;
        }

        let checkboxes_changed = prev.show_files != self.filters.show_files
            || prev.show_classes != self.filters.show_classes
            || prev.show_functions != self.filters.show_functions
            || prev.show_components != self.filters.show_components
            || prev.show_calls != self.filters.show_calls
            || prev.show_imports != self.filters.show_imports
            || prev.show_extends != self.filters.show_extends;

        let hide_changed = prev.hide_unconnected != self.filters.hide_unconnected;
        if hide_changed {
            if let Some(ViewRequest::Filtered { filters, .. }) = self.current_view.as_mut() {
                filters.hide_unconnected = self.filters.hide_unconnected;
            }
            self.needs_fit = true;
            self.auto_fit_layout = self.layout.running;
            self.bump_geometry();
        }

        let limit_committed =
            !slider_dragging && self.filters.node_limit != self.last_loaded_limit;

        if (checkboxes_changed || limit_committed) && !self.is_in_neighborhood() {
            self.request_filtered_graph(false);
        }

        hide_changed
    }

    fn render_right_inspector(&mut self, ui: &mut egui::Ui) {
        let Some(idx) = self.selected_node else {
            return;
        };
        let Some(node) = self.nodes.get(idx).cloned() else {
            self.selected_node = None;
            return;
        };

        let mut close_inspector = false;
        let mut action_drill: Option<DrillMode> = None;
        let mut start_path_pick = false;
        let mut cancel_path_pick = false;
        let mut jump_to_node_id: Option<String> = None;
        let mut new_depth: Option<usize> = None;

        let details_snapshot = self
            .node_details
            .as_ref()
            .filter(|d| d.node_id == node.id)
            .cloned();

        egui::Panel::right("graph_inspector")
            .default_size(350.0)
            .size_range(270.0..=520.0)
            .frame(Frame::side_top_panel(ui.style()).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&node.qualified_name)
                            .strong()
                            .size(14.5),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("X").on_hover_text("Close panel").clicked() {
                            close_inspector = true;
                        }
                        let copied_info = self
                            .copied_info_at
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                        let copy_info_label = if copied_info { "Copied!" } else { "Copy Info" };
                        if ui
                            .small_button(copy_info_label)
                            .on_hover_text("Copy all node details to clipboard")
                            .clicked()
                        {
                            let full_text = format_inspector_clipboard_text(
                                &node,
                                details_snapshot.as_ref(),
                                self.uncovered_count,
                            );
                            ui.ctx().copy_text(full_text);
                            self.copied_info_at = Some(Instant::now());
                        }
                    });
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let badge_color = NodeCategory::from_kind(node.kind).color();
                    ui.colored_label(badge_color, format!("[{}]", node.kind.as_str()));
                    if !node.language.is_empty() && node.language != "unknown" {
                        ui.label(RichText::new(format!("[{}]", node.language)).weak().size(11.5));
                    }
                    if let Some(ref vis) = node.visibility {
                        if !vis.is_empty() {
                            ui.label(RichText::new(vis).weak().size(11.5));
                        }
                    }
                    if node.is_exported {
                        ui.label(RichText::new("exported").weak().size(11.0));
                    }
                    if node.is_async {
                        ui.label(RichText::new("async").weak().size(11.0));
                    }
                    if node.is_static {
                        ui.label(RichText::new("static").weak().size(11.0));
                    }
                    if node.is_abstract {
                        ui.label(RichText::new("abstract").weak().size(11.0));
                    }
                });

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Callers").clicked() {
                        action_drill = Some(DrillMode::Callers);
                    }
                    if ui.button("Callees").clicked() {
                        action_drill = Some(DrillMode::Callees);
                    }
                    if ui.button("Isolate").clicked() {
                        action_drill = Some(DrillMode::Isolate);
                    }
                    if self.picking_path_from.as_deref() == Some(node.id.as_str()) {
                        if ui.button("Cancel Path").clicked() {
                            cancel_path_pick = true;
                        }
                    } else if ui.button("Find Path...").clicked() {
                        start_path_pick = true;
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Spread Depth:").weak().size(11.5));
                    for d in [1usize, 2, 3, 4] {
                        if ui
                            .selectable_label(self.filters.depth == d, format!("{d}"))
                            .clicked()
                            && self.filters.depth != d
                        {
                            new_depth = Some(d);
                        }
                    }
                });

                if self.picking_path_from.is_some() {
                    ui.add_space(6.0);
                    ui.colored_label(
                        Color32::from_rgb(255, 107, 53),
                        "Click any second node on the canvas to highlight the shortest path.",
                    );
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let scroll_height = (ui.available_height() - 36.0).max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("inspector_body_scroll")
                    .max_height(scroll_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // High-level overview card: full path, lines/size, repo, connections.
                        let card_frame = Frame::NONE
                            .fill(Color32::from_rgb(15, 23, 42))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(38, 52, 74)))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8));

                        card_frame.show(ui, |ui| {
                            ui.label(RichText::new("Overview").strong().size(11.5));
                            ui.add_space(4.0);

                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Path:").weak().size(11.5));
                                ui.label(RichText::new(&node.file_path).monospace().size(11.5));
                            });

                            if node.kind == NodeKind::File {
                                if let Some(ref d) = details_snapshot {
                                    let mut parts = Vec::new();
                                    if let Some(sz) = d.file_size_bytes {
                                        parts.push(format!("Size: {}", format_bytes(sz)));
                                    }
                                    if let Some(cnt) = d.file_symbol_count {
                                        parts.push(format!("Symbols: {cnt}"));
                                    }
                                    if !parts.is_empty() {
                                        ui.label(
                                            RichText::new(parts.join(" | ")).weak().size(11.5),
                                        );
                                    }
                                }
                            } else if node.start_line > 0 {
                                let span_lines =
                                    (node.end_line - node.start_line + 1).max(1);
                                let span_text = if node.end_line > node.start_line {
                                    format!(
                                        "Lines: L{}-L{} ({span_lines} lines)",
                                        node.start_line, node.end_line
                                    )
                                } else {
                                    format!("Line: L{}", node.start_line)
                                };
                                ui.label(RichText::new(span_text).weak().size(11.5));
                            }

                            ui.add_space(3.0);
                            if let Some(ref d) = details_snapshot {
                                let extra = if self.uncovered_count > 0 {
                                    format!(" (+{} uncovered)", self.uncovered_count)
                                } else {
                                    String::new()
                                };
                                let summary = if node.kind == NodeKind::File {
                                    format!(
                                        "{} imports | {} importers{extra}",
                                        d.degree.imports, d.degree.importers
                                    )
                                } else {
                                    format!(
                                        "{} callers | {} callees | {} importers{extra}",
                                        d.degree.callers, d.degree.callees, d.degree.importers
                                    )
                                };
                                ui.label(RichText::new(summary).size(11.5));
                            } else if self.details_loading_for.as_deref() == Some(node.id.as_str())
                            {
                                ui.label(RichText::new("Loading details...").weak().size(11.5));
                            }
                        });

                        // Definition / Signature, Parameters, Return Type, Type Params, Decorators.
                        let clean_sig = node.signature.as_deref().map(clean_signature_text);
                        let params = clean_sig
                            .as_deref()
                            .filter(|_| {
                                matches!(
                                    node.kind,
                                    NodeKind::Function | NodeKind::Method | NodeKind::Component
                                )
                            })
                            .map(extract_signature_params)
                            .unwrap_or_default();

                        if clean_sig.is_some()
                            || node.return_type.is_some()
                            || !node.type_parameters.is_empty()
                            || !node.decorators.is_empty()
                        {
                            ui.add_space(10.0);
                            ui.label(RichText::new("Definition").strong().size(12.0));
                            ui.add_space(4.0);

                            if let Some(ref sig) = clean_sig {
                                card_frame.show(ui, |ui| {
                                    ui.label(RichText::new(sig).monospace().size(11.5));
                                });
                            }

                            if !params.is_empty() {
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(format!("Parameters ({})", params.len()))
                                        .weak()
                                        .size(11.5),
                                );
                                for param in &params {
                                    ui.label(
                                        RichText::new(format!("  - {param}"))
                                            .monospace()
                                            .size(11.0),
                                    );
                                }
                            }

                            if let Some(ref ret) = node.return_type {
                                if !ret.is_empty() {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(RichText::new("Returns:").weak().size(11.5));
                                        ui.label(RichText::new(ret).monospace().size(11.5));
                                    });
                                }
                            }

                            if !node.type_parameters.is_empty() {
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Type Params:").weak().size(11.5));
                                    ui.label(
                                        RichText::new(node.type_parameters.join(", "))
                                            .monospace()
                                            .size(11.5),
                                    );
                                });
                            }

                            if !node.decorators.is_empty() {
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Decorators:").weak().size(11.5));
                                    ui.label(
                                        RichText::new(node.decorators.join(", "))
                                            .monospace()
                                            .size(11.5),
                                    );
                                });
                            }
                        }

                        if let Some(ref doc) = node.docstring {
                            let trimmed_doc = doc.trim();
                            if !trimmed_doc.is_empty() {
                                ui.add_space(10.0);
                                ui.label(RichText::new("Documentation").strong().size(12.0));
                                ui.add_space(4.0);
                                card_frame.show(ui, |ui| {
                                    ui.label(RichText::new(trimmed_doc).size(11.5));
                                });
                            }
                        }

                        // Child symbols (Symbols in File / Class Members).
                        if let Some(ref d) = details_snapshot {
                            if !d.children.is_empty() {
                                ui.add_space(10.0);
                                let heading = if node.kind == NodeKind::File {
                                    format!("Symbols in File ({})", d.children.len())
                                } else {
                                    format!("Members ({})", d.children.len())
                                };
                                ui.label(RichText::new(heading).strong().size(12.0));
                                ui.add_space(4.0);
                                card_frame.show(ui, |ui| {
                                    for child in &d.children {
                                        ui.horizontal(|ui| {
                                            let c_color = NodeCategory::from_kind(child.kind).color();
                                            ui.colored_label(
                                                c_color,
                                                RichText::new(format!("[{}]", child.kind.as_str()))
                                                    .size(10.5),
                                            );
                                            let label = if child.start_line > 0 {
                                                format!("{} :{}", child.name, child.start_line)
                                            } else {
                                                child.name.clone()
                                            };
                                            let tip = child
                                                .signature
                                                .as_deref()
                                                .unwrap_or(&child.qualified_name);
                                            if ui
                                                .selectable_label(
                                                    false,
                                                    RichText::new(label).size(11.5),
                                                )
                                                .on_hover_text(tip)
                                                .clicked()
                                            {
                                                jump_to_node_id = Some(child.id.clone());
                                            }
                                        });
                                    }
                                });
                            }

                            if !d.file_imports.is_empty() {
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new(format!(
                                        "File Dependencies ({})",
                                        d.file_imports.len()
                                    ))
                                    .strong()
                                    .size(12.0),
                                );
                                ui.add_space(4.0);
                                card_frame.show(ui, |ui| {
                                    for dep in &d.file_imports {
                                        ui.label(
                                            RichText::new(dep).monospace().weak().size(11.0),
                                        );
                                    }
                                });
                            }
                        }

                        // Qdrant source code snippet.
                        let code_text = details_snapshot.as_ref().and_then(|d| d.code.as_deref());
                        if code_text.is_some()
                            || self.details_loading_for.as_deref() == Some(node.id.as_str())
                            || node.kind != NodeKind::File
                        {
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Source Code").strong().size(12.0));
                                if let Some(code) = code_text {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let copied_code = self
                                            .copied_code_at
                                            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                                        let label = if copied_code { "Copied!" } else { "Copy" };
                                        if ui
                                            .small_button(label)
                                            .on_hover_text("Copy source code to clipboard")
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(code.to_string());
                                            self.copied_code_at = Some(Instant::now());
                                        }
                                    });
                                }
                            });
                            ui.add_space(4.0);
                            if let Some(code) = code_text {
                                egui::ScrollArea::horizontal()
                                    .id_salt("inspector_code_hscroll")
                                    .show(ui, |ui| {
                                        let mut buf = code.to_string();
                                        ui.add(
                                            egui::TextEdit::multiline(&mut buf)
                                                .font(egui::TextStyle::Monospace)
                                                .desired_width(f32::INFINITY)
                                                .desired_rows(10)
                                                .interactive(true),
                                        );
                                    });
                            } else if self.details_loading_for.as_deref() == Some(node.id.as_str())
                            {
                                ui.label(RichText::new("Fetching from Qdrant...").weak());
                            } else {
                                ui.label(
                                    RichText::new("No Qdrant source snippet matched this node.")
                                        .weak()
                                        .size(11.5),
                                );
                            }
                        }
                    });

                ui.add_space(8.0);
                let copied_recent = self
                    .copied_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                let copy_label = if copied_recent {
                    "Copied Node ID!"
                } else {
                    "Copy Node ID"
                };
                if ui.button(copy_label).clicked() {
                    ui.ctx().copy_text(node.id.clone());
                    self.copied_at = Some(Instant::now());
                }
            });

        if close_inspector {
            self.deselect_node();
        }
        if let Some(d) = new_depth {
            self.filters.depth = d;
            if let Some(ViewRequest::Filtered { filters, .. }) = self.current_view.as_mut() {
                filters.depth = d;
            }
            if let Some(ViewRequest::Neighborhood { node_id, mode, .. }) =
                self.current_view.clone()
            {
                self.drill_into_node(node_id, mode, false);
            } else if let Some(sel_id) = self.selected_node_id().map(str::to_string) {
                self.clear_uncovered();
                let edge_kinds = self.filters.selected_edge_kinds();
                if !edge_kinds.is_empty() {
                    self.selection_seq += 1;
                    let node_kinds = self.filters.selected_node_kinds_flat();
                    self.bridge.request(DataRequest::LoadNodeConnections {
                        node_id: sel_id,
                        node_kinds,
                        edge_kinds,
                        depth: d,
                        seq: self.selection_seq,
                    });
                }
            }
        }
        if let Some(mode) = action_drill {
            self.drill_into_node(node.id, mode, true);
        } else if let Some(target_id) = jump_to_node_id {
            if let Some(&target_idx) = self.node_index.get(&target_id) {
                self.select_node_index(target_idx);
                if let Some(&pos) = self.layout.positions.get(target_idx) {
                    self.camera.center = pos;
                    self.camera.zoom = self.camera.zoom.max(0.45);
                    self.auto_fit_layout = false;
                }
            } else {
                self.drill_into_node(target_id, DrillMode::Isolate, true);
            }
        } else if start_path_pick {
            self.picking_path_from = Some(node.id);
        } else if cancel_path_pick {
            self.picking_path_from = None;
        }
    }

    fn render_canvas(
        &mut self,
        ui: &mut egui::Ui,
        node_visible: &[bool],
        edge_visible: &[bool],
    ) {
        let canvas_bg = Color32::from_rgb(11, 17, 32);

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(canvas_bg))
            .show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                self.last_canvas_rect = rect;

                if (self.needs_fit || self.auto_fit_layout)
                    && rect.width() > 10.0
                    && rect.height() > 10.0
                {
                    self.fit_visible(node_visible, rect);
                    self.needs_fit = false;
                    if !self.layout.running {
                        self.auto_fit_layout = false;
                    }
                }

                let response = ui.allocate_rect(rect, Sense::click_and_drag());
                self.handle_canvas_input(ui, rect, &response, node_visible);

                let painter = ui.painter_at(rect);
                self.paint_graph(&painter, rect, node_visible, edge_visible);
                self.render_canvas_hud(ui, rect, node_visible, edge_visible);
            });
    }

    fn handle_canvas_input(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        response: &egui::Response,
        node_visible: &[bool],
    ) {
        let pointer_pos = response.hover_pos();
        if self.dragging_node.is_none() {
            self.hovered_node = pointer_pos.and_then(|pos| {
                hit_test_node(
                    pos,
                    rect,
                    &self.camera,
                    &self.layout.positions,
                    &self.radii,
                    node_visible,
                )
            });
        }

        let middle_drag = response.dragged_by(PointerButton::Middle);
        if middle_drag {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if self.hovered_node.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        } else if response.dragged_by(PointerButton::Primary) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }

        if response.hovered() {
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll_y.abs() > 0.01 {
                self.is_interacting = true;
                self.auto_fit_layout = false;
                if let Some(pos) = pointer_pos {
                    let factor = (scroll_y * 0.0022).exp();
                    self.camera.zoom_at(pos, rect, factor);
                }
            }
        }

        if middle_drag {
            self.is_interacting = true;
            self.auto_fit_layout = false;
            let delta = response.drag_delta();
            self.camera.center -= delta / self.camera.zoom;
        }

        if response.drag_started_by(PointerButton::Primary) {
            if let Some(pos) = pointer_pos {
                if let Some(hit) = hit_test_node(
                    pos,
                    rect,
                    &self.camera,
                    &self.layout.positions,
                    &self.radii,
                    node_visible,
                ) {
                    self.dragging_node = Some(hit);
                    if let Some(p) = self.layout.pinned.get_mut(hit) {
                        *p = true;
                    }
                }
            }
        }

        if response.dragged_by(PointerButton::Primary) {
            self.is_interacting = true;
            self.auto_fit_layout = false;
            let delta = response.drag_delta();
            if let Some(idx) = self.dragging_node {
                if let Some(pos) = self.layout.positions.get_mut(idx) {
                    *pos += delta / self.camera.zoom;
                    self.bump_geometry();
                }
            } else {
                self.camera.center -= delta / self.camera.zoom;
            }
        }

        if response.drag_stopped_by(PointerButton::Primary) {
            self.dragging_node = None;
        }

        if response.double_clicked_by(PointerButton::Primary) {
            if let Some(pos) = response.interact_pointer_pos() {
                if let Some(hit) = hit_test_node(
                    pos,
                    rect,
                    &self.camera,
                    &self.layout.positions,
                    &self.radii,
                    node_visible,
                ) {
                    let id = self.nodes[hit].id.clone();
                    self.drill_into_node(id, DrillMode::Isolate, true);
                }
            }
            return;
        }

        if response.clicked_by(PointerButton::Primary) {
            if let Some(pos) = response.interact_pointer_pos() {
                if let Some(hit) = hit_test_node(
                    pos,
                    rect,
                    &self.camera,
                    &self.layout.positions,
                    &self.radii,
                    node_visible,
                ) {
                    if let Some(from_id) = self.picking_path_from.take() {
                        let to_id = self.nodes[hit].id.clone();
                        if from_id != to_id {
                            self.bridge.request(DataRequest::LoadPath {
                                from_id,
                                to_id,
                                max_depth: 6,
                                seq: self.request_seq,
                            });
                        }
                    } else {
                        self.select_node_index(hit);
                    }
                } else {
                    self.deselect_node();
                }
            }
        }
    }

    fn select_label_candidates(
        &self,
        rect: Rect,
        node_visible: &[bool],
        spotlight: Option<usize>,
        min_node_px: f32,
    ) -> Vec<(usize, Pos2, f32, bool)> {
        let visible_rect = rect.expand(16.0);
        let mut seen: HashSet<usize> = HashSet::new();
        let mut out: Vec<(usize, Pos2, f32, bool)> = Vec::new();

        let mut push_node = |idx: usize, is_priority: bool| {
            if idx >= self.nodes.len() || !node_visible[idx] || !seen.insert(idx) {
                return;
            }
            let pos = self
                .camera
                .world_to_screen(self.layout.positions[idx], rect);
            if !visible_rect.contains(pos) {
                return;
            }
            let radius = (self.radii[idx] * self.camera.zoom).clamp(min_node_px, 24.0);
            out.push((idx, pos, radius, is_priority));
        };

        if let Some(sel) = self.selected_node {
            push_node(sel, true);
        }
        if let Some(hov) = self.hovered_node {
            push_node(hov, true);
        }
        if !self.active_path_nodes.is_empty() {
            for &idx in &self.nodes_by_degree {
                if self.active_path_nodes.contains(&self.nodes[idx].id) {
                    push_node(idx, true);
                }
            }
        }
        if let Some(spot) = spotlight {
            if let Some(adj) = self.neighbors.get(spot) {
                let mut sorted_adj = adj.clone();
                sorted_adj.sort_by(|&a, &b| self.degrees[b].cmp(&self.degrees[a]));
                for nidx in sorted_adj {
                    push_node(nidx, true);
                }
            }
        }
        for &idx in &self.nodes_by_degree {
            push_node(idx, false);
        }

        out
    }

    fn paint_graph(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        node_visible: &[bool],
        edge_visible: &[bool],
    ) {
        let vis_nodes = node_visible.iter().filter(|&&v| v).count();
        let vis_edges = self
            .edges
            .iter()
            .enumerate()
            .filter(|(ei, e)| edge_visible[*ei] && node_visible[e.src] && node_visible[e.dst])
            .count();

        let spotlight = self.hovered_node.or(self.selected_node);
        let has_path = !self.active_path_nodes.is_empty();
        let spotlight_hops = if self.hovered_node.is_some() && self.hovered_node != self.selected_node
        {
            1usize
        } else {
            self.filters.depth.clamp(1, 4)
        };

        let spotlight_neighbors: Option<HashSet<usize>> = spotlight.map(|root_idx| {
            let mut set = HashSet::new();
            set.insert(root_idx);
            let mut frontier = vec![root_idx];
            for _ in 0..spotlight_hops {
                let mut next = Vec::new();
                for u in frontier {
                    if let Some(adj) = self.neighbors.get(u) {
                        for &v in adj {
                            if node_visible.get(v).copied().unwrap_or(false) && set.insert(v) {
                                next.push(v);
                            }
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                frontier = next;
            }
            set
        });

        let min_node_px = min_node_radius_px(vis_nodes);
        let edge_half_width_px = if vis_edges > 25_000 {
            0.58
        } else if vis_edges > 3_000 {
            0.72
        } else {
            0.85
        };

        if self.use_gpu_renderer {
            let mut vis_hash: u64 = 0xcbf29ce484222325;
            for (i, &v) in node_visible.iter().enumerate() {
                if v {
                    vis_hash ^= i as u64;
                    vis_hash = vis_hash.wrapping_mul(0x100000001b3);
                }
            }
            for (i, &v) in edge_visible.iter().enumerate() {
                if v {
                    vis_hash ^= (i as u64) | (1u64 << 63);
                    vis_hash = vis_hash.wrapping_mul(0x100000001b3);
                }
            }
            let sig = GpuBuildSig {
                geometry_rev: self.geometry_rev,
                hovered: self.hovered_node,
                selected: self.selected_node,
                depth: spotlight_hops,
                path_nodes: self.active_path_nodes.len(),
                vis_nodes,
                vis_edges,
                vis_hash,
            };

            if self.gpu_last_sig != Some(sig) {
                self.gpu_version = self.gpu_version.wrapping_add(1).max(1);
                let mut gpu_edges = Vec::with_capacity(vis_edges);
                for (ei, edge) in self.edges.iter().enumerate() {
                    if !edge_visible[ei] || !node_visible[edge.src] || !node_visible[edge.dst] {
                        continue;
                    }
                    let is_path_edge = self.active_path_edges.contains(&(edge.src, edge.dst));
                    let is_spotlight_edge = if spotlight_hops <= 1 {
                        spotlight.is_some_and(|s| s == edge.src || s == edge.dst)
                    } else {
                        spotlight_neighbors
                            .as_ref()
                            .is_some_and(|set| set.contains(&edge.src) && set.contains(&edge.dst))
                    };
                    let color = if is_path_edge {
                        Color32::from_rgb(255, 107, 53)
                    } else if has_path {
                        dim_edge_color(vis_edges)
                    } else if spotlight.is_some() {
                        if is_spotlight_edge {
                            bright_edge_color(edge.kind)
                        } else {
                            dim_edge_color(vis_edges)
                        }
                    } else {
                        normal_edge_color(edge.kind, vis_edges)
                    };
                    gpu_edges.push((
                        self.layout.positions[edge.src],
                        self.layout.positions[edge.dst],
                        color,
                    ));
                }

                let mut gpu_nodes = Vec::with_capacity(vis_nodes);
                for (i, node) in self.nodes.iter().enumerate() {
                    if !node_visible[i] {
                        continue;
                    }
                    let base_color = NodeCategory::from_kind(node.kind).color();
                    let is_selected = self.selected_node == Some(i);
                    let is_hovered = self.hovered_node == Some(i);
                    let is_path_node = self.active_path_nodes.contains(&node.id);
                    let is_lit = if has_path {
                        is_path_node || is_hovered || is_selected
                    } else if let Some(ref set) = spotlight_neighbors {
                        set.contains(&i)
                    } else {
                        true
                    };
                    let fill = if is_lit {
                        base_color
                    } else {
                        Color32::from_rgba_unmultiplied(
                            base_color.r(),
                            base_color.g(),
                            base_color.b(),
                            135,
                        )
                    };
                    gpu_nodes.push((self.layout.positions[i], self.radii[i], fill));
                }

                let payload = Arc::new(GraphGpuPayload::build(
                    self.gpu_version,
                    &gpu_edges,
                    &gpu_nodes,
                ));
                self.gpu_payload = Some(payload);
                self.gpu_last_sig = Some(sig);
            }

            painter.add(make_paint_callback(
                rect,
                self.camera.center,
                self.camera.zoom,
                min_node_px,
                24.0,
                edge_half_width_px,
                self.gpu_payload.clone(),
            ));

            self.paint_overlays(
                painter,
                rect,
                node_visible,
                edge_visible,
                vis_nodes,
                vis_edges,
                min_node_px,
                spotlight,
                has_path,
                &spotlight_neighbors,
                true,
            );
        } else {
            self.paint_overlays(
                painter,
                rect,
                node_visible,
                edge_visible,
                vis_nodes,
                vis_edges,
                min_node_px,
                spotlight,
                has_path,
                &spotlight_neighbors,
                false,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_overlays(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        node_visible: &[bool],
        edge_visible: &[bool],
        vis_nodes: usize,
        vis_edges: usize,
        min_node_px: f32,
        spotlight: Option<usize>,
        has_path: bool,
        spotlight_neighbors: &Option<HashSet<usize>>,
        gpu_already_drew_base: bool,
    ) {
        let pad = 40.0;
        let visible_rect = rect.expand(pad);
        let draw_general_arrows = vis_edges <= 600 && (self.camera.zoom >= 0.50 || vis_nodes <= 40);

        if !gpu_already_drew_base || has_path || spotlight.is_some() || draw_general_arrows {
            for (ei, edge) in self.edges.iter().enumerate() {
                if !edge_visible[ei] || !node_visible[edge.src] || !node_visible[edge.dst] {
                    continue;
                }
                let is_path_edge = self.active_path_edges.contains(&(edge.src, edge.dst));
                let is_spotlight_edge = if self.filters.depth <= 1
                    || (self.hovered_node.is_some() && self.hovered_node != self.selected_node)
                {
                    spotlight.is_some_and(|s| s == edge.src || s == edge.dst)
                } else {
                    spotlight_neighbors
                        .as_ref()
                        .is_some_and(|set| set.contains(&edge.src) && set.contains(&edge.dst))
                };

                if gpu_already_drew_base
                    && !is_path_edge
                    && !is_spotlight_edge
                    && !draw_general_arrows
                {
                    continue;
                }

                let p1 = self
                    .camera
                    .world_to_screen(self.layout.positions[edge.src], rect);
                let p2 = self
                    .camera
                    .world_to_screen(self.layout.positions[edge.dst], rect);
                if !visible_rect.contains(p1) && !visible_rect.contains(p2) {
                    continue;
                }

                let (color, width) = if is_path_edge {
                    (Color32::from_rgb(255, 107, 53), 3.0)
                } else if has_path {
                    (dim_edge_color(vis_edges), 1.0)
                } else if spotlight.is_some() {
                    if is_spotlight_edge {
                        (bright_edge_color(edge.kind), 2.1)
                    } else {
                        (dim_edge_color(vis_edges), 1.0)
                    }
                } else {
                    (normal_edge_color(edge.kind, vis_edges), 1.4)
                };

                if !gpu_already_drew_base || is_path_edge || is_spotlight_edge {
                    painter.line_segment([p1, p2], Stroke::new(width, color));
                }

                if is_path_edge || is_spotlight_edge || draw_general_arrows {
                    let dst_r = (self.radii[edge.dst] * self.camera.zoom).clamp(min_node_px, 24.0);
                    paint_arrowhead(painter, p1, p2, dst_r, color, width);
                }
            }
        }

        if !gpu_already_drew_base {
            for (i, node) in self.nodes.iter().enumerate() {
                if !node_visible[i] {
                    continue;
                }
                let pos = self.camera.world_to_screen(self.layout.positions[i], rect);
                if !visible_rect.contains(pos) {
                    continue;
                }
                let radius = (self.radii[i] * self.camera.zoom).clamp(min_node_px, 24.0);
                let base_color = NodeCategory::from_kind(node.kind).color();
                let is_selected = self.selected_node == Some(i);
                let is_hovered = self.hovered_node == Some(i);
                let is_path_node = self.active_path_nodes.contains(&node.id);
                let is_lit = if has_path {
                    is_path_node || is_hovered || is_selected
                } else if let Some(ref set) = spotlight_neighbors {
                    set.contains(&i)
                } else {
                    true
                };
                let fill = if is_lit {
                    base_color
                } else {
                    Color32::from_rgba_unmultiplied(
                        base_color.r(),
                        base_color.g(),
                        base_color.b(),
                        135,
                    )
                };
                painter.circle_filled(pos, radius, fill);
            }
        }

        // Draw highlight rings for selected, hovered, path, and direct neighbor nodes.
        if let Some(ref set) = spotlight_neighbors {
            for &i in set {
                if i >= self.nodes.len() || !node_visible[i] {
                    continue;
                }
                let pos = self.camera.world_to_screen(self.layout.positions[i], rect);
                if !visible_rect.contains(pos) {
                    continue;
                }
                let radius = (self.radii[i] * self.camera.zoom).clamp(min_node_px, 24.0);
                let is_focus = self.selected_node == Some(i) || self.hovered_node == Some(i);
                if is_focus {
                    painter.circle_stroke(pos, radius + 2.4, Stroke::new(2.4, Color32::WHITE));
                } else {
                    painter.circle_stroke(
                        pos,
                        radius + 1.5,
                        Stroke::new(1.3, Color32::from_rgba_unmultiplied(226, 232, 240, 185)),
                    );
                }
            }
        }
        if has_path {
            for (i, node) in self.nodes.iter().enumerate() {
                if !node_visible[i] || !self.active_path_nodes.contains(&node.id) {
                    continue;
                }
                let pos = self.camera.world_to_screen(self.layout.positions[i], rect);
                if !visible_rect.contains(pos) {
                    continue;
                }
                let radius = (self.radii[i] * self.camera.zoom).clamp(min_node_px, 24.0);
                painter.circle_stroke(
                    pos,
                    radius + 2.5,
                    Stroke::new(2.5, Color32::from_rgb(255, 107, 53)),
                );
            }
        }

        // Importance-ranked, non-overlapping zoom-aware labels.
        let label_color = Color32::from_rgb(236, 242, 248);
        let label_bg = Color32::from_rgba_unmultiplied(15, 23, 42, 218);
        let candidates = self.select_label_candidates(rect, node_visible, spotlight, min_node_px);
        let budget =
            label_budget_for_zoom(self.camera.zoom * self.expand_spacing_factor().max(1.0));

        let mut placed_rects: Vec<Rect> = Vec::with_capacity(budget + 24);
        let mut general_drawn = 0usize;

        for (idx, pos, radius, is_priority) in candidates {
            if !is_priority && general_drawn >= budget {
                break;
            }
            let is_focus = self.selected_node == Some(idx) || self.hovered_node == Some(idx);
            let label_text = node_label_text(&self.nodes[idx]);
            let font_size = if is_focus { 12.5 } else { 11.0 };
            let galley =
                painter.layout_no_wrap(label_text.to_string(), FontId::proportional(font_size), label_color);
            let text_pos = Pos2::new(pos.x, pos.y + radius + 3.0);
            let bg_rect = Rect::from_center_size(
                Pos2::new(text_pos.x, text_pos.y + galley.size().y * 0.5),
                galley.size() + Vec2::new(6.0, 2.0),
            );
            let padded = bg_rect.expand2(Vec2::new(7.0, 5.0));

            if !is_focus && placed_rects.iter().any(|r| r.intersects(padded)) {
                continue;
            }

            placed_rects.push(padded);
            if !is_priority {
                general_drawn += 1;
            }

            painter.rect_filled(bg_rect, CornerRadius::same(3), label_bg);
            painter.text(
                text_pos,
                Align2::CENTER_TOP,
                label_text,
                FontId::proportional(font_size),
                label_color,
            );
        }
    }

    fn render_canvas_hud(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        node_visible: &[bool],
        edge_visible: &[bool],
    ) {
        let vis_nodes = node_visible.iter().filter(|&&v| v).count();
        let vis_edges = self
            .edges
            .iter()
            .enumerate()
            .filter(|(ei, e)| edge_visible[*ei] && node_visible[e.src] && node_visible[e.dst])
            .count();

        let hud_fill = Color32::from_rgba_unmultiplied(17, 24, 39, 228);
        let hud_stroke = Stroke::new(1.0, Color32::from_rgb(51, 65, 85));

        if let Some(summary) = self.active_path_summary.clone() {
            let banner_pos = Pos2::new(rect.left() + 14.0, rect.top() + 12.0);
            egui::Area::new(Id::unique("path_banner_hud"))
                .fixed_pos(banner_pos)
                .order(Order::Middle)
                .show(ui.ctx(), |ui| {
                    Frame::NONE
                        .fill(hud_fill)
                        .stroke(Stroke::new(1.0, Color32::from_rgb(245, 158, 11)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(summary).strong().size(12.0));
                                if ui.small_button("Clear").clicked() {
                                    self.clear_path();
                                }
                            });
                        });
                });
        }

        if let Some(err) = self.status_error.clone() {
            let pos = Pos2::new(rect.left() + 14.0, rect.top() + 12.0);
            egui::Area::new(Id::unique("error_banner_hud"))
                .fixed_pos(pos)
                .order(Order::Middle)
                .show(ui.ctx(), |ui| {
                    Frame::NONE
                        .fill(Color32::from_rgb(127, 29, 29))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.colored_label(Color32::WHITE, err);
                        });
                });
        } else if self.loading {
            let pos = rect.center() - Vec2::new(60.0, 14.0);
            egui::Area::new(Id::unique("loading_hud"))
                .fixed_pos(pos)
                .order(Order::Middle)
                .show(ui.ctx(), |ui| {
                    Frame::NONE
                        .fill(hud_fill)
                        .stroke(hud_stroke)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Loading graph...");
                            });
                        });
                });
        } else if vis_nodes == 0 {
            let empty_msg = if self.repos.is_empty() {
                "No code graph indexed yet. Upload a repository ZIP first.".to_string()
            } else if self.filters.node_limit == 0 && !self.is_in_neighborhood() {
                "Max Nodes slider is set to 0. Drag the slider right to show nodes.".to_string()
            } else if !self.search_query.trim().is_empty() {
                format!(
                    "No matching nodes for \"{}\" under the selected filters.",
                    self.search_query.trim()
                )
            } else if self.filters.selected_node_kind_groups().is_empty() {
                "Select at least one node type in Filters on the left.".to_string()
            } else if !self.nodes.is_empty() {
                "No connected nodes for the selected edge filters. Uncheck 'Hide unconnected' or enable more edges."
                    .to_string()
            } else {
                "No nodes match the selected filters in this repository.".to_string()
            };
            let pos = rect.center() - Vec2::new(190.0, 20.0);
            egui::Area::new(Id::unique("empty_hud"))
                .fixed_pos(pos)
                .order(Order::Middle)
                .show(ui.ctx(), |ui| {
                    ui.label(RichText::new(empty_msg).weak().size(13.0));
                });
        }

        let status_text = if !self.is_in_neighborhood() && self.search_query.trim().is_empty() {
            let max_avail = self.max_available_nodes();
            format!(
                "{} | {vis_nodes} / {max_avail} nodes | {vis_edges} edges",
                self.view_title
            )
        } else {
            format!(
                "{} | {vis_nodes} nodes | {vis_edges} edges",
                self.view_title
            )
        };

        let hud_pos = Pos2::new(rect.left() + 14.0, (rect.bottom() - 38.0).max(rect.top() + 8.0));
        egui::Area::new(Id::unique("graph_status_hud"))
            .fixed_pos(hud_pos)
            .order(Order::Middle)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(hud_fill)
                    .stroke(hud_stroke)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(status_text).size(11.5));
                            let phys_label = if self.layout.running {
                                "Pause"
                            } else {
                                "Resume"
                            };
                            if ui.small_button(phys_label).clicked() {
                                if self.layout.running {
                                    self.layout.running = false;
                                } else {
                                    self.layout.reheat();
                                }
                            }
                        });
                    });
            });
    }
}

impl eframe::App for GraphViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }
}

fn min_node_radius_px(vis_nodes: usize) -> f32 {
    if vis_nodes > 4000 {
        2.2
    } else if vis_nodes > 1000 {
        3.0
    } else {
        4.0
    }
}

fn label_budget_for_zoom(zoom: f32) -> usize {
    if zoom < 0.08 {
        24
    } else if zoom < 0.16 {
        30
    } else if zoom < 0.32 {
        42
    } else if zoom < 0.60 {
        56
    } else if zoom < 1.00 {
        74
    } else {
        96
    }
}

fn node_label_text(node: &GraphNode) -> &str {
    if node.kind == NodeKind::File {
        node.file_path.rsplit('/').next().unwrap_or(&node.name)
    } else {
        &node.name
    }
}

fn normal_edge_color(kind: EdgeKind, vis_edges: usize) -> Color32 {
    let alpha_scale = if vis_edges > 25_000 {
        0.56_f32
    } else if vis_edges > 4_000 {
        0.78_f32
    } else {
        1.0_f32
    };
    let (r, g, b, base_a) = match EdgeCategory::from_kind(kind) {
        EdgeCategory::Calls => (96, 232, 255, 185),
        EdgeCategory::Imports => (203, 178, 125, 115),
        EdgeCategory::Extends => (244, 114, 235, 205),
    };
    let a = ((base_a as f32) * alpha_scale).clamp(64.0, 240.0) as u8;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

fn bright_edge_color(kind: EdgeKind) -> Color32 {
    match EdgeCategory::from_kind(kind) {
        EdgeCategory::Calls => Color32::from_rgb(130, 242, 255),
        EdgeCategory::Imports => Color32::from_rgb(232, 205, 138),
        EdgeCategory::Extends => Color32::from_rgb(252, 148, 246),
    }
}

fn dim_edge_color(vis_edges: usize) -> Color32 {
    let alpha = if vis_edges > 25_000 {
        54
    } else if vis_edges > 4_000 {
        72
    } else {
        92
    };
    Color32::from_rgba_unmultiplied(165, 188, 220, alpha)
}

fn format_count_label(name: &str, count: Option<i64>) -> String {
    match count {
        Some(n) => format!("{name} ({n})"),
        None => name.to_string(),
    }
}

fn short_edge_tag(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Calls => "call",
        EdgeKind::References => "ref",
        EdgeKind::Instantiates => "new",
        EdgeKind::Decorates => "dec",
        EdgeKind::Imports => "imp",
        EdgeKind::Exports => "exp",
        EdgeKind::Contains => "has",
        EdgeKind::Extends => "ext",
        EdgeKind::Implements => "impl",
        EdgeKind::Overrides => "ovr",
        EdgeKind::TypeOf => "type",
        EdgeKind::Returns => "ret",
    }
}

pub fn format_inspector_clipboard_text(
    node: &GraphNode,
    details: Option<&NodeDetails>,
    uncovered_count: usize,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("{} [{}]", node.qualified_name, node.kind.as_str()));
    lines.push(format!("Node ID: {}", node.id));
    lines.push(format!("Path: {}", node.file_path));
    if !node.language.is_empty() && node.language != "unknown" {
        lines.push(format!("Language: {}", node.language));
    }

    let mut mods = Vec::new();
    if let Some(ref v) = node.visibility {
        if !v.is_empty() {
            mods.push(v.as_str());
        }
    }
    if node.is_exported {
        mods.push("exported");
    }
    if node.is_async {
        mods.push("async");
    }
    if node.is_static {
        mods.push("static");
    }
    if node.is_abstract {
        mods.push("abstract");
    }
    if !mods.is_empty() {
        lines.push(format!("Modifiers: {}", mods.join(", ")));
    }

    if node.kind == NodeKind::File {
        if let Some(d) = details {
            if let Some(sz) = d.file_size_bytes {
                lines.push(format!("Size: {}", format_bytes(sz)));
            }
            if let Some(cnt) = d.file_symbol_count {
                lines.push(format!("Symbols: {cnt}"));
            }
        }
    } else if node.start_line > 0 {
        if node.end_line > node.start_line {
            let span = node.end_line - node.start_line + 1;
            lines.push(format!(
                "Lines: L{}-L{} ({span} lines)",
                node.start_line, node.end_line
            ));
        } else {
            lines.push(format!("Line: L{}", node.start_line));
        }
    }

    if let Some(d) = details {
        let extra = if uncovered_count > 0 {
            format!(" (+{uncovered_count} uncovered)")
        } else {
            String::new()
        };
        if node.kind == NodeKind::File {
            lines.push(format!(
                "Connections: {} imports | {} importers{extra}",
                d.degree.imports, d.degree.importers
            ));
        } else {
            lines.push(format!(
                "Connections: {} callers | {} callees | {} importers{extra}",
                d.degree.callers, d.degree.callees, d.degree.importers
            ));
        }
    }

    if let Some(sig) = node.signature.as_deref().map(clean_signature_text) {
        if !sig.is_empty() {
            lines.push(String::new());
            lines.push(format!("Definition:\n{sig}"));
            if matches!(
                node.kind,
                NodeKind::Function | NodeKind::Method | NodeKind::Component
            ) {
                let params = extract_signature_params(&sig);
                if !params.is_empty() {
                    lines.push("Parameters:".to_string());
                    for p in params {
                        lines.push(format!("  - {p}"));
                    }
                }
            }
        }
    }

    if let Some(ref ret) = node.return_type {
        if !ret.is_empty() {
            lines.push(format!("Returns: {ret}"));
        }
    }
    if !node.type_parameters.is_empty() {
        lines.push(format!("Type Params: {}", node.type_parameters.join(", ")));
    }
    if !node.decorators.is_empty() {
        lines.push(format!("Decorators: {}", node.decorators.join(", ")));
    }
    if let Some(ref doc) = node.docstring {
        let trimmed = doc.trim();
        if !trimmed.is_empty() {
            lines.push(String::new());
            lines.push(format!("Documentation:\n{trimmed}"));
        }
    }

    if let Some(d) = details {
        if !d.children.is_empty() {
            lines.push(String::new());
            let heading = if node.kind == NodeKind::File {
                "Symbols in File"
            } else {
                "Members"
            };
            lines.push(format!("{heading} ({}):", d.children.len()));
            for ch in &d.children {
                lines.push(format!(
                    "  - [{}] {} (L{})",
                    ch.kind.as_str(),
                    ch.name,
                    ch.start_line
                ));
            }
        }
        if !d.file_imports.is_empty() {
            lines.push(String::new());
            lines.push(format!("File Dependencies ({}):", d.file_imports.len()));
            for dep in &d.file_imports {
                lines.push(format!("  - {dep}"));
            }
        }
        if let Some(ref code) = d.code {
            lines.push(String::new());
            lines.push(format!("Source Code:\n{code}"));
        }
    }

    lines.join("\n")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 3 {
        let trimmed: String = taken.chars().take(max_chars - 3).collect();
        format!("{trimmed}...")
    } else {
        taken
    }
}

fn format_bytes(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn clean_signature_text(sig: &str) -> String {
    sig.trim()
        .trim_end_matches('{')
        .trim_end_matches(':')
        .trim()
        .to_string()
}

pub fn extract_signature_params(sig: &str) -> Vec<String> {
    let Some(open) = sig.find('(') else {
        return Vec::new();
    };
    let rest = &sig[open + 1..];
    let mut depth_paren = 0usize;
    let mut depth_angle = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_brace = 0usize;
    let mut close_idx = None;
    for (i, ch) in rest.char_indices() {
        match ch {
            '(' => depth_paren += 1,
            ')' => {
                if depth_paren == 0 {
                    close_idx = Some(i);
                    break;
                }
                depth_paren -= 1;
            }
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            _ => {}
        }
    }
    let inside = match close_idx {
        Some(end) => rest[..end].trim(),
        None => rest.trim(),
    };
    if inside.is_empty() || inside.eq_ignore_ascii_case("void") {
        return Vec::new();
    }

    let mut params = Vec::new();
    let mut start = 0usize;
    depth_paren = 0;
    depth_angle = 0;
    depth_bracket = 0;
    depth_brace = 0;
    for (i, ch) in inside.char_indices() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            ',' if depth_paren == 0
                && depth_angle == 0
                && depth_bracket == 0
                && depth_brace == 0 =>
            {
                let item = inside[start..i].trim();
                if !item.is_empty() {
                    params.push(item.to_string());
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = inside[start..].trim();
    if !tail.is_empty() {
        params.push(tail.to_string());
    }
    params
}

fn color_checkbox(ui: &mut egui::Ui, value: &mut bool, label: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.checkbox(value, "");
        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
        ui.painter()
            .circle_filled(dot_rect.center(), 4.5, color);
        if ui.add(egui::Label::new(label).sense(Sense::click())).clicked() {
            *value = !*value;
        }
    });
}

fn paint_arrowhead(
    painter: &egui::Painter,
    from: Pos2,
    to: Pos2,
    target_radius: f32,
    color: Color32,
    stroke_width: f32,
) {
    let delta = to - from;
    let len = delta.length();
    if len <= target_radius + 8.0 {
        return;
    }
    let dir = delta / len;
    let tip = to - dir * (target_radius + 2.0);
    let perp = Vec2::new(-dir.y, dir.x);
    let head_len = (5.5 + stroke_width * 1.2).min(10.0);
    let head_half_w = head_len * 0.48;
    let left = tip - dir * head_len + perp * head_half_w;
    let right = tip - dir * head_len - perp * head_half_w;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, left, right],
        color,
        Stroke::NONE,
    ));
    let _ = StrokeKind::Outside;
}
