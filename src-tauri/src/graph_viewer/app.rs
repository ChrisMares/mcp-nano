use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Layout, Margin,
    Order, PointerButton, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};

use super::data::{
    file_extension_label, fuzzy_match_node, DataBridge, DataRequest, DataResponse, DrillMode,
    NodeDetails, PreparedGraph, RepoCategoryCounts, DEFAULT_NODE_LIMIT,
};
use super::flow_layout::{
    build_flow_layout, hit_test_flow_node, FlowEdgeClass, FlowLayout, FLOW_MAX_NODES,
};
use super::ipc::ViewerCommand;
use super::layout::{Camera, LayoutState, SpatialGrid};
use super::renderer::{make_paint_callback, GraphGpuPayload};
use crate::services::graph::{EdgeKind, GraphEdge, GraphNode, NodeKind, RepoGraphStats};


mod state;
use state::*;
mod theme;
use theme::*;
pub use state::{
    CanvasMode, ColorMode, EdgeCategory, FilterState, FocusPreset, HotListSort, MetricThresholds,
    NodeCategory,
};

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
    counts_seq: u64,
    pending_reload_after_counts: bool,
    selection_seq: u64,

    pub view_title: String,
    pub loading: bool,
    pub status_error: Option<String>,

    pub canvas_mode: CanvasMode,
    pub flow_root: Option<String>,
    flow_layout: FlowLayout,
    flow_sig: Option<FlowLayoutSig>,
    pub flow_camera: Camera,
    flow_needs_fit: bool,

    pub filters_open: bool,
    pub filters: FilterState,
    pub excluded_extensions: HashSet<String>,
    pub file_types_open: bool,
    pub color_mode: ColorMode,
    pub focus_preset: FocusPreset,
    pub hot_list_sort: HotListSort,
    pub thresholds: MetricThresholds,
    pub thresholds_open: bool,
    pub risk_map_open: bool,
    risk_map_selection: Option<HashSet<String>>,
    risk_map_drag_start: Option<Pos2>,
    risk_map_hovered: Option<usize>,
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
    incident_edges: Vec<Vec<usize>>,
    cycle_nodes: Vec<usize>,
    nodes_by_degree: Vec<usize>,
    base_degrees: Vec<usize>,
    base_hottest_order: Vec<usize>,
    base_node_count: usize,
    base_edge_count: usize,
    pub uncovered_count: usize,
    pub expanded_hot_node: Option<usize>,

    pub layout: LayoutState,
    spatial_grid: SpatialGrid,
    pub camera: Camera,
    pub expand_slider: f32,
    needs_fit: bool,
    auto_fit_layout: bool,
    last_canvas_rect: Rect,
    is_interacting: bool,

    geometry_rev: u64,
    graph_rev: u64,
    risk_rev: u64,
    vis_cache: Arc<VisibilityCache>,
    hot_list_cache: Arc<HotListCache>,
    label_galleys: HashMap<(usize, u8), Arc<egui::Galley>>,
    view_is_truncated: bool,
    loaded_node_mask: [bool; 4],
    loaded_edge_mask: [bool; 3],
    pending_request_masks: Option<(u64, [bool; 4], [bool; 3])>,
    warmed_snapshot_repo: Option<String>,
    snapshot_ready_repo: Option<String>,
    initial_load_dispatched: bool,
    last_selection_connections_instant: bool,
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

    load_started_at: Option<Instant>,
    last_load_ms: f64,
    gpu_rebuild_count: u64,
    frame_count: u64,
    recent_frame_ms: Vec<f64>,
    screenshot_in_flight: Arc<std::sync::atomic::AtomicBool>,
    simulated_hover_pos: Option<Pos2>,
    last_hit_test_us: f64,
    hover_bench: Option<HoverBenchState>,
    zoom_bench: Option<ZoomBenchState>,
    stress_click: Option<StressClickState>,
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
        let filters = FilterState::default();
        let mut selected_repo = None;
        let mut pending_initial_repo = initial_repo;
        let mut request_seq = 0u64;
        let mut counts_seq = 0u64;
        let mut initial_load_dispatched = false;
        let mut pending_request_masks = None;
        let mut current_view = None;

        if initial_node.is_none() {
            if let Some(repo) = pending_initial_repo.clone() {
                selected_repo = Some(repo.clone());
                counts_seq = 1;
                request_seq = 1;
                initial_load_dispatched = true;
                pending_request_masks = Some((request_seq, filters.node_mask(), filters.edge_mask()));
                current_view = Some(ViewRequest::Filtered {
                    repo: repo.clone(),
                    filters: filters.clone(),
                    excluded_extensions: HashSet::new(),
                    query: String::new(),
                });
                bridge.request(DataRequest::LoadRepoCounts {
                    repo: repo.clone(),
                    excluded_extensions: HashSet::new(),
                    seq: counts_seq,
                });
                bridge.request(DataRequest::LoadFiltered {
                    repo,
                    node_kind_groups: filters.selected_node_kind_groups(),
                    edge_kinds: filters.selected_edge_kinds(),
                    excluded_extensions: HashSet::new(),
                    query: String::new(),
                    max_nodes: filters.node_limit,
                    sort_by: FocusPreset::All.sort_by(),
                    seq: request_seq,
                });
                pending_initial_repo = None;
            }
        }

        Self {
            bridge,
            cmd_rx,
            use_gpu_renderer,
            theme_applied: false,
            repos: Vec::new(),
            selected_repo,
            category_counts: None,
            current_view,
            history: Vec::new(),
            pending_initial_repo,
            pending_initial_node: initial_node,
            request_seq,
            counts_seq,
            pending_reload_after_counts: false,
            selection_seq: 0,
            view_title: "Code Graph".into(),
            loading: true,
            status_error: None,
            canvas_mode: CanvasMode::Graph,
            flow_root: None,
            flow_layout: FlowLayout::default(),
            flow_sig: None,
            flow_camera: Camera::default(),
            flow_needs_fit: true,
            filters_open: true,
            filters,
            excluded_extensions: HashSet::new(),
            file_types_open: false,
            color_mode: ColorMode::Kind,
            focus_preset: FocusPreset::All,
            hot_list_sort: HotListSort::Hits,
            thresholds: MetricThresholds::default(),
            thresholds_open: false,
            risk_map_open: false,
            risk_map_selection: None,
            risk_map_drag_start: None,
            risk_map_hovered: None,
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
            incident_edges: Vec::new(),
            cycle_nodes: Vec::new(),
            nodes_by_degree: Vec::new(),
            base_degrees: Vec::new(),
            base_hottest_order: Vec::new(),
            base_node_count: 0,
            base_edge_count: 0,
            uncovered_count: 0,
            expanded_hot_node: None,
            layout: LayoutState::default(),
            spatial_grid: SpatialGrid::default(),
            camera: Camera::default(),
            expand_slider: 0.0,
            needs_fit: false,
            auto_fit_layout: false,
            last_canvas_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0)),
            is_interacting: false,
            geometry_rev: 1,
            graph_rev: 1,
            risk_rev: 1,
            vis_cache: Arc::new(VisibilityCache::default()),
            hot_list_cache: Arc::new(HotListCache::default()),
            label_galleys: HashMap::new(),
            view_is_truncated: true,
            loaded_node_mask: [false; 4],
            loaded_edge_mask: [false; 3],
            pending_request_masks,
            warmed_snapshot_repo: None,
            snapshot_ready_repo: None,
            initial_load_dispatched,
            last_selection_connections_instant: false,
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
            load_started_at: Some(Instant::now()),
            last_load_ms: 0.0,
            gpu_rebuild_count: 0,
            frame_count: 0,
            recent_frame_ms: Vec::with_capacity(256),
            screenshot_in_flight: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            simulated_hover_pos: None,
            last_hit_test_us: 0.0,
            hover_bench: None,
            zoom_bench: None,
            stress_click: None,
        }
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn has_warm_snapshot(&self) -> bool {
        self.snapshot_ready_repo.is_some() && self.snapshot_ready_repo == self.selected_repo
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
            self.nodes
                .len()
                .max(DEFAULT_NODE_LIMIT)
                .max(self.filters.node_limit)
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
        let (origin, ratio) = self.layout.apply_expand_scale(self.expand_slider);
        self.camera.center = origin + (self.camera.center - origin) * ratio;
        self.bump_geometry();
    }

    pub fn set_color_mode(&mut self, mode: ColorMode) {
        if self.color_mode != mode {
            self.color_mode = mode;
            self.recompute_radii();
            self.bump_geometry();
        }
    }

    pub fn set_focus_preset(&mut self, preset: FocusPreset) {
        let changed = self.focus_preset != preset;
        self.focus_preset = preset;
        match preset {
            FocusPreset::All => {
                self.color_mode = ColorMode::Kind;
                self.hot_list_sort = HotListSort::Hits;
            }
            FocusPreset::Hotspots => {
                self.color_mode = ColorMode::Hotspot;
                self.hot_list_sort = HotListSort::Risk;
            }
            FocusPreset::Complex => {
                self.color_mode = ColorMode::Complexity;
                self.hot_list_sort = HotListSort::Complex;
            }
            FocusPreset::MostHit => {
                self.color_mode = ColorMode::MostHit;
                self.hot_list_sort = HotListSort::Hits;
            }
            FocusPreset::Cycles => {
                self.color_mode = ColorMode::Cycles;
                self.hot_list_sort = HotListSort::Risk;
            }
        }
        self.recompute_radii();
        self.bump_geometry();
        if changed && !self.is_in_neighborhood() {
            self.request_filtered_graph(false);
        }
    }

    fn clear_risk_map_selection(&mut self) {
        if self.risk_map_selection.take().is_some() {
            self.risk_rev = self.risk_rev.wrapping_add(1);
            self.needs_fit = true;
            self.bump_geometry();
        }
    }

    fn recompute_radii(&mut self) {
        self.radii = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| {
                let d = self.degrees.get(i).copied().unwrap_or(0) as f32;
                let m = &node.metrics;
                match self.color_mode {
                    ColorMode::Kind => 6.5 + d.sqrt().min(9.0) * 1.5,
                    ColorMode::Hotspot => {
                        let t = (m.hotspot_score as f32 / 100.0).clamp(0.0, 1.0);
                        5.0 + t.powf(0.75) * 15.0
                    }
                    ColorMode::Complexity => {
                        let raw = m.cognitive.max(m.cyclomatic.saturating_sub(1)) as f32;
                        let t = (1.0 - (-raw / 20.0).exp()).clamp(0.0, 1.0);
                        5.0 + t * 15.0
                    }
                    ColorMode::MostHit => {
                        let hit = (m.impact_count + m.fan_in).max(0) as f32;
                        let signal = if hit > 0.0 { hit } else { d };
                        5.0 + signal.sqrt().min(10.0) * 1.6
                    }
                    ColorMode::Cycles => {
                        if m.in_cycle {
                            10.5 + d.sqrt().min(6.0) * 1.1
                        } else {
                            5.0
                        }
                    }
                    ColorMode::SemanticCluster => 6.5 + d.sqrt().min(9.0) * 1.2,
                }
            })
            .collect();
    }

    fn node_draw_priority(&self, i: usize, has_path: bool, spotlight_neighbors: &Option<HashSet<usize>>) -> f32 {
        if self.selected_node == Some(i) || self.hovered_node == Some(i) {
            return 10_000.0;
        }
        let node = &self.nodes[i];
        if has_path && self.active_path_nodes.contains(&node.id) {
            return 9_000.0;
        }
        let lit_boost = if spotlight_neighbors.as_ref().is_some_and(|s| s.contains(&i)) {
            2_000.0
        } else {
            0.0
        };
        let d = self.degrees.get(i).copied().unwrap_or(0) as f32;
        let m = &node.metrics;
        let base = match self.color_mode {
            ColorMode::Kind => d,
            ColorMode::Hotspot => m.hotspot_score as f32 * 10.0 + m.cognitive as f32,
            ColorMode::Complexity => {
                m.cognitive.max(m.cyclomatic.saturating_sub(1)) as f32 * 10.0 + d
            }
            ColorMode::MostHit => (m.impact_count + m.fan_in).max(0) as f32 * 10.0 + d,
            ColorMode::Cycles => {
                if m.in_cycle {
                    1_000.0 + d
                } else {
                    d
                }
            }
            ColorMode::SemanticCluster => d,
        };
        lit_boost + base
    }

    fn node_color(&self, node: &GraphNode) -> Color32 {
        match self.color_mode {
            ColorMode::Kind => NodeCategory::from_kind(node.kind).color(),
            ColorMode::Hotspot => {
                focus_palette_color((node.metrics.hotspot_score as f32 / 100.0).clamp(0.0, 1.0))
            }
            ColorMode::Complexity => {
                let raw = node
                    .metrics
                    .cognitive
                    .max(node.metrics.cyclomatic.saturating_sub(1)) as f32;
                let t = 1.0 - (-raw / 20.0).exp();
                focus_palette_color(t.clamp(0.0, 1.0))
            }
            ColorMode::MostHit => {
                let raw = (node.metrics.impact_count + node.metrics.fan_in).max(0) as f32;
                let t = ((1.0 + raw).ln() / (1.0 + 45.0_f32).ln()).clamp(0.0, 1.0);
                focus_palette_color(t)
            }
            ColorMode::Cycles => {
                if node.metrics.in_cycle {
                    let boost = (node.metrics.hotspot_score as f32 / 100.0).clamp(0.0, 1.0);
                    focus_palette_color(0.76 + boost * 0.24)
                } else {
                    Color32::from_rgb(48, 62, 82)
                }
            }
            ColorMode::SemanticCluster => match node.semantic_cluster {
                Some(cid) => semantic_cluster_color(cid),
                None => Color32::from_rgb(71, 85, 105),
            },
        }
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
        let budget =
            label_budget_for_zoom(self.camera.zoom * self.expand_spacing_factor().max(1.0));
        let max_general = if spotlight.is_some() || !self.active_path_nodes.is_empty() {
            0
        } else {
            budget.saturating_mul(6).max(160)
        };
        let candidates = self.select_label_candidates(
            rect,
            &node_vis,
            spotlight,
            None,
            min_node_px,
            max_general,
        );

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

    fn request_repo_counts(&mut self, repo: String, reload_after: bool) {
        self.counts_seq += 1;
        if reload_after {
            self.pending_reload_after_counts = true;
            self.loading = true;
        }
        self.bridge.request(DataRequest::LoadRepoCounts {
            repo,
            excluded_extensions: self.excluded_extensions.clone(),
            seq: self.counts_seq,
        });
    }

    fn bump_geometry(&mut self) {
        self.geometry_rev = self.geometry_rev.wrapping_add(1);
    }

    fn bump_graph_rev(&mut self) {
        self.graph_rev = self.graph_rev.wrapping_add(1);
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
                                self.request_repo_counts(r, false);
                            }
                            self.drill_into_node(nid, DrillMode::Isolate, true);
                        } else if let Some(r) = repo {
                            self.switch_repo(r);
                        }
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    ViewerCommand::SetNodeLimit { limit } => {
                        self.set_node_limit(limit);
                    }
                    ViewerCommand::ShowAll { hide_unconnected } => {
                        self.filters.show_files = true;
                        self.filters.show_classes = true;
                        self.filters.show_functions = true;
                        self.filters.show_components = true;
                        self.filters.show_calls = true;
                        self.filters.show_imports = true;
                        self.filters.show_extends = true;
                        if let Some(h) = hide_unconnected {
                            self.filters.hide_unconnected = h;
                        }
                        let max_avail = self.max_available_nodes().max(100_000);
                        self.desired_node_limit = max_avail;
                        self.filters.node_limit = max_avail;
                        if self.can_apply_filters_client_side() {
                            self.apply_filters_client_side();
                        } else {
                            self.request_filtered_graph(false);
                        }
                    }
                    ViewerCommand::SetFilters {
                        show_files,
                        show_classes,
                        show_functions,
                        show_components,
                        show_calls,
                        show_imports,
                        show_extends,
                        node_limit,
                        hide_unconnected,
                    } => {
                        let prev_max_avail = self.max_available_nodes();
                        if let Some(v) = show_files {
                            self.filters.show_files = v;
                        }
                        if let Some(v) = show_classes {
                            self.filters.show_classes = v;
                        }
                        if let Some(v) = show_functions {
                            self.filters.show_functions = v;
                        }
                        if let Some(v) = show_components {
                            self.filters.show_components = v;
                        }
                        if let Some(v) = show_calls {
                            self.filters.show_calls = v;
                        }
                        if let Some(v) = show_imports {
                            self.filters.show_imports = v;
                        }
                        if let Some(v) = show_extends {
                            self.filters.show_extends = v;
                        }
                        if let Some(v) = hide_unconnected {
                            self.filters.hide_unconnected = v;
                        }
                        if let Some(lim) = node_limit {
                            self.desired_node_limit = lim;
                            self.filters.node_limit = lim.min(self.max_available_nodes());
                        } else {
                            let new_max = self.max_available_nodes();
                            if new_max != prev_max_avail {
                                self.filters.node_limit = self.desired_node_limit.min(new_max);
                            } else if self.filters.node_limit > new_max {
                                self.filters.node_limit = new_max;
                            }
                        }
                        if self.can_apply_filters_client_side() {
                            self.apply_filters_client_side();
                        } else {
                            self.request_filtered_graph(false);
                        }
                    }
                    ViewerCommand::SelectNode { node_id } => {
                        if let Some(&idx) = self.node_index.get(&node_id) {
                            self.select_node_index(idx);
                        }
                    }
                    ViewerCommand::Screenshot { path } => {
                        self.trigger_screenshot(ctx, path);
                    }
                    ViewerCommand::Status => {
                        self.emit_status_event();
                    }
                    ViewerCommand::HoverBench { samples } => {
                        self.hover_bench = Some(HoverBenchState::new(samples.max(1), self.gpu_rebuild_count));
                        ctx.request_repaint();
                    }
                    ViewerCommand::ZoomBench { steps } => {
                        self.zoom_bench = Some(ZoomBenchState::new(steps.max(2), self.gpu_rebuild_count));
                        ctx.request_repaint();
                    }
                    ViewerCommand::ClickAllFiles {
                        max_files,
                        wait_details,
                        wait_connections,
                        screenshot_dir,
                        screenshot_every,
                    } => {
                        self.stress_click = Some(StressClickState::new(
                            max_files,
                            wait_details.unwrap_or(true),
                            wait_connections.unwrap_or(true),
                            screenshot_dir,
                            screenshot_every,
                            self.gpu_rebuild_count,
                        ));
                        ctx.request_repaint();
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
                if self.initial_load_dispatched {
                    self.initial_load_dispatched = false;
                    if let Some(ref cur) = self.selected_repo {
                        if self.repos.iter().any(|item| &item.repo_name == cur) {
                            return;
                        }
                    }
                }
                let chosen_repo = self
                    .pending_initial_repo
                    .take()
                    .filter(|r| self.repos.iter().any(|item| &item.repo_name == r))
                    .or_else(|| self.selected_repo.clone())
                    .or_else(|| self.repos.first().map(|r| r.repo_name.clone()));

                if let Some(repo) = chosen_repo.clone() {
                    self.selected_repo = Some(repo.clone());
                    self.request_repo_counts(repo, false);
                }

                if let Some(initial_node) = self.pending_initial_node.take() {
                    self.drill_into_node(initial_node, DrillMode::Isolate, false);
                } else if chosen_repo.is_some() {
                    self.request_filtered_graph(false);
                } else {
                    self.loading = false;
                }
            }
            DataResponse::RepoCounts { repo, counts, seq } => {
                if seq != self.counts_seq || self.selected_repo.as_deref() != Some(repo.as_str()) {
                    return;
                }
                self.category_counts = Some(counts);
                let max_avail = self.max_available_nodes();
                let next_limit = self.desired_node_limit.min(max_avail);
                let should_reload = self.pending_reload_after_counts;
                self.pending_reload_after_counts = false;
                if should_reload {
                    self.filters.node_limit = next_limit;
                    self.last_loaded_limit = next_limit;
                    self.request_filtered_graph(false);
                } else if self.filters.node_limit > max_avail {
                    self.filters.node_limit = next_limit;
                    self.last_loaded_limit = next_limit;
                }
            }
            DataResponse::GraphLoaded {
                repo,
                title,
                prepared,
                focus_node,
                is_overview,
                seq,
            } => {
                if seq != self.request_seq {
                    return;
                }
                self.loading = false;
                if let Some(started) = self.load_started_at.take() {
                    self.last_load_ms = started.elapsed().as_secs_f64() * 1000.0;
                }
                self.status_error = None;
                let loaded_repo = repo.clone();
                if self.selected_repo.as_deref() != Some(repo.as_str()) {
                    self.selected_repo = Some(repo.clone());
                    self.request_repo_counts(repo, false);
                }
                if is_overview {
                    if let Some((pseq, nm, em)) = self.pending_request_masks {
                        if pseq == seq {
                            self.loaded_node_mask = nm;
                            self.loaded_edge_mask = em;
                            self.pending_request_masks = None;
                        }
                    }
                } else {
                    self.loaded_node_mask = [false; 4];
                    self.loaded_edge_mask = [false; 3];
                }
                self.view_title = title;
                self.clear_path();
                self.picking_path_from = None;
                if !is_overview {
                    self.filters
                        .enable_for_prepared(&prepared.nodes, &prepared.edges);
                }
                self.load_prepared_graph(*prepared);
                self.maybe_warm_snapshot(&loaded_repo);
                if is_overview {
                    self.selected_node = None;
                    self.node_details = None;
                } else if let Some(fid) = focus_node {
                    if let Some(&idx) = self.node_index.get(&fid) {
                        self.select_node_index(idx);
                    }
                }
                if self.cmd_rx.is_some() {
                    emit_json_event(serde_json::json!({
                        "event": "graph_loaded",
                        "repo": self.selected_repo,
                        "nodes": self.nodes.len(),
                        "edges": self.edges.len(),
                        "load_ms": round2(self.last_load_ms),
                    }));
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
                    if let (Some(idx), Some(ref meta)) = (self.selected_node, &details.rich_meta) {
                        if let Some(node) = self.nodes.get_mut(idx) {
                            meta.apply_to(node);
                        }
                    }
                    self.details_loading_for = None;
                    self.node_details = Some(details);
                    if let Some(st) = self.stress_click.as_mut() {
                        st.mark_details_received();
                    }
                }
            }
            DataResponse::SnapshotWarmed {
                repo,
                node_count,
                edge_count,
                elapsed_ms,
            } => {
                if self.selected_repo.as_deref() == Some(repo.as_str()) {
                    self.snapshot_ready_repo = Some(repo.clone());
                }
                if self.cmd_rx.is_some() {
                    emit_json_event(serde_json::json!({
                        "event": "snapshot_warmed",
                        "repo": repo,
                        "nodes": node_count,
                        "edges": edge_count,
                        "elapsed_ms": round2(elapsed_ms),
                    }));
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
                let merge_start = Instant::now();
                let before_uncovered = self.uncovered_count;
                self.merge_uncovered_connections(nodes, edges);
                let merge_ms = merge_start.elapsed().as_secs_f64() * 1000.0;
                if let Some(st) = self.stress_click.as_mut() {
                    st.mark_connections_received(
                        merge_ms,
                        self.uncovered_count.saturating_sub(before_uncovered),
                    );
                }
            }
            DataResponse::Error(msg) => {
                self.pending_reload_after_counts = false;
                self.loading = false;
                self.status_error = Some(msg);
            }
        }
    }

    fn load_prepared_graph(&mut self, prepared: PreparedGraph) {
        let edges: Vec<GraphEdgeIndexed> = prepared
            .edges
            .into_iter()
            .map(|(src, dst, kind)| GraphEdgeIndexed { src, dst, kind })
            .collect();

        self.base_node_count = prepared.nodes.len();
        self.base_edge_count = edges.len();
        self.base_degrees = prepared.degrees.clone();
        self.base_hottest_order = prepared.nodes_by_degree.clone();
        self.uncovered_count = 0;
        self.expanded_hot_node = None;
        self.view_is_truncated = prepared.truncated;

        self.nodes = prepared.nodes;
        self.node_index = prepared.node_index;
        self.edges = edges;
        self.edge_pairs = prepared.edge_pairs;
        self.degrees = prepared.degrees;
        self.recompute_radii();
        self.neighbors = prepared.neighbors;
        self.incident_edges = prepared.incident_edges;
        self.cycle_nodes = prepared.cycle_nodes;
        self.nodes_by_degree = prepared.nodes_by_degree;
        self.layout = prepared.layout;
        self.label_galleys.clear();
        self.selected_node = None;
        self.node_details = None;
        self.details_loading_for = None;
        self.hovered_node = None;
        self.risk_map_hovered = None;
        self.dragging_node = None;
        self.expand_slider = 0.0;
        self.needs_fit = true;
        self.auto_fit_layout = self.layout.running;
        self.bump_graph_rev();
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
        self.layout.truncate(keep_nodes);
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
        self.incident_edges = vec![Vec::new(); self.nodes.len()];
        for (ei, e) in self.edges.iter().enumerate() {
            self.degrees[e.src] += 1;
            self.degrees[e.dst] += 1;
            self.neighbors[e.src].push(e.dst);
            self.neighbors[e.dst].push(e.src);
            self.incident_edges[e.src].push(ei);
            self.incident_edges[e.dst].push(ei);
        }
        for list in &mut self.neighbors {
            list.sort_unstable();
            list.dedup();
        }
        self.cycle_nodes = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.metrics.in_cycle.then_some(i))
            .collect();
        self.recompute_radii();
        self.rebuild_nodes_by_degree();
        self.uncovered_count = 0;
        if !self.label_galleys.is_empty() {
            self.label_galleys.retain(|&(idx, _), _| idx < keep_nodes);
        }
        if self.hovered_node.is_some_and(|h| h >= self.nodes.len()) {
            self.hovered_node = None;
        }
        if self.selected_node.is_some_and(|s| s >= self.nodes.len()) {
            self.selected_node = None;
        }
        if self
            .expanded_hot_node
            .is_some_and(|expanded| expanded >= self.nodes.len())
        {
            self.expanded_hot_node = None;
        }
        self.bump_graph_rev();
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
            if node.metrics.in_cycle {
                self.cycle_nodes.push(idx);
            }
            self.node_index.insert(node.id.clone(), idx);
            self.nodes.push(node);
            self.degrees.push(0);
            self.radii.push(7.5);
            self.neighbors.push(Vec::new());
            self.incident_edges.push(Vec::new());
            self.layout.push_node(pos, true);
        }

        let mut added_edges = 0usize;
        for edge in extra_edges {
            let (Some(&u), Some(&v)) = (
                self.node_index.get(&edge.source),
                self.node_index.get(&edge.target),
            ) else {
                continue;
            };
            if u == v {
                continue;
            }
            let exists = self.incident_edges[u].iter().any(|&ei| {
                let e = &self.edges[ei];
                e.src == u && e.dst == v && e.kind == edge.kind
            });
            if exists {
                continue;
            }
            let ei = self.edges.len();
            self.edges.push(GraphEdgeIndexed {
                src: u,
                dst: v,
                kind: edge.kind,
            });
            self.edge_pairs.push((u, v));
            self.incident_edges[u].push(ei);
            self.incident_edges[v].push(ei);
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
            self.bump_graph_rev();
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

        let prev_node_count = self.nodes.len();
        let mut added_any = false;
        let mut added_count = 0usize;
        for node in extra_nodes {
            if !self.node_index.contains_key(&node.id) {
                let idx = self.nodes.len();
                let angle = (added_count as f32) * 1.1;
                let radius = 96.0 + (added_count as f32) * 24.0;
                added_count += 1;
                if node.metrics.in_cycle {
                    self.cycle_nodes.push(idx);
                }
                self.node_index.insert(node.id.clone(), idx);
                self.nodes.push(node);
                self.degrees.push(0);
                self.radii.push(7.0);
                self.neighbors.push(Vec::new());
                self.incident_edges.push(Vec::new());
                self.layout
                    .push_node(anchor + Vec2::new(angle.cos() * radius, angle.sin() * radius), false);
                added_any = true;
            }
        }
        for edge in path_edges {
            if let (Some(&u), Some(&v)) = (
                self.node_index.get(&edge.source),
                self.node_index.get(&edge.target),
            ) {
                let exists = u != v
                    && self.incident_edges[u].iter().any(|&ei| {
                        let e = &self.edges[ei];
                        e.src == u && e.dst == v && e.kind == edge.kind
                    });
                if u != v && !exists {
                    let ei = self.edges.len();
                    self.edges.push(GraphEdgeIndexed {
                        src: u,
                        dst: v,
                        kind: edge.kind,
                    });
                    self.edge_pairs.push((u, v));
                    self.incident_edges[u].push(ei);
                    self.incident_edges[v].push(ei);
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
            self.recompute_radii();
            self.base_degrees = self.degrees.clone();
            self.rebuild_nodes_by_degree();
            self.base_hottest_order = self.nodes_by_degree.clone();
            self.layout
                .settle_added_nodes(prev_node_count, &self.edge_pairs, 30);
            self.bump_graph_rev();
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
        self.excluded_extensions.clear();
        self.file_types_open = false;
        self.color_mode = ColorMode::Kind;
        self.focus_preset = FocusPreset::All;
        self.hot_list_sort = HotListSort::Hits;
        self.thresholds = MetricThresholds::default();
        self.thresholds_open = false;
        self.risk_map_selection = None;
        self.risk_rev = self.risk_rev.wrapping_add(1);
        self.risk_map_drag_start = None;
        self.risk_map_hovered = None;
        self.desired_node_limit = DEFAULT_NODE_LIMIT;
        self.expand_slider = 0.0;
        self.layout.apply_expand_scale(0.0);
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
        self.canvas_mode = CanvasMode::Graph;
        self.flow_root = None;
        self.flow_sig = None;
        self.flow_needs_fit = true;
        self.clear_uncovered();
        self.clear_path();
        self.loaded_node_mask = [false; 4];
        self.loaded_edge_mask = [false; 3];
        self.warmed_snapshot_repo = None;
        self.snapshot_ready_repo = None;
        self.bridge
            .request(DataRequest::InvalidateSnapshot { repo: None });

        if self.selected_repo.is_none() {
            self.selected_repo = self.repos.first().map(|r| r.repo_name.clone());
        }
        if let Some(repo) = self.selected_repo.clone() {
            self.category_counts = None;
            self.filters.node_limit = DEFAULT_NODE_LIMIT;
            self.request_repo_counts(repo, true);
        }
    }

    fn switch_repo(&mut self, repo: String) {
        self.selected_repo = Some(repo.clone());
        self.category_counts = None;
        self.loaded_node_mask = [false; 4];
        self.loaded_edge_mask = [false; 3];
        self.warmed_snapshot_repo = None;
        self.snapshot_ready_repo = None;
        self.excluded_extensions.clear();
        self.file_types_open = false;
        self.history.clear();
        self.search_query.clear();
        self.last_searched_query.clear();
        self.selected_node = None;
        self.node_details = None;
        self.risk_map_selection = None;
        self.risk_rev = self.risk_rev.wrapping_add(1);
        self.risk_map_hovered = None;
        self.clear_uncovered();
        self.desired_node_limit = DEFAULT_NODE_LIMIT;
        self.expand_slider = 0.0;
        self.filters.node_limit = DEFAULT_NODE_LIMIT;
        self.clear_path();
        self.flow_root = None;
        self.flow_sig = None;
        self.flow_needs_fit = true;
        self.request_repo_counts(repo, true);
    }

    fn maybe_warm_snapshot(&mut self, repo: &str) {
        if self.warmed_snapshot_repo.as_deref() == Some(repo) {
            return;
        }
        self.warmed_snapshot_repo = Some(repo.to_string());
        self.bridge.request(DataRequest::WarmRepoSnapshot {
            repo: repo.to_string(),
        });
    }

    fn can_apply_filters_client_side(&self) -> bool {
        if self.view_is_truncated || self.is_in_neighborhood() || !self.search_query.trim().is_empty()
        {
            return false;
        }
        let nm = self.filters.node_mask();
        let em = self.filters.edge_mask();
        let nodes_subset = nm
            .iter()
            .zip(self.loaded_node_mask.iter())
            .all(|(&want, &have)| !want || have);
        let edges_subset = em
            .iter()
            .zip(self.loaded_edge_mask.iter())
            .all(|(&want, &have)| !want || have);
        if !nodes_subset || !edges_subset {
            return false;
        }
        self.filters.node_limit >= self.max_available_nodes()
    }

    fn apply_filters_client_side(&mut self) {
        let started = Instant::now();
        self.clear_uncovered();
        self.last_loaded_limit = self.filters.node_limit;
        if let Some(ViewRequest::Filtered { filters, .. }) = self.current_view.as_mut() {
            *filters = self.filters.clone();
        }
        self.bump_geometry();
        let vis = self.ensure_visibility();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.last_load_ms = elapsed_ms;
        if self.cmd_rx.is_some() {
            emit_json_event(serde_json::json!({
                "event": "filter_applied",
                "client_side": true,
                "vis_nodes": vis.vis_nodes,
                "vis_edges": vis.vis_edges,
                "elapsed_ms": round2(elapsed_ms),
            }));
        }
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
        let excluded_extensions = self.excluded_extensions.clone();
        let max_nodes = self.filters.node_limit;
        let sort_by = self.focus_preset.sort_by();
        self.last_loaded_limit = max_nodes;
        let seq = self.next_seq();
        self.pending_request_masks = Some((seq, self.filters.node_mask(), self.filters.edge_mask()));
        self.current_view = Some(ViewRequest::Filtered {
            repo: repo.clone(),
            filters: self.filters.clone(),
            excluded_extensions: excluded_extensions.clone(),
            query: query.clone(),
        });
        self.loading = true;
        self.load_started_at = Some(Instant::now());
        self.bridge.request(DataRequest::LoadFiltered {
            repo,
            node_kind_groups,
            edge_kinds,
            excluded_extensions,
            query,
            max_nodes,
            sort_by,
            seq,
        });
    }

    fn drill_into_node(&mut self, node_id: String, mode: DrillMode, push_history: bool) {
        if push_history {
            if let Some(prev) = self.current_view.take() {
                self.history.push(prev);
            }
        }
        self.flow_root = Some(node_id.clone());
        self.flow_needs_fit = true;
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
                excluded_extensions,
                query,
            } => {
                self.selected_repo = Some(repo.clone());
                self.last_loaded_limit = filters.node_limit;
                self.desired_node_limit = filters.node_limit;
                self.filters = filters;
                self.excluded_extensions = excluded_extensions.clone();
                self.search_query = query.clone();
                self.last_searched_query = query.clone();
                self.request_repo_counts(repo.clone(), false);
                let node_kind_groups = self.filters.selected_node_kind_groups();
                let edge_kinds = self.filters.selected_edge_kinds();
                let max_nodes = self.filters.node_limit;
                let sort_by = self.focus_preset.sort_by();
                self.pending_request_masks =
                    Some((seq, self.filters.node_mask(), self.filters.edge_mask()));
                self.bridge.request(DataRequest::LoadFiltered {
                    repo,
                    node_kind_groups,
                    edge_kinds,
                    excluded_extensions,
                    query,
                    max_nodes,
                    sort_by,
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

        let mut promoted = false;
        let target_idx = if idx >= self.base_node_count {
            let promoted_node = self.nodes[idx].clone();
            let promoted_pos = self.layout.positions[idx];
            self.clear_uncovered();
            if let Some(&existing) = self.node_index.get(&promoted_node.id) {
                existing
            } else {
                let new_idx = self.nodes.len();
                if promoted_node.metrics.in_cycle {
                    self.cycle_nodes.push(new_idx);
                }
                self.node_index.insert(promoted_node.id.clone(), new_idx);
                self.nodes.push(promoted_node);
                self.degrees.push(0);
                self.radii.push(8.0);
                self.neighbors.push(Vec::new());
                self.incident_edges.push(Vec::new());
                self.layout.push_node(promoted_pos, true);
                self.base_node_count = self.nodes.len();
                self.rebuild_nodes_by_degree();
                promoted = true;
                new_idx
            }
        } else {
            self.clear_uncovered();
            idx
        };

        self.selected_node = Some(target_idx);
        if promoted {
            self.bump_graph_rev();
            self.bump_geometry();
        }

        self.last_selection_connections_instant = false;
        if let Some(node) = self.nodes.get(target_idx) {
            let id = node.id.clone();
            let repo_name = node.repo_name.clone();
            let file_path = node.file_path.clone();
            let kind = node.kind;
            if self.node_details.as_ref().map(|d| d.node_id.as_str()) != Some(id.as_str()) {
                self.node_details = None;
                self.details_loading_for = Some(id.clone());
                self.bridge.request(DataRequest::LoadNodeDetails {
                    node_id: id.clone(),
                    repo_name: Some(repo_name),
                    file_path: Some(file_path),
                    kind: Some(kind),
                });
            }

            if self.canvas_mode != CanvasMode::Flow && !self.is_in_neighborhood() {
                let edge_kinds = self.filters.selected_edge_kinds();
                if edge_kinds.is_empty()
                    || (!self.view_is_truncated && self.search_query.trim().is_empty())
                {
                    self.last_selection_connections_instant = true;
                } else {
                    self.selection_seq += 1;
                    let node_kinds = self.filters.selected_node_kinds_flat();
                    self.bridge.request(DataRequest::LoadNodeConnections {
                        node_id: id,
                        node_kinds,
                        edge_kinds,
                        excluded_extensions: self.excluded_extensions.clone(),
                        depth: self.filters.depth,
                        seq: self.selection_seq,
                    });
                }
            }
        }
    }

    fn focus_selected_node(&mut self, min_zoom: f32) {
        let Some(sel) = self.selected_node else {
            return;
        };
        if self.canvas_mode == CanvasMode::Flow {
            if let Some(node) = self.nodes.get(sel) {
                self.flow_root = Some(node.id.clone());
                self.flow_needs_fit = true;
            }
        } else if let Some(&pos) = self.layout.positions.get(sel) {
            self.camera.center = pos;
            self.camera.zoom = self.camera.zoom.max(min_zoom);
            self.auto_fit_layout = false;
        }
    }

    fn is_in_neighborhood(&self) -> bool {
        matches!(self.current_view, Some(ViewRequest::Neighborhood { .. }))
    }

    fn build_visibility_sig(&self) -> VisibilitySig {
        VisibilitySig {
            graph_rev: self.graph_rev,
            show_files: self.filters.show_files,
            show_classes: self.filters.show_classes,
            show_functions: self.filters.show_functions,
            show_components: self.filters.show_components,
            show_calls: self.filters.show_calls,
            show_imports: self.filters.show_imports,
            show_extends: self.filters.show_extends,
            hide_unconnected: self.filters.hide_unconnected,
            search_query: self.search_query.trim().to_string(),
            thresholds: self.thresholds.clone(),
            ext_rev: hash_string_set(&self.excluded_extensions),
            risk_rev: self.risk_rev,
            path_rev: hash_string_set(&self.active_path_nodes)
                ^ ((self.active_path_edges.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        }
    }

    fn ensure_visibility(&mut self) -> Arc<VisibilityCache> {
        let sig = self.build_visibility_sig();
        if self.vis_cache.sig.as_ref() == Some(&sig) {
            if self.vis_cache.pinned_selected == self.selected_node {
                return Arc::clone(&self.vis_cache);
            }
            if self.vis_cache.pinned_selected.is_none() {
                let already_visible = match self.selected_node {
                    None => true,
                    Some(sel) => {
                        self.vis_cache
                            .node_visible
                            .get(sel)
                            .copied()
                            .unwrap_or(false)
                            && self
                                .vis_cache
                                .node_matches
                                .get(sel)
                                .copied()
                                .unwrap_or(false)
                    }
                };
                if already_visible {
                    return Arc::clone(&self.vis_cache);
                }
            }
        }

        let (node_matches, node_visible, edge_visible, selected_was_pinned) =
            self.compute_visibility_detailed();
        let vis_nodes = node_visible.iter().filter(|&&v| v).count();
        let vis_edges = self
            .edges
            .iter()
            .enumerate()
            .filter(|(ei, e)| edge_visible[*ei] && node_visible[e.src] && node_visible[e.dst])
            .count();
        let vis_hash = visibility_hash(&node_visible, &edge_visible);

        let cache = Arc::new(VisibilityCache {
            sig: Some(sig),
            pinned_selected: if selected_was_pinned {
                self.selected_node
            } else {
                None
            },
            node_matches,
            node_visible,
            edge_visible,
            vis_nodes,
            vis_edges,
            vis_hash,
        });
        self.vis_cache = Arc::clone(&cache);
        cache
    }

    fn compute_visibility(&self) -> (Vec<bool>, Vec<bool>) {
        let (_, node_visible, edge_visible, _) = self.compute_visibility_detailed();
        (node_visible, edge_visible)
    }

    fn compute_visibility_detailed(&self) -> (Vec<bool>, Vec<bool>, Vec<bool>, bool) {
        let trimmed_query = self.search_query.trim();
        let search_active = !trimmed_query.is_empty();
        let thresholds_active = self.thresholds.is_active();
        let ext_filter_active = !self.excluded_extensions.is_empty();
        let risk_sel = self.risk_map_selection.as_ref();

        let mut node_base_match = vec![false; self.nodes.len()];
        let mut node_matches = vec![false; self.nodes.len()];
        let mut selected_was_pinned = false;
        for (i, node) in self.nodes.iter().enumerate() {
            let is_uncovered = i >= self.base_node_count;
            let is_selected = self.selected_node == Some(i);
            let other_pinned = self.active_path_nodes.contains(&node.id) || is_uncovered;
            let natural_match = if self.filters.allows_node(node.kind) {
                let query_ok = !search_active || fuzzy_match_node(trimmed_query, node).is_some();
                let thresh_ok = !thresholds_active || self.thresholds.matches(node);
                let risk_ok = risk_sel.is_none_or(|set| set.contains(&node.id));
                let base_ok = query_ok && thresh_ok && risk_ok;
                node_base_match[i] = base_ok;
                let ext_ok = !ext_filter_active
                    || !self
                        .excluded_extensions
                        .contains(&file_extension_label(&node.file_path));
                base_ok && ext_ok
            } else {
                false
            };

            if other_pinned || is_selected {
                if is_selected && !other_pinned && !natural_match {
                    selected_was_pinned = true;
                }
                node_base_match[i] = true;
                node_matches[i] = true;
            } else {
                node_matches[i] = natural_match;
            }
        }

        let mut edge_visible = vec![false; self.edges.len()];
        let mut connected_visible = vec![false; self.nodes.len()];

        for (ei, edge) in self.edges.iter().enumerate() {
            let in_path = self.active_path_edges.contains(&(edge.src, edge.dst));
            let is_uncovered_edge = ei >= self.base_edge_count;
            let allow_kind = self.filters.allows_edge(edge.kind);
            let allow = in_path
                || is_uncovered_edge
                || (allow_kind && node_matches[edge.src] && node_matches[edge.dst]);
            if allow {
                edge_visible[ei] = true;
                connected_visible[edge.src] = true;
                connected_visible[edge.dst] = true;
            } else if ext_filter_active
                && allow_kind
                && node_base_match[edge.src]
                && node_base_match[edge.dst]
            {
                connected_visible[edge.src] = true;
                connected_visible[edge.dst] = true;
            }
        }

        let enforce_connected = self.filters.hide_unconnected
            && self.filters.has_any_edge_filter()
            && !search_active
            && !thresholds_active
            && risk_sel.is_none();

        let mut node_visible = vec![false; self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            let is_uncovered = i >= self.base_node_count;
            let is_selected = self.selected_node == Some(i);
            let other_pinned = self.active_path_nodes.contains(&node.id) || is_uncovered;
            if other_pinned || is_selected {
                if is_selected && !other_pinned && enforce_connected && !connected_visible[i] {
                    selected_was_pinned = true;
                }
                node_visible[i] = true;
            } else if node_matches[i] {
                node_visible[i] = !enforce_connected || connected_visible[i];
            }
        }

        (node_matches, node_visible, edge_visible, selected_was_pinned)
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
        v.panel_fill = Color32::from_rgb(14, 20, 33);
        v.window_fill = Color32::from_rgb(14, 20, 33);
        v.extreme_bg_color = Color32::from_rgb(10, 15, 27);
        v.faint_bg_color = Color32::from_rgb(24, 34, 52);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(30, 41, 59));
        v.selection.bg_fill = Color32::from_rgb(30, 80, 118);
        v.window_corner_radius = CornerRadius::same(8);
        ctx.set_visuals(v);
    }

    pub fn render_ui(&mut self, ui: &mut egui::Ui) {
        let frame_start = Instant::now();
        let ctx = ui.ctx().clone();
        self.apply_dark_theme_once(&ctx);
        self.poll_background(&ctx);
        self.prepare_benchmarks_pre_frame(&ctx);

        if self.canvas_mode == CanvasMode::Graph
            && !self.is_interacting
            && self.layout.step(&self.edge_pairs)
        {
            self.bump_geometry();
            ctx.request_repaint();
        }
        self.is_interacting = false;

        let mut vis = self.ensure_visibility();

        self.render_top_bar(ui, &vis.node_visible);
        if self.render_left_filters(ui, &vis) {
            vis = self.ensure_visibility();
        }
        if self.selected_node.is_some() {
            self.render_right_inspector(ui);
        }
        match self.canvas_mode {
            CanvasMode::Graph => self.render_canvas(ui, &vis),
            CanvasMode::Flow => self.render_flow_canvas(ui, &vis.node_visible, &vis.edge_visible),
        }
        if self.risk_map_open {
            self.render_risk_map(ui, &vis.node_visible);
        } else {
            self.risk_map_hovered = None;
        }

        let frame_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        self.frame_count += 1;
        if self.recent_frame_ms.len() >= 256 {
            self.recent_frame_ms.remove(0);
        }
        self.recent_frame_ms.push(frame_ms);
        self.finish_benchmarks_post_frame(&ctx, frame_ms);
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
                        })
                        .response
                        .on_hover_text("Switch which indexed repository is shown on the canvas");
                    if let Some(r) = next_repo {
                        self.switch_repo(r);
                    }

                    let search_resp = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text("Fuzzy search visible filters...")
                                .desired_width(210.0),
                        )
                        .on_hover_text(
                            "Filter visible nodes by symbol or file path (press Enter to fit matches, Esc to clear)",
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

                    ui.separator();
                    ui.label(RichText::new("Color").weak().size(11.5))
                        .on_hover_text(
                            "Choose how nodes are colored on the canvas (by code kind or by risk/complexity/impact/cycles)",
                        );
                    let mut next_color_mode = self.color_mode;
                    egui::ComboBox::from_id_salt("color_mode_selector")
                        .selected_text(self.color_mode.label())
                        .width(105.0)
                        .show_ui(ui, |ui| {
                            for mode in [
                                ColorMode::Kind,
                                ColorMode::Hotspot,
                                ColorMode::Complexity,
                                ColorMode::MostHit,
                                ColorMode::Cycles,
                                ColorMode::SemanticCluster,
                            ] {
                                ui.selectable_value(&mut next_color_mode, mode, mode.label())
                                    .on_hover_text(mode.description());
                            }
                        })
                        .response
                        .on_hover_text(self.color_mode.description());
                    if next_color_mode != self.color_mode {
                        self.set_color_mode(next_color_mode);
                    }

                    let rm_label = if self.risk_map_open {
                        RichText::new("Risk Map").strong()
                    } else {
                        RichText::new("Risk Map")
                    };
                    if ui
                        .selectable_label(self.risk_map_open, rm_label)
                        .on_hover_text(
                            "Open a 2D Complexity vs Blast Radius scatter plot. Nodes in the red top-right Danger Quadrant are both hard to read and widely depended on.",
                        )
                        .clicked()
                    {
                        self.risk_map_open = !self.risk_map_open;
                    }

                    ui.separator();
                    let is_graph = self.canvas_mode == CanvasMode::Graph;
                    let is_flow = self.canvas_mode == CanvasMode::Flow;
                    if ui
                        .selectable_label(is_graph, RichText::new("Graph").size(11.5))
                        .on_hover_text("Interactive force-directed network graph")
                        .clicked()
                        && !is_graph
                    {
                        self.canvas_mode = CanvasMode::Graph;
                    }
                    if ui
                        .selectable_label(is_flow, RichText::new("Flow").size(11.5))
                        .on_hover_text(
                            "Left-to-right hierarchical call / dependency flow chart (DAG)",
                        )
                        .clicked()
                        && !is_flow
                    {
                        self.canvas_mode = CanvasMode::Flow;
                        if let Some(sel) = self.selected_node {
                            if let Some(node) = self.nodes.get(sel) {
                                self.flow_root = Some(node.id.clone());
                            }
                        }
                        self.flow_needs_fit = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button("Fit View")
                            .on_hover_text("Zoom and center the camera to fit all visible nodes")
                            .clicked()
                        {
                            match self.canvas_mode {
                                CanvasMode::Graph => {
                                    self.fit_visible(node_visible, self.last_canvas_rect);
                                    self.auto_fit_layout = self.layout.running;
                                }
                                CanvasMode::Flow => {
                                    self.fit_flow_view(self.last_canvas_rect);
                                }
                            }
                        }
                        let can_back = !self.history.is_empty();
                        if ui
                            .add_enabled(can_back, egui::Button::new("Back"))
                            .on_hover_text("Return to the previously inspected node")
                            .on_disabled_hover_text("Select nodes to build navigation history")
                            .clicked()
                        {
                            self.navigate_back();
                        }
                        ui.separator();
                        let prev_expand = self.expand_slider;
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
                        }
                    });
                });
            });
    }

    fn ensure_hot_list(&mut self, vis: &VisibilityCache) -> Arc<HotListCache> {
        let sig = HotListSig {
            vis_hash: vis.vis_hash,
            base_node_count: self.base_node_count,
            hot_list_sort: self.hot_list_sort,
            focus_preset: self.focus_preset,
            color_mode: self.color_mode,
        };
        if self.hot_list_cache.sig == Some(sig) {
            return Arc::clone(&self.hot_list_cache);
        }

        let top_indices: Vec<usize> = match self.hot_list_sort {
            HotListSort::Hits => self
                .base_hottest_order
                .iter()
                .copied()
                .filter(|&idx| {
                    idx < self.base_node_count
                        && vis.node_visible.get(idx).copied().unwrap_or(false)
                })
                .take(100)
                .collect(),
            HotListSort::Risk | HotListSort::Complex | HotListSort::Nesting => {
                let mut hot_indices: Vec<usize> = self
                    .base_hottest_order
                    .iter()
                    .copied()
                    .filter(|&idx| {
                        idx < self.base_node_count
                            && vis.node_visible.get(idx).copied().unwrap_or(false)
                    })
                    .collect();
                let cmp = |&a: &usize, &b: &usize| match self.hot_list_sort {
                    HotListSort::Hits => std::cmp::Ordering::Equal,
                    HotListSort::Risk => self.nodes[b]
                        .metrics
                        .hotspot_score
                        .total_cmp(&self.nodes[a].metrics.hotspot_score)
                        .then_with(|| {
                            self.nodes[b]
                                .metrics
                                .cognitive
                                .cmp(&self.nodes[a].metrics.cognitive)
                        })
                        .then_with(|| {
                            self.base_degrees
                                .get(b)
                                .copied()
                                .unwrap_or(0)
                                .cmp(&self.base_degrees.get(a).copied().unwrap_or(0))
                        }),
                    HotListSort::Complex => self.nodes[b]
                        .metrics
                        .cognitive
                        .cmp(&self.nodes[a].metrics.cognitive)
                        .then_with(|| {
                            self.nodes[b]
                                .metrics
                                .cyclomatic
                                .cmp(&self.nodes[a].metrics.cyclomatic)
                        })
                        .then_with(|| {
                            self.nodes[b]
                                .metrics
                                .hotspot_score
                                .total_cmp(&self.nodes[a].metrics.hotspot_score)
                        }),
                    HotListSort::Nesting => self.nodes[b]
                        .metrics
                        .max_nesting
                        .cmp(&self.nodes[a].metrics.max_nesting)
                        .then_with(|| {
                            self.nodes[b]
                                .metrics
                                .cognitive
                                .cmp(&self.nodes[a].metrics.cognitive)
                        }),
                };
                if hot_indices.len() > 100 {
                    hot_indices.select_nth_unstable_by(100, cmp);
                    hot_indices.truncate(100);
                }
                hot_indices.sort_by(cmp);
                hot_indices
            }
        };

        let entries: Vec<HotListEntry> = top_indices
            .into_iter()
            .map(|idx| {
                let n = &self.nodes[idx];
                let m = &n.metrics;
                let deg = self.base_degrees.get(idx).copied().unwrap_or(0);
                let (badge, badge_color) = match self.hot_list_sort {
                    HotListSort::Hits => (
                        if m.impact_count > 0 {
                            format!("{}", m.impact_count + m.fan_in)
                        } else {
                            format!("{deg}")
                        },
                        None,
                    ),
                    HotListSort::Risk => (
                        format!("{:.0}", m.hotspot_score),
                        Some(hotspot_severity_color(m.hotspot_score)),
                    ),
                    HotListSort::Complex => (
                        format!("C:{}", m.cognitive),
                        Some(complexity_severity_color(m.cognitive)),
                    ),
                    HotListSort::Nesting => (
                        format!("D:{}", m.max_nesting),
                        Some(nesting_severity_color(m.max_nesting)),
                    ),
                };
                HotListEntry {
                    idx,
                    name: node_label_text(n).to_string(),
                    color: self.node_color(n),
                    badge,
                    badge_color,
                }
            })
            .collect();

        let cache = Arc::new(HotListCache {
            sig: Some(sig),
            entries,
        });
        self.hot_list_cache = Arc::clone(&cache);
        cache
    }

    fn format_hot_node_tooltip(&self, idx: usize) -> String {
        let Some(n) = self.nodes.get(idx) else {
            return String::new();
        };
        let m = &n.metrics;
        let (verdict, _, _) = node_health_summary(n, self.focus_preset, self.color_mode);
        format!(
            "{} ({})\n{} — Risk {:.1}/100 ({})\nBlast radius: {} upstream ({} direct callers/importers)\nComplexity: Cog {} · {} paths · Nest {} deep{}",
            n.qualified_name,
            n.file_path,
            verdict,
            m.hotspot_score,
            hotspot_tier_label(m.hotspot_score),
            m.impact_count,
            m.fan_in,
            m.cognitive,
            m.cyclomatic,
            m.max_nesting,
            if m.in_cycle {
                format!("\nIn a {}-node circular dependency loop", m.cycle_size)
            } else {
                String::new()
            }
        )
    }

    fn render_left_filters(&mut self, ui: &mut egui::Ui, vis: &VisibilityCache) -> bool {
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

        let hottest = self.ensure_hot_list(vis);

        let expanded_connections: Vec<(usize, String, String, Color32, &'static str)> =
            if let Some(exp_idx) = self.expanded_hot_node {
                if exp_idx < self.nodes.len() {
                    let mut edge_kind_by_nbr: HashMap<usize, EdgeKind> = HashMap::new();
                    if let Some(inc) = self.incident_edges.get(exp_idx) {
                        for &ei in inc {
                            let e = &self.edges[ei];
                            if e.src == exp_idx {
                                edge_kind_by_nbr.entry(e.dst).or_insert(e.kind);
                            } else if e.dst == exp_idx {
                                edge_kind_by_nbr.entry(e.src).or_insert(e.kind);
                            }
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

        let mut next_focus_chosen: Option<FocusPreset> = None;
        let mut thresholds_changed = false;
        let mut ext_filter_changed = false;
        let mut slider_dragging = false;
        let mut clicked_hot_idx: Option<usize> = None;
        let mut toggled_hot_arrow_idx: Option<usize> = None;
        let mut clicked_conn_idx: Option<usize> = None;

        let repo_extensions: Vec<(String, usize)> = self
            .category_counts
            .as_ref()
            .filter(|c| !c.file_extensions.is_empty())
            .map(|c| c.file_extensions.clone())
            .unwrap_or_else(|| {
                let mut seen: HashMap<String, HashSet<&str>> = HashMap::new();
                for n in &self.nodes {
                    seen.entry(file_extension_label(&n.file_path))
                        .or_default()
                        .insert(n.file_path.as_str());
                }
                let mut list: Vec<(String, usize)> =
                    seen.into_iter().map(|(k, v)| (k, v.len())).collect();
                list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                list
            });

        egui::Panel::left("graph_filters")
            .default_size(270.0)
            .size_range(246.0..=420.0)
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

                ui.label(RichText::new("Show Nodes").weak().size(11.5))
                    .on_hover_text("Toggle which code element types are included on the graph");
                ui.add_space(4.0);
                color_checkbox(
                    ui,
                    &mut self.filters.show_files,
                    &files_label,
                    NodeCategory::Files.color(),
                    "Show source files and modules",
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_classes,
                    &classes_label,
                    NodeCategory::Classes.color(),
                    "Show classes, structs, traits, interfaces, enums, and type definitions",
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_functions,
                    &functions_label,
                    NodeCategory::Functions.color(),
                    "Show functions and methods",
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_components,
                    &components_label,
                    NodeCategory::Components.color(),
                    "Show UI components (e.g., React/JSX components)",
                );

                if !repo_extensions.is_empty() {
                    ui.add_space(6.0);
                    let total_exts = repo_extensions.len();
                    let active_exts = repo_extensions
                        .iter()
                        .filter(|(ext, _)| !self.excluded_extensions.contains(ext))
                        .count();
                    let arrow = if self.file_types_open { "v" } else { ">" };
                    let ft_label = if active_exts == total_exts {
                        format!("{arrow} File Types ({total_exts})")
                    } else {
                        format!("{arrow} File Types ({active_exts}/{total_exts})")
                    };
                    ui.horizontal(|ui| {
                        let text = if active_exts < total_exts {
                            RichText::new(ft_label)
                                .color(Color32::from_rgb(56, 189, 248))
                                .size(11.0)
                        } else {
                            RichText::new(ft_label).weak().size(11.0)
                        };
                        if ui
                            .selectable_label(false, text)
                            .on_hover_text(
                                "Filter the graph in real time by file extension. All extensions in this repo are checked by default; uncheck any extension to hide its nodes and edges.",
                            )
                            .clicked()
                        {
                            self.file_types_open = !self.file_types_open;
                        }
                        if active_exts < total_exts {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .small_button("Reset")
                                    .on_hover_text("Re-check all file extensions")
                                    .clicked()
                                {
                                    self.excluded_extensions.clear();
                                    ext_filter_changed = true;
                                }
                            });
                        }
                    });
                    if self.file_types_open {
                        ui.indent("file_types_accordion_indent", |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if ui
                                    .small_button("Select All")
                                    .on_hover_text("Check every file extension")
                                    .clicked()
                                    && !self.excluded_extensions.is_empty()
                                {
                                    self.excluded_extensions.clear();
                                    ext_filter_changed = true;
                                }
                                if ui
                                    .small_button("Select None")
                                    .on_hover_text(
                                        "Uncheck all file extensions so you can pick just one or two",
                                    )
                                    .clicked()
                                {
                                    for (ext, _) in &repo_extensions {
                                        if self.excluded_extensions.insert(ext.clone()) {
                                            ext_filter_changed = true;
                                        }
                                    }
                                }
                            });
                            ui.add_space(2.0);
                            egui::ScrollArea::vertical()
                                .id_salt("file_types_scroll")
                                .max_height(130.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for (ext, count) in &repo_extensions {
                                        let mut checked = !self.excluded_extensions.contains(ext);
                                        let prev_checked = checked;
                                        ui.checkbox(&mut checked, format!("{ext} ({count})"))
                                            .on_hover_text(format!(
                                                "Show or hide nodes from {ext} files ({count} file{} in repo)",
                                                if *count == 1 { "" } else { "s" }
                                            ));
                                        if checked != prev_checked {
                                            if checked {
                                                self.excluded_extensions.remove(ext);
                                            } else {
                                                self.excluded_extensions.insert(ext.clone());
                                            }
                                            ext_filter_changed = true;
                                        }
                                    }
                                });
                        });
                    }
                }

                ui.add_space(10.0);
                let slider_max = self.max_available_nodes();
                if self.filters.node_limit > slider_max {
                    self.filters.node_limit = slider_max;
                }

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Max Nodes").weak().size(11.5)).on_hover_text(
                        "Cap how many top-ranked nodes are loaded on the canvas (ranked by your active FOCUS preset)",
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} / {}", self.filters.node_limit, slider_max))
                                .strong()
                                .size(11.5),
                        );
                    });
                });
                ui.add_space(2.0);
                let slider_resp = ui
                    .add_enabled(
                        slider_max > 0,
                        egui::Slider::new(&mut self.filters.node_limit, 0..=slider_max)
                            .show_value(false)
                            .clamping(egui::SliderClamping::Always),
                    )
                    .on_hover_text(
                        "Drag to show fewer or more top-ranked nodes (keeps the graph responsive on large repos)",
                    );
                if slider_resp.changed() {
                    self.desired_node_limit = self.filters.node_limit;
                }
                slider_dragging = slider_resp.dragged();

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if ui
                        .small_button("0")
                        .on_hover_text("Hide all nodes on canvas")
                        .clicked()
                    {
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
                            .on_hover_text(format!("Load up to {preset} top-ranked nodes"))
                            .clicked()
                        {
                            self.desired_node_limit = preset;
                            self.filters.node_limit = target;
                        }
                    }
                    if ui
                        .add_enabled(slider_max > 0, egui::Button::new("All").small())
                        .on_hover_text("Load every node matching the active filters")
                        .clicked()
                    {
                        self.desired_node_limit = usize::MAX;
                        self.filters.node_limit = slider_max;
                    }
                });

                ui.add_space(10.0);
                ui.label(RichText::new("Show Edges").weak().size(11.5))
                    .on_hover_text("Toggle which dependency arrows are drawn between nodes");
                ui.add_space(4.0);
                color_checkbox(
                    ui,
                    &mut self.filters.show_calls,
                    &calls_label,
                    EdgeCategory::Calls.swatch_color(),
                    "Show function/method calls and JSX component render edges",
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_imports,
                    &imports_label,
                    EdgeCategory::Imports.swatch_color(),
                    "Show file/module import and re-export dependency edges",
                );
                color_checkbox(
                    ui,
                    &mut self.filters.show_extends,
                    &extends_label,
                    EdgeCategory::Extends.swatch_color(),
                    "Show class inheritance, interface implementation, and trait edges",
                );

                ui.add_space(10.0);
                ui.checkbox(&mut self.filters.hide_unconnected, "Hide unconnected")
                    .on_hover_text(
                        "Hide isolated nodes that have no visible dependency edges on the current canvas",
                    );

                ui.add_space(8.0);
                ui.label(RichText::new("FOCUS").weak().size(11.0))
                    .on_hover_text(
                        "Quick lenses that rank, color, and size nodes by risk, complexity, impact, or dependency cycles",
                    );
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                    for preset in [
                        FocusPreset::All,
                        FocusPreset::Hotspots,
                        FocusPreset::Complex,
                        FocusPreset::MostHit,
                        FocusPreset::Cycles,
                    ] {
                        let active = self.focus_preset == preset;
                        if ui
                            .selectable_label(active, RichText::new(preset.label()).size(11.0))
                            .on_hover_text(preset.description())
                            .clicked()
                            && !active
                        {
                            next_focus_chosen = Some(preset);
                        }
                    }
                });

                let prev_thresholds = self.thresholds.clone();
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let arrow = if self.thresholds_open { "v" } else { ">" };
                    let label = if self.thresholds.is_active() {
                        format!("{arrow} Thresholds (active)")
                    } else {
                        format!("{arrow} Thresholds")
                    };
                    if ui
                        .selectable_label(false, RichText::new(label).weak().size(11.0))
                        .on_hover_text(
                            "Filter the canvas to only show nodes meeting minimum complexity, nesting, fan-in, or cycle rules",
                        )
                        .clicked()
                    {
                        self.thresholds_open = !self.thresholds_open;
                    }
                    if self.thresholds.is_active() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .small_button("Clear")
                                .on_hover_text("Reset all metric threshold filters back to 0")
                                .clicked()
                            {
                                self.thresholds = MetricThresholds::default();
                            }
                        });
                    }
                });
                if self.thresholds_open {
                    ui.indent("metric_thresholds_indent", |ui| {
                        ui.spacing_mut().slider_width = 100.0;
                        ui.add(
                            egui::Slider::new(&mut self.thresholds.min_cognitive, 0..=60)
                                .prefix("Cog >= "),
                        )
                        .on_hover_text(
                            "Minimum Cognitive Complexity (branches weighted by nesting depth; >= 15 is usually hard to follow)",
                        );
                        ui.add(
                            egui::Slider::new(&mut self.thresholds.min_cyclomatic, 0..=40)
                                .prefix("Cyc >= "),
                        )
                        .on_hover_text(
                            "Minimum Cyclomatic Complexity (number of independent code paths; >= 10 means many branches to test)",
                        );
                        ui.add(
                            egui::Slider::new(&mut self.thresholds.min_nesting, 0..=8)
                                .prefix("Nest >= "),
                        )
                        .on_hover_text(
                            "Minimum max nesting depth (levels of if/loop/try/match nested inside one another)",
                        );
                        ui.add(
                            egui::Slider::new(&mut self.thresholds.min_fan_in, 0..=40)
                                .prefix("In >= "),
                        )
                        .on_hover_text(
                            "Minimum Fan-in (number of direct callers or importers pointing at this node)",
                        );
                        ui.checkbox(&mut self.thresholds.cycles_only, "Cycles only")
                            .on_hover_text(
                                "Only show nodes that belong to a circular dependency loop (2+ mutually dependent nodes)",
                            );
                    });
                }
                if prev_thresholds != self.thresholds {
                    thresholds_changed = true;
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("HOTTEST NODES").strong().size(11.5))
                        .on_hover_text(
                            "Top visible nodes ranked by the selected metric. Click a row to focus and inspect it, or use the arrow to expand connections.",
                        );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("hot_list_sort_selector")
                            .selected_text(RichText::new(self.hot_list_sort.label()).size(10.5))
                            .width(68.0)
                            .show_ui(ui, |ui| {
                                for s in [
                                    HotListSort::Hits,
                                    HotListSort::Risk,
                                    HotListSort::Complex,
                                    HotListSort::Nesting,
                                ] {
                                    ui.selectable_value(&mut self.hot_list_sort, s, s.label())
                                        .on_hover_text(s.description());
                                }
                            })
                            .response
                            .on_hover_text(self.hot_list_sort.description());
                    });
                });
                ui.add_space(4.0);

                if hottest.entries.is_empty() {
                    ui.label(RichText::new("No visible nodes").weak().size(11.0));
                } else {
                    let row_height = ui.spacing().interact_size.y.max(18.0);
                    let scroll = egui::ScrollArea::vertical()
                        .id_salt("hottest_nodes_scroll")
                        .auto_shrink([false, false]);
                    let mut render_hot_row = |ui: &mut egui::Ui, entry: &HotListEntry| {
                        let idx = entry.idx;
                        let is_sel = self.selected_node == Some(idx);
                        let is_expanded = self.expanded_hot_node == Some(idx);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let arrow = if is_expanded { "v" } else { ">" };
                            let arrow_resp = ui
                                .add(
                                    egui::Button::new(RichText::new(arrow).weak().size(10.0))
                                        .frame(false)
                                        .min_size(Vec2::splat(16.0)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(if is_expanded {
                                    "Collapse connections"
                                } else {
                                    "Expand connections"
                                });
                            if arrow_resp.clicked() {
                                toggled_hot_arrow_idx = Some(idx);
                            }
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter()
                                .circle_filled(dot_rect.center(), 3.5, entry.color);

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut rt = RichText::new(&entry.badge).size(10.5);
                                if let Some(c) = entry.badge_color {
                                    rt = rt.color(c).strong();
                                } else {
                                    rt = rt.weak();
                                }
                                ui.label(rt);
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    let resp = ui
                                        .add(
                                            egui::Button::selectable(
                                                is_sel,
                                                RichText::new(entry.name.as_str()).size(11.5),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_ui(|ui| {
                                            ui.label(self.format_hot_node_tooltip(idx));
                                        });
                                    if resp.clicked() {
                                        clicked_hot_idx = Some(idx);
                                    }
                                });
                            });
                        });
                    };

                    if self.expanded_hot_node.is_none() {
                        scroll.show_rows(ui, row_height, hottest.entries.len(), |ui, row_range| {
                            for entry in &hottest.entries[row_range] {
                                render_hot_row(ui, entry);
                            }
                        });
                    } else {
                        scroll.show(ui, |ui| {
                            for entry in &hottest.entries {
                                let idx = entry.idx;
                                let is_expanded = self.expanded_hot_node == Some(idx);
                                render_hot_row(ui, entry);

                                if is_expanded {
                                    ui.indent(Id::unique(("hot_acc", idx)), |ui| {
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
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    let (dr, _) = ui.allocate_exact_size(
                                                        Vec2::splat(7.0),
                                                        Sense::hover(),
                                                    );
                                                    ui.painter()
                                                        .circle_filled(dr.center(), 3.0, *ccolor);
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(*ctag)
                                                                    .weak()
                                                                    .size(9.5),
                                                            );
                                                            ui.with_layout(
                                                                Layout::left_to_right(Align::Center),
                                                                |ui| {
                                                                    let resp = ui
                                                                        .add(
                                                                            egui::Button::selectable(
                                                                                false,
                                                                                RichText::new(
                                                                                    cname.as_str(),
                                                                                )
                                                                                .size(11.0),
                                                                            )
                                                                            .truncate(),
                                                                        )
                                                                        .on_hover_text(ctip);
                                                                    if resp.clicked() {
                                                                        clicked_conn_idx =
                                                                            Some(*cidx);
                                                                    }
                                                                },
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
                }
            });

        if let Some(idx) = toggled_hot_arrow_idx {
            if self.expanded_hot_node == Some(idx) {
                self.expanded_hot_node = None;
            } else {
                self.expanded_hot_node = Some(idx);
            }
        }
        if let Some(idx) = clicked_hot_idx {
            self.select_node_index(idx);
            self.focus_selected_node(0.35);
        } else if let Some(cidx) = clicked_conn_idx {
            self.select_node_index(cidx);
            self.focus_selected_node(0.45);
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

        let user_changed_limit = prev.node_limit != self.filters.node_limit;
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
        if ext_filter_changed {
            self.selected_node = None;
            self.hovered_node = None;
            self.dragging_node = None;
            self.node_details = None;
            self.details_loading_for = None;
            self.expanded_hot_node = None;
            self.picking_path_from = None;
            self.risk_map_selection = None;
            self.risk_rev = self.risk_rev.wrapping_add(1);
            self.risk_map_drag_start = None;
            self.risk_map_hovered = None;
            self.expand_slider = 0.0;
            self.clear_uncovered();
            self.clear_path();
            if let Some(repo) = self.selected_repo.clone() {
                self.request_repo_counts(repo, true);
            }
            self.bump_geometry();
        }
        if hide_changed || thresholds_changed {
            if let Some(ViewRequest::Filtered { filters, .. }) = self.current_view.as_mut() {
                filters.hide_unconnected = self.filters.hide_unconnected;
            }
            self.needs_fit = true;
            self.auto_fit_layout = self.layout.running;
            self.bump_geometry();
        }

        if let Some(preset) = next_focus_chosen {
            self.set_focus_preset(preset);
        }

        let limit_committed =
            !slider_dragging && self.filters.node_limit != self.last_loaded_limit;

        let mut client_filtered = false;
        if !ext_filter_changed && (checkboxes_changed || limit_committed) && !self.is_in_neighborhood() {
            if !user_changed_limit && self.can_apply_filters_client_side() {
                self.apply_filters_client_side();
                client_filtered = true;
            } else {
                self.request_filtered_graph(false);
            }
        }

        hide_changed || thresholds_changed || ext_filter_changed || client_filtered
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
                    if ui
                        .button("Callers")
                        .on_hover_text(
                            "Show only upstream nodes that call or import this node (up to Spread Depth hops)",
                        )
                        .clicked()
                    {
                        action_drill = Some(DrillMode::Callers);
                    }
                    if ui
                        .button("Callees")
                        .on_hover_text(
                            "Show only downstream nodes that this node calls or imports (up to Spread Depth hops)",
                        )
                        .clicked()
                    {
                        action_drill = Some(DrillMode::Callees);
                    }
                    if ui
                        .button("Isolate")
                        .on_hover_text(
                            "Hide everything except this node and its connected neighbors (up to Spread Depth hops)",
                        )
                        .clicked()
                    {
                        action_drill = Some(DrillMode::Isolate);
                    }
                    if self.picking_path_from.as_deref() == Some(node.id.as_str()) {
                        if ui
                            .button("Cancel Path")
                            .on_hover_text("Cancel choosing a target node for path finding")
                            .clicked()
                        {
                            cancel_path_pick = true;
                        }
                    } else if ui
                        .button("Find Path...")
                        .on_hover_text(
                            "Click a second node on the canvas to highlight the shortest call/import chain between them",
                        )
                        .clicked()
                    {
                        start_path_pick = true;
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Spread Depth:").weak().size(11.5))
                        .on_hover_text(
                            "How many hops away to expand when using Callers, Callees, or Isolate",
                        );
                    for d in [1usize, 2, 3, 4] {
                        if ui
                            .selectable_label(self.filters.depth == d, format!("{d}"))
                            .on_hover_text(format!(
                                "Expand up to {d} hop{} away from the selected node",
                                if d == 1 { "" } else { "s" }
                            ))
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
                        Color32::from_rgb(223, 138, 95),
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
                        let card_frame = Frame::NONE
                            .fill(Color32::from_rgb(15, 23, 42))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(38, 52, 74)))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8));

                        let m = &node.metrics;
                        let has_any_metrics = m.sloc > 0
                            || m.cyclomatic > 0
                            || m.cognitive > 0
                            || m.fan_in > 0
                            || m.fan_out > 0
                            || m.impact_count > 0
                            || m.in_cycle
                            || m.hotspot_score > 0.0;
                        if has_any_metrics {
                            let (verdict, verdict_color, diagnosis) =
                                node_health_summary(&node, self.focus_preset, self.color_mode);
                            let is_file = node.kind == NodeKind::File;
                            let in_word = if is_file { "imported by" } else { "called by" };
                            let out_word = if is_file { "imports" } else { "calls" };
                            card_frame.show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(verdict)
                                            .strong()
                                            .color(verdict_color)
                                            .size(12.0),
                                    );
                                    if m.in_cycle {
                                        ui.colored_label(
                                            Color32::from_rgb(224, 108, 117),
                                            RichText::new(format!("[Cycle: {}]", m.cycle_size))
                                                .strong()
                                                .size(11.0),
                                        )
                                        .on_hover_text(
                                            "Circular dependency: this node is part of a loop of files or symbols that depend on each other (detected via Tarjan SCC).",
                                        );
                                    }
                                });
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new(diagnosis)
                                        .color(Color32::from_rgb(203, 213, 225))
                                        .size(11.0),
                                );
                                ui.add_space(6.0);

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Hotspot Risk:").weak().size(11.0))
                                        .on_hover_text(
                                            "Overall change-risk score from 0 to 100. Combines how complex the code is with how many other nodes depend on it, plus a 1.22x boost if it sits in a dependency cycle.",
                                        );
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.1}/100 ({})",
                                            m.hotspot_score,
                                            hotspot_tier_label(m.hotspot_score)
                                        ))
                                        .strong()
                                        .color(hotspot_severity_color(m.hotspot_score))
                                        .size(11.0),
                                    )
                                    .on_hover_text(
                                        "0-14 Low · 15-34 Mild · 35-64 Moderate · 65-100 High Risk",
                                    );
                                });

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Blast Radius:").weak().size(11.0))
                                        .on_hover_text(
                                            "Ripple effect: total number of upstream nodes (up to 5 hops away) that directly or indirectly depend on this node. Higher means a bug or breaking change here affects more of the app.",
                                        );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} upstream node{}",
                                            m.impact_count,
                                            if m.impact_count == 1 { "" } else { "s" }
                                        ))
                                        .size(11.0),
                                    )
                                    .on_hover_text(
                                        "Calculated by walking callers/importers backward up to 5 hops.",
                                    );
                                });

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Direct Usage:").weak().size(11.0))
                                        .on_hover_text(
                                            "Immediate connections: how many nodes directly depend on this one (Fan-in) vs how many it directly depends on (Fan-out).",
                                        );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {} · {} {}",
                                            m.fan_in, in_word, m.fan_out, out_word
                                        ))
                                        .size(11.0),
                                    );
                                });

                                let readability_val = if node.kind.is_container() && m.symbol_count > 0 {
                                    format!(
                                        "Hardest symbol Cog {} (Sum {} across {} syms) · {} paths · Nest {}",
                                        m.cognitive,
                                        m.total_cognitive,
                                        m.symbol_count,
                                        m.cyclomatic,
                                        m.max_nesting
                                    )
                                } else {
                                    format!(
                                        "Cog {} · {} path{} · Nest {} deep",
                                        m.cognitive,
                                        m.cyclomatic,
                                        if m.cyclomatic == 1 { "" } else { "s" },
                                        m.max_nesting
                                    )
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Complexity:").weak().size(11.0))
                                        .on_hover_text(
                                            "How hard the code is to read and test:\n• Cog (Cognitive): branches weighted by nesting depth (<12 easy, 12-24 moderate, 25+ hard)\n• Paths (Cyclomatic): independent execution branches to test\n• Nest: deepest nested if/loop/try/match level",
                                        );
                                    ui.label(
                                        RichText::new(readability_val)
                                            .color(complexity_severity_color(m.cognitive))
                                            .size(11.0),
                                    )
                                    .on_hover_text(
                                        "Cognitive Complexity penalizes deeply nested conditionals and loops more heavily than flat code.",
                                    );
                                });

                                let size_val = if node.kind.is_container() && m.symbol_count > 0 {
                                    format!("{} lines · {} symbols", m.sloc, m.symbol_count)
                                } else if m.param_count > 0 {
                                    format!("{} lines · {} params", m.sloc, m.param_count)
                                } else {
                                    format!("{} lines", m.sloc)
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new("Size & Hub:").weak().size(11.0))
                                        .on_hover_text(
                                            "Non-blank source lines of code (SLOC), parameter/symbol count, and Hub Centrality (PageRank: 1.0 is average; higher means heavily referenced by other important nodes).",
                                        );
                                    ui.label(
                                        RichText::new(format!(
                                            "{size_val} · Centrality {:.1}",
                                            m.pagerank
                                        ))
                                        .weak()
                                        .size(11.0),
                                    )
                                    .on_hover_text(
                                        "PageRank centrality: ~1.0 is average. Values >2.0 indicate a core hub referenced by other important code.",
                                    );
                                });
                            });
                            ui.add_space(6.0);
                        }

                        // High-level overview card: full path, lines/size, repo, connections.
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
                                    let mut sorted_children: Vec<&GraphNode> =
                                        d.children.iter().collect();
                                    let any_child_risk = sorted_children.iter().any(|c| {
                                        c.metrics.hotspot_score > 0.0 || c.metrics.cognitive > 0
                                    });
                                    if any_child_risk {
                                        sorted_children.sort_by(|a, b| {
                                            b.metrics
                                                .hotspot_score
                                                .total_cmp(&a.metrics.hotspot_score)
                                                .then_with(|| {
                                                    b.metrics.cognitive.cmp(&a.metrics.cognitive)
                                                })
                                                .then_with(|| a.start_line.cmp(&b.start_line))
                                        });
                                    }
                                    for child in sorted_children {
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
                                            let tip = format!(
                                                "{}\nHotspot {:.1} | Cog {} | Cyc {} | Nest {} | In {}",
                                                child
                                                    .signature
                                                    .as_deref()
                                                    .unwrap_or(&child.qualified_name),
                                                child.metrics.hotspot_score,
                                                child.metrics.cognitive,
                                                child.metrics.cyclomatic,
                                                child.metrics.max_nesting,
                                                child.metrics.fan_in,
                                            );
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
                                            if child.metrics.cognitive > 0
                                                || child.metrics.hotspot_score > 0.0
                                            {
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        ui.colored_label(
                                                            complexity_severity_color(
                                                                child.metrics.cognitive,
                                                            ),
                                                            RichText::new(format!(
                                                                "C:{}",
                                                                child.metrics.cognitive
                                                            ))
                                                            .size(10.0),
                                                        );
                                                    },
                                                );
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
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(code).font(egui::FontId::monospace(12.0)),
                                            )
                                            .selectable(true),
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
                        excluded_extensions: self.excluded_extensions.clone(),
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

    fn all_visible_in_rect(&self, visible: &[bool], rect: Rect, margin: f32) -> bool {
        let inner = rect.shrink(margin);
        if !inner.is_positive() {
            return true;
        }
        for (i, &pos) in self.layout.positions.iter().enumerate() {
            if !visible.get(i).copied().unwrap_or(false) {
                continue;
            }
            let screen = self.camera.world_to_screen(pos, rect);
            if !inner.contains(screen) {
                return false;
            }
        }
        true
    }

    fn render_canvas(&mut self, ui: &mut egui::Ui, vis: &VisibilityCache) {
        let canvas_bg = Color32::from_rgb(9, 14, 26);

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(canvas_bg))
            .show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                let rect_resized = (rect.size() - self.last_canvas_rect.size()).length_sq() > 1.0;
                self.last_canvas_rect = rect;

                if !self.needs_fit && rect_resized {
                    self.auto_fit_layout = false;
                }

                if rect.width() > 10.0 && rect.height() > 10.0 {
                    if self.needs_fit {
                        self.fit_visible(&vis.node_visible, rect);
                        self.needs_fit = false;
                        if !self.layout.running {
                            self.auto_fit_layout = false;
                        }
                    } else if self.auto_fit_layout {
                        if !self.all_visible_in_rect(&vis.node_visible, rect, 12.0) {
                            self.fit_visible(&vis.node_visible, rect);
                        }
                        if !self.layout.running {
                            self.auto_fit_layout = false;
                        }
                    }
                }

                let response = ui.allocate_rect(rect, Sense::click_and_drag());
                self.handle_canvas_input(ui, rect, &response, &vis.node_visible);

                let painter = ui.painter_at(rect);
                self.paint_graph(&painter, rect, vis);
                self.render_canvas_hud(ui, rect, vis);
            });
    }

    fn handle_canvas_input(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        response: &egui::Response,
        node_visible: &[bool],
    ) {
        let pointer_pos = response.hover_pos().or(self.simulated_hover_pos);
        let need_hit = pointer_pos.is_some()
            || response.double_clicked_by(PointerButton::Primary)
            || response.clicked_by(PointerButton::Primary);
        if need_hit {
            self.spatial_grid
                .ensure_built(&self.layout.positions, self.geometry_rev);
        }
        if self.dragging_node.is_none() {
            let hit_start = Instant::now();
            self.hovered_node = pointer_pos.and_then(|pos| {
                self.spatial_grid.hit_test(
                    pos,
                    rect,
                    &self.camera,
                    &self.layout.positions,
                    &self.radii,
                    node_visible,
                )
            });
            if pointer_pos.is_some() {
                self.last_hit_test_us = hit_start.elapsed().as_secs_f64() * 1_000_000.0;
            }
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
                if let Some(hit) = self.spatial_grid.hit_test(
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
                if idx < self.layout.positions.len() {
                    self.layout.move_node(idx, delta / self.camera.zoom);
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
                if let Some(hit) = self.spatial_grid.hit_test(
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
                if let Some(hit) = self.spatial_grid.hit_test(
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
        spotlight_neighbors: Option<&HashSet<usize>>,
        min_node_px: f32,
        max_general: usize,
    ) -> Vec<(usize, Pos2, f32, bool)> {
        let visible_rect = rect.expand(16.0);
        let mut seen: HashSet<usize> = HashSet::new();
        let mut out: Vec<(usize, Pos2, f32, bool)> = Vec::new();
        let mut general_added = 0usize;

        let push_node = |seen: &mut HashSet<usize>,
                         out: &mut Vec<(usize, Pos2, f32, bool)>,
                         idx: usize,
                         is_priority: bool|
         -> bool {
            if idx >= self.nodes.len() || !node_visible[idx] || !seen.insert(idx) {
                return false;
            }
            let pos = self
                .camera
                .world_to_screen(self.layout.positions[idx], rect);
            if !visible_rect.contains(pos) {
                return false;
            }
            let radius = (self.radii[idx] * self.camera.zoom).clamp(min_node_px, 24.0);
            out.push((idx, pos, radius, is_priority));
            true
        };

        if let Some(hov) = self.hovered_node {
            push_node(&mut seen, &mut out, hov, true);
        }
        if let Some(sel) = self.selected_node {
            if self.hovered_node.is_none() || self.hovered_node == Some(sel) {
                push_node(&mut seen, &mut out, sel, true);
            }
        }
        if !self.active_path_nodes.is_empty() {
            let mut path_indices: Vec<usize> = self
                .active_path_nodes
                .iter()
                .filter_map(|id| self.node_index.get(id).copied())
                .collect();
            path_indices.sort_by(|&a, &b| self.degrees[b].cmp(&self.degrees[a]));
            for idx in path_indices {
                push_node(&mut seen, &mut out, idx, true);
            }
        }
        if let Some(spot) = spotlight {
            if let Some(adj) = self.neighbors.get(spot) {
                let mut sorted_adj = adj.clone();
                if sorted_adj.len() > 160 {
                    sorted_adj.select_nth_unstable_by(160, |&a, &b| {
                        self.degrees[b].cmp(&self.degrees[a])
                    });
                    sorted_adj.truncate(160);
                }
                sorted_adj.sort_unstable_by(|&a, &b| self.degrees[b].cmp(&self.degrees[a]));
                for nidx in sorted_adj {
                    push_node(&mut seen, &mut out, nidx, true);
                }
            }
        }
        if let Some(set) = spotlight_neighbors {
            if set.len() > seen.len() {
                let mut rest: Vec<usize> = set
                    .iter()
                    .copied()
                    .filter(|idx| !seen.contains(idx))
                    .collect();
                if rest.len() > 160 {
                    rest.select_nth_unstable_by(160, |&a, &b| {
                        self.degrees[b].cmp(&self.degrees[a])
                    });
                    rest.truncate(160);
                }
                rest.sort_unstable_by(|&a, &b| self.degrees[b].cmp(&self.degrees[a]));
                for nidx in rest {
                    push_node(&mut seen, &mut out, nidx, true);
                }
            }
        }
        if max_general > 0 {
            for &idx in &self.nodes_by_degree {
                if push_node(&mut seen, &mut out, idx, false) {
                    general_added += 1;
                    if general_added >= max_general {
                        break;
                    }
                }
            }
        }

        out
    }

    fn paint_graph(&mut self, painter: &egui::Painter, rect: Rect, vis: &VisibilityCache) {
        let node_visible = &vis.node_visible;
        let edge_visible = &vis.edge_visible;
        let vis_nodes = vis.vis_nodes;
        let vis_edges = vis.vis_edges;

        let spotlight = self.hovered_node.or(self.selected_node);
        let has_path = !self.active_path_nodes.is_empty();
        let spotlight_hops = if self.hovered_node.is_some() && self.hovered_node != self.selected_node
        {
            1usize
        } else {
            self.filters.depth.clamp(1, 4)
        };

        let spotlight_neighbors: Option<HashSet<usize>> = spotlight.map(|root_idx| {
            if spotlight_hops == 1 {
                let adj = self.neighbors.get(root_idx).map(Vec::as_slice).unwrap_or(&[]);
                let mut set = HashSet::with_capacity(adj.len() + 1);
                set.insert(root_idx);
                for &v in adj {
                    if node_visible.get(v).copied().unwrap_or(false) {
                        set.insert(v);
                    }
                }
                return set;
            }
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
        let edge_half_width_px = if vis_edges > 15_000 {
            0.40
        } else if vis_edges > 2_500 {
            0.48
        } else if vis_edges > 500 {
            0.56
        } else {
            0.65
        };

        if self.use_gpu_renderer {
            let sig = GpuBuildSig {
                geometry_rev: self.geometry_rev,
                path_nodes: self.active_path_nodes.len(),
                vis_nodes,
                vis_edges,
                vis_hash: vis.vis_hash,
                color_mode: self.color_mode,
            };

            if self.gpu_last_sig != Some(sig) {
                self.gpu_version = self.gpu_version.wrapping_add(1).max(1);
                self.gpu_rebuild_count += 1;
                let mut gpu_edges = Vec::with_capacity(vis_edges);
                for (ei, edge) in self.edges.iter().enumerate() {
                    if !edge_visible[ei] || !node_visible[edge.src] || !node_visible[edge.dst] {
                        continue;
                    }
                    let is_path_edge = has_path && self.active_path_edges.contains(&(edge.src, edge.dst));
                    let is_cycle_edge = self.color_mode == ColorMode::Cycles
                        && self.nodes[edge.src].metrics.in_cycle
                        && self.nodes[edge.dst].metrics.in_cycle;
                    let color = if is_path_edge {
                        Color32::from_rgb(223, 138, 95)
                    } else if has_path {
                        dim_edge_color(vis_edges)
                    } else if is_cycle_edge {
                        Color32::from_rgba_unmultiplied(224, 108, 117, 175)
                    } else if self.color_mode == ColorMode::Cycles {
                        Color32::from_rgba_unmultiplied(82, 98, 122, 20)
                    } else {
                        normal_edge_color(edge.kind, vis_edges, self.color_mode)
                    };
                    gpu_edges.push((
                        self.layout.positions[edge.src],
                        self.layout.positions[edge.dst],
                        color,
                    ));
                }

                let draw_priority: Vec<f32> = (0..self.nodes.len())
                    .map(|i| self.node_draw_priority(i, has_path, &None))
                    .collect();
                let mut node_draw_order: Vec<usize> = (0..self.nodes.len())
                    .filter(|&i| node_visible[i])
                    .collect();
                node_draw_order.sort_by(|&a, &b| draw_priority[a].total_cmp(&draw_priority[b]));

                let mut gpu_nodes = Vec::with_capacity(node_draw_order.len());
                for i in node_draw_order {
                    let node = &self.nodes[i];
                    let base_color = self.node_color(node);
                    let fill = if has_path && !self.active_path_nodes.contains(&node.id) {
                        Color32::from_rgba_unmultiplied(
                            base_color.r(),
                            base_color.g(),
                            base_color.b(),
                            26,
                        )
                    } else {
                        base_color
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
                spotlight_hops,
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
                spotlight_hops,
                has_path,
                &spotlight_neighbors,
                false,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_overlays(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        node_visible: &[bool],
        edge_visible: &[bool],
        vis_nodes: usize,
        vis_edges: usize,
        min_node_px: f32,
        spotlight: Option<usize>,
        spotlight_hops: usize,
        has_path: bool,
        spotlight_neighbors: &Option<HashSet<usize>>,
        gpu_already_drew_base: bool,
    ) {
        let pad = 40.0;
        let visible_rect = rect.expand(pad);
        let spotlight_active = spotlight.is_some() || has_path;
        let draw_general_arrows =
            !spotlight_active && vis_edges <= 600 && (self.camera.zoom >= 0.50 || vis_nodes <= 40);

        let is_lit_node = |i: usize| -> bool {
            if has_path {
                self.active_path_nodes.contains(&self.nodes[i].id)
                    || self.hovered_node == Some(i)
                    || self.selected_node == Some(i)
            } else if let Some(ref set) = spotlight_neighbors {
                set.contains(&i)
            } else {
                true
            }
        };

        let is_lit_edge = |edge: &GraphEdgeIndexed| -> (bool, bool) {
            let is_path_edge = has_path && self.active_path_edges.contains(&(edge.src, edge.dst));
            let is_spotlight_edge = if spotlight_hops <= 1 {
                spotlight.is_some_and(|s| s == edge.src || s == edge.dst)
            } else {
                spotlight_neighbors
                    .as_ref()
                    .is_some_and(|set| set.contains(&edge.src) && set.contains(&edge.dst))
            };
            (is_path_edge, is_spotlight_edge)
        };

        if !gpu_already_drew_base {
            let draw_priority: Vec<f32> = (0..self.nodes.len())
                .map(|i| self.node_draw_priority(i, has_path, spotlight_neighbors))
                .collect();
            let normal_width = if vis_edges > 1_000 { 0.95 } else { 1.15 };
            for (ei, edge) in self.edges.iter().enumerate() {
                if !edge_visible[ei] || !node_visible[edge.src] || !node_visible[edge.dst] {
                    continue;
                }
                let (is_path_edge, is_spotlight_edge) = is_lit_edge(edge);
                if spotlight_active && (is_path_edge || is_spotlight_edge) {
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
                let is_cycle_edge = self.color_mode == ColorMode::Cycles
                    && self.nodes[edge.src].metrics.in_cycle
                    && self.nodes[edge.dst].metrics.in_cycle;
                let (color, width) = if spotlight_active {
                    (dim_edge_color(vis_edges), 0.7)
                } else if is_cycle_edge {
                    (Color32::from_rgba_unmultiplied(224, 108, 117, 175), 1.5)
                } else if self.color_mode == ColorMode::Cycles {
                    (Color32::from_rgba_unmultiplied(82, 98, 122, 20), 0.75)
                } else {
                    (
                        normal_edge_color(edge.kind, vis_edges, self.color_mode),
                        normal_width,
                    )
                };
                painter.line_segment([p1, p2], Stroke::new(width, color));
                if draw_general_arrows {
                    let dst_r = (self.radii[edge.dst] * self.camera.zoom).clamp(min_node_px, 24.0);
                    paint_arrowhead(painter, p1, p2, dst_r, color, width);
                }
            }

            let mut bg_nodes: Vec<usize> = (0..self.nodes.len())
                .filter(|&i| node_visible[i] && (!spotlight_active || !is_lit_node(i)))
                .collect();
            bg_nodes.sort_by(|&a, &b| draw_priority[a].total_cmp(&draw_priority[b]));
            let rim_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(9, 14, 26, 215));
            for i in bg_nodes {
                let pos = self.camera.world_to_screen(self.layout.positions[i], rect);
                if !visible_rect.contains(pos) {
                    continue;
                }
                let radius = (self.radii[i] * self.camera.zoom).clamp(min_node_px, 24.0);
                let base_color = self.node_color(&self.nodes[i]);
                if spotlight_active {
                    let fill = Color32::from_rgba_unmultiplied(
                        base_color.r(),
                        base_color.g(),
                        base_color.b(),
                        26,
                    );
                    painter.circle_filled(pos, radius, fill);
                } else if radius >= 2.8 {
                    painter.circle(pos, radius, base_color, rim_stroke);
                } else {
                    painter.circle_filled(pos, radius, base_color);
                }
            }
        } else if draw_general_arrows {
            let normal_width = if vis_edges > 1_000 { 0.95 } else { 1.15 };
            for (ei, edge) in self.edges.iter().enumerate() {
                if !edge_visible[ei] || !node_visible[edge.src] || !node_visible[edge.dst] {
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
                let is_cycle_edge = self.color_mode == ColorMode::Cycles
                    && self.nodes[edge.src].metrics.in_cycle
                    && self.nodes[edge.dst].metrics.in_cycle;
                let color = if is_cycle_edge {
                    Color32::from_rgba_unmultiplied(224, 108, 117, 175)
                } else if self.color_mode == ColorMode::Cycles {
                    Color32::from_rgba_unmultiplied(82, 98, 122, 20)
                } else {
                    normal_edge_color(edge.kind, vis_edges, self.color_mode)
                };
                let dst_r = (self.radii[edge.dst] * self.camera.zoom).clamp(min_node_px, 24.0);
                paint_arrowhead(painter, p1, p2, dst_r, color, normal_width);
            }
        }

        if spotlight_active {
            let veil_alpha = if gpu_already_drew_base && !has_path {
                212
            } else {
                115
            };
            painter.rect_filled(
                rect,
                0.0,
                Color32::from_rgba_unmultiplied(9, 14, 26, veil_alpha),
            );

            let draw_fg_edge = |ei: usize, is_path_edge: bool, with_arrow: bool| {
                if !edge_visible[ei] {
                    return;
                }
                let edge = &self.edges[ei];
                if !node_visible[edge.src] || !node_visible[edge.dst] {
                    return;
                }
                let p1 = self
                    .camera
                    .world_to_screen(self.layout.positions[edge.src], rect);
                let p2 = self
                    .camera
                    .world_to_screen(self.layout.positions[edge.dst], rect);
                if !visible_rect.contains(p1) && !visible_rect.contains(p2) {
                    return;
                }
                let (color, width) = if is_path_edge {
                    (Color32::from_rgb(223, 138, 95), 2.8)
                } else {
                    (bright_edge_color(edge.kind), 2.0)
                };
                painter.line_segment([p1, p2], Stroke::new(width, color));
                if with_arrow {
                    let dst_r = (self.radii[edge.dst] * self.camera.zoom).clamp(min_node_px, 24.0);
                    paint_arrowhead(painter, p1, p2, dst_r, color, width);
                }
            };

            if has_path {
                for id in &self.active_path_nodes {
                    if let Some(&u) = self.node_index.get(id) {
                        if let Some(inc) = self.incident_edges.get(u) {
                            for &ei in inc {
                                let e = &self.edges[ei];
                                if e.src == u && self.active_path_edges.contains(&(e.src, e.dst)) {
                                    draw_fg_edge(ei, true, true);
                                }
                            }
                        }
                    }
                }
            } else if spotlight_hops <= 1 {
                if let Some(spot) = spotlight {
                    if let Some(inc) = self.incident_edges.get(spot) {
                        let with_arrow = inc.len() <= 250;
                        for &ei in inc {
                            draw_fg_edge(ei, false, with_arrow);
                        }
                    }
                }
            } else if let Some(ref set) = spotlight_neighbors {
                let with_arrow = set.len() <= 250;
                for &u in set {
                    if let Some(inc) = self.incident_edges.get(u) {
                        for &ei in inc {
                            let e = &self.edges[ei];
                            if e.src == u && set.contains(&e.dst) {
                                draw_fg_edge(ei, false, with_arrow);
                            }
                        }
                    }
                }
            }

            let mut lit_nodes: Vec<usize> = if has_path {
                let mut v: Vec<usize> = self
                    .active_path_nodes
                    .iter()
                    .filter_map(|id| self.node_index.get(id).copied())
                    .filter(|&i| node_visible.get(i).copied().unwrap_or(false))
                    .collect();
                if let Some(h) = self.hovered_node {
                    if node_visible.get(h).copied().unwrap_or(false) && !v.contains(&h) {
                        v.push(h);
                    }
                }
                if let Some(s) = self.selected_node {
                    if node_visible.get(s).copied().unwrap_or(false) && !v.contains(&s) {
                        v.push(s);
                    }
                }
                v
            } else if let Some(ref set) = spotlight_neighbors {
                set.iter()
                    .copied()
                    .filter(|&i| node_visible.get(i).copied().unwrap_or(false))
                    .collect()
            } else {
                Vec::new()
            };
            lit_nodes.sort_by(|&a, &b| {
                self.node_draw_priority(a, has_path, spotlight_neighbors)
                    .total_cmp(&self.node_draw_priority(b, has_path, spotlight_neighbors))
            });
            let lit_rim = Stroke::new(1.2, Color32::from_rgba_unmultiplied(9, 14, 26, 235));
            for i in lit_nodes {
                let pos = self.camera.world_to_screen(self.layout.positions[i], rect);
                if !visible_rect.contains(pos) {
                    continue;
                }
                let radius = (self.radii[i] * self.camera.zoom).clamp(min_node_px, 24.0);
                let fill = self.node_color(&self.nodes[i]);
                if radius >= 2.4 {
                    painter.circle(pos, radius, fill, lit_rim);
                } else {
                    painter.circle_filled(pos, radius, fill);
                }
            }
        }

        if self.color_mode != ColorMode::Kind && self.color_mode != ColorMode::SemanticCluster {
            let mut drawn_cycle_rings = 0usize;
            for &i in &self.cycle_nodes {
                if i >= self.nodes.len() || !node_visible[i] {
                    continue;
                }
                if has_path && !self.active_path_nodes.contains(&self.nodes[i].id) {
                    continue;
                }
                if let Some(ref set) = spotlight_neighbors {
                    if !set.contains(&i) {
                        continue;
                    }
                }
                if drawn_cycle_rings >= 400 {
                    break;
                }
                let pos = self.camera.world_to_screen(self.layout.positions[i], rect);
                if !visible_rect.contains(pos) {
                    continue;
                }
                let radius = (self.radii[i] * self.camera.zoom).clamp(min_node_px, 24.0);
                painter.circle_stroke(
                    pos,
                    radius + 2.0,
                    Stroke::new(1.4, Color32::from_rgb(224, 108, 117)),
                );
                drawn_cycle_rings += 1;
            }
        }
        if let Some(rm_idx) = self.risk_map_hovered {
            if rm_idx < self.nodes.len() && node_visible[rm_idx] {
                let pos = self
                    .camera
                    .world_to_screen(self.layout.positions[rm_idx], rect);
                if visible_rect.contains(pos) {
                    let radius = (self.radii[rm_idx] * self.camera.zoom).clamp(min_node_px, 24.0);
                    painter.circle_stroke(
                        pos,
                        radius + 3.2,
                        Stroke::new(2.4, Color32::from_rgb(56, 189, 248)),
                    );
                }
            }
        }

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
                    painter.circle_stroke(
                        pos,
                        radius + 2.4,
                        Stroke::new(2.4, Color32::from_rgb(248, 250, 252)),
                    );
                } else {
                    painter.circle_stroke(
                        pos,
                        radius + 1.5,
                        Stroke::new(1.3, Color32::from_rgba_unmultiplied(203, 213, 225, 190)),
                    );
                }
            }
        }
        if has_path {
            for id in &self.active_path_nodes {
                let Some(&i) = self.node_index.get(id) else {
                    continue;
                };
                if !node_visible[i] {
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
                    Stroke::new(2.5, Color32::from_rgb(223, 138, 95)),
                );
            }
        }

        let budget =
            label_budget_for_zoom(self.camera.zoom * self.expand_spacing_factor().max(1.0));
        let max_general = if spotlight_active {
            0
        } else {
            budget.saturating_mul(6).max(160)
        };
        let candidates = self.select_label_candidates(
            rect,
            node_visible,
            spotlight,
            spotlight_neighbors.as_ref(),
            min_node_px,
            max_general,
        );

        let mut placed_rects: Vec<Rect> = Vec::with_capacity(budget + 84);
        let mut general_drawn = 0usize;
        let mut priority_drawn = 0usize;
        const MAX_PRIORITY_LABELS: usize = 80;

        if self.label_galleys.len() > 2048 {
            self.label_galleys.clear();
        }

        for (idx, pos, radius, is_priority) in candidates {
            if spotlight_active && !is_priority {
                continue;
            }
            if !is_priority && general_drawn >= budget {
                break;
            }
            let is_focus = self.selected_node == Some(idx) || self.hovered_node == Some(idx);
            if is_priority && !is_focus && priority_drawn >= MAX_PRIORITY_LABELS {
                continue;
            }
            let label_text = node_label_text(&self.nodes[idx]);
            let (style_key, font_size, text_col, bg_col, border_stroke) = if is_focus {
                (
                    0u8,
                    12.5,
                    Color32::from_rgb(248, 250, 252),
                    Color32::from_rgba_unmultiplied(9, 14, 26, 248),
                    Stroke::new(1.2, Color32::from_rgba_unmultiplied(148, 163, 184, 215)),
                )
            } else if spotlight_active {
                (
                    1u8,
                    11.5,
                    Color32::from_rgb(226, 232, 240),
                    Color32::from_rgba_unmultiplied(9, 14, 26, 242),
                    Stroke::new(0.9, Color32::from_rgba_unmultiplied(71, 85, 105, 195)),
                )
            } else {
                (
                    2u8,
                    11.0,
                    Color32::from_rgb(226, 232, 240),
                    Color32::from_rgba_unmultiplied(9, 14, 26, 228),
                    Stroke::new(0.8, Color32::from_rgba_unmultiplied(51, 65, 85, 160)),
                )
            };
            let text_pos = Pos2::new(pos.x, pos.y + radius + 3.5);
            if !is_focus && !self.label_galleys.contains_key(&(idx, style_key)) {
                let est_w = (label_text.len() as f32 * font_size * 0.48).max(font_size);
                let est_h = font_size * 1.15;
                let est_bg = Rect::from_center_size(
                    Pos2::new(text_pos.x, text_pos.y + est_h * 0.5),
                    Vec2::new(est_w + 7.0, est_h + 2.5),
                );
                let est_padded = est_bg.expand2(Vec2::new(7.0, 5.0));
                if placed_rects.iter().any(|r| r.intersects(est_padded)) {
                    continue;
                }
            }
            let galley = self
                .label_galleys
                .entry((idx, style_key))
                .or_insert_with(|| {
                    painter.layout_no_wrap(
                        label_text.to_string(),
                        FontId::proportional(font_size),
                        text_col,
                    )
                })
                .clone();
            let bg_rect = Rect::from_center_size(
                Pos2::new(text_pos.x, text_pos.y + galley.size().y * 0.5),
                galley.size() + Vec2::new(7.0, 2.5),
            );
            let padded = bg_rect.expand2(Vec2::new(7.0, 5.0));

            if !is_focus && placed_rects.iter().any(|r| r.intersects(padded)) {
                continue;
            }

            placed_rects.push(padded);
            if is_priority {
                priority_drawn += 1;
            } else {
                general_drawn += 1;
            }

            painter.rect(
                bg_rect,
                CornerRadius::same(3),
                bg_col,
                border_stroke,
                StrokeKind::Outside,
            );
            let galley_pos = Pos2::new(text_pos.x - galley.size().x * 0.5, text_pos.y);
            painter.galley(galley_pos, galley, text_col);
        }
    }

    fn ensure_flow_layout(&mut self, node_visible: &[bool], edge_visible: &[bool]) {
        let vis_hash = visibility_hash(node_visible, edge_visible);
        let valid_root_id = self
            .flow_root
            .as_ref()
            .filter(|id| {
                self.node_index
                    .get(*id)
                    .is_some_and(|&idx| node_visible.get(idx).copied().unwrap_or(false))
            })
            .cloned();

        let sig = FlowLayoutSig {
            geometry_rev: self.geometry_rev,
            vis_hash,
            root_id: valid_root_id.clone(),
        };
        if self.flow_sig.as_ref() == Some(&sig) {
            return;
        }

        let root_idx = valid_root_id.and_then(|id| self.node_index.get(&id).copied());
        let raw_edges: Vec<(usize, usize, EdgeKind)> = self
            .edges
            .iter()
            .map(|e| (e.src, e.dst, e.kind))
            .collect();
        let scores: Vec<f32> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let m = &n.metrics;
                let deg = self.degrees.get(i).copied().unwrap_or(0) as f32;
                m.hotspot_score as f32 * 10.0 + m.cognitive as f32 * 2.0 + m.impact_count as f32 + deg
            })
            .collect();

        self.flow_layout = build_flow_layout(
            self.nodes.len(),
            &raw_edges,
            node_visible,
            edge_visible,
            &scores,
            root_idx,
            FLOW_MAX_NODES,
        );
        self.flow_sig = Some(sig);
        self.flow_needs_fit = true;
    }

    fn fit_flow_view(&mut self, rect: Rect) {
        if self.flow_layout.nodes.is_empty() || rect.width() <= 10.0 || rect.height() <= 10.0 {
            self.flow_camera = Camera::default();
            return;
        }
        let b = self.flow_layout.bounds.expand2(Vec2::new(48.0, 56.0));
        self.flow_camera.center = Vec2::new(b.center().x, b.center().y);
        let span_x = b.width().max(240.0);
        let span_y = b.height().max(180.0);
        let pad = 0.90;
        let zx = (rect.width() * pad) / span_x;
        let zy = (rect.height() * pad) / span_y;
        self.flow_camera.zoom = zx.min(zy).clamp(Camera::MIN_ZOOM, 1.35);
    }

    fn render_flow_canvas(
        &mut self,
        ui: &mut egui::Ui,
        node_visible: &[bool],
        edge_visible: &[bool],
    ) {
        let canvas_bg = Color32::from_rgb(9, 14, 26);
        self.ensure_flow_layout(node_visible, edge_visible);

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(canvas_bg))
            .show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                self.last_canvas_rect = rect;

                if self.flow_needs_fit && rect.width() > 10.0 && rect.height() > 10.0 {
                    self.fit_flow_view(rect);
                    self.flow_needs_fit = false;
                }

                let response = ui.allocate_rect(rect, Sense::click_and_drag());
                let geometry_before = self.geometry_rev;
                let flow_root_before = self.flow_root.clone();
                self.handle_flow_input(ui, rect, &response);

                let mut vis_nodes = node_visible.iter().filter(|&&v| v).count();
                if self.geometry_rev != geometry_before || self.flow_root != flow_root_before {
                    let (node_visible, edge_visible) = self.compute_visibility();
                    vis_nodes = node_visible.iter().filter(|&&v| v).count();
                    self.ensure_flow_layout(&node_visible, &edge_visible);
                }
                if self.flow_needs_fit && rect.width() > 10.0 && rect.height() > 10.0 {
                    self.fit_flow_view(rect);
                    self.flow_needs_fit = false;
                }

                let painter = ui.painter_at(rect);
                self.paint_flow_graph(&painter, rect);
                self.render_canvas_banners(ui, rect, vis_nodes);
                self.render_flow_hud(ui, rect);
            });
    }

    fn handle_flow_input(&mut self, ui: &egui::Ui, rect: Rect, response: &egui::Response) {
        let pointer_pos = response.hover_pos();
        self.hovered_node = pointer_pos
            .and_then(|pos| hit_test_flow_node(pos, rect, &self.flow_camera, &self.flow_layout))
            .filter(|&idx| idx < self.nodes.len());

        if response.dragged_by(PointerButton::Primary) || response.dragged_by(PointerButton::Middle) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            self.is_interacting = true;
            let delta = response.drag_delta();
            self.flow_camera.center -= delta / self.flow_camera.zoom;
        } else if self.hovered_node.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        if response.hovered() {
            let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll_y.abs() > 0.01 {
                self.is_interacting = true;
                if let Some(pos) = pointer_pos {
                    let factor = (scroll_y * 0.0022).exp();
                    self.flow_camera.zoom_at(pos, rect, factor);
                }
            }
        }

        if response.double_clicked() {
            if let Some(hit) = self.hovered_node {
                self.select_node_index(hit);
                if let Some(sel) = self.selected_node {
                    if let Some(node) = self.nodes.get(sel) {
                        self.flow_root = Some(node.id.clone());
                        self.flow_needs_fit = true;
                    }
                }
            }
        } else if response.clicked() {
            if let Some(hit) = self.hovered_node {
                if let Some(from_id) = self.picking_path_from.take() {
                    if let Some(to_id) = self.nodes.get(hit).map(|node| node.id.clone()) {
                        if to_id != from_id {
                            self.bridge.request(DataRequest::LoadPath {
                                from_id,
                                to_id,
                                max_depth: 6,
                                seq: self.request_seq,
                            });
                        }
                    }
                } else {
                    self.select_node_index(hit);
                }
            } else {
                self.deselect_node();
            }
        }

        if let Some(hidx) = self.hovered_node {
            if let Some(n) = self.nodes.get(hidx) {
                let m = &n.metrics;
                let (verdict, _, _) = node_health_summary(n, self.focus_preset, self.color_mode);
                let tip = format!(
                    "{}\n{}\n{} — Risk {:.1}/100 ({})\nBlast radius: {} upstream · {} direct in · {} out\nCog {} · {} paths · Nest {} deep\nClick to inspect · Double-click to center flow",
                    n.qualified_name,
                    n.file_path,
                    verdict,
                    m.hotspot_score,
                    hotspot_tier_label(m.hotspot_score),
                    m.impact_count,
                    m.fan_in,
                    m.fan_out,
                    m.cognitive,
                    m.cyclomatic,
                    m.max_nesting,
                );
                egui::Tooltip::always_open(
                    ui.ctx().clone(),
                    ui.layer_id(),
                    Id::unique("flow_node_hover_tip"),
                    egui::PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.set_max_width(340.0);
                    ui.label(RichText::new(tip).size(11.0));
                });
            }
        }
    }

    fn paint_flow_graph(&self, painter: &egui::Painter, rect: Rect) {
        let zoom = self.flow_camera.zoom;
        let to_screen = |p: Pos2| -> Pos2 {
            self.flow_camera
                .world_to_screen(Vec2::new(p.x, p.y), rect)
        };

        if self.flow_layout.nodes.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "No visible nodes for Flow chart. Adjust filters or select a node.",
                FontId::proportional(13.5),
                Color32::from_rgb(148, 163, 184),
            );
            return;
        }

        let is_rooted = self.flow_layout.root_idx.is_some();
        for &(layer_num, world_cx) in &self.flow_layout.layer_x_centers {
            let sx = to_screen(Pos2::new(world_cx, 0.0)).x;
            if sx < rect.left() - 220.0 || sx > rect.right() + 220.0 {
                continue;
            }
            painter.line_segment(
                [Pos2::new(sx, rect.top() + 34.0), Pos2::new(sx, rect.bottom())],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(30, 41, 59, 95)),
            );
            let label = if is_rooted {
                if layer_num == 0 {
                    "FOCUS".to_string()
                } else if layer_num < 0 {
                    format!("CALLER {}", -layer_num)
                } else {
                    format!("CALLEE {layer_num}")
                }
            } else {
                format!("LAYER {}", layer_num + 1)
            };
            let hdr_col = if is_rooted && layer_num == 0 {
                Color32::from_rgb(125, 211, 252)
            } else {
                Color32::from_rgb(100, 116, 139)
            };
            painter.text(
                Pos2::new(sx, rect.top() + 18.0),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(10.5),
                hdr_col,
            );
        }

        let focus_idx = self.hovered_node.or(self.selected_node);
        let has_path = !self.active_path_nodes.is_empty();

        for edge in &self.flow_layout.edges {
            let (Some(&si), Some(&di)) = (
                self.flow_layout.node_pos.get(&edge.src),
                self.flow_layout.node_pos.get(&edge.dst),
            ) else {
                continue;
            };
            let (Some(src_node), Some(dst_node)) = (
                self.flow_layout.nodes.get(si),
                self.flow_layout.nodes.get(di),
            ) else {
                continue;
            };
            let src_rect = src_node.rect;
            let dst_rect = dst_node.rect;

            let is_path_edge = self.active_path_edges.contains(&(edge.src, edge.dst));
            let is_focus_edge = focus_idx.is_some_and(|f| f == edge.src || f == edge.dst);
            let is_same_layer = edge.class == FlowEdgeClass::SameLayer;

            let (p0, p1, p2, p3) = if edge.is_back_edge {
                let top_y = src_rect.min.y.min(dst_rect.min.y);
                let dist = (src_rect.center().x - dst_rect.center().x).abs().max(80.0);
                let lane = ((edge.src.wrapping_mul(31) ^ edge.dst.wrapping_mul(17)) % 3) as f32;
                let arc_h = (32.0 + dist * 0.14).clamp(32.0, 140.0) + lane * 14.0;
                let w0 = Pos2::new(src_rect.center().x, src_rect.min.y);
                let w3 = Pos2::new(dst_rect.center().x, dst_rect.min.y);
                let w1 = Pos2::new(w0.x, top_y - arc_h);
                let w2 = Pos2::new(w3.x, top_y - arc_h);
                (to_screen(w0), to_screen(w1), to_screen(w2), to_screen(w3))
            } else if is_same_layer {
                let w0 = Pos2::new(src_rect.max.x, src_rect.center().y);
                let w3 = Pos2::new(dst_rect.max.x, dst_rect.center().y);
                let bow = 58.0;
                let w1 = Pos2::new(w0.x + bow, w0.y);
                let w2 = Pos2::new(w3.x + bow, w3.y);
                (to_screen(w0), to_screen(w1), to_screen(w2), to_screen(w3))
            } else {
                let w0 = Pos2::new(src_rect.max.x, src_rect.center().y);
                let w3 = Pos2::new(dst_rect.min.x, dst_rect.center().y);
                let dx = ((w3.x - w0.x) * 0.5).max(36.0);
                let w1 = Pos2::new(w0.x + dx, w0.y);
                let w2 = Pos2::new(w3.x - dx, w3.y);
                (to_screen(w0), to_screen(w1), to_screen(w2), to_screen(w3))
            };

            let edge_bounds = Rect::from_points(&[p0, p1, p2, p3]).expand(24.0);
            if !edge_bounds.intersects(rect) {
                continue;
            }

            let (color, stroke_w) = if is_path_edge {
                (Color32::from_rgb(244, 162, 97), 2.4)
            } else if edge.is_back_edge {
                let alpha = if focus_idx.is_some() && !is_focus_edge { 45 } else { 200 };
                (Color32::from_rgba_unmultiplied(235, 111, 118, alpha), if is_focus_edge { 2.1 } else { 1.4 })
            } else if has_path {
                (Color32::from_rgba_unmultiplied(64, 78, 98, 32), 1.0)
            } else if focus_idx.is_some() {
                if is_focus_edge {
                    (bright_edge_color(edge.kind), 2.0)
                } else {
                    (Color32::from_rgba_unmultiplied(71, 85, 105, 36), 1.0)
                }
            } else {
                (bright_edge_color(edge.kind).gamma_multiply(0.72), 1.25)
            };

            let approx_len = (p1 - p0).length() + (p2 - p1).length() + (p3 - p2).length();
            let segments = ((approx_len / 36.0).ceil() as usize).clamp(6, 18);
            let pts = sample_cubic_bezier(p0, p1, p2, p3, segments);
            let arrow_dir = if pts.len() >= 2 {
                let dir = (pts[pts.len() - 1] - pts[pts.len() - 2]).normalized();
                dir.is_finite().then(|| (pts[pts.len() - 1], dir))
            } else {
                None
            };

            let stroke = Stroke::new(stroke_w, color);
            if edge.is_back_edge {
                let dash = (6.0 * zoom).clamp(3.0, 20.0);
                let gap = (4.0 * zoom).clamp(2.0, 14.0);
                paint_dashed_polyline(painter, &pts, stroke, dash, gap);
            } else {
                painter.add(egui::Shape::line(pts, stroke));
            }

            if let Some((tip, dir)) = arrow_dir {
                let perp = Vec2::new(-dir.y, dir.x);
                let arrow_len = (6.5 * zoom.clamp(0.65, 1.2)).max(4.5);
                let arrow_w = arrow_len * 0.58;
                let base = tip - dir * arrow_len;
                painter.add(egui::Shape::convex_polygon(
                    vec![tip, base + perp * arrow_w, base - perp * arrow_w],
                    color,
                    Stroke::NONE,
                ));
            }

            if (is_focus_edge || is_path_edge || (zoom >= 0.85 && self.flow_layout.edges.len() <= 45))
                && zoom >= 0.5
            {
                let mid = cubic_bezier_point(p0, p1, p2, p3, 0.5);
                if rect.contains(mid) {
                    let tag = if edge.is_back_edge {
                        format!("{} ↺", short_edge_tag(edge.kind))
                    } else {
                        short_edge_tag(edge.kind).to_string()
                    };
                    let galley =
                        painter.layout_no_wrap(tag, FontId::proportional(9.5), color);
                    let bg = Rect::from_center_size(mid, galley.size() + Vec2::new(6.0, 2.0));
                    painter.rect_filled(bg, CornerRadius::same(3), Color32::from_rgba_unmultiplied(10, 15, 27, 232));
                    painter.galley(bg.min + Vec2::new(3.0, 1.0), galley, color);
                }
            }
        }

        let focus_neighbors: Option<HashSet<usize>> = focus_idx.map(|f| {
            let mut set = HashSet::new();
            set.insert(f);
            for e in &self.flow_layout.edges {
                if e.src == f {
                    set.insert(e.dst);
                } else if e.dst == f {
                    set.insert(e.src);
                }
            }
            set
        });

        for fn_node in &self.flow_layout.nodes {
            let p_min = to_screen(fn_node.rect.min);
            let p_max = to_screen(fn_node.rect.max);
            let card = Rect::from_min_max(p_min, p_max);
            if !card.intersects(rect) {
                continue;
            }

            let Some(node) = self.nodes.get(fn_node.idx) else {
                continue;
            };
            let is_sel = self.selected_node == Some(fn_node.idx);
            let is_hov = self.hovered_node == Some(fn_node.idx);
            let is_path = self.active_path_nodes.contains(&node.id);
            let dimmed = if has_path {
                !is_path && !is_sel && !is_hov
            } else {
                focus_neighbors
                    .as_ref()
                    .is_some_and(|set| !set.contains(&fn_node.idx))
            };

            let accent = self.node_color(node);
            let fill = if is_sel || fn_node.is_root {
                Color32::from_rgb(24, 38, 62)
            } else if is_hov {
                Color32::from_rgb(22, 34, 54)
            } else {
                Color32::from_rgb(17, 25, 42)
            };
            let fill = if dimmed { fill.gamma_multiply(0.55) } else { fill };
            let accent = if dimmed { accent.gamma_multiply(0.38) } else { accent };

            let border = if is_sel {
                Stroke::new(2.0, Color32::from_rgb(125, 211, 252))
            } else if is_path {
                Stroke::new(1.8, Color32::from_rgb(244, 162, 97))
            } else if is_hov {
                Stroke::new(1.6, Color32::from_rgb(186, 230, 253))
            } else if fn_node.is_root {
                Stroke::new(1.5, Color32::from_rgb(56, 189, 248))
            } else if node.metrics.in_cycle {
                Stroke::new(1.2, Color32::from_rgba_unmultiplied(235, 111, 118, if dimmed { 70 } else { 190 }))
            } else {
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(51, 65, 85, if dimmed { 80 } else { 200 }))
            };

            let cr = CornerRadius::same((6.0 * zoom.clamp(0.5, 1.2)).round() as u8);
            painter.rect(card, cr, fill, border, StrokeKind::Outside);

            let bar_w = (4.5 * zoom).clamp(2.0, 5.5);
            let bar_rect = Rect::from_min_max(card.min, Pos2::new(card.min.x + bar_w, card.max.y));
            painter.rect_filled(bar_rect, CornerRadius { nw: cr.nw, sw: cr.sw, ne: 0, se: 0 }, accent);

            if zoom >= 0.45 {
                let pr = (2.8 * zoom).clamp(1.8, 3.2);
                painter.circle_filled(Pos2::new(card.min.x, card.center().y), pr, Color32::from_rgb(71, 85, 105));
                painter.circle_filled(Pos2::new(card.max.x, card.center().y), pr, Color32::from_rgb(71, 85, 105));
            }

            if zoom >= 0.34 {
                let name_sz = (12.0 * zoom).clamp(8.5, 13.5).round().clamp(8.5, 13.5);
                let sub_sz = (9.5 * zoom).clamp(7.0, 10.5).round().clamp(7.0, 10.5);
                let max_chars = if card.width() >= 150.0 { 22 } else { 16 };
                let title = truncate_chars(node_label_text(node), max_chars);
                let text_col = if dimmed {
                    Color32::from_rgb(100, 116, 139)
                } else {
                    Color32::from_rgb(241, 245, 249)
                };
                painter.text(
                    Pos2::new(card.min.x + bar_w + 7.0 * zoom.clamp(0.6, 1.2), card.center().y - card.height() * 0.19),
                    Align2::LEFT_CENTER,
                    title,
                    FontId::proportional(name_sz),
                    text_col,
                );

                let m = &node.metrics;
                let sub = if m.hotspot_score > 0.0 {
                    format!("{} · R:{:.0} C:{}", node.kind.as_str(), m.hotspot_score, m.cognitive)
                } else {
                    node.kind.as_str().to_string()
                };
                let sub_col = if dimmed {
                    Color32::from_rgb(71, 85, 105)
                } else if m.in_cycle {
                    Color32::from_rgb(240, 128, 134)
                } else if m.hotspot_score >= 65.0 {
                    hotspot_severity_color(m.hotspot_score)
                } else {
                    Color32::from_rgb(148, 163, 184)
                };
                painter.text(
                    Pos2::new(card.min.x + bar_w + 7.0 * zoom.clamp(0.6, 1.2), card.center().y + card.height() * 0.21),
                    Align2::LEFT_CENTER,
                    sub,
                    FontId::proportional(sub_sz),
                    sub_col,
                );
            }
        }
    }

    fn render_flow_hud(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let hud_fill = Color32::from_rgba_unmultiplied(17, 24, 39, 232);
        let hud_stroke = Stroke::new(1.0, Color32::from_rgb(51, 65, 85));

        let mut top_offset = 12.0f32;
        if self.active_path_summary.is_some() || self.status_error.is_some() {
            top_offset = 50.0;
        }
        if self.risk_map_selection.is_some() {
            top_offset = top_offset.max(88.0);
        }
        let banner_pos = Pos2::new(rect.left() + 14.0, rect.top() + top_offset);
        egui::Area::new(Id::unique("flow_controls_hud"))
            .fixed_pos(banner_pos)
            .order(Order::Middle)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(hud_fill)
                    .stroke(hud_stroke)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let root_label = self
                                .flow_layout
                                .root_idx
                                .and_then(|idx| self.nodes.get(idx))
                                .map(|n| format!("Focus: {}", node_label_text(n)))
                                .unwrap_or_else(|| "Overview DAG".to_string());
                            ui.label(RichText::new(root_label).strong().size(11.0));

                            if let Some(sel) = self.selected_node {
                                if let Some(node) = self.nodes.get(sel) {
                                    if self.flow_root.as_deref() != Some(node.id.as_str())
                                        && ui
                                            .small_button("Center Selected")
                                            .on_hover_text("Re-center the flow chart on the selected node")
                                            .clicked()
                                    {
                                        self.flow_root = Some(node.id.clone());
                                        self.flow_needs_fit = true;
                                    }
                                }
                            }
                            if self.flow_root.is_some()
                                && ui
                                    .small_button("Overview")
                                    .on_hover_text("Switch back to topological overview of visible nodes")
                                    .clicked()
                            {
                                self.flow_root = None;
                                self.flow_needs_fit = true;
                            }
                        });
                    });
            });

        let stats_pos = Pos2::new(rect.left() + 14.0, rect.bottom() - 34.0);
        let mut status = format!(
            "{} cards · {} edges · {} layers",
            self.flow_layout.nodes.len(),
            self.flow_layout.edges.len(),
            self.flow_layout.layer_count
        );
        if self.flow_layout.cycle_edge_count > 0 {
            status.push_str(&format!(" · {} cycle back-edges", self.flow_layout.cycle_edge_count));
        }
        if self.flow_layout.truncated {
            status.push_str(&format!(
                " · capped at {} of {}",
                FLOW_MAX_NODES, self.flow_layout.total_visible
            ));
        }
        egui::Area::new(Id::unique("flow_stats_hud"))
            .fixed_pos(stats_pos)
            .order(Order::Middle)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(hud_fill)
                    .stroke(hud_stroke)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.label(RichText::new(status).weak().size(10.5));
                    });
            });
    }

    fn render_canvas_banners(&mut self, ui: &mut egui::Ui, rect: Rect, vis_nodes: usize) {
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
                        .stroke(Stroke::new(1.0, Color32::from_rgb(212, 180, 106)))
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

        if let Some(ref rm_sel) = self.risk_map_selection {
            let rm_count = rm_sel.len();
            let top_offset = if self.active_path_summary.is_some() {
                50.0
            } else {
                12.0
            };
            let rm_pos = Pos2::new(rect.left() + 14.0, rect.top() + top_offset);
            let mut clear_rm = false;
            egui::Area::new(Id::unique("risk_map_filter_hud"))
                .fixed_pos(rm_pos)
                .order(Order::Middle)
                .show(ui.ctx(), |ui| {
                    Frame::NONE
                        .fill(hud_fill)
                        .stroke(Stroke::new(1.0, Color32::from_rgb(224, 108, 117)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("Risk Map focus ({rm_count} nodes)"))
                                        .strong()
                                        .size(12.0),
                                );
                                if ui.small_button("Clear").clicked() {
                                    clear_rm = true;
                                }
                            });
                        });
                });
            if clear_rm {
                self.clear_risk_map_selection();
            }
        }
    }

    fn render_canvas_hud(&mut self, ui: &mut egui::Ui, rect: Rect, vis: &VisibilityCache) {
        let vis_nodes = vis.vis_nodes;
        let vis_edges = vis.vis_edges;

        let hud_fill = Color32::from_rgba_unmultiplied(17, 24, 39, 228);
        let hud_stroke = Stroke::new(1.0, Color32::from_rgb(51, 65, 85));

        self.render_canvas_banners(ui, rect, vis_nodes);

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

        if self.color_mode != ColorMode::Kind {
            let legend_w = if self.color_mode == ColorMode::Cycles {
                235.0
            } else {
                305.0
            };
            let legend_pos = Pos2::new(
                (rect.right() - legend_w - 14.0).max(rect.left() + 260.0),
                (rect.bottom() - 38.0).max(rect.top() + 8.0),
            );
            egui::Area::new(Id::unique("heatmap_legend_hud"))
                .fixed_pos(legend_pos)
                .order(Order::Middle)
                .show(ui.ctx(), |ui| {
                    Frame::NONE
                        .fill(hud_fill)
                        .stroke(hud_stroke)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                if self.color_mode == ColorMode::Cycles {
                                    let (dr, _) = ui
                                        .allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        dr.center(),
                                        4.0,
                                        Color32::from_rgb(224, 108, 117),
                                    );
                                    ui.label(RichText::new("In Cycle").size(11.0));
                                    ui.label(RichText::new("· Size = Blast Radius").weak().size(11.0));
                                } else {
                                    ui.label(
                                        RichText::new(format!("{}: Low", self.color_mode.label()))
                                            .weak()
                                            .size(10.5),
                                    );
                                    for step in 0..5 {
                                        let t = (step as f32) / 4.0;
                                        let col = focus_palette_color(t);
                                        let (r, _) = ui.allocate_exact_size(
                                            Vec2::new(10.0, 9.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().rect_filled(r, 2.0, col);
                                    }
                                    ui.label(RichText::new("High").weak().size(10.5));
                                    ui.label(
                                        RichText::new("· Size = Priority · Ring = Cycle")
                                            .weak()
                                            .size(10.5),
                                    );
                                }
                            });
                        });
                });
        }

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

    fn render_risk_map(&mut self, ui: &mut egui::Ui, _node_visible: &[bool]) {
        let mut open = self.risk_map_open;
        let canvas_rect = self.last_canvas_rect;
        let default_pos = Pos2::new(
            (canvas_rect.right() - 360.0).max(canvas_rect.left() + 20.0),
            (canvas_rect.bottom() - 330.0).max(canvas_rect.top() + 20.0),
        );

        let mut plotted: Vec<(usize, f32, f32, Color32)> = Vec::new();
        let mut max_x = 10.0_f32;
        let mut max_y = 1.0_f32;
        for (i, node) in self.nodes.iter().enumerate() {
            if i >= self.base_node_count || !self.filters.allows_node(node.kind) {
                continue;
            }
            let m = &node.metrics;
            let x = m.cognitive.max(m.cyclomatic.saturating_sub(1)) as f32;
            let hit = (m.impact_count + m.fan_in).max(0) as f32;
            let fallback_deg = self.base_degrees.get(i).copied().unwrap_or(0) as f32;
            let y = (1.0 + if hit > 0.0 { hit } else { fallback_deg }).ln();
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            plotted.push((i, x, y, self.node_color(node)));
        }

        let mut clicked_node: Option<usize> = None;
        let mut new_selection: Option<HashSet<String>> = None;
        let mut clear_selection = false;
        let mut hovered_idx: Option<usize> = None;

        egui::Window::new("Risk Map — Complexity vs Blast Radius")
            .open(&mut open)
            .default_pos(default_pos)
            .default_size(Vec2::new(340.0, 275.0))
            .resizable(true)
            .collapsible(false)
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .small_button("Focus Top-Right")
                        .on_hover_text(
                            "Filter main canvas to the high-complexity + high-blast-radius quadrant",
                        )
                        .clicked()
                    {
                        let x_cut = (max_x * 0.45).max(4.0);
                        let y_cut = (max_y * 0.45).max(0.6);
                        let set: HashSet<String> = plotted
                            .iter()
                            .filter(|&&(_, x, y, _)| x >= x_cut && y >= y_cut)
                            .map(|&(i, _, _, _)| self.nodes[i].id.clone())
                            .collect();
                        if !set.is_empty() {
                            new_selection = Some(set);
                        }
                    }
                    if self.risk_map_selection.is_some()
                        && ui
                            .small_button("Clear")
                            .on_hover_text("Clear the Risk Map selection filter and show all matching nodes again")
                            .clicked()
                    {
                        clear_selection = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} nodes · drag to box-select", plotted.len()))
                                .weak()
                                .size(10.0),
                        );
                    });
                });
                ui.add_space(4.0);

                let desired = Vec2::new(
                    ui.available_width().max(240.0),
                    (ui.available_height() - 18.0).max(150.0),
                );
                let (plot_rect, resp) = ui.allocate_exact_size(desired, Sense::click_and_drag());
                let painter = ui.painter_at(plot_rect);

                painter.rect_filled(plot_rect, 4.0, Color32::from_rgb(10, 15, 28));
                let inner = plot_rect.shrink2(Vec2::new(10.0, 10.0));
                let mid_x = inner.left() + inner.width() * 0.45;
                let mid_y = inner.bottom() - inner.height() * 0.45;

                // Subtle soft-rose tint on the top-right "Human Focus" quadrant.
                let danger_rect =
                    Rect::from_min_max(Pos2::new(mid_x, inner.top()), Pos2::new(inner.right(), mid_y));
                painter.rect_filled(
                    danger_rect,
                    2.0,
                    Color32::from_rgba_unmultiplied(224, 108, 117, 24),
                );
                let grid_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(71, 85, 105, 120));
                painter.line_segment(
                    [Pos2::new(mid_x, inner.top()), Pos2::new(mid_x, inner.bottom())],
                    grid_stroke,
                );
                painter.line_segment(
                    [Pos2::new(inner.left(), mid_y), Pos2::new(inner.right(), mid_y)],
                    grid_stroke,
                );
                painter.rect_stroke(
                    plot_rect,
                    4.0,
                    Stroke::new(1.0, Color32::from_rgb(51, 65, 85)),
                    StrokeKind::Inside,
                );

                painter.text(
                    Pos2::new(inner.right() - 4.0, inner.top() + 3.0),
                    Align2::RIGHT_TOP,
                    "HUMAN FOCUS",
                    FontId::proportional(9.5),
                    Color32::from_rgb(224, 108, 117),
                );
                painter.text(
                    Pos2::new(inner.left() + 4.0, inner.top() + 3.0),
                    Align2::LEFT_TOP,
                    "Core Utilities",
                    FontId::proportional(9.5),
                    Color32::from_rgb(148, 163, 184),
                );
                painter.text(
                    Pos2::new(inner.right() - 4.0, inner.bottom() - 3.0),
                    Align2::RIGHT_BOTTOM,
                    "Isolated Debt",
                    FontId::proportional(9.5),
                    Color32::from_rgb(148, 163, 184),
                );

                let to_plot_pos = |x: f32, y: f32| -> Pos2 {
                    let nx = (x / max_x.max(1.0)).clamp(0.0, 1.0);
                    let ny = (y / max_y.max(0.01)).clamp(0.0, 1.0);
                    Pos2::new(
                        inner.left() + nx * inner.width(),
                        inner.bottom() - ny * inner.height(),
                    )
                };

                let pointer = resp.hover_pos();
                let mut best_dist = 9.0_f32;
                for &(idx, x, y, col) in &plotted {
                    let pt = to_plot_pos(x, y);
                    let is_sel = self.selected_node == Some(idx);
                    let r = if is_sel { 5.0 } else { 3.3 };
                    painter.circle_filled(pt, r, col);
                    if self.nodes[idx].metrics.in_cycle {
                        painter.circle_stroke(
                            pt,
                            r + 1.2,
                            Stroke::new(1.0, Color32::from_rgb(224, 108, 117)),
                        );
                    }
                    if is_sel {
                        painter.circle_stroke(pt, r + 1.8, Stroke::new(1.6, Color32::WHITE));
                    }
                    if let Some(p) = pointer {
                        let d = (pt - p).length();
                        if d < best_dist {
                            best_dist = d;
                            hovered_idx = Some(idx);
                        }
                    }
                }

                if resp.drag_started_by(PointerButton::Primary) {
                    self.risk_map_drag_start = resp.interact_pointer_pos();
                }
                if let (Some(start), Some(cur)) =
                    (self.risk_map_drag_start, resp.interact_pointer_pos())
                {
                    let drag_rect = Rect::from_two_pos(start, cur);
                    if drag_rect.width() > 6.0 || drag_rect.height() > 6.0 {
                        painter.rect_filled(
                            drag_rect,
                            2.0,
                            Color32::from_rgba_unmultiplied(56, 189, 248, 36),
                        );
                        painter.rect_stroke(
                            drag_rect,
                            2.0,
                            Stroke::new(1.2, Color32::from_rgb(56, 189, 248)),
                            StrokeKind::Inside,
                        );
                    }
                }
                if resp.drag_stopped_by(PointerButton::Primary) {
                    if let (Some(start), Some(end)) =
                        (self.risk_map_drag_start.take(), resp.interact_pointer_pos())
                    {
                        let sel_rect = Rect::from_two_pos(start, end);
                        if sel_rect.width() > 6.0 || sel_rect.height() > 6.0 {
                            let set: HashSet<String> = plotted
                                .iter()
                                .filter(|&&(_, x, y, _)| sel_rect.contains(to_plot_pos(x, y)))
                                .map(|&(i, _, _, _)| self.nodes[i].id.clone())
                                .collect();
                            if !set.is_empty() {
                                new_selection = Some(set);
                            }
                        }
                    }
                } else if resp.clicked() {
                    if let Some(h) = hovered_idx {
                        clicked_node = Some(h);
                    }
                }

                if let Some(h) = hovered_idx {
                    let n = &self.nodes[h];
                    let m = &n.metrics;
                    let (verdict, _, _) =
                        node_health_summary(n, self.focus_preset, self.color_mode);
                    resp.on_hover_text(format!(
                        "{}\n{} — Risk {:.1}/100 ({})\nBlast radius: {} upstream ({} direct)\nComplexity: Cog {} · {} paths · Nest {} deep{}",
                        n.qualified_name,
                        verdict,
                        m.hotspot_score,
                        hotspot_tier_label(m.hotspot_score),
                        m.impact_count,
                        m.fan_in,
                        m.cognitive,
                        m.cyclomatic,
                        m.max_nesting,
                        if m.in_cycle {
                            format!("\nIn a {}-node circular dependency loop", m.cycle_size)
                        } else {
                            String::new()
                        }
                    ));
                }

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Y: Blast Radius (log)").weak().size(9.5));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("X: Cognitive Complexity ->").weak().size(9.5));
                    });
                });
            });

        self.risk_map_open = open;
        self.risk_map_hovered = hovered_idx;
        if clear_selection {
            self.clear_risk_map_selection();
        }
        if let Some(set) = new_selection {
            self.risk_map_selection = Some(set);
            self.risk_rev = self.risk_rev.wrapping_add(1);
            self.needs_fit = true;
            self.bump_geometry();
        }
        if let Some(idx) = clicked_node {
            self.select_node_index(idx);
            if let Some(&pos) = self.layout.positions.get(idx) {
                self.camera.center = pos;
                self.camera.zoom = self.camera.zoom.max(0.45);
                self.auto_fit_layout = false;
            }
        }
    }

    fn trigger_screenshot(&self, ctx: &egui::Context, path: String) {
        use std::sync::atomic::Ordering;
        self.screenshot_in_flight.store(true, Ordering::SeqCst);
        let flag = Arc::clone(&self.screenshot_in_flight);
        let wake = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
            egui::ScreenshotCallback::new(move |image: Arc<egui::ColorImage>| {
                let w = image.resolution()[0];
                let h = image.resolution()[1];
                match save_color_image_png(&path, &image) {
                    Ok(()) => emit_json_event(serde_json::json!({
                        "event": "screenshot_saved",
                        "path": path,
                        "width": w,
                        "height": h,
                    })),
                    Err(err) => emit_json_event(serde_json::json!({
                        "event": "screenshot_error",
                        "path": path,
                        "error": err.to_string(),
                    })),
                }
                flag.store(false, Ordering::SeqCst);
                wake.request_repaint();
            }),
        ));
    }

    fn emit_status_event(&self) {
        let stats = percentile_stats(&self.recent_frame_ms);
        emit_json_event(serde_json::json!({
            "event": "status",
            "repo": self.selected_repo,
            "loading": self.loading,
            "layout_running": self.layout.running,
            "nodes": self.nodes.len(),
            "base_nodes": self.base_node_count,
            "edges": self.edges.len(),
            "uncovered": self.uncovered_count,
            "selected_node": self.selected_node_id(),
            "hovered_node": self.hovered_node.and_then(|i| self.nodes.get(i)).map(|n| n.id.as_str()),
            "zoom": self.camera.zoom,
            "use_gpu": self.use_gpu_renderer,
            "snapshot_ready": self.snapshot_ready_repo.is_some() && self.snapshot_ready_repo == self.selected_repo,
            "gpu_rebuilds": self.gpu_rebuild_count,
            "frame_count": self.frame_count,
            "last_load_ms": round2(self.last_load_ms),
            "frame_ms": stats,
        }));
    }

    fn prepare_benchmarks_pre_frame(&mut self, ctx: &egui::Context) {
        self.simulated_hover_pos = None;
        if self.loading || self.nodes.is_empty() {
            if self.hover_bench.is_some()
                || self.zoom_bench.is_some()
                || self.stress_click.is_some()
            {
                ctx.request_repaint();
            }
            return;
        }

        if let Some(ref mut hb) = self.hover_bench {
            if hb.targets.is_empty() {
                hb.targets = self
                    .nodes_by_degree
                    .iter()
                    .copied()
                    .filter(|&i| i < self.base_node_count)
                    .collect();
            }
            if hb.index < hb.samples && !hb.targets.is_empty() {
                let node_idx = hb.targets[hb.index % hb.targets.len()];
                if let Some(&world) = self.layout.positions.get(node_idx) {
                    let screen = self.camera.world_to_screen(world, self.last_canvas_rect);
                    self.simulated_hover_pos = Some(screen);
                }
            }
        }

        if let Some(ref mut zb) = self.zoom_bench {
            if zb.index < zb.steps {
                let half = zb.steps / 2;
                let factor = if zb.index < half { 1.045 } else { 1.0 / 1.045 };
                let center = self.last_canvas_rect.center();
                self.auto_fit_layout = false;
                self.is_interacting = true;
                self.camera.zoom_at(center, self.last_canvas_rect, factor);
            }
        }

        let mut click_next: Option<(usize, Option<String>)> = None;
        if let Some(ref mut st) = self.stress_click {
            if !st.initialized {
                let mut files: Vec<usize> = (0..self.base_node_count)
                    .filter(|&i| self.nodes[i].kind == NodeKind::File)
                    .collect();
                if let Some(max_f) = st.max_files {
                    files.truncate(max_f);
                }
                st.file_indices = files;
                st.initialized = true;
                st.started_at = Instant::now();
                st.gpu_rebuilds_start = self.gpu_rebuild_count;
                emit_json_event(serde_json::json!({
                    "event": "stress_start",
                    "total_files": st.file_indices.len(),
                    "nodes": self.nodes.len(),
                    "edges": self.edges.len(),
                }));
            }
            if st.in_flight.is_none()
                && !self
                    .screenshot_in_flight
                    .load(std::sync::atomic::Ordering::SeqCst)
                && st.next_pos < st.file_indices.len()
            {
                let idx = st.file_indices[st.next_pos];
                let shot_path = st.screenshot_path_for(st.next_pos);
                click_next = Some((idx, shot_path));
            }
        }

        if let Some((idx, shot_path)) = click_next {
            let t0 = Instant::now();
            self.select_node_index(idx);
            let click_sync_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let connections_ms = self.last_selection_connections_instant.then_some(0.0);
            if let Some(ref mut st) = self.stress_click {
                st.in_flight = Some(StressInFlight {
                    clicked_at: t0,
                    click_sync_ms,
                    connections_ms,
                    details_ms: None,
                    merge_ms: 0.0,
                    uncovered_added: 0,
                    frames_waited: 0,
                    pending_shot: shot_path,
                });
            }
        }
    }

    fn finish_benchmarks_post_frame(&mut self, ctx: &egui::Context, frame_ms: f64) {
        if let Some(mut hb) = self.hover_bench.take() {
            if !self.loading && !self.nodes.is_empty() {
                hb.frame_ms.push(frame_ms);
                hb.hit_test_us.push(self.last_hit_test_us);
                if self.hovered_node.is_some() {
                    hb.hits += 1;
                }
                hb.index += 1;
            }
            if hb.index >= hb.samples {
                let rebuilds = self.gpu_rebuild_count.saturating_sub(hb.gpu_rebuilds_start);
                self.simulated_hover_pos = None;
                self.hovered_node = None;
                emit_json_event(serde_json::json!({
                    "event": "hover_bench",
                    "samples": hb.frame_ms.len(),
                    "hits": hb.hits,
                    "gpu_rebuilds": rebuilds,
                    "frame_ms": percentile_stats(&hb.frame_ms),
                    "hit_test_us": percentile_stats(&hb.hit_test_us),
                }));
            } else {
                self.hover_bench = Some(hb);
                ctx.request_repaint();
            }
        }

        if let Some(mut zb) = self.zoom_bench.take() {
            if !self.loading && !self.nodes.is_empty() {
                zb.frame_ms.push(frame_ms);
                zb.index += 1;
            }
            if zb.index >= zb.steps {
                let rebuilds = self.gpu_rebuild_count.saturating_sub(zb.gpu_rebuilds_start);
                emit_json_event(serde_json::json!({
                    "event": "zoom_bench",
                    "steps": zb.frame_ms.len(),
                    "gpu_rebuilds": rebuilds,
                    "frame_ms": percentile_stats(&zb.frame_ms),
                }));
            } else {
                self.zoom_bench = Some(zb);
                ctx.request_repaint();
            }
        }

        if let Some(mut st) = self.stress_click.take() {
            if !st.initialized {
                self.stress_click = Some(st);
                ctx.request_repaint();
                return;
            }
            st.frame_ms.push(frame_ms);
            let mut request_shot: Option<String> = None;
            let mut completed_step = false;
            if let Some(ref mut inflight) = st.in_flight {
                inflight.frames_waited += 1;
                let elapsed = inflight.clicked_at.elapsed();
                let timed_out = elapsed > Duration::from_secs(5);
                let conn_ready = !st.wait_connections || inflight.connections_ms.is_some() || timed_out;
                let det_ready = !st.wait_details || inflight.details_ms.is_some() || timed_out;
                if conn_ready && det_ready {
                    if let Some(path) = inflight.pending_shot.take() {
                        request_shot = Some(path);
                    } else if !self
                        .screenshot_in_flight
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        completed_step = true;
                    }
                }
            }
            if let Some(path) = request_shot {
                self.trigger_screenshot(ctx, path);
            }
            if completed_step {
                if let Some(inflight) = st.in_flight.take() {
                    st.click_sync_ms.push(inflight.click_sync_ms);
                    if let Some(c) = inflight.connections_ms {
                        st.connections_ms.push(c);
                    } else {
                        st.connection_timeouts += 1;
                    }
                    if let Some(d) = inflight.details_ms {
                        st.details_ms.push(d);
                    } else if st.wait_details {
                        st.detail_timeouts += 1;
                    }
                    st.merge_ms.push(inflight.merge_ms);
                    st.total_uncovered_added += inflight.uncovered_added;
                    st.next_pos += 1;
                    if st.next_pos % 200 == 0 && st.next_pos < st.file_indices.len() {
                        emit_json_event(serde_json::json!({
                            "event": "stress_progress",
                            "clicked": st.next_pos,
                            "total": st.file_indices.len(),
                            "elapsed_s": round2(st.started_at.elapsed().as_secs_f64()),
                            "gpu_rebuilds": self.gpu_rebuild_count.saturating_sub(st.gpu_rebuilds_start),
                        }));
                    }
                }
            }

            if st.next_pos >= st.file_indices.len()
                && st.in_flight.is_none()
                && !self
                    .screenshot_in_flight
                    .load(std::sync::atomic::Ordering::SeqCst)
            {
                let total_s = st.started_at.elapsed().as_secs_f64();
                let rebuilds = self.gpu_rebuild_count.saturating_sub(st.gpu_rebuilds_start);
                emit_json_event(serde_json::json!({
                    "event": "stress_done",
                    "files_clicked": st.next_pos,
                    "total_s": round2(total_s),
                    "files_per_sec": round2(if total_s > 0.0 { st.next_pos as f64 / total_s } else { 0.0 }),
                    "gpu_rebuilds": rebuilds,
                    "total_uncovered_added": st.total_uncovered_added,
                    "connection_timeouts": st.connection_timeouts,
                    "detail_timeouts": st.detail_timeouts,
                    "click_sync_ms": percentile_stats(&st.click_sync_ms),
                    "connections_ms": percentile_stats(&st.connections_ms),
                    "details_ms": percentile_stats(&st.details_ms),
                    "merge_ms": percentile_stats(&st.merge_ms),
                    "frame_ms": percentile_stats(&st.frame_ms),
                }));
            } else {
                self.stress_click = Some(st);
                ctx.request_repaint();
            }
        }
    }
}

