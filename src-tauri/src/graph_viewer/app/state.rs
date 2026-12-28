use std::collections::HashSet;

use eframe::egui::Color32;

use super::super::data::{DrillMode, DEFAULT_NODE_LIMIT};
use crate::services::graph::{EdgeKind, GraphNode, NodeKind, NodeSortBy, Subgraph};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasMode {
    #[default]
    Graph,
    Flow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMode {
    #[default]
    Kind,
    Hotspot,
    Complexity,
    MostHit,
    Cycles,
    SemanticCluster,
}

impl ColorMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Kind => "Kind",
            Self::Hotspot => "Hotspot Risk",
            Self::Complexity => "Complexity",
            Self::MostHit => "Most Hit",
            Self::Cycles => "Cycles",
            Self::SemanticCluster => "Semantic Cluster",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Kind => {
                "Color nodes by code type (files, classes, functions, components) with neutral sizing."
            }
            Self::Hotspot => {
                "Color by Hotspot Risk (0-100): combines code complexity with how many other nodes depend on it, plus a 1.22x boost if it is in a dependency cycle. Larger dots have a bigger ripple effect; coral rings mark cycles."
            }
            Self::Complexity => {
                "Color by Cognitive Complexity: measures how hard code is to follow by weighting branches (if/loops/catch/match) by their nesting depth. Larger dots have more upstream dependents."
            }
            Self::MostHit => {
                "Color by Blast Radius & Usage: highlights core hubs that many upstream files or symbols call or import (direct callers + transitive dependents up to 5 hops away + PageRank)."
            }
            Self::Cycles => {
                "Highlight circular dependencies (Tarjan strongly connected components): coral nodes and edges form a loop of 2+ files or symbols that mutually depend on each other."
            }
            Self::SemanticCluster => {
                "Color by semantic cluster computed from the repo's dense embeddings (k-means over per-symbol pooled vectors)."
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusPreset {
    #[default]
    All,
    Hotspots,
    Complex,
    MostHit,
    Cycles,
}

impl FocusPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Default",
            Self::Hotspots => "Hotspots",
            Self::Complex => "Complex",
            Self::MostHit => "Most Hit",
            Self::Cycles => "Cycles",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::All => {
                "Default view: loads the most-connected nodes colored by type (files, classes, functions, components) with no risk heatmap."
            }
            Self::Hotspots => {
                "Focus on the riskiest code to change (Hotspot Score 0-100).\nHow it's calculated: combines code complexity (cognitive, cyclomatic, nesting depth, line count) x structural impact (direct callers, transitive blast radius, PageRank) x 1.22 if inside a dependency cycle."
            }
            Self::Complex => {
                "Focus on the hardest-to-read code (Cognitive Complexity).\nHow it's calculated: counts control-flow branches (if, loops, switch, catch, boolean chains) with extra penalty for each level of nesting. Files and classes roll up their worst symbol."
            }
            Self::MostHit => {
                "Focus on the highest-impact core hubs (Blast Radius).\nHow it's calculated: traces callers/importers backward up to 5 hops to count how many upstream nodes could be affected by a change here, ranked with direct fan-in and PageRank."
            }
            Self::Cycles => {
                "Focus on circular dependencies (dependency loops).\nHow it's calculated: runs Tarjan's strongly connected components (SCC) algorithm on call/import edges to find groups of 2+ files or symbols that directly or indirectly depend on each other."
            }
        }
    }

    pub fn sort_by(self) -> NodeSortBy {
        match self {
            Self::All => NodeSortBy::Degree,
            Self::Hotspots => NodeSortBy::Hotspot,
            Self::Complex => NodeSortBy::Cognitive,
            Self::MostHit => NodeSortBy::Impact,
            Self::Cycles => NodeSortBy::Cycles,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HotListSort {
    #[default]
    Hits,
    Risk,
    Complex,
    Nesting,
}

impl HotListSort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hits => "Hits",
            Self::Risk => "Risk",
            Self::Complex => "Complex",
            Self::Nesting => "Nesting",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Hits => "Sort by most direct connections (incoming + outgoing calls/imports).",
            Self::Risk => "Sort by composite Hotspot Risk score (0-100): complexity x blast radius.",
            Self::Complex => "Sort by Cognitive Complexity (nesting-weighted branch difficulty).",
            Self::Nesting => "Sort by deepest control-flow nesting level (if/loop inside if/loop).",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetricThresholds {
    pub min_cognitive: i64,
    pub min_cyclomatic: i64,
    pub min_nesting: i64,
    pub min_fan_in: i64,
    pub cycles_only: bool,
}

impl MetricThresholds {
    pub fn is_active(&self) -> bool {
        self.min_cognitive > 0
            || self.min_cyclomatic > 0
            || self.min_nesting > 0
            || self.min_fan_in > 0
            || self.cycles_only
    }

    pub fn matches(&self, node: &GraphNode) -> bool {
        let m = &node.metrics;
        if self.min_cognitive > 0 && m.cognitive < self.min_cognitive {
            return false;
        }
        if self.min_cyclomatic > 0 && m.cyclomatic < self.min_cyclomatic {
            return false;
        }
        if self.min_nesting > 0 && m.max_nesting < self.min_nesting {
            return false;
        }
        if self.min_fan_in > 0 && m.fan_in < self.min_fan_in {
            return false;
        }
        if self.cycles_only && !m.in_cycle {
            return false;
        }
        true
    }
}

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
            Self::Files => Color32::from_rgb(96, 165, 250),
            Self::Classes => Color32::from_rgb(192, 132, 252),
            Self::Functions => Color32::from_rgb(52, 211, 153),
            Self::Components => Color32::from_rgb(251, 146, 60),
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
            Self::Calls => Color32::from_rgb(96, 165, 218),
            Self::Imports => Color32::from_rgb(168, 152, 118),
            Self::Extends => Color32::from_rgb(176, 136, 232),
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

    pub fn node_mask(&self) -> [bool; 4] {
        [
            self.show_files,
            self.show_classes,
            self.show_functions,
            self.show_components,
        ]
    }

    pub fn edge_mask(&self) -> [bool; 3] {
        [self.show_calls, self.show_imports, self.show_extends]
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

    pub fn enable_for_prepared(
        &mut self,
        nodes: &[crate::services::graph::GraphNode],
        edges: &[(usize, usize, EdgeKind)],
    ) {
        for node in nodes {
            match NodeCategory::from_kind(node.kind) {
                NodeCategory::Files => self.show_files = true,
                NodeCategory::Classes => self.show_classes = true,
                NodeCategory::Functions => self.show_functions = true,
                NodeCategory::Components => self.show_components = true,
            }
        }
        for &(_, _, kind) in edges {
            match EdgeCategory::from_kind(kind) {
                EdgeCategory::Calls => self.show_calls = true,
                EdgeCategory::Imports => self.show_imports = true,
                EdgeCategory::Extends => self.show_extends = true,
            }
        }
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
pub(super) enum ViewRequest {
    Filtered {
        repo: String,
        filters: FilterState,
        excluded_extensions: HashSet<String>,
        query: String,
    },
    Neighborhood {
        node_id: String,
        mode: DrillMode,
        depth: usize,
    },
}

#[derive(Debug, Clone)]
pub struct GraphEdgeIndexed {
    pub src: usize,
    pub dst: usize,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuBuildSig {
    pub geometry_rev: u64,
    pub path_nodes: usize,
    pub vis_nodes: usize,
    pub vis_edges: usize,
    pub vis_hash: u64,
    pub color_mode: ColorMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibilitySig {
    pub graph_rev: u64,
    pub show_files: bool,
    pub show_classes: bool,
    pub show_functions: bool,
    pub show_components: bool,
    pub show_calls: bool,
    pub show_imports: bool,
    pub show_extends: bool,
    pub hide_unconnected: bool,
    pub search_query: String,
    pub thresholds: MetricThresholds,
    pub ext_rev: u64,
    pub risk_rev: u64,
    pub path_rev: u64,
}

#[derive(Debug, Default)]
pub struct VisibilityCache {
    pub sig: Option<VisibilitySig>,
    pub pinned_selected: Option<usize>,
    pub node_matches: Vec<bool>,
    pub node_visible: Vec<bool>,
    pub edge_visible: Vec<bool>,
    pub vis_nodes: usize,
    pub vis_edges: usize,
    pub vis_hash: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotListSig {
    pub vis_hash: u64,
    pub base_node_count: usize,
    pub hot_list_sort: HotListSort,
    pub focus_preset: FocusPreset,
    pub color_mode: ColorMode,
}

#[derive(Debug, Clone)]
pub struct HotListEntry {
    pub idx: usize,
    pub name: String,
    pub color: Color32,
    pub badge: String,
    pub badge_color: Option<Color32>,
}

#[derive(Debug, Default)]
pub struct HotListCache {
    pub sig: Option<HotListSig>,
    pub entries: Vec<HotListEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowLayoutSig {
    pub geometry_rev: u64,
    pub vis_hash: u64,
    pub root_id: Option<String>,
}
