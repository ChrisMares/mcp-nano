use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, Implementation, ListToolsResult,
    PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerInfo, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use sqlx::SqlitePool;

use super::format::format_rag_response_with_graph;
use super::graph_tools::{
    allowed_code_repos, execute_hotspots, execute_path, execute_traverse, hotspots_tool_definition,
    path_tool_definition, traverse_tool_definition, GRAPH_HOTSPOTS_TOOL, GRAPH_PATH_TOOL,
    GRAPH_TRAVERSE_TOOL,
};
use super::server_id::{server_id_from_uri, ServerId};
use crate::models::request::{RagQueryRequest, SymbolRelation};
use crate::services::graph::{GraphService, NodeDegreeSummary};
use crate::services::mcp_config;
use crate::services::rag::RagService;

/// Fallback result count when the caller doesn't request a limit, and the
/// ceiling used if the tool itself has no configured `max_chunk_limit`.
const DEFAULT_LIMIT: i64 = 5;

/// Shared state for every MCP session handler.
#[derive(Clone)]
pub struct McpAppState {
    pub pool: SqlitePool,
    pub rag: Arc<RagService>,
}

/// Dynamic MCP server: tools are loaded from SQLite per server name (`server_id` query).
#[derive(Clone)]
pub struct McpHandler {
    state: Arc<McpAppState>,
}

impl McpHandler {
    pub fn new(state: Arc<McpAppState>) -> Self {
        Self { state }
    }
}

impl ServerHandler for McpHandler {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("MCP Nano", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Local RAG semantic search + SQLite code knowledge graph scoped by MCP server configuration.\n\
                 Workflow for code questions:\n\
                 1. Start with a semantic search tool to locate relevant code — indexed results include a `Node ID` and caller/callee/importer counts.\n\
                 2. Pass any `Node ID` (or symbol/file path) to `code_graph_traverse` (direction: callers, callees, both, impact, imports, importers, members, type_hierarchy) to trace call/JSX render/dependency chains, or to `code_graph_path` to find the shortest chain between two symbols.\n\
                 3. Use `code_graph_hotspots` to find the highest-risk, most complex (Cognitive/Cyclomatic/nesting), most-hit (blast radius/fan-in/PageRank), or circular-dependency areas of a codebase.",
            )
            .with_protocol_version(ProtocolVersion::V_2025_03_26)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let server_id = resolve_server_id(&context);
        let tools = mcp_config::list_active_tools(&self.state.pool, server_id.as_deref())
            .await
            .map_err(|e| McpError::internal_error(e, None))?;

        let has_code_graph = allowed_code_repos(&tools).is_some();
        let schema = search_input_schema();
        let mut mcp_tools: Vec<Tool> = tools
            .into_iter()
            .map(|t| {
                let mut desc = t.description.unwrap_or_default();
                if !t.code_search_scopes.is_empty() {
                    if !desc.is_empty() {
                        desc.push(' ');
                    }
                    desc.push_str("Code results include Node IDs for follow-up traversal with code_graph_traverse.");
                }
                Tool::new(t.name, desc, Arc::new(schema.clone()))
            })
            .collect();

        if has_code_graph {
            mcp_tools.push(traverse_tool_definition());
            mcp_tools.push(path_tool_definition());
            mcp_tools.push(hotspots_tool_definition());
        }

