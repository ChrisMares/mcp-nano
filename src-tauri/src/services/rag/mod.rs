//! RAG retrieval shared by the Tauri `rag_query` command and MCP tool calls:
//! hybrid dense + BM25 search with cross-encoder reranking, plus code symbol
//! lookups (see [`symbols`]).

mod symbols;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use qdrant_client::qdrant::{Condition, Filter};
use tracing::{debug, info};

pub use symbols::{distinct_calls, metadata_strings};

use crate::models::request::RagQueryRequest;
use crate::models::response::RagResponse;
use crate::models::RagResult;
use crate::services::embedder_state::EmbedderState;
use crate::services::embedders::EncodeQuery;
use crate::services::file_filters::DATA_EXTENSIONS;
use crate::services::graph::GraphService;
use crate::services::ingestion::code_chunker::language_for_extension;
use crate::services::qdrant_service::{Include, QdrantService};

/// Keep rerank batches modest on GPU; pairs are truncated to 512 tokens but
/// attention still scales with batch × seq².
const RERANK_BATCH_SIZE: usize = 16;
const DEFAULT_LIMIT: i64 = 10;
/// Collection that carries `symbol` / `calls` payload fields.
const CODE_COLLECTION: &str = "codebase";
/// Score subtracted from low-value files in codebase searches. Reranker
/// scores are logits; a changelog paragraph typically outscores the best
/// code hit by 1-3 for feature-name queries.
const LOW_VALUE_PENALTY: f64 = 4.0;
/// Data files longer than this are dumps, not hand-written configs.
const MAX_CONFIG_LINES: u64 = 300;
/// Data files above [`MIN_DUMP_BYTES`] whose average line is longer than
/// this are minified or embed scraped pages: dumps, whatever their line
/// count.
const MAX_CONFIG_LINE_LENGTH: u64 = 500;
/// Smallest data file judged by line length.
const MIN_DUMP_BYTES: u64 = 4 * 1024;
/// File names (without extension) of release notes and legal boilerplate.
const LOW_VALUE_NAMES: [&str; 10] = [
    "changelog",
    "changes",
    "history",
    "news",
    "license",
    "licence",
    "copying",
    "authors",
    "contributors",
    "notice",
];
/// Documentation formats never down-ranked, whatever the file is called.
const DOC_EXTENSIONS: [&str; 6] = ["md", "mdx", "markdown", "rst", "dox", "adoc"];
/// Share of non-empty lines that must be imports/exports for a leftover
/// chunk to be ranked behind real code.
const IMPORT_ONLY_RATIO: f64 = 0.7;

/// Shared RAG pipeline used by the Tauri `rag_query` command and MCP tool calls.
#[derive(Clone)]
pub struct RagService {
    embedders: Arc<EmbedderState>,
    qdrant: QdrantService,
    graph: Option<GraphService>,
}

impl RagService {
    pub fn new(embedders: Arc<EmbedderState>, qdrant: QdrantService) -> Self {
        Self {
            embedders,
            qdrant,
            graph: None,
        }
    }

    pub fn with_graph(mut self, graph: GraphService) -> Self {
        self.graph = Some(graph);
        self
    }

    pub async fn fetch_chunks_by_node_ids(
        &self,
        node_ids: &[String],
        max_chunks: usize,
    ) -> Result<HashMap<String, Vec<RagResult>>> {
        let mut out: HashMap<String, Vec<RagResult>> = HashMap::new();
        if node_ids.is_empty() || max_chunks == 0 {
            return Ok(out);
        }
        let per_node_limit = max_chunks.div_ceil(node_ids.len()).max(3);
        let fetches = node_ids.iter().map(|nid| {
            let filter = Filter::must([Condition::matches("node_id", nid.clone())]);
            async move {
                let raw = self
                    .qdrant
                    .scroll_items_ordered(CODE_COLLECTION, filter, per_node_limit, "chunk_index")
                    .await
                    .context("scrolling code chunks by node_id")?;
                let mut items = vec_db_to_rag_results(&raw);
                items.sort_by_key(|r| {
                    r.metadata
                        .get("chunk_index")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                });
                Ok::<(String, Vec<RagResult>), anyhow::Error>((nid.clone(), items))
            }
        });
        let pairs = futures_util::future::try_join_all(fetches).await?;
        let mut remaining = max_chunks;
        for (nid, mut items) in pairs {
            if remaining == 0 {
                break;
            }
            if items.len() > remaining {
                items.truncate(remaining);
            }
            if !items.is_empty() {
                remaining -= items.len();
                out.insert(nid, items);
            }
        }
        Ok(out)
    }