struct HoverBenchState {
    samples: usize,
    index: usize,
    targets: Vec<usize>,
    frame_ms: Vec<f64>,
    hit_test_us: Vec<f64>,
    hits: usize,
    gpu_rebuilds_start: u64,
}

impl HoverBenchState {
    fn new(samples: usize, gpu_rebuilds_start: u64) -> Self {
        Self {
            samples,
            index: 0,
            targets: Vec::new(),
            frame_ms: Vec::with_capacity(samples),
            hit_test_us: Vec::with_capacity(samples),
            hits: 0,
            gpu_rebuilds_start,
        }
    }
}

struct ZoomBenchState {
    steps: usize,
    index: usize,
    frame_ms: Vec<f64>,
    gpu_rebuilds_start: u64,
}

impl ZoomBenchState {
    fn new(steps: usize, gpu_rebuilds_start: u64) -> Self {
        Self {
            steps,
            index: 0,
            frame_ms: Vec::with_capacity(steps),
            gpu_rebuilds_start,
        }
    }
}

struct StressInFlight {
    clicked_at: Instant,
    click_sync_ms: f64,
    connections_ms: Option<f64>,
    details_ms: Option<f64>,
    merge_ms: f64,
    uncovered_added: usize,
    frames_waited: usize,
    pending_shot: Option<String>,
}