        Ok(ListToolsResult::with_all_items(mcp_tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let server_id = resolve_server_id(&context);
        let name = request.name.as_ref();
        let args = request.arguments.unwrap_or_default();

        if name == GRAPH_TRAVERSE_TOOL || name == GRAPH_PATH_TOOL || name == GRAPH_HOTSPOTS_TOOL {
            let active_tools =
                match mcp_config::list_active_tools(&self.state.pool, server_id.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                            "Error loading server tools: {e}"
                        ))]));
                    }
                };
            let Some(allowed_repos) = allowed_code_repos(&active_tools) else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "Error: code graph tools are not enabled for this server (no code search scopes configured).",
                )]));
            };
            let graph = GraphService::new(self.state.pool.clone());
            let result = if name == GRAPH_TRAVERSE_TOOL {
                execute_traverse(&graph, Some(&self.state.rag), &allowed_repos, &args).await
            } else if name == GRAPH_PATH_TOOL {
                execute_path(&graph, &allowed_repos, &args).await
            } else {
                execute_hotspots(&graph, &allowed_repos, &args).await
            };
            return Ok(match result {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(msg) => CallToolResult::error(vec![ContentBlock::text(msg)]),
            });
        }

        let tool = match mcp_config::find_active_tool_by_name(
            &self.state.pool,
            server_id.as_deref(),
            name,
        )
        .await
        {
            Ok(Some(t)) => t,
            Ok(None) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "Error: tool '{name}' not found for this server"
                ))]));
            }
            Err(e) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "Error loading tool: {e}"
                ))]));
            }
        };

        let call = match parse_search_args(&args) {
            Ok(call) => call,
            Err(message) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(message)]));
            }
        };

        let requested_limit = args.get("limit").and_then(|v| v.as_i64());
        let limit = effective_limit(requested_limit, tool.max_chunk_limit);

        let mut requests = Vec::new();
        for req in mcp_config::collection_requests(&tool) {
            let collection = req
                .get("collection")
                .and_then(|v| v.as_str())
                .unwrap_or("codebase")
                .to_string();
            let where_clause = req.get("where").cloned();
            requests.push(RagQueryRequest {
                collection,
                query: call.query.clone(),
                limit: Some(limit),
                show_documents: Some(false),
                where_clause,
                symbol: call.symbol.clone(),
                relation: call.relation,
                expand: Some(call.expand),
            });
        }

        let display_query = call.display();
        match self.state.rag.run_rag_query(&requests).await {
            Ok(result) => {
                let ranked = call.symbol.is_none() || !call.query.is_empty();
                let summaries = load_graph_summaries(&self.state.pool, &result).await;
                let text = format_rag_response_with_graph(
                    &result,
                    &display_query,
                    limit as usize,
                    ranked,
                    &summaries,
                );
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Error executing search: {e:#}"
            ))])),
        }
    }
}

async fn load_graph_summaries(
    pool: &SqlitePool,
    response: &crate::models::response::RagResponse,
) -> HashMap<String, NodeDegreeSummary> {
    let mut ids: HashSet<String> = HashSet::new();
    for item in response.results.iter().chain(response.related.iter()) {
        if let Some(nid) = item.metadata.get("node_id").and_then(|v| v.as_str()) {
            if !nid.is_empty() {
                ids.insert(nid.to_string());
            }
        }
    }
    let mut summaries = HashMap::new();
    if ids.is_empty() {
        return summaries;
    }
    let graph = GraphService::new(pool.clone());
    for id in ids {
        if let Ok(summary) = graph.get_node_degree_summary(&id).await {
            summaries.insert(id, summary);
        }
    }
    summaries
}

fn resolve_server_id(context: &RequestContext<RoleServer>) -> Option<String> {
    if let Some(parts) = context.extensions.get::<axum::http::request::Parts>() {
        if let Some(ServerId(id)) = parts.extensions.get::<ServerId>() {
            return Some(id.clone());
        }
        if let Some(id) = server_id_from_uri(&parts.uri) {
            return Some(id);
        }
    }
    None
}

fn search_input_schema() -> serde_json::Map<String, serde_json::Value> {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Natural language search query. Required unless 'symbol' is given; with 'symbol' it ranks the lookup results."
            },
            "limit": {
                "type": "integer",
                "description": "Maximum number of results to return",
                "default": 5
            },
            "symbol": {
                "type": "string",
                "description": "Function, method, or type name to look up in indexed code instead of a text search, e.g. 'run_rag_query' or 'RagService::run_rag_query'. Matching is by name, not by type."
            },
            "relation": {
                "type": "string",
                "enum": ["definition", "references", "callees", "members"],
                "default": "definition",
                "description": "With 'symbol': 'definition' returns the code that defines it, 'references' returns code that calls it (find references), 'callees' returns the definitions of the functions it calls, 'members' returns a class or interface and the methods defined in it."
            },
            "expand": {
                "type": "boolean",
                "default": false,
                "description": "For text searches: also return definitions of the functions called by the code results, listed under 'Related definitions'."
            }
        }
    });
    schema.as_object().cloned().unwrap_or_default()
}

/// Validated arguments of a search tool call.
#[derive(Debug, PartialEq)]
struct SearchCall {
    query: String,
    symbol: Option<String>,
    relation: Option<SymbolRelation>,
    expand: bool,
}

impl SearchCall {
    /// Short description of the request for the response header.
    fn display(&self) -> String {
        match &self.symbol {
            Some(symbol) => {
                let relation = match self.relation.unwrap_or_default() {
                    SymbolRelation::Definition => "definition",
                    SymbolRelation::References => "references",
                    SymbolRelation::Callees => "callees",
                    SymbolRelation::Members => "members",
                };
                format!("{relation} of {symbol}")
            }
            None => self.query.clone(),
        }
    }
}