    /// Run one or more RAG requests and merge their results.
    ///
    /// A request with a `symbol` performs a symbol lookup (definition,
    /// references, or callees) in the `codebase` collection instead of a
    /// free-text search; other collections are skipped for such requests.
    /// A text request with `expand: true` also returns, in `related`, the
    /// definitions of functions its hits call.
    pub async fn run_rag_query(&self, requests: &[RagQueryRequest]) -> Result<RagResponse> {
        if requests.is_empty() {
            return Err(anyhow!("at least one query request is required"));
        }

        let device = self.embedders.device_mode();
        let total_start = Instant::now();
        info!(
            "RAG query start: {} request(s) inference_device={device}",
            requests.len()
        );
        let mut ranked_results: Vec<RagResult> = Vec::new();
        let mut unranked_results: Vec<RagResult> = Vec::new();
        let mut related: Vec<RagResult> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut combined_query = String::new();
        let mut seen_queries: HashSet<String> = HashSet::new();
        let mut dense_cache: HashMap<String, Arc<[f32]>> = HashMap::new();
        let mut merged_limit: usize = 0;

        for req in requests {
            let limit = normalize_limit(req.limit) as usize;
            let query = req.query.trim();
            let symbol = req.symbol.as_deref().map(str::trim).unwrap_or("");
            debug!(
                "  collection={} query_chars={} symbol={symbol:?} relation={:?} limit={limit}",
                req.collection,
                query.len(),
                req.relation
            );

            if !symbol.is_empty() && req.collection != CODE_COLLECTION {
                continue;
            }
            merged_limit = merged_limit.max(limit);
            let show_documents = req.show_documents.unwrap_or(true);
            let scope = match &req.where_clause {
                Some(w) if !w.is_null() && w.as_object().is_none_or(|o| !o.is_empty()) => {
                    Some(QdrantService::build_filter(w).context("building filter")?)
                }
                _ => None,
            };

            if !symbol.is_empty() {
                let relation = req.relation.unwrap_or_default();
                let mut lookup = self
                    .symbol_lookup(symbol, relation, query, scope, limit)
                    .await?;
                if !show_documents {
                    for r in &mut lookup.results {
                        r.document.clear();
                    }
                }
                if query.is_empty() {
                    unranked_results.extend(lookup.results);
                } else {
                    ranked_results.extend(lookup.results);
                }
                notes.extend(lookup.note);
                append_query(&mut combined_query, &mut seen_queries, symbol);
                continue;
            }

            if query.is_empty() {
                return Err(anyhow!("a query or a symbol is required"));
            }
            let mut results = self
                .semantic_search(&req.collection, query, scope.clone(), limit, &mut dense_cache)
                .await?;
            if req.expand.unwrap_or(false) && req.collection == CODE_COLLECTION {
                let mut expanded = self.expand_callees(&results, scope).await?;
                if !show_documents {
                    for r in &mut expanded {
                        r.document.clear();
                    }
                }
                related.extend(expanded);
            }
            if !show_documents {
                for r in &mut results {
                    r.document.clear();
                }
            }
            ranked_results.extend(results);
            append_query(&mut combined_query, &mut seen_queries, query);
        }

        let all_results = if unranked_results.is_empty() {
            merge_rag_results(ranked_results, true, merged_limit)
        } else if ranked_results.is_empty() {
            merge_rag_results(unranked_results, false, merged_limit)
        } else {
            let mut combined = merge_rag_results(unranked_results, false, merged_limit);
            let ranked = merge_rag_results(ranked_results, true, merged_limit);
            let mut seen: HashSet<String> = combined.iter().map(|r| r.id.clone()).collect();
            for r in ranked {
                if combined.len() >= merged_limit {
                    break;
                }
                if seen.insert(r.id.clone()) {
                    combined.push(r);
                }
            }
            combined
        };

        let mut seen_ids: HashSet<String> = HashSet::new();
        for r in &all_results {
            seen_ids.insert(r.id.clone());
        }
        let mut unique_related: Vec<RagResult> = Vec::new();
        for r in related {
            if seen_ids.insert(r.id.clone()) {
                unique_related.push(r);
            }
        }

        info!(
            "RAG query complete device={device} results={} related={} total_elapsed_ms={}",
            all_results.len(),
            unique_related.len(),
            total_start.elapsed().as_millis()
        );

        Ok(RagResponse {
            total_count: all_results.len() as i64,
            results: all_results,
            related: unique_related,
            notes,
            user_query: combined_query,
        })
    }

