use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;
use std::sync::Arc;

use rmcp::model::Tool;
use serde_json::{Map, Value};

use crate::models::entities::ToolDefinition;
use crate::services::graph::{
    EdgeKind, EdgeProvenance, GraphEdge, GraphNode, GraphService, NodeKind, NodeSortBy,
    RelatedNode, TraversalDirection,
};
use crate::services::rag::RagService;

pub const GRAPH_TRAVERSE_TOOL: &str = "code_graph_traverse";
pub const GRAPH_PATH_TOOL: &str = "code_graph_path";
pub const GRAPH_HOTSPOTS_TOOL: &str = "code_graph_hotspots";

const MAX_TRAVERSE_DEPTH: usize = 5;
const MAX_PATH_DEPTH: usize = 8;
const MAX_INCLUDE_CODE_NODES: usize = 10;
const MAX_HOTSPOTS_LIMIT: usize = 50;

pub fn allowed_code_repos(tools: &[ToolDefinition]) -> Option<Vec<String>> {
    let mut has_code_scope = false;
    let mut unrestricted = false;
    let mut repos: BTreeSet<String> = BTreeSet::new();

    for tool in tools {
        if tool.code_search_scopes.is_empty() && tool.document_search_scopes.is_empty() {
            has_code_scope = true;
            unrestricted = true;
            continue;
        }
        for scope in &tool.code_search_scopes {
            if scope.collection.is_empty() || scope.collection == "codebase" {
                has_code_scope = true;
                let non_empty: Vec<&str> = scope
                    .repo_names
                    .iter()
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .collect();
                if non_empty.is_empty() {
                    unrestricted = true;
                } else {
                    for r in non_empty {
                        repos.insert(r.to_string());
                    }
                }
            }
        }
    }

    if !has_code_scope {
        return None;
    }
    if unrestricted {
        Some(Vec::new())
    } else {
        Some(repos.into_iter().collect())
    }
}

pub fn traverse_tool_definition() -> Tool {
    let schema = serde_json::json!({
        "type": "object",
        "required": ["target"],
        "properties": {
            "target": {
                "type": "string",
                "description": "A Node ID copied from a previous semantic search result (preferred, unambiguous), or a symbol name (e.g. 'useAuth', 'RagService::run_rag_query'), or a file path."
            },
            "direction": {
                "type": "string",
                "enum": ["callers", "callees", "both", "impact", "imports", "importers", "members", "type_hierarchy"],
                "default": "callers",
                "description": "Traversal mode: 'callers' walks UP the call and React JSX render chain, 'callees' walks DOWN, 'both' returns the local call neighborhood, 'impact' computes blast radius (expanding class/struct members), 'imports'/'importers' trace file dependencies, 'members' lists symbols inside a file or type, 'type_hierarchy' shows extends/implements."
            },
            "depth": {
                "type": "integer",
                "minimum": 1,
                "maximum": 5,
                "default": 2,
                "description": "Maximum traversal depth (1-5). Defaults to 2 (3 for 'impact')."
            },
            "edge_kinds": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": ["contains", "calls", "imports", "exports", "extends", "implements", "references", "type_of", "returns", "instantiates", "overrides", "decorates"]
                },
                "description": "Optional edge kind filter for callers/callees traversals."
            },
            "repo": {
                "type": "string",
                "description": "Optional repository name to narrow bare symbol lookups when multiple repos are configured."
            },
            "include_code": {
                "type": "boolean",
                "default": false,
                "description": "When true, fetches and appends matching source chunks from Qdrant for the returned nodes (up to 10 nodes)."
            }
        }
    });
    Tool::new(
        GRAPH_TRAVERSE_TOOL,
        "Traverse the SQLite code knowledge graph starting from a Node ID (from semantic search), symbol name, or file path. Use after semantic search to trace callers (up), callees/React renders (down), blast-radius impact, module imports, type hierarchies, or members.",
        Arc::new(schema.as_object().cloned().unwrap_or_default()),
    )
}

