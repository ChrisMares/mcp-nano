pub mod imports;
pub mod jsx;
pub mod name_match;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use rayon::prelude::*;
use tracing::info;

use super::extract::JSX_RENDER_MARKER;
use super::ids::file_node_id;
use super::store::GraphStore;
use super::types::{
    reference_name_tail, CrossFileIncomingEdge, EdgeKind, EdgeProvenance, FileExtraction,
    GraphEdge, GraphImport, GraphNode, RefStatus, UnresolvedRef,
};
use imports::{resolve_import_path, resolve_symbol_via_import};
use jsx::{resolve_jsx_ref, MAX_JSX_CHILDREN_PER_COMPONENT};
use name_match::{allowed_target_kinds, resolve_by_name, resolve_same_file};

const RETRY_PER_NAME_CEILING: i64 = 500;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolutionSummary {
    pub resolved: usize,
    pub failed: usize,
    pub reattached: usize,
    pub retried_resolved: usize,
}

#[derive(Debug, Clone)]
pub struct ResolvedImport {
    pub import: GraphImport,
    pub target_file: String,
}

pub struct ResolutionIndex {
    pub file_paths: HashSet<String>,
    pub files_by_basename: HashMap<String, Vec<String>>,
    pub files_by_stem: HashMap<String, Vec<String>>,
    pub nodes: Vec<GraphNode>,
    pub nodes_by_id: HashMap<String, usize>,
    pub nodes_by_file: HashMap<String, Vec<usize>>,
    pub nodes_by_file_and_name: HashMap<String, HashMap<String, Vec<usize>>>,
    pub nodes_by_file_and_qname: HashMap<String, HashMap<String, Vec<usize>>>,
    pub nodes_by_name: HashMap<String, Vec<usize>>,
    pub nodes_by_qname: HashMap<String, Vec<usize>>,
    pub named_imports_by_file: HashMap<String, HashMap<String, Vec<ResolvedImport>>>,
    pub reexports_by_file: HashMap<String, HashMap<String, Vec<ResolvedImport>>>,
    pub wildcard_imports_by_file: HashMap<String, Vec<ResolvedImport>>,
}

impl ResolutionIndex {
    pub async fn load(store: &GraphStore, repo_name: &str) -> Result<Self> {
        let all_files = store.get_all_file_paths(repo_name).await?;
        let nodes = store.get_all_nodes_by_repo(repo_name).await?;
        let all_imports = store.get_all_imports_by_repo(repo_name).await?;
        Ok(Self::from_parts(all_files, nodes, all_imports))
    }

    pub fn from_extractions(extractions: &[FileExtraction]) -> Self {
        let mut all_files: Vec<String> = Vec::with_capacity(extractions.len());
        let mut nodes: Vec<GraphNode> = Vec::new();
        let mut all_imports: Vec<GraphImport> = Vec::new();
        for ext in extractions {
            if let Some(file) = &ext.file {
                all_files.push(file.path.clone());
            }
            nodes.extend(ext.nodes.iter().cloned());
            all_imports.extend(ext.imports.iter().cloned());
        }
        Self::from_parts(all_files, nodes, all_imports)
    }