    /// Hybrid dense + BM25 retrieval followed by cross-encoder reranking.
    async fn semantic_search(
        &self,
        collection: &str,
        query: &str,
        filter: Option<Filter>,
        limit: usize,
        dense_cache: &mut HashMap<String, Arc<[f32]>>,
    ) -> Result<Vec<RagResult>> {
        let device = self.embedders.device_mode();
        let dense = if let Some(cached) = dense_cache.get(query) {
            cached.clone()
        } else {
            let encode_start = Instant::now();
            let embedders = self.embedders.clone();
            let query_owned = query.to_string();
            let encoded = tokio::task::spawn_blocking(move || {
                embedders.dense.encode_query(&query_owned)
            })
            .await
            .map_err(|e| anyhow!("dense encode_query task failed: {e}"))?
            .context("encoding query")?;
            debug!(
                "RAG dense encode_query done device={device} dim={} elapsed_ms={}",
                encoded.len(),
                encode_start.elapsed().as_millis()
            );
            let dense: Arc<[f32]> = Arc::from(encoded);
            dense_cache.insert(query.to_string(), Arc::clone(&dense));
            dense
        };

        // Over-fetch so the reranker has candidates to reorder.
        let multiple = match limit {
            0..=10 => 5,
            11..=25 => 4,
            26..=50 => 3,
            _ => 2,
        };
        let retrieve_n = limit * multiple;
        let retrieve_start = Instant::now();
        let vec_result = self
            .qdrant
            .query_items(
                collection,
                dense.as_ref(),
                Some(query),
                retrieve_n,
                filter,
                Include::all(),
                Some(&self.embedders.bm25),
            )
            .await
            .with_context(|| format!("querying collection '{collection}'"))?;
        let results = vec_db_to_rag_results(&vec_result);
        debug!(
            "RAG qdrant retrieve done collection={collection} candidates={} elapsed_ms={}",
            results.len(),
            retrieve_start.elapsed().as_millis()
        );

        self.rerank_results(query, results, limit, collection == CODE_COLLECTION)
            .await
    }