struct StressClickState {
    max_files: Option<usize>,
    wait_details: bool,
    wait_connections: bool,
    screenshot_dir: Option<String>,
    screenshot_every: Option<usize>,
    initialized: bool,
    file_indices: Vec<usize>,
    next_pos: usize,
    in_flight: Option<StressInFlight>,
    started_at: Instant,
    gpu_rebuilds_start: u64,
    click_sync_ms: Vec<f64>,
    connections_ms: Vec<f64>,
    details_ms: Vec<f64>,
    merge_ms: Vec<f64>,
    frame_ms: Vec<f64>,
    total_uncovered_added: usize,
    connection_timeouts: usize,
    detail_timeouts: usize,
}

impl StressClickState {
    fn new(
        max_files: Option<usize>,
        wait_details: bool,
        wait_connections: bool,
        screenshot_dir: Option<String>,
        screenshot_every: Option<usize>,
        gpu_rebuilds_start: u64,
    ) -> Self {
        Self {
            max_files,
            wait_details,
            wait_connections,
            screenshot_dir,
            screenshot_every,
            initialized: false,
            file_indices: Vec::new(),
            next_pos: 0,
            in_flight: None,
            started_at: Instant::now(),
            gpu_rebuilds_start,
            click_sync_ms: Vec::new(),
            connections_ms: Vec::new(),
            details_ms: Vec::new(),
            merge_ms: Vec::new(),
            frame_ms: Vec::new(),
            total_uncovered_added: 0,
            connection_timeouts: 0,
            detail_timeouts: 0,
        }
    }