    pub fn from_parts(
        all_files: Vec<String>,
        nodes: Vec<GraphNode>,
        all_imports: Vec<GraphImport>,
    ) -> Self {
        let mut file_paths: HashSet<String> = all_files.into_iter().collect();
        let mut file_language: HashMap<String, String> = HashMap::new();
        let mut nodes_by_id: HashMap<String, usize> = HashMap::with_capacity(nodes.len());
        let mut nodes_by_file: HashMap<String, Vec<usize>> = HashMap::new();
        let mut nodes_by_file_and_name: HashMap<String, HashMap<String, Vec<usize>>> =
            HashMap::new();
        let mut nodes_by_file_and_qname: HashMap<String, HashMap<String, Vec<usize>>> =
            HashMap::new();
        let mut nodes_by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut nodes_by_qname: HashMap<String, Vec<usize>> = HashMap::new();

        for (i, node) in nodes.iter().enumerate() {
            file_paths.insert(node.file_path.clone());
            file_language
                .entry(node.file_path.clone())
                .or_insert_with(|| node.language.clone());
            nodes_by_id.insert(node.id.clone(), i);
            nodes_by_file
                .entry(node.file_path.clone())
                .or_default()
                .push(i);
            nodes_by_file_and_name
                .entry(node.file_path.clone())
                .or_default()
                .entry(node.name.clone())
                .or_default()
                .push(i);
            nodes_by_file_and_qname
                .entry(node.file_path.clone())
                .or_default()
                .entry(node.qualified_name.clone())
                .or_default()
                .push(i);
            nodes_by_name.entry(node.name.clone()).or_default().push(i);
            nodes_by_qname
                .entry(node.qualified_name.clone())
                .or_default()
                .push(i);
        }

        let mut files_by_basename: HashMap<String, Vec<String>> =
            HashMap::with_capacity(file_paths.len());
        let mut files_by_stem: HashMap<String, Vec<String>> =
            HashMap::with_capacity(file_paths.len());
        for fp in &file_paths {
            let fname = fp.rsplit('/').next().unwrap_or(fp.as_str());
            files_by_basename
                .entry(fname.to_string())
                .or_default()
                .push(fp.clone());
            let fstem = fname.split('.').next().unwrap_or(fname);
            files_by_stem
                .entry(fstem.to_string())
                .or_default()
                .push(fp.clone());
        }

        let mut idx = Self {
            file_paths,
            files_by_basename,
            files_by_stem,
            nodes,
            nodes_by_id,
            nodes_by_file,
            nodes_by_file_and_name,
            nodes_by_file_and_qname,
            nodes_by_name,
            nodes_by_qname,
            named_imports_by_file: HashMap::new(),
            reexports_by_file: HashMap::new(),
            wildcard_imports_by_file: HashMap::new(),
        };

        let mut named_imports_by_file: HashMap<String, HashMap<String, Vec<ResolvedImport>>> =
            HashMap::new();
        let mut reexports_by_file: HashMap<String, HashMap<String, Vec<ResolvedImport>>> =
            HashMap::new();
        let mut wildcard_imports_by_file: HashMap<String, Vec<ResolvedImport>> = HashMap::new();
        let mut path_cache: HashMap<(String, String), Option<String>> = HashMap::new();

        for imp in all_imports {
            let lang = file_language
                .get(&imp.file_path)
                .map(String::as_str)
                .unwrap_or("unknown");
            let cache_key = (imp.file_path.clone(), imp.source_specifier.clone());
            let target_file = path_cache
                .entry(cache_key)
                .or_insert_with(|| {
                    resolve_import_path(&imp.source_specifier, &imp.file_path, lang, &idx)
                })
                .clone();

            let Some(target_file) = target_file else {
                continue;
            };
            let file_path = imp.file_path.clone();
            let is_wildcard = imp.is_namespace && imp.local_name == "*";
            let local_name = imp.local_name.clone();
            let imported_name = imp.imported_name.clone();
            let resolved = ResolvedImport {
                import: imp,
                target_file,
            };

            if is_wildcard {
                wildcard_imports_by_file
                    .entry(file_path)
                    .or_default()
                    .push(resolved);
            } else {
                reexports_by_file
                    .entry(file_path.clone())
                    .or_default()
                    .entry(local_name.clone())
                    .or_default()
                    .push(resolved.clone());
                if imported_name != local_name && !imported_name.is_empty() {
                    reexports_by_file
                        .entry(file_path.clone())
                        .or_default()
                        .entry(imported_name)
                        .or_default()
                        .push(resolved.clone());
                }
                named_imports_by_file
                    .entry(file_path)
                    .or_default()
                    .entry(local_name)
                    .or_default()
                    .push(resolved);
            }
        }

        idx.named_imports_by_file = named_imports_by_file;
        idx.reexports_by_file = reexports_by_file;
        idx.wildcard_imports_by_file = wildcard_imports_by_file;
        idx
    }
}

pub async fn resolve_repo(store: &GraphStore, repo_name: &str) -> Result<ResolutionSummary> {
    let t0 = Instant::now();
    let idx = Arc::new(ResolutionIndex::load(store, repo_name).await?);
    let pending = store.get_pending_unresolved_refs(repo_name, None).await?;
    let load_ms = t0.elapsed().as_millis();
    info!(
        "graph resolve_repo: repo={repo_name} nodes={} pending_refs={} load_ms={load_ms}",
        idx.nodes.len(),
        pending.len()
    );
    resolve_ref_list(store, idx, pending).await
}