    /// Cross-encoder rerank of `results` against `query`, keeping `top`.
    /// In the codebase collection (`penalize_low_value`), release notes,
    /// license files, and large data files lose [`LOW_VALUE_PENALTY`] so code
    /// and docs win unless those files are clearly the better match.
    async fn rerank_results(
        &self,
        query: &str,
        mut results: Vec<RagResult>,
        top: usize,
        penalize_low_value: bool,
    ) -> Result<Vec<RagResult>> {
        if top == 0 {
            return Ok(Vec::new());
        }
        if results.is_empty() {
            return Ok(results);
        }

        let device = self.embedders.reranker.device().label();
        let docs: Vec<&str> = results.iter().map(|r| r.document.as_str()).collect();
        let total_chars: usize = docs.iter().map(|d| d.len()).sum();
        let max_chars = docs.iter().map(|d| d.len()).max().unwrap_or(0);
        let batches = docs.len().div_ceil(RERANK_BATCH_SIZE.max(1));
        let start = Instant::now();
        debug!(
            "RAG rerank begin device={device} docs={} batch_size={RERANK_BATCH_SIZE} batches={batches} total_chars={total_chars} max_doc_chars={max_chars} top={top}",
            docs.len()
        );

        let embedders = self.embedders.clone();
        let query_owned = query.to_string();
        let docs_owned: Vec<String> = results.iter().map(|r| r.document.clone()).collect();
        let scores = tokio::task::spawn_blocking(move || {
            let doc_refs: Vec<&str> = docs_owned.iter().map(String::as_str).collect();
            embedders
                .reranker
                .rerank(&query_owned, &doc_refs, RERANK_BATCH_SIZE)
        })
        .await
        .map_err(|e| anyhow!("rerank task failed: {e}"))?
        .context("reranking")?;
        anyhow::ensure!(
            scores.len() == results.len(),
            "reranker returned {} scores for {} candidates",
            scores.len(),
            results.len()
        );

        debug!(
            "RAG rerank done device={device} scores={} elapsed_ms={}",
            scores.len(),
            start.elapsed().as_millis()
        );

        for (result, score) in results.iter_mut().zip(scores.iter()) {
            result.score = f64::from(*score);
            if penalize_low_value && is_low_value_file(&result.metadata) {
                result.score -= LOW_VALUE_PENALTY;
            }
        }
        if let Some(graph) = &self.graph {
            let ids: Vec<String> = results
                .iter()
                .filter_map(|r| r.metadata.get("node_id").and_then(|v| v.as_str()))
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !ids.is_empty() {
                if let Ok(nodes) = graph.store().get_nodes_by_ids(&ids).await {
                    for result in results.iter_mut() {
                        let Some(node_id) = result
                            .metadata
                            .get("node_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                        else {
                            continue;
                        };
                        let Some(node) = nodes.get(&node_id) else {
                            continue;
                        };
                        let m = &node.metrics;
                        let hub_bonus = ((1.0 + m.fan_in.max(0) as f64).ln() * 0.015
                            + m.pagerank.clamp(0.0, 1.0) * 0.04)
                            .min(0.12);
                        result.score += hub_bonus;
                        if let Some(obj) = result.metadata.as_object_mut() {
                            obj.insert(
                                "graph_fan_in".into(),
                                serde_json::Value::from(m.fan_in),
                            );
                            obj.insert(
                                "graph_hotspot_score".into(),
                                serde_json::Value::from(m.hotspot_score),
                            );
                            obj.insert(
                                "graph_in_cycle".into(),
                                serde_json::Value::from(m.in_cycle),
                            );
                        }
                    }
                }
            }
        }
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut results = demote_import_only(results);
        results.truncate(top);
        Ok(results)
    }
}

fn append_query(combined: &mut String, seen: &mut HashSet<String>, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
        return;
    }
    if !combined.is_empty() {
        combined.push(' ');
    }
    combined.push_str(trimmed);
}

fn merge_rag_results(results: Vec<RagResult>, ranked: bool, limit: usize) -> Vec<RagResult> {
    if results.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut deduped: Vec<RagResult> = Vec::with_capacity(results.len());
    let mut index_by_id: HashMap<String, usize> = HashMap::with_capacity(results.len());
    for item in results {
        if let Some(&idx) = index_by_id.get(&item.id) {
            if ranked && item.score > deduped[idx].score {
                deduped[idx] = item;
            }
        } else {
            index_by_id.insert(item.id.clone(), deduped.len());
            deduped.push(item);
        }
    }

    if ranked {
        deduped.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        deduped = demote_import_only(deduped);
    }

    deduped.truncate(limit);
    deduped
}

/// Move leftover chunks that are mostly import/export lines behind every
/// other result, keeping relative order. Import lists are full of matching
/// words, so they otherwise outrank the code an agent is looking for; they
/// are still returned when nothing better matches.
fn demote_import_only(results: Vec<RagResult>) -> Vec<RagResult> {
    let mut kept = Vec::with_capacity(results.len());
    let mut demoted = Vec::new();
    for r in results {
        let is_remainder =
            r.metadata.get("type").and_then(|v| v.as_str()) == Some("file_remainder");
        if is_remainder && is_import_only(&r.document) {
            demoted.push(r);
        } else {
            kept.push(r);
        }
    }
    kept.extend(demoted);
    kept
}

/// True when at least [`IMPORT_ONLY_RATIO`] of the non-empty, non-comment
/// lines of `text` are import or export statements (or their continuation
/// lines inside a multi-line import).
fn is_import_only(text: &str) -> bool {
    let mut lines = 0usize;
    let mut imports = 0usize;
    let mut in_block = false;
    for raw in text.lines() {
        let line = raw.trim();
        let comment = line.starts_with("//")
            || line.starts_with("/*")
            || line.starts_with('*')
            || (line.starts_with('#') && !line.starts_with("#include"));
        if line.is_empty() || comment {
            continue;
        }
        lines += 1;
        if in_block {
            imports += 1;
            if line.contains('}') || line.contains(')') {
                in_block = false;
            }
            continue;
        }
        if is_import_line(line) {
            imports += 1;
            let opens = line.ends_with('{') || line.ends_with('(') || line.ends_with(',');
            if opens {
                in_block = true;
            }
        }
    }
    lines > 0 && imports as f64 / lines as f64 >= IMPORT_ONLY_RATIO
}