pub fn path_tool_definition() -> Tool {
    let schema = serde_json::json!({
        "type": "object",
        "required": ["from", "to"],
        "properties": {
            "from": {
                "type": "string",
                "description": "Starting Node ID or symbol name."
            },
            "to": {
                "type": "string",
                "description": "Destination Node ID or symbol name."
            },
            "max_depth": {
                "type": "integer",
                "minimum": 1,
                "maximum": 8,
                "default": 5,
                "description": "Maximum hop count (1-8, default 5)."
            },
            "edge_kinds": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": ["contains", "calls", "imports", "exports", "extends", "implements", "references", "type_of", "returns", "instantiates", "overrides", "decorates"]
                },
                "description": "Optional edge kinds to follow (defaults to all)."
            },
            "repo": {
                "type": "string",
                "description": "Optional repository name filter when resolving bare symbol names."
            }
        }
    });
    Tool::new(
        GRAPH_PATH_TOOL,
        "Find the shortest call, JSX render, or dependency path between two symbols or Node IDs in the code knowledge graph.",
        Arc::new(schema.as_object().cloned().unwrap_or_default()),
    )
}

pub fn hotspots_tool_definition() -> Tool {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "repo": {
                "type": "string",
                "description": "Optional repository name to analyze. Omit to scan across all allowed repositories."
            },
            "sort_by": {
                "type": "string",
                "enum": ["hotspot", "cognitive", "cyclomatic", "nesting", "impact", "fan_in", "pagerank", "cycles"],
                "default": "hotspot",
                "description": "Ranking metric: 'hotspot' (complexity x blast radius x cycle penalty), 'cognitive', 'cyclomatic', 'nesting' (max depth), 'impact' (transitive blast radius), 'fan_in' (direct callers/importers), 'pagerank', or 'cycles' (circular dependencies)."
            },
            "kinds": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": ["file", "class", "struct", "interface", "trait", "enum", "module", "namespace", "function", "method", "component", "all"]
                },
                "description": "Optional node kinds to rank. Defaults to callable symbols (['function', 'method', 'component']). Pass ['file'] for file-level hotspots or ['all'] for everything."
            },
            "min_cognitive": {
                "type": "integer",
                "minimum": 0,
                "description": "Optional minimum cognitive complexity filter."
            },
            "min_cyclomatic": {
                "type": "integer",
                "minimum": 0,
                "description": "Optional minimum cyclomatic complexity filter."
            },
            "min_fan_in": {
                "type": "integer",
                "minimum": 0,
                "description": "Optional minimum direct caller/importer (fan-in) filter."
            },
            "cycles_only": {
                "type": "boolean",
                "default": false,
                "description": "When true, return only nodes participating in circular dependency cycles (SCC size >= 2)."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": 50,
                "default": 15,
                "description": "Maximum number of hotspot items to return (1-50, default 15)."
            }
        }
    });
    Tool::new(
        GRAPH_HOTSPOTS_TOOL,
        "Find high-risk hotspots, complex functions/files, most-hit architectural hubs, and circular dependencies in the code knowledge graph. Returns ranked Node IDs with Cyclomatic/Cognitive complexity, max nesting, SLOC, fan-in/out, blast radius, PageRank, and cycle status for follow-up traversal.",
        Arc::new(schema.as_object().cloned().unwrap_or_default()),
    )
}