pub async fn resolve_extractions_in_memory(
    extractions: Arc<Vec<FileExtraction>>,
) -> Result<(Vec<GraphEdge>, Vec<UnresolvedRef>, ResolutionSummary)> {
    tokio::task::spawn_blocking(move || {
        let t0 = Instant::now();
        let idx = ResolutionIndex::from_extractions(&extractions);
        let refs: Vec<&UnresolvedRef> = extractions
            .iter()
            .flat_map(|e| e.unresolved_refs.iter())
            .collect();
        let build_ms = t0.elapsed().as_millis();

        let t1 = Instant::now();
        let raw_results: Vec<Option<GraphEdge>> =
            refs.par_iter().map(|uref| resolve_one(uref, &idx)).collect();
        let resolve_ms = t1.elapsed().as_millis();

        let mut edges: Vec<GraphEdge> = Vec::new();
        let mut failed_refs: Vec<UnresolvedRef> = Vec::new();
        let mut jsx_counts: HashMap<String, usize> = HashMap::new();

        for (uref, outcome) in refs.into_iter().zip(raw_results) {
            let is_jsx = uref.candidates.iter().any(|c| c == JSX_RENDER_MARKER);
            let accepted = match outcome {
                Some(edge) if is_jsx => {
                    let cnt = jsx_counts.entry(uref.from_node_id.clone()).or_insert(0);
                    if *cnt < MAX_JSX_CHILDREN_PER_COMPONENT {
                        *cnt += 1;
                        Some(edge)
                    } else {
                        None
                    }
                }
                other => other,
            };
            match accepted {
                Some(edge) => edges.push(edge),
                None => {
                    let mut failed = uref.clone();
                    failed.status = RefStatus::Failed;
                    if failed.name_tail.is_empty() {
                        failed.name_tail = reference_name_tail(&failed.reference_name).to_string();
                    }
                    failed_refs.push(failed);
                }
            }
        }

        let summary = ResolutionSummary {
            resolved: edges.len(),
            failed: failed_refs.len(),
            reattached: 0,
            retried_resolved: 0,
        };
        info!(
            "graph resolve_in_memory: nodes={} resolved={} failed={} index_ms={build_ms} resolve_ms={resolve_ms}",
            idx.nodes.len(),
            summary.resolved,
            summary.failed
        );
        (edges, failed_refs, summary)
    })
    .await
    .map_err(|e| anyhow::anyhow!("graph resolution task panicked: {e}"))
}

pub async fn resolve_file_incremental(
    store: &GraphStore,
    repo_name: &str,
    file_path: &str,
    incoming_snapshot: &[CrossFileIncomingEdge],
) -> Result<ResolutionSummary> {
    let idx = Arc::new(ResolutionIndex::load(store, repo_name).await?);
    let mut summary = ResolutionSummary::default();

    if !incoming_snapshot.is_empty() {
        let mut reattached_edges: Vec<GraphEdge> = Vec::new();
        let mut resurrected_refs: Vec<UnresolvedRef> = Vec::new();
        let new_file_indices = idx.nodes_by_file.get(file_path);

        for snap in incoming_snapshot {
            let matched_target = new_file_indices.and_then(|indices| {
                indices
                    .iter()
                    .map(|&i| &idx.nodes[i])
                    .find(|n| n.name == snap.target_name && n.kind == snap.target_kind)
            });
            if let Some(target) = matched_target {
                let mut edge = snap.edge.clone();
                edge.target = target.id.clone();
                reattached_edges.push(edge);
            } else {
                resurrected_refs.push(UnresolvedRef {
                    id: None,
                    repo_name: repo_name.to_string(),
                    from_node_id: snap.edge.source.clone(),
                    reference_name: snap.target_name.clone(),
                    reference_kind: snap.edge.kind,
                    line: snap.edge.line.unwrap_or(1),
                    column: snap.edge.column.unwrap_or(0),
                    candidates: Vec::new(),
                    file_path: snap.source_file_path.clone(),
                    language: snap.source_language.clone(),
                    status: RefStatus::Pending,
                    name_tail: reference_name_tail(&snap.target_name).to_string(),
                });
            }
        }

        if !reattached_edges.is_empty() {
            summary.reattached = reattached_edges.len();
            store.insert_edges(&reattached_edges).await?;
        }
        if !resurrected_refs.is_empty() {
            store.insert_unresolved_refs(&resurrected_refs).await?;
        }
    }

    let pending = store
        .get_pending_unresolved_refs(repo_name, Some(file_path))
        .await?;
    let file_res = resolve_ref_list(store, Arc::clone(&idx), pending).await?;
    summary.resolved += file_res.resolved;
    summary.failed += file_res.failed;

    let new_symbol_names: Vec<String> = idx
        .nodes_by_file
        .get(file_path)
        .map(|indices| {
            let mut names: HashSet<String> = HashSet::new();
            for &i in indices {
                names.insert(idx.nodes[i].name.clone());
            }
            names.into_iter().collect()
        })
        .unwrap_or_default();

    if !new_symbol_names.is_empty() {
        let retryable = store
            .get_retryable_failed_refs(repo_name, &new_symbol_names, RETRY_PER_NAME_CEILING)
            .await?;
        if !retryable.is_empty() {
            let retry_res = resolve_ref_list(store, idx, retryable).await?;
            summary.retried_resolved = retry_res.resolved;
            summary.resolved += retry_res.resolved;
        }
    }

    Ok(summary)
}