fn is_import_line(line: &str) -> bool {
    const PREFIXES: [&str; 10] = [
        "import ",
        "import{",
        "from ",
        "export {",
        "export *",
        "export type {",
        "#include",
        "using ",
        "use ",
        "extern crate ",
    ];
    for prefix in PREFIXES {
        if line.starts_with(prefix) {
            return true;
        }
    }
    (line.starts_with("const ") && line.contains("require("))
        || line == "export default"
        || (line.starts_with("package ") && line.ends_with(';'))
}

/// True for release notes (`Changelog`, `NEWS`), license and authors files,
/// and data dumps: data files over [`MAX_CONFIG_LINES`] lines, or with very
/// long lines. Markdown and other doc
/// formats, READMEs, small configs, and code are never low-value.
fn is_low_value_file(metadata: &serde_json::Value) -> bool {
    let field = |key: &str| metadata.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let path = if field("path").is_empty() {
        field("file_name")
    } else {
        field("path")
    };
    let file = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let (stem, ext) = match file.split_once('.') {
        Some((stem, ext)) => (stem, ext.rsplit('.').next().unwrap_or(ext)),
        None => (file.as_str(), ""),
    };
    if DOC_EXTENSIONS.contains(&ext) || language_for_extension(ext).is_some() {
        return false;
    }
    for name in LOW_VALUE_NAMES {
        let rest = stem.strip_prefix(name);
        if rest.is_some_and(|r| r.is_empty() || r.starts_with(['-', '_', ' '])) {
            return true;
        }
    }
    if !DATA_EXTENSIONS.contains(&ext) {
        return false;
    }
    let number = |key: &str| metadata.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let lines = number("file_lines");
    let bytes = number("file_bytes");
    let long_lines = bytes > MIN_DUMP_BYTES && bytes / lines.max(1) > MAX_CONFIG_LINE_LENGTH;
    lines > MAX_CONFIG_LINES || long_lines
}

fn normalize_limit(limit: Option<i64>) -> i64 {
    let n = limit.unwrap_or(DEFAULT_LIMIT);
    n.clamp(1, 100)
}