pub async fn execute_hotspots(
    graph: &GraphService,
    allowed_repos: &[String],
    args: &Map<String, Value>,
) -> Result<String, String> {
    let sort_by = match args.get("sort_by").and_then(Value::as_str) {
        Some(raw) => NodeSortBy::from_str(raw).map_err(|_| {
            format!(
                "Invalid 'sort_by' value '{raw}'. Use one of: hotspot, cognitive, cyclomatic, nesting, impact, fan_in, pagerank, cycles."
            )
        })?,
        None => NodeSortBy::Hotspot,
    };

    let kinds = parse_hotspot_kinds(args.get("kinds"))?;
    let min_cognitive = args.get("min_cognitive").and_then(Value::as_i64);
    let min_cyclomatic = args.get("min_cyclomatic").and_then(Value::as_i64);
    let min_fan_in = args.get("min_fan_in").and_then(Value::as_i64);
    let cycles_only = args
        .get("cycles_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| (l as usize).clamp(1, MAX_HOTSPOTS_LIMIT))
        .unwrap_or(15);

    let repo_arg = args
        .get("repo")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let effective_repos = resolve_effective_repos(allowed_repos, repo_arg)?;
    let repo_filter = if effective_repos.len() == 1 {
        Some(effective_repos[0].as_str())
    } else {
        None
    };

    let (nodes, total_scanned, total_in_cycles) = graph
        .get_repo_hotspots(
            &effective_repos,
            repo_filter,
            &kinds,
            sort_by,
            min_cognitive,
            min_cyclomatic,
            min_fan_in,
            cycles_only,
            limit,
        )
        .await
        .map_err(|e| format!("hotspot query failed: {e:#}"))?;

    if nodes.is_empty() {
        return Ok(format!(
            "No matching nodes found (scanned {total_scanned} nodes, {total_in_cycles} in cycles). If this repository was indexed before complexity metrics were added, re-upload/re-embed it to populate AST complexity and hotspot scores."
        ));
    }

    let scope_label = repo_filter.unwrap_or("all allowed repos");
    let mut out = format!(
        "Code Graph Hotspots ({scope_label} · sort={sort_by:?} · scanned {total_scanned} nodes, {total_in_cycles} in cycles):\n"
    );
    for (idx, node) in nodes.iter().enumerate() {
        let m = &node.metrics;
        let cycle_tag = if m.in_cycle {
            format!(" · IN CYCLE ({})", m.cycle_size)
        } else {
            String::new()
        };
        let detail = if node.kind.is_container() && m.symbol_count > 0 {
            format!(
                "Hotspot {:.1} | MaxCog {} (Sum {}) | MaxCyc {} (Sum {}) | Nest {} | SLOC {} | {} syms | In {} / Out {} | Blast {} | PR {:.1}{}",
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
                cycle_tag
            )
        } else {
            format!(
                "Hotspot {:.1} | Cog {} | Cyc {} | Nest {} | SLOC {} | Params {} | In {} / Out {} | Blast {} | PR {:.1}{}",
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
                cycle_tag
            )
        };
        out.push_str(&format!(
            "{}. [{}] {} — {}:{}-{} [{}]\n   {} (Node ID: {})\n",
            idx + 1,
            node.kind.as_str(),
            node.qualified_name,
            node.file_path,
            node.start_line,
            node.end_line,
            node.repo_name,
            detail,
            node.id
        ));
    }
    Ok(out.trim_end().to_string())
}

fn parse_hotspot_kinds(value: Option<&Value>) -> Result<Vec<NodeKind>, String> {
    let Some(val) = value else {
        return Ok(vec![
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Component,
        ]);
    };
    let Some(arr) = val.as_array() else {
        return Err("'kinds' must be an array of node kind strings.".into());
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err("'kinds' entries must be strings.".into());
        };
        if s == "all" {
            return Ok(Vec::new());
        }
        let kind = NodeKind::from_str(s)
            .map_err(|_| format!("Unknown node kind '{s}' in 'kinds'."))?;
        out.push(kind);
    }
    if out.is_empty() {
        return Ok(vec![
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Component,
        ]);
    }
    Ok(out)
}

