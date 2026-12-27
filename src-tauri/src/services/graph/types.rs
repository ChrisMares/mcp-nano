use std::collections::HashMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    File,
    Module,
    Class,
    Struct,
    Interface,
    Trait,
    Protocol,
    Function,
    Method,
    Property,
    Field,
    Variable,
    Constant,
    Enum,
    EnumMember,
    TypeAlias,
    Namespace,
    Parameter,
    Import,
    Export,
    Route,
    Component,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::File => "file",
            NodeKind::Module => "module",
            NodeKind::Class => "class",
            NodeKind::Struct => "struct",
            NodeKind::Interface => "interface",
            NodeKind::Trait => "trait",
            NodeKind::Protocol => "protocol",
            NodeKind::Function => "function",
            NodeKind::Method => "method",
            NodeKind::Property => "property",
            NodeKind::Field => "field",
            NodeKind::Variable => "variable",
            NodeKind::Constant => "constant",
            NodeKind::Enum => "enum",
            NodeKind::EnumMember => "enum_member",
            NodeKind::TypeAlias => "type_alias",
            NodeKind::Namespace => "namespace",
            NodeKind::Parameter => "parameter",
            NodeKind::Import => "import",
            NodeKind::Export => "export",
            NodeKind::Route => "route",
            NodeKind::Component => "component",
        }
    }

    pub fn is_container(self) -> bool {
        matches!(
            self,
            NodeKind::File
                | NodeKind::Class
                | NodeKind::Interface
                | NodeKind::Struct
                | NodeKind::Trait
                | NodeKind::Protocol
                | NodeKind::Module
                | NodeKind::Namespace
                | NodeKind::Enum
        )
    }

    pub fn is_callable(self) -> bool {
        matches!(self, NodeKind::Function | NodeKind::Method | NodeKind::Component)
    }
}

impl FromStr for NodeKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "file" => Ok(NodeKind::File),
            "module" => Ok(NodeKind::Module),
            "class" => Ok(NodeKind::Class),
            "struct" => Ok(NodeKind::Struct),
            "interface" => Ok(NodeKind::Interface),
            "trait" => Ok(NodeKind::Trait),
            "protocol" => Ok(NodeKind::Protocol),
            "function" => Ok(NodeKind::Function),
            "method" => Ok(NodeKind::Method),
            "property" => Ok(NodeKind::Property),
            "field" => Ok(NodeKind::Field),
            "variable" => Ok(NodeKind::Variable),
            "constant" => Ok(NodeKind::Constant),
            "enum" => Ok(NodeKind::Enum),
            "enum_member" => Ok(NodeKind::EnumMember),
            "type_alias" => Ok(NodeKind::TypeAlias),
            "namespace" => Ok(NodeKind::Namespace),
            "parameter" => Ok(NodeKind::Parameter),
            "import" => Ok(NodeKind::Import),
            "export" => Ok(NodeKind::Export),
            "route" => Ok(NodeKind::Route),
            "component" => Ok(NodeKind::Component),
            other => Err(format!("unknown NodeKind: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Contains,
    Calls,
    Imports,
    Exports,
    Extends,
    Implements,
    References,
    TypeOf,
    Returns,
    Instantiates,
    Overrides,
    Decorates,
}

impl EdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Contains => "contains",
            EdgeKind::Calls => "calls",
            EdgeKind::Imports => "imports",
            EdgeKind::Exports => "exports",
            EdgeKind::Extends => "extends",
            EdgeKind::Implements => "implements",
            EdgeKind::References => "references",
            EdgeKind::TypeOf => "type_of",
            EdgeKind::Returns => "returns",
            EdgeKind::Instantiates => "instantiates",
            EdgeKind::Overrides => "overrides",
            EdgeKind::Decorates => "decorates",
        }
    }

    pub fn bfs_priority(self) -> u8 {
        match self {
            EdgeKind::Contains => 0,
            EdgeKind::Calls => 1,
            _ => 2,
        }
    }
}

impl FromStr for EdgeKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "contains" => Ok(EdgeKind::Contains),
            "calls" => Ok(EdgeKind::Calls),
            "imports" => Ok(EdgeKind::Imports),
            "exports" => Ok(EdgeKind::Exports),
            "extends" => Ok(EdgeKind::Extends),
            "implements" => Ok(EdgeKind::Implements),
            "references" => Ok(EdgeKind::References),
            "type_of" => Ok(EdgeKind::TypeOf),
            "returns" => Ok(EdgeKind::Returns),
            "instantiates" => Ok(EdgeKind::Instantiates),
            "overrides" => Ok(EdgeKind::Overrides),
            "decorates" => Ok(EdgeKind::Decorates),
            other => Err(format!("unknown EdgeKind: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EdgeProvenance {
    TreeSitter,
    Import,
    Heuristic,
    Scip,
}

impl EdgeProvenance {
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeProvenance::TreeSitter => "tree-sitter",
            EdgeProvenance::Import => "import",
            EdgeProvenance::Heuristic => "heuristic",
            EdgeProvenance::Scip => "scip",
        }
    }
}

impl FromStr for EdgeProvenance {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "tree-sitter" => Ok(EdgeProvenance::TreeSitter),
            "import" => Ok(EdgeProvenance::Import),
            "heuristic" => Ok(EdgeProvenance::Heuristic),
            "scip" => Ok(EdgeProvenance::Scip),
            other => Err(format!("unknown EdgeProvenance: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefStatus {
    Pending,
    Failed,
}

impl RefStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RefStatus::Pending => "pending",
            RefStatus::Failed => "failed",
        }
    }
}