fn vec_db_to_rag_results(vec: &crate::models::VecDbResult) -> Vec<RagResult> {
    let ids = vec.ids.first().map(Vec::as_slice).unwrap_or_default();
    let docs = vec.documents.first().map(Vec::as_slice).unwrap_or_default();
    let metas = vec.metadatas.first().map(Vec::as_slice).unwrap_or_default();
    let dists = vec.distances.first().map(Vec::as_slice).unwrap_or_default();

    let mut out = Vec::with_capacity(ids.len());
    for (i, id) in ids.iter().enumerate() {
        out.push(RagResult {
            id: id.clone(),
            document: docs.get(i).cloned().unwrap_or_default(),
            metadata: metas
                .get(i)
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
            score: dists.get(i).copied().unwrap_or(0.0),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_limit_clamps() {
        assert_eq!(normalize_limit(None), 10);
        assert_eq!(normalize_limit(Some(0)), 1);
        assert_eq!(normalize_limit(Some(5)), 5);
        assert_eq!(normalize_limit(Some(200)), 100);
    }

    fn remainder(text: &str) -> RagResult {
        RagResult {
            id: text.to_string(),
            document: text.to_string(),
            metadata: serde_json::json!({ "type": "file_remainder" }),
            ..Default::default()
        }
    }

    #[test]
    fn detects_import_only_text_across_languages() {
        assert!(is_import_only(
            "import React, { useState } from \"react\";\nimport {\n  Dropzone,\n  DropzoneContent,\n} from \"@/components/ui/dropzone\";\n\nexport default"
        ));
        assert!(is_import_only("from fastapi import APIRouter\nimport os\n"));
        assert!(is_import_only("using System;\nusing System.Linq;\n"));
        assert!(is_import_only("#include <stdio.h>\n#include \"fl.h\"\n"));
    }

    #[test]
    fn real_code_with_some_imports_is_not_import_only() {
        let text = "import os\n\nROUTES = {}\n\ndef register(name):\n    ROUTES[name] = True\n    return name\n";
        assert!(!is_import_only(text));
        assert!(!is_import_only(""));
    }

    #[test]
    fn import_only_remainders_move_behind_other_results() {
        let code = RagResult {
            id: "code".into(),
            document: "fn a() {}".into(),
            ..Default::default()
        };
        let results = vec![
            remainder("import a from \"a\";"),
            code,
            remainder("const x = 1;"),
        ];
        let ids: Vec<String> = demote_import_only(results)
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, vec!["code", "const x = 1;", "import a from \"a\";"]);
    }

    #[test]
    fn release_notes_license_and_large_data_files_are_low_value() {
        let low = |meta: serde_json::Value| is_low_value_file(&meta);
        assert!(low(serde_json::json!({"path": "Changelog"})));
        assert!(low(serde_json::json!({"path": "doc/NEWS"})));
        assert!(low(serde_json::json!({"path": "LICENSE-MIT.txt"})));
        assert!(low(
            serde_json::json!({"path": "raw/golfleague_raw.json", "file_lines": 900})
        ));
        assert!(low(
            serde_json::json!({"file_name": "dump.csv", "file_lines": 301})
        ));
        assert!(low(
            serde_json::json!({"path": "raw/page.json", "file_lines": 3, "file_bytes": 21937})
        ));
    }

    #[test]
    fn docs_readmes_small_configs_and_code_are_not_low_value() {
        let low = |meta: serde_json::Value| is_low_value_file(&meta);
        assert!(!low(serde_json::json!({"path": "CHANGELOG.md"})));
        assert!(!low(serde_json::json!({"path": "README"})));
        assert!(!low(serde_json::json!({"path": "docs/guide.md"})));
        assert!(!low(
            serde_json::json!({"path": "package.json", "file_lines": 60, "file_bytes": 2400})
        ));
        assert!(!low(
            serde_json::json!({"path": "tiny.json", "file_lines": 1, "file_bytes": 900})
        ));
        assert!(!low(serde_json::json!({"path": "appsettings.json"})));
        assert!(!low(serde_json::json!({"path": "src/newsfeed.cpp"})));
        assert!(!low(serde_json::json!({"path": "src/license.rs"})));
        assert!(!low(serde_json::json!({"path": "NewsFeed"})));
    }

    #[test]
    fn empty_vec_db_maps_to_empty() {
        assert!(vec_db_to_rag_results(&crate::models::VecDbResult::default()).is_empty());
    }

    #[test]
    fn merge_rag_results_interleaves_code_and_docs_by_score_and_deduplicates() {
        let hit = |id: &str, doc: &str, score: f64| RagResult {
            id: id.into(),
            document: doc.into(),
            score,
            ..Default::default()
        };
        let mut import_chunk = remainder("import foo from './foo';");
        import_chunk.id = "imp".into();
        import_chunk.score = 9.5;

        let combined = vec![
            hit("code-1", "fn low_code() {}", 1.2),
            hit("code-2", "fn mid_code() {}", 6.5),
            hit("dup", "fn auth() {}", 4.0),
            import_chunk,
            hit("doc-1", "Architecture guide for auth", 8.8),
            hit("doc-2", "Deployment runbook", 7.1),
            hit("dup", "fn auth() {}", 7.9),
        ];

        let merged = merge_rag_results(combined, true, 4);
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["doc-1", "dup", "doc-2", "code-2"]);
        assert_eq!(merged[1].score, 7.9);
    }

    #[test]
    fn merge_rag_results_preserves_order_for_unranked_symbol_lookups() {
        let hit = |id: &str, score: f64| RagResult {
            id: id.into(),
            document: "fn x() {}".into(),
            score,
            ..Default::default()
        };
        let merged = merge_rag_results(
            vec![hit("a", 0.1), hit("b", 9.9), hit("a", 5.0), hit("c", 2.0)],
            false,
            2,
        );
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn append_query_deduplicates_identical_multi_scope_queries() {
        let mut combined = String::new();
        let mut seen = HashSet::new();
        append_query(&mut combined, &mut seen, "auth flow");
        append_query(&mut combined, &mut seen, "auth flow");
        append_query(&mut combined, &mut seen, "token refresh");
        assert_eq!(combined, "auth flow token refresh");
    }
}