async fn resolve_ref_list(
    store: &GraphStore,
    idx: Arc<ResolutionIndex>,
    refs: Vec<UnresolvedRef>,
) -> Result<ResolutionSummary> {
    if refs.is_empty() {
        return Ok(ResolutionSummary::default());
    }

    let t0 = Instant::now();
    let (edges_to_insert, resolved_ids, failed_ids) = tokio::task::spawn_blocking(move || {
        let raw: Vec<Option<GraphEdge>> =
            refs.par_iter().map(|uref| resolve_one(uref, &idx)).collect();

        let mut edges_to_insert: Vec<GraphEdge> = Vec::new();
        let mut resolved_ids: Vec<i64> = Vec::new();
        let mut failed_ids: Vec<i64> = Vec::new();
        let mut jsx_counts: HashMap<String, usize> = HashMap::new();

        for (uref, outcome) in refs.into_iter().zip(raw) {
            let is_jsx = uref.candidates.iter().any(|c| c == JSX_RENDER_MARKER);
            let accepted = match outcome {
                Some(edge) if is_jsx => {
                    let cnt = jsx_counts.entry(uref.from_node_id.clone()).or_insert(0);
                    if *cnt < MAX_JSX_CHILDREN_PER_COMPONENT {
                        *cnt += 1;
                        Some(edge)
                    } else {
                        None
                    }
                }
                other => other,
            };
            match accepted {
                Some(edge) => {
                    edges_to_insert.push(edge);
                    if let Some(id) = uref.id {
                        resolved_ids.push(id);
                    }
                }
                None => {
                    if let Some(id) = uref.id {
                        failed_ids.push(id);
                    }
                }
            }
        }
        (edges_to_insert, resolved_ids, failed_ids)
    })
    .await
    .map_err(|e| anyhow::anyhow!("resolve_ref_list worker panicked: {e}"))?;

    let compute_ms = t0.elapsed().as_millis();
    let t_db = Instant::now();
    let resolved = edges_to_insert.len();
    let failed = failed_ids.len();

    if !edges_to_insert.is_empty() {
        store.insert_edges(&edges_to_insert).await?;
    }
    if !resolved_ids.is_empty() {
        store.mark_unresolved_resolved(&resolved_ids).await?;
    }
    if !failed_ids.is_empty() {
        store.mark_unresolved_failed(&failed_ids).await?;
    }

    let db_ms = t_db.elapsed().as_millis();
    if resolved + failed >= 500 {
        info!(
            "graph resolve_ref_list: resolved={resolved} failed={failed} compute_ms={compute_ms} db_ms={db_ms}"
        );
    }

    Ok(ResolutionSummary {
        resolved,
        failed,
        reattached: 0,
        retried_resolved: 0,
    })
}

fn resolve_one(uref: &UnresolvedRef, idx: &ResolutionIndex) -> Option<GraphEdge> {
    if uref.reference_kind == EdgeKind::Imports {
        let target_file =
            resolve_import_path(&uref.reference_name, &uref.file_path, &uref.language, idx)?;
        let target_id = file_node_id(&uref.repo_name, &target_file);
        if target_id == uref.from_node_id || !idx.nodes_by_id.contains_key(&target_id) {
            return None;
        }
        return Some(GraphEdge {
            repo_name: uref.repo_name.clone(),
            source: uref.from_node_id.clone(),
            target: target_id,
            kind: EdgeKind::Imports,
            metadata: None,
            line: Some(uref.line),
            column: Some(uref.column),
            provenance: Some(EdgeProvenance::Import),
        });
    }

    if uref.candidates.iter().any(|c| c == JSX_RENDER_MARKER) {
        return resolve_jsx_ref(uref, idx);
    }

    let kinds = allowed_target_kinds(uref.reference_kind);
    if let Some(target) =
        resolve_symbol_via_import(&uref.reference_name, &uref.file_path, idx, Some(kinds))
    {
        if target.id != uref.from_node_id {
            return Some(GraphEdge {
                repo_name: uref.repo_name.clone(),
                source: uref.from_node_id.clone(),
                target: target.id.clone(),
                kind: uref.reference_kind,
                metadata: None,
                line: Some(uref.line),
                column: Some(uref.column),
                provenance: Some(EdgeProvenance::Import),
            });
        }
    }

    if let Some(target) = resolve_same_file(uref, idx) {
        return Some(GraphEdge {
            repo_name: uref.repo_name.clone(),
            source: uref.from_node_id.clone(),
            target: target.id.clone(),
            kind: uref.reference_kind,
            metadata: None,
            line: Some(uref.line),
            column: Some(uref.column),
            provenance: Some(EdgeProvenance::TreeSitter),
        });
    }

    let (target, prov) = resolve_by_name(uref, idx)?;
    Some(GraphEdge {
        repo_name: uref.repo_name.clone(),
        source: uref.from_node_id.clone(),
        target: target.id.clone(),
        kind: uref.reference_kind,
        metadata: None,
        line: Some(uref.line),
        column: Some(uref.column),
        provenance: Some(prov),
    })
}