fn parse_search_args(
    args: &serde_json::Map<String, serde_json::Value>,
) -> Result<SearchCall, String> {
    let text_arg = |key: &str| -> String {
        args.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let query = text_arg("query");
    let symbol = text_arg("symbol");
    let relation_text = text_arg("relation");

    if query.is_empty() && symbol.is_empty() {
        return Err("Provide a non-empty 'query', or a 'symbol' to look up.".into());
    }
    let relation = if relation_text.is_empty() {
        None
    } else {
        let parsed = serde_json::from_value(serde_json::Value::String(relation_text.clone()));
        Some(parsed.map_err(|_| {
            format!(
                "Unknown relation '{relation_text}'. Use definition, references, callees, or members."
            )
        })?)
    };
    if relation.is_some() && symbol.is_empty() {
        return Err("'relation' requires a 'symbol'.".into());
    }

    Ok(SearchCall {
        query,
        symbol: (!symbol.is_empty()).then_some(symbol),
        relation,
        expand: args
            .get("expand")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

/// Resolves the effective result limit for a tool call.
///
/// - `requested`: the `limit` argument the caller/LLM passed to the tool (if any).
/// - `tool_max`: the tool's configured `max_chunk_limit` (set by the admin in the UI).
///
/// The requested limit is always capped at the tool's configured max. If the
/// tool has no configured max (or an invalid/non-positive one, which
/// shouldn't happen given `mcp_config::normalize_max_chunk_limit`, but is
/// handled defensively here), `DEFAULT_LIMIT` is used as the cap instead. If
/// the caller didn't request a limit, or requested an invalid (missing,
/// zero, or negative) value, `DEFAULT_LIMIT` is used as the requested value
/// before capping. This guarantees a sane, positive limit no matter what
/// (or whether) the caller sends anything.
fn effective_limit(requested: Option<i64>, tool_max: Option<i32>) -> i64 {
    let cap = tool_max
        .filter(|v| *v > 0)
        .map(i64::from)
        .unwrap_or(DEFAULT_LIMIT);
    let requested = requested.filter(|v| *v > 0).unwrap_or(DEFAULT_LIMIT);
    requested.min(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn search_args_require_query_or_symbol() {
        assert!(parse_search_args(&args(serde_json::json!({}))).is_err());
        assert!(parse_search_args(&args(serde_json::json!({"query": "  "}))).is_err());
    }

    #[test]
    fn search_args_accept_symbol_lookup_without_query() {
        let call = parse_search_args(&args(serde_json::json!({
            "symbol": "run_rag_query",
            "relation": "references"
        })))
        .unwrap();
        assert_eq!(call.symbol.as_deref(), Some("run_rag_query"));
        assert_eq!(call.relation, Some(SymbolRelation::References));
        assert!(!call.expand);
        assert_eq!(call.display(), "references of run_rag_query");
    }

    #[test]
    fn search_args_reject_unknown_relation_and_relation_without_symbol() {
        assert!(parse_search_args(&args(serde_json::json!({
            "symbol": "x", "relation": "callers"
        })))
        .is_err());
        assert!(parse_search_args(&args(serde_json::json!({
            "query": "x", "relation": "references"
        })))
        .is_err());
    }

    #[test]
    fn search_args_accept_members_relation() {
        let call = parse_search_args(&args(serde_json::json!({
            "symbol": "CustomerController",
            "relation": "members"
        })))
        .unwrap();
        assert_eq!(call.relation, Some(SymbolRelation::Members));
        assert_eq!(call.display(), "members of CustomerController");
    }

    #[test]
    fn search_args_read_expand_flag() {
        let call =
            parse_search_args(&args(serde_json::json!({"query": "q", "expand": true}))).unwrap();
        assert!(call.expand);
        assert_eq!(call.display(), "q");
    }

    #[test]
    fn effective_limit_respects_defaults_and_tool_cap() {
        assert_eq!(effective_limit(None, None), 5);
        assert_eq!(effective_limit(None, Some(20)), 5);
        assert_eq!(effective_limit(Some(3), Some(20)), 3);
        assert_eq!(effective_limit(Some(100), Some(20)), 20);
        assert_eq!(effective_limit(Some(100), Some(1)), 1);
        assert_eq!(effective_limit(Some(100), None), 5);
        assert_eq!(effective_limit(Some(3), None), 3);
    }

    #[test]
    fn effective_limit_handles_non_positive_inputs_defensively() {
        assert_eq!(effective_limit(Some(0), Some(20)), 5);
        assert_eq!(effective_limit(Some(0), Some(2)), 2);
        assert_eq!(effective_limit(Some(-5), Some(20)), 5);
        assert_eq!(effective_limit(Some(-5), Some(2)), 2);
        assert_eq!(effective_limit(Some(100), Some(0)), 5);
        assert_eq!(effective_limit(Some(100), Some(-10)), 5);
        assert_eq!(effective_limit(None, Some(0)), 5);
        assert_eq!(effective_limit(Some(-1), Some(-1)), 5);
    }
}