pub async fn execute_traverse(
    graph: &GraphService,
    rag: Option<&RagService>,
    allowed_repos: &[String],
    args: &Map<String, Value>,
) -> Result<String, String> {
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if target.is_empty() {
        return Err("Provide a non-empty 'target' (Node ID, symbol name, or file path).".into());
    }

    let direction = args
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("callers");
    let default_depth = if direction == "impact" { 3 } else { 2 };
    let depth = args
        .get("depth")
        .and_then(Value::as_u64)
        .map(|d| (d as usize).clamp(1, MAX_TRAVERSE_DEPTH))
        .unwrap_or(default_depth);
    let include_code = args
        .get("include_code")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let edge_kinds = parse_edge_kinds(args.get("edge_kinds"))?;
    let effective_repos = resolve_effective_repos(allowed_repos, args.get("repo").and_then(Value::as_str))?;

    let matches = graph
        .find_nodes_by_target(&effective_repos, target)
        .await
        .map_err(|e| format!("graph lookup failed: {e:#}"))?;

    if matches.is_empty() {
        return Ok(missing_target_message(graph, &effective_repos, target).await);
    }
    if matches.len() > 1 {
        return Ok(format_ambiguous_targets(target, &matches));
    }

    let root = &matches[0];
    let mut output = String::new();
    let mut code_node_ids: Vec<String> = Vec::new();

    match direction {
        "callers" => {
            let items = if edge_kinds.is_empty() {
                graph.get_callers(&root.id, depth).await
            } else {
                graph
                    .traverser()
                    .expand_chain_with_kinds(&root.id, depth, TraversalDirection::Incoming, &edge_kinds)
                    .await
            }
            .map_err(|e| format!("traversing callers: {e:#}"))?;
            output.push_str(&format_related_list("Callers", root, depth, &items));
            code_node_ids.extend(items.iter().take(MAX_INCLUDE_CODE_NODES).map(|r| r.node.id.clone()));
        }
        "callees" => {
            let items = if edge_kinds.is_empty() {
                graph.get_callees(&root.id, depth).await
            } else {
                graph
                    .traverser()
                    .expand_chain_with_kinds(&root.id, depth, TraversalDirection::Outgoing, &edge_kinds)
                    .await
            }
            .map_err(|e| format!("traversing callees: {e:#}"))?;
            output.push_str(&format_related_list("Callees", root, depth, &items));
            code_node_ids.extend(items.iter().take(MAX_INCLUDE_CODE_NODES).map(|r| r.node.id.clone()));
        }
        "both" => {
            let callers = if edge_kinds.is_empty() {
                graph.get_callers(&root.id, depth).await
            } else {
                graph
                    .traverser()
                    .expand_chain_with_kinds(&root.id, depth, TraversalDirection::Incoming, &edge_kinds)
                    .await
            }
            .map_err(|e| format!("traversing callers: {e:#}"))?;
            let callees = if edge_kinds.is_empty() {
                graph.get_callees(&root.id, depth).await
            } else {
                graph
                    .traverser()
                    .expand_chain_with_kinds(&root.id, depth, TraversalDirection::Outgoing, &edge_kinds)
                    .await
            }
            .map_err(|e| format!("traversing callees: {e:#}"))?;
            output.push_str(&format_related_list("Callers", root, depth, &callers));
            output.push_str("\n\n");
            output.push_str(&format_related_list("Callees", root, depth, &callees));
            code_node_ids.push(root.id.clone());
            for item in callers.iter().chain(callees.iter()) {
                if code_node_ids.len() >= MAX_INCLUDE_CODE_NODES {
                    break;
                }
                if !code_node_ids.contains(&item.node.id) {
                    code_node_ids.push(item.node.id.clone());
                }
            }
        }
        "impact" => {
            let sub = graph
                .get_impact_radius(&root.id, depth)
                .await
                .map_err(|e| format!("computing impact radius: {e:#}"))?;
            output.push_str(&format_subgraph("Impact radius", root, depth, &sub.nodes, &sub.edges));
            let mut sorted_ids: Vec<&crate::services::graph::GraphNode> = sub
                .nodes
                .values()
                .filter(|n| n.id != root.id)
                .collect();
            sorted_ids.sort_by(|a, b| {
                a.file_path
                    .cmp(&b.file_path)
                    .then_with(|| a.start_line.cmp(&b.start_line))
                    .then_with(|| a.id.cmp(&b.id))
            });
            for node in sorted_ids.into_iter().take(MAX_INCLUDE_CODE_NODES) {
                code_node_ids.push(node.id.clone());
            }
        }
        "imports" => {
            let deps = graph
                .get_file_dependencies(&root.repo_name, &root.file_path)
                .await
                .map_err(|e| format!("querying file dependencies: {e:#}"))?;
            output.push_str(&format_file_list(
                "Dependencies (imports)",
                &root.repo_name,
                &root.file_path,
                &deps,
            ));
        }
        "importers" => {
            let deps = graph
                .get_file_dependents(&root.repo_name, &root.file_path)
                .await
                .map_err(|e| format!("querying file dependents: {e:#}"))?;
            output.push_str(&format_file_list(
                "Dependents (importers)",
                &root.repo_name,
                &root.file_path,
                &deps,
            ));
        }
        "members" => {
            let children = graph
                .get_children(&root.id)
                .await
                .map_err(|e| format!("querying members: {e:#}"))?;
            output.push_str(&format!(
                "Members of {} [{}] ({}:{}) — Node ID: {}\n",
                root.qualified_name, root.repo_name, root.file_path, root.start_line, root.id
            ));
            if children.is_empty() {
                output.push_str("  (no contained members)\n");
            } else {
                for child in &children {
                    output.push_str(&format!(
                        "- [{}] {} — {}:{}-{} (Node ID: {})\n",
                        child.kind.as_str(),
                        child.qualified_name,
                        child.file_path,
                        child.start_line,
                        child.end_line,
                        child.id
                    ));
                }
                code_node_ids.extend(
                    children
                        .iter()
                        .take(MAX_INCLUDE_CODE_NODES)
                        .map(|c| c.id.clone()),
                );
            }
        }
        "type_hierarchy" => {
            let sub = graph
                .get_type_hierarchy(&root.id)
                .await
                .map_err(|e| format!("querying type hierarchy: {e:#}"))?;
            output.push_str(&format_subgraph(
                "Type hierarchy",
                root,
                depth,
                &sub.nodes,
                &sub.edges,
            ));
            let mut sorted_nodes: Vec<&crate::services::graph::GraphNode> =
                sub.nodes.values().collect();
            sorted_nodes.sort_by(|a, b| {
                a.file_path
                    .cmp(&b.file_path)
                    .then_with(|| a.start_line.cmp(&b.start_line))
                    .then_with(|| a.id.cmp(&b.id))
            });
            for node in sorted_nodes.into_iter().take(MAX_INCLUDE_CODE_NODES) {
                code_node_ids.push(node.id.clone());
            }
        }
        other => {
            return Err(format!(
                "Unknown direction '{other}'. Use callers, callees, both, impact, imports, importers, members, or type_hierarchy."
            ));
        }
    }

    if include_code {
        if let Some(rag) = rag {
            if code_node_ids.is_empty() {
                code_node_ids.push(root.id.clone());
            }
            if let Ok(chunks_by_node) = rag
                .fetch_chunks_by_node_ids(&code_node_ids, MAX_INCLUDE_CODE_NODES * 3)
                .await
            {
                if !chunks_by_node.is_empty() {
                    output.push_str("\n===\nSource Code:\n");
                    for nid in &code_node_ids {
                        if let Some(chunks) = chunks_by_node.get(nid) {
                            for chunk in chunks {
                                let path = chunk
                                    .metadata
                                    .get("path")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                output.push_str(&format!(
                                    "\n--- {path} (Node ID: {nid}) ---\n{}\n",
                                    chunk.document
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(output.trim_end().to_string())
}

pub async fn execute_path(
    graph: &GraphService,
    allowed_repos: &[String],
    args: &Map<String, Value>,
) -> Result<String, String> {
    let from = args
        .get("from")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let to = args
        .get("to")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if from.is_empty() || to.is_empty() {
        return Err("Provide both non-empty 'from' and 'to' (Node ID or symbol name).".into());
    }

    let max_depth = args
        .get("max_depth")
        .and_then(Value::as_u64)
        .map(|d| (d as usize).clamp(1, MAX_PATH_DEPTH))
        .unwrap_or(5);
    let edge_kinds = parse_edge_kinds(args.get("edge_kinds"))?;
    let effective_repos =
        resolve_effective_repos(allowed_repos, args.get("repo").and_then(Value::as_str))?;

    let from_matches = graph
        .find_nodes_by_target(&effective_repos, from)
        .await
        .map_err(|e| format!("graph lookup failed for 'from': {e:#}"))?;
    if from_matches.is_empty() {
        return Ok(missing_target_message(graph, &effective_repos, from).await);
    }
    if from_matches.len() > 1 {
        return Ok(format_ambiguous_targets(from, &from_matches));
    }

    let to_matches = graph
        .find_nodes_by_target(&effective_repos, to)
        .await
        .map_err(|e| format!("graph lookup failed for 'to': {e:#}"))?;
    if to_matches.is_empty() {
        return Ok(missing_target_message(graph, &effective_repos, to).await);
    }
    if to_matches.len() > 1 {
        return Ok(format_ambiguous_targets(to, &to_matches));
    }

    let start = &from_matches[0];
    let end = &to_matches[0];
    let path = graph
        .find_path(&start.id, &end.id, &edge_kinds, max_depth)
        .await
        .map_err(|e| format!("finding path: {e:#}"))?;

    match path {
        None => Ok(format!(
            "No path found from {} ({}:{}) to {} ({}:{}) within max_depth={max_depth}.",
            start.qualified_name,
            start.file_path,
            start.start_line,
            end.qualified_name,
            end.file_path,
            end.start_line
        )),
        Some(steps) => {
            let mut out = format!(
                "Shortest path ({} hop(s)) from {} to {}:\n",
                steps.len().saturating_sub(1),
                start.qualified_name,
                end.qualified_name
            );
            for (idx, step) in steps.iter().enumerate() {
                let prefix = match &step.edge {
                    None => format!("{}. [start]", idx + 1),
                    Some(e) => format!("{}. --[{}]-->", idx + 1, edge_label(e)),
                };
                out.push_str(&format!(
                    "{prefix} {} ({}:{}, Node ID: {})\n",
                    step.node.qualified_name,
                    step.node.file_path,
                    step.node.start_line,
                    step.node.id
                ));
            }
            Ok(out.trim_end().to_string())
        }
    }
}

fn resolve_effective_repos(
    allowed_repos: &[String],
    requested: Option<&str>,
) -> Result<Vec<String>, String> {
    let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(allowed_repos.to_vec());
    };
    if !allowed_repos.is_empty() && !allowed_repos.iter().any(|r| r == req) {
        return Err(format!(
            "Repository '{req}' is not enabled on this MCP server."
        ));
    }
    Ok(vec![req.to_string()])
}

fn parse_edge_kinds(val: Option<&Value>) -> Result<Vec<EdgeKind>, String> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    let arr = v
        .as_array()
        .ok_or_else(|| "'edge_kinds' must be an array of edge kind strings.".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| "each item in 'edge_kinds' must be a string.".to_string())?;
        let kind = EdgeKind::from_str(s)?;
        out.push(kind);
    }
    Ok(out)
}

async fn missing_target_message(
    graph: &GraphService,
    repos: &[String],
    target: &str,
) -> String {
    let mut unindexed = Vec::new();
    for repo in repos {
        if let Ok(false) = graph.has_repo_graph(repo).await {
            unindexed.push(repo.as_str());
        }
    }
    if !unindexed.is_empty() {
        return format!(
            "No graph node found matching '{target}'. Note: repository(ies) [{}] have no code graph indexed yet (uploaded before graph indexing was enabled). Re-upload those repositories to enable graph traversal.",
            unindexed.join(", ")
        );
    }
    format!("No graph node found matching '{target}'.")
}

fn format_ambiguous_targets(target: &str, matches: &[GraphNode]) -> String {
    let mut out = format!(
        "Multiple graph nodes match '{target}' ({} matches). Re-run with an exact Node ID:\n",
        matches.len()
    );
    for node in matches.iter().take(15) {
        out.push_str(&format!(
            "- [{}] {} [{}] ({}:{}) — Node ID: {}\n",
            node.kind.as_str(),
            node.qualified_name,
            node.repo_name,
            node.file_path,
            node.start_line,
            node.id
        ));
    }
    out.trim_end().to_string()
}

fn format_related_list(
    title: &str,
    root: &GraphNode,
    depth: usize,
    items: &[RelatedNode],
) -> String {
    let mut out = format!(
        "{title} of {} [{}] ({}:{}, depth={depth}) — Node ID: {}\n",
        root.qualified_name, root.repo_name, root.file_path, root.start_line, root.id
    );
    if items.is_empty() {
        out.push_str("  (none)");
        return out;
    }
    for item in items {
        let indent = "  ".repeat(item.depth.saturating_sub(1));
        let line_info = item
            .edge
            .line
            .map(|l| format!(" @line {l}"))
            .unwrap_or_default();
        let prov = item
            .edge
            .provenance
            .map(EdgeProvenance::as_str)
            .unwrap_or("unknown");
        out.push_str(&format!(
            "{indent}- d{} [{}] {} ({}:{}{line_info}, {prov}) — Node ID: {}\n",
            item.depth,
            edge_label(&item.edge),
            item.node.qualified_name,
            item.node.file_path,
            item.node.start_line,
            item.node.id
        ));
    }
    out.trim_end().to_string()
}

fn format_subgraph(
    title: &str,
    root: &GraphNode,
    depth: usize,
    nodes: &HashMap<String, GraphNode>,
    edges: &[GraphEdge],
) -> String {
    let mut out = format!(
        "{title} of {} [{}] ({}:{}, depth={depth}) — {} node(s), {} edge(s)\n",
        root.qualified_name,
        root.repo_name,
        root.file_path,
        root.start_line,
        nodes.len(),
        edges.len()
    );
    let mut sorted_nodes: Vec<&GraphNode> = nodes.values().filter(|n| n.id != root.id).collect();
    sorted_nodes.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    if sorted_nodes.is_empty() {
        out.push_str("  (no impacted/related nodes)");
        return out;
    }
    for node in sorted_nodes {
        out.push_str(&format!(
            "- [{}] {} — {}:{}-{} (Node ID: {})\n",
            node.kind.as_str(),
            node.qualified_name,
            node.file_path,
            node.start_line,
            node.end_line,
            node.id
        ));
    }
    out.trim_end().to_string()
}

fn format_file_list(title: &str, repo: &str, file_path: &str, files: &[String]) -> String {
    let mut out = format!("{title} for {file_path} [{repo}]:\n");
    if files.is_empty() {
        out.push_str("  (none)");
        return out;
    }
    for fp in files {
        out.push_str(&format!("- {fp}\n"));
    }
    out.trim_end().to_string()
}

fn edge_label(edge: &GraphEdge) -> String {
    if let Some(meta) = &edge.metadata {
        if meta.get("synthesizedBy").and_then(Value::as_str) == Some("jsx-render") {
            let via = meta.get("via").and_then(Value::as_str).unwrap_or("JSX");
            return format!("renders <{via}>");
        }
    }
    edge.kind.as_str().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::entities::{ToolCodeSearchScope, ToolDocumentSearchScope};
    use crate::services::graph::extract_file;
    use crate::services::ingestion::code_chunker::Language;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    async fn test_graph() -> (tempfile::TempDir, GraphService) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-graph.db");
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        (dir, GraphService::new(pool))
    }

    fn make_tool(code_repos: Option<Vec<&str>>, doc_groups: Option<Vec<&str>>) -> ToolDefinition {
        ToolDefinition {
            id: "t1".into(),
            mcp_server_id: "s1".into(),
            name: "tool".into(),
            description: None,
            active: true,
            created_at: None,
            updated_at: None,
            max_chunk_limit: Some(5),
            code_search_scopes: code_repos
                .map(|r| {
                    vec![ToolCodeSearchScope {
                        id: "c1".into(),
                        tool_definition_id: "t1".into(),
                        collection: "codebase".into(),
                        repo_names: r.into_iter().map(String::from).collect(),
                    }]
                })
                .unwrap_or_default(),
            document_search_scopes: doc_groups
                .map(|g| {
                    vec![ToolDocumentSearchScope {
                        id: "d1".into(),
                        tool_definition_id: "t1".into(),
                        collection: "general".into(),
                        group_ids: g.into_iter().map(String::from).collect(),
                    }]
                })
                .unwrap_or_default(),
        }
    }

    #[test]
    fn allowed_code_repos_respects_scopes() {
        assert_eq!(allowed_code_repos(&[make_tool(None, Some(vec!["docs"]))]), None);
        assert_eq!(
            allowed_code_repos(&[make_tool(Some(vec!["b", "a"]), None)]),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            allowed_code_repos(&[make_tool(Some(vec![]), None)]),
            Some(Vec::new())
        );
    }

    #[tokio::test]
    async fn path_and_unindexed_repo_guard_work() {
        let (_dir, graph) = test_graph().await;
        let repo = "demo";
        let exts = vec![
            extract_file(
                repo,
                "src/useAuth.ts",
                Language::TypeScript,
                "export function useAuth() { return 1; }",
            ),
            extract_file(
                repo,
                "src/Header.tsx",
                Language::TypeScriptTsx,
                "import { useAuth } from './useAuth'; export function Header() { useAuth(); return <div/>; }",
            ),
        ];
        graph.index_repo_extractions(repo, &exts).await.unwrap();

        let args = serde_json::json!({ "from": "Header", "to": "useAuth" })
            .as_object()
            .cloned()
            .unwrap();
        let text = execute_path(&graph, &[repo.to_string()], &args)
            .await
            .unwrap();
        assert!(text.contains("Shortest path (1 hop(s))"));
        assert!(text.contains("Header"));
        assert!(text.contains("useAuth"));

        let missing_args = serde_json::json!({ "from": "Missing", "to": "Other" })
            .as_object()
            .cloned()
            .unwrap();
        let msg = execute_path(&graph, &["old-repo".to_string()], &missing_args)
            .await
            .unwrap();
        assert!(msg.contains("no code graph indexed yet"));
    }

    #[tokio::test]
    async fn traverse_modes_scope_enforcement_and_ambiguity_work() {
        let (_dir, graph) = test_graph().await;
        let repo_a = "repo-a";
        let repo_b = "repo-b";

        let exts_a = vec![
            extract_file(
                repo_a,
                "src/base.ts",
                Language::TypeScript,
                "export interface Auditable { audit(): void; }\nexport class BaseService { init() {} }",
            ),
            extract_file(
                repo_a,
                "src/auth.ts",
                Language::TypeScript,
                "import { BaseService, Auditable } from './base';\nexport class AuthService extends BaseService implements Auditable { audit() {} login() { return 1; } }\nexport function helper() { return 1; }",
            ),
            extract_file(
                repo_a,
                "src/Header.tsx",
                Language::TypeScriptTsx,
                "import { helper } from './auth';\nexport function Header() { helper(); return <div/>; }",
            ),
            extract_file(
                repo_a,
                "src/App.tsx",
                Language::TypeScriptTsx,
                "import { Header } from './Header';\nexport function App() { return <main><Header /></main>; }",
            ),
        ];
        let exts_b = vec![extract_file(
            repo_b,
            "src/other.ts",
            Language::TypeScript,
            "export function helper() { return 2; }",
        )];

        graph.index_repo_extractions(repo_a, &exts_a).await.unwrap();
        graph.index_repo_extractions(repo_b, &exts_b).await.unwrap();

        let obj = |v: serde_json::Value| v.as_object().cloned().unwrap();

        let callers = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "helper", "direction": "callers", "depth": 3 })),
        )
        .await
        .unwrap();
        assert!(callers.contains("Header"));
        assert!(callers.contains("App"));
        assert!(callers.contains("renders <Header>"));

        let callees = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "App", "direction": "callees", "depth": 3 })),
        )
        .await
        .unwrap();
        assert!(callees.contains("Header"));
        assert!(callees.contains("helper"));

        let imports = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "src/App.tsx", "direction": "imports" })),
        )
        .await
        .unwrap();
        assert!(imports.contains("src/Header.tsx"));

        let importers = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "src/Header.tsx", "direction": "importers" })),
        )
        .await
        .unwrap();
        assert!(importers.contains("src/App.tsx"));

        let members = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "AuthService", "direction": "members" })),
        )
        .await
        .unwrap();
        assert!(members.contains("AuthService.login"));

        let hierarchy = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "AuthService", "direction": "type_hierarchy" })),
        )
        .await
        .unwrap();
        assert!(hierarchy.contains("BaseService"));
        assert!(hierarchy.contains("Auditable"));

        let denied = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string()],
            &obj(serde_json::json!({ "target": "helper", "repo": "repo-b" })),
        )
        .await;
        assert!(denied.is_err());

        let ambiguous = execute_traverse(
            &graph,
            None,
            &[repo_a.to_string(), repo_b.to_string()],
            &obj(serde_json::json!({ "target": "helper" })),
        )
        .await
        .unwrap();
        assert!(ambiguous.contains("Multiple graph nodes match 'helper'"));
        assert!(ambiguous.contains(repo_a));
        assert!(ambiguous.contains(repo_b));
    }

    #[tokio::test]
    async fn execute_hotspots_ranks_complex_hubs_filters_cycles_and_enforces_scope() {
        let (_dir, graph) = test_graph().await;
        let repo = "hotspot-repo";
        let exts = vec![
            extract_file(
                repo,
                "src/engine.ts",
                Language::TypeScript,
                r#"
import { loopBack } from "./loop";
export function hotEngine(a: number, b: number, c: boolean) {
    if (a > 0 && b > 0 || c) {
        for (let i = 0; i < a; i++) {
            if (i % 2 === 0) {
                return loopBack(i);
            }
        }
    }
    return 0;
}
export function tinyUtil(x: number) { return x; }
"#,
            ),
            extract_file(
                repo,
                "src/loop.ts",
                Language::TypeScript,
                r#"
import { hotEngine } from "./engine";
export function loopBack(n: number) {
    if (n > 1) return hotEngine(n - 1, 1, false);
    return 0;
}
"#,
            ),
            extract_file(
                repo,
                "src/app.ts",
                Language::TypeScript,
                r#"
import { hotEngine, tinyUtil } from "./engine";
export function runApp() { return hotEngine(3, 2, true) + tinyUtil(1); }
"#,
            ),
        ];
        graph.index_repo_extractions(repo, &exts).await.unwrap();
        let obj = |v: serde_json::Value| v.as_object().cloned().unwrap();

        let top = execute_hotspots(
            &graph,
            &[repo.to_string()],
            &obj(serde_json::json!({ "sort_by": "hotspot", "limit": 5 })),
        )
        .await
        .unwrap();
        assert!(top.contains("1. [function] hotEngine"));
        assert!(top.contains("IN CYCLE (2)"));

        let file_hot = execute_hotspots(
            &graph,
            &[repo.to_string()],
            &obj(serde_json::json!({ "kinds": ["file"], "cycles_only": true })),
        )
        .await
        .unwrap();
        assert!(file_hot.contains("src/engine.ts"));
        assert!(file_hot.contains("src/loop.ts"));
        assert!(!file_hot.contains("src/app.ts"));

        let denied = execute_hotspots(
            &graph,
            &[repo.to_string()],
            &obj(serde_json::json!({ "repo": "other-repo" })),
        )
        .await;
        assert!(denied.is_err());
    }
}