    fn mark_details_received(&mut self) {
        if let Some(ref mut inflight) = self.in_flight {
            if inflight.details_ms.is_none() {
                inflight.details_ms = Some(inflight.clicked_at.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    fn mark_connections_received(&mut self, merge_ms: f64, uncovered_added: usize) {
        if let Some(ref mut inflight) = self.in_flight {
            if inflight.connections_ms.is_none() {
                inflight.connections_ms =
                    Some(inflight.clicked_at.elapsed().as_secs_f64() * 1000.0);
                inflight.merge_ms = merge_ms;
                inflight.uncovered_added = uncovered_added;
            }
        }
    }

    fn screenshot_path_for(&self, pos: usize) -> Option<String> {
        let dir = self.screenshot_dir.as_deref()?;
        let every = self.screenshot_every.unwrap_or(0);
        if every == 0 {
            return None;
        }
        if pos == 0 || pos.is_multiple_of(every) {
            Some(format!("{dir}/stress_{pos:04}.png"))
        } else {
            None
        }
    }
}

fn hash_string_set(set: &HashSet<String>) -> u64 {
    let mut acc = (set.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for s in set {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        acc ^= h.rotate_left(7);
    }
    acc
}

fn emit_json_event(val: serde_json::Value) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{val}");
    let _ = out.flush();
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn percentile_stats(samples: &[f64]) -> serde_json::Value {
    if samples.is_empty() {
        return serde_json::json!({
            "count": 0,
            "mean": 0.0,
            "p50": 0.0,
            "p95": 0.0,
            "p99": 0.0,
            "max": 0.0,
        });
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let mean = sorted.iter().sum::<f64>() / n as f64;
    let pct = |p: f64| -> f64 {
        let idx = (((n - 1) as f64) * p).round() as usize;
        sorted[idx.min(n - 1)]
    };
    serde_json::json!({
        "count": n,
        "mean": round2(mean),
        "p50": round2(pct(0.50)),
        "p95": round2(pct(0.95)),
        "p99": round2(pct(0.99)),
        "max": round2(sorted[n - 1]),
    })
}

fn save_color_image_png(path: &str, image: &egui::ColorImage) -> std::io::Result<()> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    let width = image.resolution()[0] as u32;
    let height = image.resolution()[1] as u32;
    let pixels = image.pixels();
    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    for y in 0..height as usize {
        raw.push(0u8);
        let row = &pixels[y * width as usize..(y + 1) * width as usize];
        for px in row {
            raw.extend_from_slice(&px.to_array());
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&raw)?;
    let compressed = encoder.finish()?;

    let mut png = Vec::with_capacity(compressed.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &compressed);
    write_png_chunk(&mut png, b"IEND", &[]);

    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, png)
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

impl eframe::App for GraphViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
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

    let m = &node.metrics;
    if m.sloc > 0
        || m.cyclomatic > 0
        || m.cognitive > 0
        || m.fan_in > 0
        || m.impact_count > 0
        || m.in_cycle
        || m.hotspot_score > 0.0
    {
        let cycle_str = if m.in_cycle {
            format!(" | In Cycle ({})", m.cycle_size)
        } else {
            String::new()
        };
        if node.kind.is_container() && m.symbol_count > 0 {
            lines.push(format!(
                "Metrics: Hotspot {:.1}/100 | Max Cog {} (Sum {}) | Max Cyc {} (Sum {}) | Nest {} | SLOC {} | {} syms | In {} / Out {} | Blast {} | PageRank {:.1}{}",
                m.hotspot_score,
                m.cognitive,
                m.total_cognitive,
                m.cyclomatic,
                m.total_cyclomatic,
                m.max_nesting,
                m.sloc,
                m.symbol_count,
                m.fan_in,
                m.fan_out,
                m.impact_count,
                m.pagerank,
                cycle_str
            ));
        } else {
            lines.push(format!(
                "Metrics: Hotspot {:.1}/100 | Cog {} | Cyc {} | Nest {} | SLOC {} | Params {} | In {} / Out {} | Blast {} | PageRank {:.1}{}",
                m.hotspot_score,
                m.cognitive,
                m.cyclomatic,
                m.max_nesting,
                m.sloc,
                m.param_count,
                m.fan_in,
                m.fan_out,
                m.impact_count,
                m.pagerank,
                cycle_str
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

fn cubic_bezier_point(p0: Pos2, p1: Pos2, p2: Pos2, p3: Pos2, t: f32) -> Pos2 {
    let u = 1.0 - t;
    let tt = t * t;
    let uu = u * u;
    let uuu = uu * u;
    let ttt = tt * t;
    Pos2::new(
        uuu * p0.x + 3.0 * uu * t * p1.x + 3.0 * u * tt * p2.x + ttt * p3.x,
        uuu * p0.y + 3.0 * uu * t * p1.y + 3.0 * u * tt * p2.y + ttt * p3.y,
    )
}

fn sample_cubic_bezier(p0: Pos2, p1: Pos2, p2: Pos2, p3: Pos2, segments: usize) -> Vec<Pos2> {
    let n = segments.max(2);
    (0..=n)
        .map(|i| cubic_bezier_point(p0, p1, p2, p3, i as f32 / n as f32))
        .collect()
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

fn clip_segment_to_rect(a: Pos2, b: Pos2, clip: Rect) -> Option<(f32, f32)> {
    if !clip.is_positive() {
        return None;
    }
    let delta = b - a;
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    for (p, q) in [
        (-delta.x, a.x - clip.min.x),
        (delta.x, clip.max.x - a.x),
        (-delta.y, a.y - clip.min.y),
        (delta.y, clip.max.y - a.y),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let r = q / p;
        if p < 0.0 {
            if r > t1 {
                return None;
            }
            if r > t0 {
                t0 = r;
            }
        } else {
            if r < t0 {
                return None;
            }
            if r < t1 {
                t1 = r;
            }
        }
    }
    (t0.is_finite() && t1.is_finite() && t0 <= t1).then_some((t0, t1))
}

fn advance_dash_phase(
    in_dash: &mut bool,
    phase_remaining: &mut f32,
    mut dist: f32,
    dash_len: f32,
    gap_len: f32,
) {
    if !dist.is_finite() || dist <= 0.0 {
        return;
    }
    if dist < *phase_remaining {
        *phase_remaining -= dist;
        return;
    }
    dist -= *phase_remaining;
    *in_dash = !*in_dash;
    let period = dash_len + gap_len;
    if dist >= period {
        let cycles = (dist / period).floor();
        let rem = dist - cycles * period;
        dist = if rem > 0.0 { rem } else { 0.0 };
    }
    let cur_len = if *in_dash { dash_len } else { gap_len };
    if dist >= cur_len {
        dist -= cur_len;
        *in_dash = !*in_dash;
        let next_len = if *in_dash { dash_len } else { gap_len };
        *phase_remaining = (next_len - dist).max(1e-4);
    } else {
        *phase_remaining = (cur_len - dist).max(1e-4);
    }
}

fn walk_dashed_polyline(
    pts: &[Pos2],
    dash_len: f32,
    gap_len: f32,
    clip: Option<Rect>,
    mut emit: impl FnMut(Pos2, Pos2),
) {
    if pts.len() < 2
        || !dash_len.is_finite()
        || dash_len <= 0.0
        || !gap_len.is_finite()
        || gap_len < 0.0
    {
        return;
    }
    if gap_len <= 0.0 {
        for pair in pts.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let delta = b - a;
            let seg_len = delta.length();
            if !seg_len.is_finite() || seg_len <= 0.0001 {
                continue;
            }
            if let Some(clip_rect) = clip {
                if let Some((t0, t1)) = clip_segment_to_rect(a, b, clip_rect) {
                    if t1 > t0 {
                        emit(a + delta * t0, a + delta * t1);
                    }
                }
            } else {
                emit(a, b);
            }
        }
        return;
    }

    let mut in_dash = true;
    let mut phase_remaining = dash_len;
    for pair in pts.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let delta = b - a;
        let seg_len = delta.length();
        if !seg_len.is_finite() || seg_len <= 0.0001 {
            continue;
        }
        let (local_start, local_end) = if let Some(clip_rect) = clip {
            let Some((t0, t1)) = clip_segment_to_rect(a, b, clip_rect) else {
                advance_dash_phase(
                    &mut in_dash,
                    &mut phase_remaining,
                    seg_len,
                    dash_len,
                    gap_len,
                );
                continue;
            };
            let start = (t0.clamp(0.0, 1.0) * seg_len).max(0.0);
            let end = (t1.clamp(0.0, 1.0) * seg_len).min(seg_len);
            if end <= start {
                advance_dash_phase(
                    &mut in_dash,
                    &mut phase_remaining,
                    seg_len,
                    dash_len,
                    gap_len,
                );
                continue;
            }
            (start, end)
        } else {
            (0.0, seg_len)
        };

        if local_start > 0.0 {
            advance_dash_phase(
                &mut in_dash,
                &mut phase_remaining,
                local_start,
                dash_len,
                gap_len,
            );
        }
        let dir = delta / seg_len;
        let mut local = local_start;
        while local < local_end {
            let left = local_end - local;
            if left <= 0.0 {
                break;
            }
            let step = phase_remaining.min(left);
            let next_local = local + step;
            if next_local <= local {
                break;
            }
            if in_dash {
                emit(a + dir * local, a + dir * next_local);
            }
            local = next_local;
            phase_remaining -= step;
            if phase_remaining <= 1e-4 {
                in_dash = !in_dash;
                phase_remaining = if in_dash { dash_len } else { gap_len };
            }
        }
        let tail = seg_len - local_end;
        if tail > 0.0 {
            advance_dash_phase(
                &mut in_dash,
                &mut phase_remaining,
                tail,
                dash_len,
                gap_len,
            );
        }
    }
}

#[cfg(test)]
fn dashed_polyline_segments(
    pts: &[Pos2],
    dash_len: f32,
    gap_len: f32,
) -> Vec<(Pos2, Pos2)> {
    let mut segments = Vec::new();
    walk_dashed_polyline(pts, dash_len, gap_len, None, |start, end| {
        segments.push((start, end));
    });
    segments
}

fn paint_dashed_polyline(
    painter: &egui::Painter,
    pts: &[Pos2],
    stroke: Stroke,
    dash_len: f32,
    gap_len: f32,
) {
    let clip = painter.clip_rect().expand(16.0);
    walk_dashed_polyline(pts, dash_len, gap_len, Some(clip), |start, end| {
        painter.line_segment([start, end], stroke);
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
}

fn node_health_summary(
    node: &GraphNode,
    focus: FocusPreset,
    color_mode: ColorMode,
) -> (&'static str, Color32, String) {
    let m = &node.metrics;
    let noun = if node.kind == NodeKind::File {
        "file"
    } else if node.kind.is_container() {
        "container"
    } else {
        "symbol"
    };
    let effective_mode = match focus {
        FocusPreset::Hotspots => ColorMode::Hotspot,
        FocusPreset::Complex => ColorMode::Complexity,
        FocusPreset::MostHit => ColorMode::MostHit,
        FocusPreset::Cycles => ColorMode::Cycles,
        FocusPreset::All => color_mode,
    };

    match effective_mode {
        ColorMode::Hotspot => {
            let cycle_note = if m.in_cycle {
                format!(" It is also inside a {}-node dependency cycle.", m.cycle_size)
            } else {
                String::new()
            };
            if m.hotspot_score >= 65.0 {
                (
                    "High-Risk Hotspot",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "This {noun} is both hard to follow and heavily relied on ({} upstream nodes in its blast radius). Changes here carry high risk without strong test coverage.{cycle_note}",
                        m.impact_count
                    ),
                )
            } else if m.hotspot_score >= 35.0 {
                (
                    "Moderate Hotspot",
                    Color32::from_rgb(212, 180, 106),
                    format!(
                        "Notable mix of code complexity (Cog {}) and downstream reach ({} upstream nodes). Worth extra review when modifying.{cycle_note}",
                        m.cognitive, m.impact_count
                    ),
                )
            } else {
                (
                    "Low-Risk Code",
                    Color32::from_rgb(126, 196, 158),
                    format!(
                        "Relatively simple and/or isolated, so edits to this {noun} are unlikely to trigger wide regressions.{cycle_note}"
                    ),
                )
            }
        }
        ColorMode::Complexity => {
            if m.cognitive >= 25 || m.max_nesting >= 5 {
                (
                    "Hard to Follow",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "Heavy branching or deep nesting ({} nesting levels, {} independent paths across {} lines). Good candidate to split into smaller helpers.",
                        m.max_nesting, m.cyclomatic, m.sloc
                    ),
                )
            } else if m.cognitive >= 12 || m.max_nesting >= 3 {
                (
                    "Moderately Complex",
                    Color32::from_rgb(212, 180, 106),
                    format!(
                        "Several nested branches ({} paths, depth {}). Manageable today, but watch for further growth.",
                        m.cyclomatic, m.max_nesting
                    ),
                )
            } else {
                (
                    "Easy to Read",
                    Color32::from_rgb(126, 196, 158),
                    format!(
                        "Flat, straightforward control flow ({} paths, depth {}) that is easy to understand and test.",
                        m.cyclomatic, m.max_nesting
                    ),
                )
            }
        }
        ColorMode::MostHit => {
            if m.impact_count >= 15 || m.fan_in >= 10 {
                (
                    "High-Impact Hub",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "Core dependency used directly in {} place{} with a blast radius of {} upstream nodes. Breaking its contract ripples across the codebase.",
                        m.fan_in,
                        if m.fan_in == 1 { "" } else { "s" },
                        m.impact_count
                    ),
                )
            } else if m.impact_count >= 4 || m.fan_in >= 3 {
                (
                    "Shared Dependency",
                    Color32::from_rgb(212, 180, 106),
                    format!(
                        "Reused by {} direct caller{}/importer{} ({} total upstream ripple). Check dependents before changing behavior.",
                        m.fan_in,
                        if m.fan_in == 1 { "" } else { "s" },
                        if m.fan_in == 1 { "" } else { "s" },
                        m.impact_count
                    ),
                )
            } else {
                (
                    "Localized Impact",
                    Color32::from_rgb(126, 196, 158),
                    format!(
                        "Few or no upstream dependents ({} direct, {} blast radius), so changes here stay contained.",
                        m.fan_in, m.impact_count
                    ),
                )
            }
        }
        ColorMode::Cycles => {
            if m.in_cycle {
                (
                    "Circular Dependency",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "Part of a {}-node dependency loop where files/symbols depend on each other. Cycles tightly couple code and make refactoring or isolated testing harder.",
                        m.cycle_size
                    ),
                )
            } else {
                (
                    "No Dependency Cycle",
                    Color32::from_rgb(126, 196, 158),
                    format!(
                        "This {noun} is not part of any circular dependency loop — its dependencies flow cleanly in one direction."
                    ),
                )
            }
        }
        ColorMode::SemanticCluster => {
            let label = node
                .semantic_label
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("unclustered");
            (
                "Semantic Cluster",
                node.semantic_cluster
                    .map(semantic_cluster_color)
                    .unwrap_or(Color32::from_rgb(126, 196, 158)),
                format!(
                    "This {noun} belongs to semantic cluster \"{label}\"{}.",
                    node.semantic_cluster
                        .map(|c| format!(" (#{c})"))
                        .unwrap_or_default()
                ),
            )
        }
        ColorMode::Kind => {
            if m.in_cycle && m.hotspot_score >= 35.0 {
                (
                    "Hotspot in a Cycle",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "Complex, widely depended-on {noun} ({} upstream ripple) sitting inside a {}-node circular dependency loop.",
                        m.impact_count, m.cycle_size
                    ),
                )
            } else if m.hotspot_score >= 65.0 {
                (
                    "High-Risk Hotspot",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "Complex code with a wide blast radius ({} upstream nodes). High priority for tests or refactoring.",
                        m.impact_count
                    ),
                )
            } else if m.in_cycle {
                (
                    "Circular Dependency",
                    Color32::from_rgb(224, 108, 117),
                    format!(
                        "Part of a {}-node dependency loop where files/symbols mutually depend on each other.",
                        m.cycle_size
                    ),
                )
            } else if m.impact_count >= 15 || m.fan_in >= 10 {
                (
                    "High-Impact Hub",
                    Color32::from_rgb(212, 180, 106),
                    format!(
                        "Core dependency relied on by {} direct callers/importers ({} upstream blast radius).",
                        m.fan_in, m.impact_count
                    ),
                )
            } else if m.cognitive >= 25 || m.max_nesting >= 5 {
                (
                    "Hard to Follow",
                    Color32::from_rgb(212, 180, 106),
                    format!(
                        "High branching/nesting complexity (Cog {}, depth {}, {} paths) — consider simplifying.",
                        m.cognitive, m.max_nesting, m.cyclomatic
                    ),
                )
            } else if m.hotspot_score >= 35.0 {
                (
                    "Moderate Risk",
                    Color32::from_rgb(212, 180, 106),
                    format!(
                        "Moderate complexity and usage ({} upstream ripple). Worth careful review when editing.",
                        m.impact_count
                    ),
                )
            } else {
                (
                    "Healthy / Low Risk",
                    Color32::from_rgb(126, 196, 158),
                    format!(
                        "Straightforward {noun} with low risk and limited blast radius ({} upstream nodes).",
                        m.impact_count
                    ),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashed_polyline_terminates_across_fractional_zooms() {
        let pts = sample_cubic_bezier(
            Pos2::new(48.0, 34.0),
            Pos2::new(420.0, -260.0),
            Pos2::new(880.0, 420.0),
            Pos2::new(1210.0, 34.0),
            18,
        );
        let total_len: f32 = pts.windows(2).map(|pair| (pair[1] - pair[0]).length()).sum();

        for i in 0..4000 {
            let zoom = 0.006 + i as f32 * 0.0011;
            let dash = (6.0 * zoom).clamp(3.0, 20.0);
            let gap = (4.0 * zoom).clamp(2.0, 14.0);
            let segments = dashed_polyline_segments(&pts, dash, gap);
            let max_segments =
                (total_len / (dash + gap)).ceil() as usize + pts.len() + 2;
            assert!(!segments.is_empty());
            assert!(
                segments.len() <= max_segments,
                "zoom={zoom} dash={dash} gap={gap} segments={} max={max_segments}",
                segments.len()
            );
            for (start, end) in segments {
                assert!(start.x.is_finite() && start.y.is_finite());
                assert!(end.x.is_finite() && end.y.is_finite());
            }
        }

        for i in 0..1000 {
            let zoom = 0.4 + i as f32 * 0.0021;
            let segments = dashed_polyline_segments(&pts, 6.0 * zoom, 4.0 * zoom);
            assert!(!segments.is_empty());
            assert!(segments.iter().all(|(start, end)| {
                start.x.is_finite()
                    && start.y.is_finite()
                    && end.x.is_finite()
                    && end.y.is_finite()
            }));
        }

        assert!(dashed_polyline_segments(&[], 4.0, 2.0).is_empty());
        let solid = dashed_polyline_segments(&pts, 4.0, 0.0);
        assert_eq!(solid.len(), pts.len() - 1);
    }

    #[test]
    fn dashed_polyline_clips_offscreen_parts_and_preserves_phase() {
        let pts = [Pos2::new(0.0, 0.0), Pos2::new(100.0, 0.0), Pos2::new(100.0, 100.0)];
        let clip = Rect::from_min_max(Pos2::new(90.0, 20.0), Pos2::new(110.0, 40.0));
        let mut clipped = Vec::new();
        walk_dashed_polyline(&pts, 10.0, 5.0, Some(clip), |start, end| {
            clipped.push((start, end));
        });
        assert_eq!(clipped.len(), 2);
        assert!((clipped[0].0.x - 100.0).abs() < 1e-3);
        assert!((clipped[0].0.y - 20.0).abs() < 1e-3);
        assert!((clipped[0].1.x - 100.0).abs() < 1e-3);
        assert!((clipped[0].1.y - 30.0).abs() < 1e-3);
        assert!((clipped[1].0.x - 100.0).abs() < 1e-3);
        assert!((clipped[1].0.y - 35.0).abs() < 1e-3);
        assert!((clipped[1].1.x - 100.0).abs() < 1e-3);
        assert!((clipped[1].1.y - 40.0).abs() < 1e-3);

        let far_clip = Rect::from_min_max(Pos2::new(-50.0, -50.0), Pos2::new(-40.0, -40.0));
        let mut far_segments = Vec::new();
        walk_dashed_polyline(&pts, 10.0, 5.0, Some(far_clip), |start, end| {
            far_segments.push((start, end));
        });
        assert!(far_segments.is_empty());
    }
}