impl FromStr for RefStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(RefStatus::Pending),
            "failed" => Ok(RefStatus::Failed),
            other => Err(format!("unknown RefStatus: {other}")),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeMetrics {
    pub sloc: i64,
    pub cyclomatic: i64,
    pub cognitive: i64,
    pub max_nesting: i64,
    pub param_count: i64,
    pub symbol_count: i64,
    pub total_cyclomatic: i64,
    pub total_cognitive: i64,
    pub fan_in: i64,
    pub fan_out: i64,
    pub impact_count: i64,
    pub pagerank: f64,
    pub in_cycle: bool,
    pub cycle_size: i64,
    pub hotspot_score: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeSortBy {
    #[default]
    Degree,
    Hotspot,
    Cognitive,
    Cyclomatic,
    Nesting,
    Impact,
    FanIn,
    Pagerank,
    Cycles,
}

impl FromStr for NodeSortBy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "degree" => Ok(NodeSortBy::Degree),
            "hotspot" => Ok(NodeSortBy::Hotspot),
            "cognitive" => Ok(NodeSortBy::Cognitive),
            "cyclomatic" => Ok(NodeSortBy::Cyclomatic),
            "nesting" => Ok(NodeSortBy::Nesting),
            "impact" => Ok(NodeSortBy::Impact),
            "fan_in" => Ok(NodeSortBy::FanIn),
            "pagerank" => Ok(NodeSortBy::Pagerank),
            "cycles" => Ok(NodeSortBy::Cycles),
            other => Err(format!("unknown NodeSortBy: {other}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub repo_name: String,
    pub kind: NodeKind,
    pub name: String,
    pub qualified_name: String,
    pub file_path: String,
    pub language: String,
    pub start_line: i64,
    pub end_line: i64,
    pub start_column: i64,
    pub end_column: i64,
    pub docstring: Option<String>,
    pub signature: Option<String>,
    pub visibility: Option<String>,
    pub is_exported: bool,
    #[serde(default)]
    pub is_default_export: bool,
    pub is_async: bool,
    pub is_static: bool,
    pub is_abstract: bool,
    pub decorators: Vec<String>,
    pub type_parameters: Vec<String>,
    pub return_type: Option<String>,
    pub updated_at: i64,
    #[serde(default)]
    pub metrics: NodeMetrics,
    #[serde(default)]
    pub semantic_cluster: Option<i64>,
    #[serde(default)]
    pub semantic_label: Option<String>,
    #[serde(default)]
    pub semantic_x: Option<f32>,
    #[serde(default)]
    pub semantic_y: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub repo_name: String,
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    pub metadata: Option<Value>,
    pub line: Option<i64>,
    pub column: Option<i64>,
    pub provenance: Option<EdgeProvenance>,
}

impl GraphEdge {
    pub fn identity_key(&self) -> (String, String, EdgeKind, i64, i64) {
        (
            self.source.clone(),
            self.target.clone(),
            self.kind,
            self.line.unwrap_or(-1),
            self.column.unwrap_or(-1),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphFile {
    pub repo_name: String,
    pub path: String,
    pub content_hash: String,
    pub language: String,
    pub size: i64,
    pub modified_at: i64,
    pub indexed_at: i64,
    pub node_count: i64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnresolvedRef {
    pub id: Option<i64>,
    pub repo_name: String,
    pub from_node_id: String,
    pub reference_name: String,
    pub reference_kind: EdgeKind,
    pub line: i64,
    pub column: i64,
    pub candidates: Vec<String>,
    pub file_path: String,
    pub language: String,
    pub status: RefStatus,
    pub name_tail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphImport {
    pub repo_name: String,
    pub file_path: String,
    pub source_specifier: String,
    pub imported_name: String,
    pub local_name: String,
    pub is_default: bool,
    pub is_namespace: bool,
    #[serde(default)]
    pub is_reexport: bool,
    pub line: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossFileIncomingEdge {
    pub edge: GraphEdge,
    pub target_name: String,
    #[serde(default)]
    pub target_qualified_name: String,
    pub target_kind: NodeKind,
    pub source_file_path: String,
    pub source_language: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalDirection {
    Outgoing,
    Incoming,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraversalOptions {
    pub max_depth: usize,
    pub edge_kinds: Vec<EdgeKind>,
    pub node_kinds: Vec<NodeKind>,
    pub direction: TraversalDirection,
    pub limit: usize,
    pub include_start: bool,
}

impl Default for TraversalOptions {
    fn default() -> Self {
        Self {
            max_depth: usize::MAX,
            edge_kinds: Vec::new(),
            node_kinds: Vec::new(),
            direction: TraversalDirection::Outgoing,
            limit: 1000,
            include_start: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Subgraph {
    pub nodes: HashMap<String, GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub roots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelatedNode {
    pub node: GraphNode,
    pub edge: GraphEdge,
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PathStep {
    pub node: GraphNode,
    pub edge: Option<GraphEdge>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDegreeSummary {
    pub callers: i64,
    pub callees: i64,
    pub importers: i64,
    pub imports: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoGraphStats {
    pub repo_name: String,
    pub files: i64,
    pub nodes: i64,
    pub edges: i64,
    pub unresolved_pending: i64,
    pub unresolved_failed: i64,
}

#[derive(Debug, Clone, Default)]
pub struct FileExtraction {
    pub file: Option<GraphFile>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub imports: Vec<GraphImport>,
    pub unresolved_refs: Vec<UnresolvedRef>,
}

pub fn reference_name_tail(reference_name: &str) -> &str {
    match (reference_name.rfind('.'), reference_name.rfind(':')) {
        (Some(a), Some(b)) => &reference_name[a.max(b) + 1..],
        (Some(a), None) => &reference_name[a + 1..],
        (None, Some(b)) => &reference_name[b + 1..],
        (None, None) => reference_name,
    }
}
