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
    GraphEdge, GraphImport, GraphNode, NodeKind, RefStatus, UnresolvedRef,
};
use imports::{resolve_import_path, resolve_namespace_files, resolve_symbol_via_import};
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
    pub file_paths_lower: HashMap<String, String>,
    pub files_by_basename: HashMap<String, Vec<String>>,
    pub files_by_stem: HashMap<String, Vec<String>>,
    pub namespace_files: HashMap<String, Vec<String>>,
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
    pub external_imports_by_file: HashMap<String, HashSet<String>>,
}

impl ResolutionIndex {
    pub async fn load(store: &GraphStore, repo_name: &str) -> Result<Self> {
        let all_files = store.get_all_file_paths(repo_name).await?;
        let nodes = store.get_resolution_nodes_by_repo(repo_name).await?;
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

        let mut file_paths_lower: HashMap<String, String> =
            HashMap::with_capacity(file_paths.len());
        let mut files_by_basename: HashMap<String, Vec<String>> =
            HashMap::with_capacity(file_paths.len());
        let mut files_by_stem: HashMap<String, Vec<String>> =
            HashMap::with_capacity(file_paths.len());
        let mut namespace_files: HashMap<String, Vec<String>> = HashMap::new();
        for fp in &file_paths {
            file_paths_lower
                .entry(fp.to_lowercase())
                .or_insert_with(|| fp.clone());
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

            let ext_opt = if fp.ends_with(".cs") {
                Some(".cs")
            } else if fp.ends_with(".java") {
                Some(".java")
            } else {
                None
            };
            if let Some(ext) = ext_opt {
                let dir = imports::parent_dir(fp);
                let segs: Vec<String> = dir
                    .split(['/', '.'])
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                    .collect();
                for start in 0..segs.len() {
                    let key = format!("{ext}:{}", segs[start..].join("."));
                    namespace_files.entry(key).or_default().push(fp.clone());
                }
            }
        }

        for list in namespace_files.values_mut() {
            list.sort();
            list.dedup();
        }
        for list in files_by_basename.values_mut() {
            list.sort();
        }
        for list in files_by_stem.values_mut() {
            list.sort();
        }

        let mut idx = Self {
            file_paths,
            file_paths_lower,
            files_by_basename,
            files_by_stem,
            namespace_files,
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
            external_imports_by_file: HashMap::new(),
        };

        let mut named_imports_by_file: HashMap<String, HashMap<String, Vec<ResolvedImport>>> =
            HashMap::new();
        let mut reexports_by_file: HashMap<String, HashMap<String, Vec<ResolvedImport>>> =
            HashMap::new();
        let mut wildcard_imports_by_file: HashMap<String, Vec<ResolvedImport>> = HashMap::new();
        let mut external_imports_by_file: HashMap<String, HashSet<String>> = HashMap::new();
        let mut path_cache: HashMap<(String, String), Option<String>> = HashMap::new();

        let mut global_cs_wildcards: Vec<ResolvedImport> = Vec::new();
        for imp in all_imports {
            let lang = file_language
                .get(&imp.file_path)
                .map(String::as_str)
                .unwrap_or("unknown");
            let is_global_wildcard = imp.is_namespace && imp.local_name == "**";
            let is_wildcard = imp.is_namespace && (imp.local_name == "*" || is_global_wildcard);

            if is_wildcard && matches!(lang, "csharp" | "java") {
                let ns_targets = resolve_namespace_files(&imp.source_specifier, lang, &idx);
                if !ns_targets.is_empty() {
                    if is_global_wildcard && lang == "csharp" {
                        for tf in ns_targets {
                            global_cs_wildcards.push(ResolvedImport {
                                import: imp.clone(),
                                target_file: tf,
                            });
                        }
                    } else {
                        let entry = wildcard_imports_by_file
                            .entry(imp.file_path.clone())
                            .or_default();
                        for tf in ns_targets {
                            if tf != imp.file_path {
                                entry.push(ResolvedImport {
                                    import: imp.clone(),
                                    target_file: tf,
                                });
                            }
                        }
                    }
                    continue;
                }
            }

            let cache_key = (imp.file_path.clone(), imp.source_specifier.clone());
            let target_file = path_cache
                .entry(cache_key)
                .or_insert_with(|| {
                    resolve_import_path(&imp.source_specifier, &imp.file_path, lang, &idx)
                })
                .clone();

            let Some(target_file) = target_file else {
                if !imp.local_name.is_empty()
                    && imp.local_name != "*"
                    && imp.local_name != "**"
                {
                    external_imports_by_file
                        .entry(imp.file_path.clone())
                        .or_default()
                        .insert(imp.local_name.clone());
                }
                if is_wildcard && !imp.source_specifier.starts_with('.') {
                    if let Some(head) = imp
                        .source_specifier
                        .split(['/', '.'])
                        .find(|segment| !segment.is_empty())
                    {
                        external_imports_by_file
                            .entry(imp.file_path.clone())
                            .or_default()
                            .insert(head.to_string());
                    }
                }
                continue;
            };
            let file_path = imp.file_path.clone();
            let local_name = imp.local_name.clone();
            let is_reexport = imp.is_reexport;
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
                if is_reexport {
                    reexports_by_file
                        .entry(file_path.clone())
                        .or_default()
                        .entry(local_name.clone())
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

        if !global_cs_wildcards.is_empty() {
            for (fp, lang) in &file_language {
                if lang == "csharp" {
                    let entry = wildcard_imports_by_file.entry(fp.clone()).or_default();
                    for g in &global_cs_wildcards {
                        if &g.target_file != fp {
                            entry.push(g.clone());
                        }
                    }
                }
            }
        }

        idx.named_imports_by_file = named_imports_by_file;
        idx.reexports_by_file = reexports_by_file;
        idx.wildcard_imports_by_file = wildcard_imports_by_file;
        idx.external_imports_by_file = external_imports_by_file;
        idx
    }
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
        let mut jsx_targets: HashMap<String, HashSet<String>> = HashMap::new();

        for (uref, outcome) in refs.into_iter().zip(raw_results) {
            let is_jsx = uref.candidates.iter().any(|c| c == JSX_RENDER_MARKER);
            let accepted = match outcome {
                Some(edge) if is_jsx => {
                    let targets = jsx_targets.entry(uref.from_node_id.clone()).or_default();
                    if targets.contains(&edge.target) {
                        Some(edge)
                    } else if targets.len() < MAX_JSX_CHILDREN_PER_COMPONENT {
                        targets.insert(edge.target.clone());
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

        derive_cross_file_import_edges(&mut edges, &idx, None);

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
    let mut existing_imports = store.get_existing_file_import_pairs(repo_name).await?;
    let mut summary = ResolutionSummary::default();

    if !incoming_snapshot.is_empty() {
        let mut reattached_edges: Vec<GraphEdge> = Vec::new();
        let mut resurrected_refs: Vec<UnresolvedRef> = Vec::new();
        let new_file_indices = idx.nodes_by_file.get(file_path);

        for snap in incoming_snapshot {
            let matched_target = new_file_indices.and_then(|indices| {
                if !snap.target_qualified_name.is_empty() {
                    let qmatches: Vec<&GraphNode> = indices
                        .iter()
                        .map(|&i| &idx.nodes[i])
                        .filter(|n| {
                            n.qualified_name == snap.target_qualified_name
                                && n.kind == snap.target_kind
                        })
                        .collect();
                    if qmatches.len() == 1 {
                        return Some(qmatches[0]);
                    }
                    if qmatches.len() > 1 {
                        return None;
                    }
                }
                let nmatches: Vec<&GraphNode> = indices
                    .iter()
                    .map(|&i| &idx.nodes[i])
                    .filter(|n| n.name == snap.target_name && n.kind == snap.target_kind)
                    .collect();
                if nmatches.len() == 1 {
                    Some(nmatches[0])
                } else {
                    None
                }
            });
            if let Some(target) = matched_target {
                let mut edge = snap.edge.clone();
                edge.target = target.id.clone();
                reattached_edges.push(edge);
            } else {
                resurrected_refs.push(super::store::resurrected_ref_from_snapshot(
                    repo_name,
                    snap.clone(),
                ));
            }
        }

        if !reattached_edges.is_empty() {
            summary.reattached = reattached_edges.len();
            for e in &reattached_edges {
                if e.kind == EdgeKind::Imports {
                    existing_imports.insert((e.source.clone(), e.target.clone()));
                }
            }
            store.insert_edges(&reattached_edges).await?;
        }
        if !resurrected_refs.is_empty() {
            let mut still_failed: Vec<UnresolvedRef> = Vec::new();
            let mut resolved_edges: Vec<GraphEdge> = Vec::new();
            for mut uref in resurrected_refs {
                if let Some(edge) = resolve_one(&uref, &idx) {
                    resolved_edges.push(edge);
                } else {
                    uref.status = RefStatus::Failed;
                    still_failed.push(uref);
                }
            }
            if !resolved_edges.is_empty() {
                derive_cross_file_import_edges(&mut resolved_edges, &idx, Some(&existing_imports));
                for e in &resolved_edges {
                    if e.kind == EdgeKind::Imports {
                        existing_imports.insert((e.source.clone(), e.target.clone()));
                    }
                }
                summary.resolved += resolved_edges.len();
                store.insert_edges(&resolved_edges).await?;
            }
            if !still_failed.is_empty() {
                summary.failed += still_failed.len();
                store.insert_unresolved_refs(&still_failed).await?;
            }
        }
    }

    let pending = store
        .get_pending_unresolved_refs(repo_name, Some(file_path))
        .await?;
    let file_res =
        resolve_ref_list_with_imports(store, Arc::clone(&idx), pending, &mut existing_imports)
            .await?;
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

    let mut importer_files: HashSet<String> = HashSet::new();
    let mut frontier: HashSet<String> = HashSet::from([file_path.to_string()]);
    for _depth in 0..=4 {
        let mut next: HashSet<String> = HashSet::new();
        for (src_file, named_map) in &idx.named_imports_by_file {
            if src_file == file_path || importer_files.contains(src_file) {
                continue;
            }
            if named_map
                .values()
                .any(|list| list.iter().any(|r| frontier.contains(&r.target_file)))
            {
                next.insert(src_file.clone());
            }
        }
        for (src_file, wildcards) in &idx.wildcard_imports_by_file {
            if src_file == file_path || importer_files.contains(src_file) {
                continue;
            }
            if wildcards.iter().any(|r| {
                r.import.local_name != "**" && frontier.contains(&r.target_file)
            }) {
                next.insert(src_file.clone());
            }
        }
        if next.is_empty() {
            break;
        }
        for src_file in &next {
            importer_files.insert(src_file.clone());
        }
        frontier = next;
    }

    let mut retryable: Vec<UnresolvedRef> = Vec::new();
    let mut seen_retry_ids: HashSet<i64> = HashSet::new();
    if !new_symbol_names.is_empty() {
        for r in store
            .get_retryable_failed_refs(repo_name, &new_symbol_names, RETRY_PER_NAME_CEILING)
            .await?
        {
            if r.id.is_none_or(|id| seen_retry_ids.insert(id)) {
                retryable.push(r);
            }
        }
    }
    if !importer_files.is_empty() {
        let importer_vec: Vec<String> = importer_files.into_iter().collect();
        for r in store
            .get_failed_refs_by_files(repo_name, &importer_vec)
            .await?
        {
            if r.id.is_none_or(|id| seen_retry_ids.insert(id)) {
                retryable.push(r);
            }
        }
    }
    for r in store.get_failed_import_refs(repo_name).await? {
        if r.id.is_none_or(|id| seen_retry_ids.insert(id)) {
            retryable.push(r);
        }
    }
    if !retryable.is_empty() {
        let retry_res =
            resolve_ref_list_with_imports(store, idx, retryable, &mut existing_imports).await?;
        summary.retried_resolved = retry_res.resolved;
        summary.resolved += retry_res.resolved;
    }

    Ok(summary)
}

async fn resolve_ref_list_with_imports(
    store: &GraphStore,
    idx: Arc<ResolutionIndex>,
    refs: Vec<UnresolvedRef>,
    existing_imports: &mut HashSet<(String, String)>,
) -> Result<ResolutionSummary> {
    if refs.is_empty() {
        return Ok(ResolutionSummary::default());
    }

    let existing_snapshot = existing_imports.clone();
    let t0 = Instant::now();
    let (edges_to_insert, resolved_ids, failed_ids) = tokio::task::spawn_blocking(move || {
        let raw: Vec<Option<GraphEdge>> =
            refs.par_iter().map(|uref| resolve_one(uref, &idx)).collect();

        let mut edges_to_insert: Vec<GraphEdge> = Vec::new();
        let mut resolved_ids: Vec<i64> = Vec::new();
        let mut failed_ids: Vec<i64> = Vec::new();
        let mut jsx_targets: HashMap<String, HashSet<String>> = HashMap::new();

        for (uref, outcome) in refs.into_iter().zip(raw) {
            let is_jsx = uref.candidates.iter().any(|c| c == JSX_RENDER_MARKER);
            let accepted = match outcome {
                Some(edge) if is_jsx => {
                    let targets = jsx_targets.entry(uref.from_node_id.clone()).or_default();
                    if targets.contains(&edge.target) {
                        Some(edge)
                    } else if targets.len() < MAX_JSX_CHILDREN_PER_COMPONENT {
                        targets.insert(edge.target.clone());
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
                    if uref.status != RefStatus::Failed {
                        if let Some(id) = uref.id {
                            failed_ids.push(id);
                        }
                    }
                }
            }
        }
        derive_cross_file_import_edges(&mut edges_to_insert, &idx, Some(&existing_snapshot));
        (edges_to_insert, resolved_ids, failed_ids)
    })
    .await
    .map_err(|e| anyhow::anyhow!("resolve_ref_list worker panicked: {e}"))?;

    let compute_ms = t0.elapsed().as_millis();
    let t_db = Instant::now();
    let resolved = edges_to_insert.len();
    let failed = failed_ids.len();

    if !edges_to_insert.is_empty() {
        for e in &edges_to_insert {
            if e.kind == EdgeKind::Imports {
                existing_imports.insert((e.source.clone(), e.target.clone()));
            }
        }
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
            let edge_kind = effective_edge_kind(uref, target, idx);
            return Some(GraphEdge {
                repo_name: uref.repo_name.clone(),
                source: uref.from_node_id.clone(),
                target: target.id.clone(),
                kind: edge_kind,
                metadata: None,
                line: Some(uref.line),
                column: Some(uref.column),
                provenance: Some(EdgeProvenance::Import),
            });
        }
    }

    if let Some(target) = resolve_same_file(uref, idx) {
        let edge_kind = effective_edge_kind(uref, target, idx);
        return Some(GraphEdge {
            repo_name: uref.repo_name.clone(),
            source: uref.from_node_id.clone(),
            target: target.id.clone(),
            kind: edge_kind,
            metadata: None,
            line: Some(uref.line),
            column: Some(uref.column),
            provenance: Some(EdgeProvenance::TreeSitter),
        });
    }

    let head = uref
        .reference_name
        .split(['.', ':'])
        .next()
        .unwrap_or(uref.reference_name.as_str());
    if idx
        .external_imports_by_file
        .get(&uref.file_path)
        .is_some_and(|exts| exts.contains(head))
    {
        return None;
    }

    let (target, prov) = resolve_by_name(uref, idx)?;
    let edge_kind = effective_edge_kind(uref, target, idx);
    Some(GraphEdge {
        repo_name: uref.repo_name.clone(),
        source: uref.from_node_id.clone(),
        target: target.id.clone(),
        kind: edge_kind,
        metadata: None,
        line: Some(uref.line),
        column: Some(uref.column),
        provenance: Some(prov),
    })
}

fn effective_edge_kind(
    uref: &UnresolvedRef,
    target: &GraphNode,
    idx: &ResolutionIndex,
) -> EdgeKind {
    if uref.reference_kind == EdgeKind::Extends && target.kind == NodeKind::Interface {
        let src_is_interface = idx
            .nodes_by_id
            .get(&uref.from_node_id)
            .is_some_and(|&i| idx.nodes[i].kind == NodeKind::Interface);
        if !src_is_interface {
            return EdgeKind::Implements;
        }
    }
    uref.reference_kind
}

fn derive_cross_file_import_edges(
    edges: &mut Vec<GraphEdge>,
    idx: &ResolutionIndex,
    preexisting: Option<&HashSet<(String, String)>>,
) {
    let mut existing_imports: HashSet<(String, String)> =
        preexisting.cloned().unwrap_or_default();
    for e in edges.iter() {
        if e.kind == EdgeKind::Imports {
            existing_imports.insert((e.source.clone(), e.target.clone()));
        }
    }

    let mut derived: Vec<GraphEdge> = Vec::new();
    for e in edges.iter() {
        if matches!(e.kind, EdgeKind::Contains | EdgeKind::Imports) {
            continue;
        }
        let (Some(&src_i), Some(&dst_i)) =
            (idx.nodes_by_id.get(&e.source), idx.nodes_by_id.get(&e.target))
        else {
            continue;
        };
        let src_file = &idx.nodes[src_i].file_path;
        let dst_file = &idx.nodes[dst_i].file_path;
        if src_file == dst_file {
            continue;
        }
        let src_file_id = file_node_id(&e.repo_name, src_file);
        let dst_file_id = file_node_id(&e.repo_name, dst_file);
        if !idx.nodes_by_id.contains_key(&src_file_id)
            || !idx.nodes_by_id.contains_key(&dst_file_id)
        {
            continue;
        }
        if existing_imports.insert((src_file_id.clone(), dst_file_id.clone())) {
            derived.push(GraphEdge {
                repo_name: e.repo_name.clone(),
                source: src_file_id,
                target: dst_file_id,
                kind: EdgeKind::Imports,
                metadata: None,
                line: e.line,
                column: e.column,
                provenance: Some(EdgeProvenance::Import),
            });
        }
    }
    edges.extend(derived);
}
