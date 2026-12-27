use serde_json::json;

use super::imports::resolve_symbol_via_import;
use super::name_match::find_best_candidate;
use super::ResolutionIndex;
use crate::services::graph::types::{
    EdgeKind, EdgeProvenance, GraphEdge, NodeKind, UnresolvedRef,
};

pub const MAX_JSX_CHILDREN_PER_COMPONENT: usize = 256;

const JSX_TARGET_KINDS: [NodeKind; 3] = [NodeKind::Component, NodeKind::Function, NodeKind::Class];

pub fn resolve_jsx_ref(uref: &UnresolvedRef, idx: &ResolutionIndex) -> Option<GraphEdge> {
    let tag = uref.reference_name.as_str();
    let lookup_name = tag.split('.').next().unwrap_or(tag);

    let is_external = idx
        .external_imports_by_file
        .get(&uref.file_path)
        .is_some_and(|exts| exts.contains(lookup_name));

    let target = resolve_symbol_via_import(tag, &uref.file_path, idx, Some(&JSX_TARGET_KINDS))
        .or_else(|| {
            let by_name = idx.nodes_by_file_and_name.get(&uref.file_path)?;
            by_name
                .get(tag)
                .into_iter()
                .chain(if lookup_name != tag {
                    by_name.get(lookup_name)
                } else {
                    None
                })
                .flatten()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.id != uref.from_node_id && JSX_TARGET_KINDS.contains(&n.kind))
        })
        .or_else(|| {
            if is_external || tag.contains('.') {
                None
            } else {
                find_best_candidate(uref, lookup_name, &JSX_TARGET_KINDS, idx)
            }
        })?;

    if target.id == uref.from_node_id {
        return None;
    }

    Some(GraphEdge {
        repo_name: uref.repo_name.clone(),
        source: uref.from_node_id.clone(),
        target: target.id.clone(),
        kind: EdgeKind::Calls,
        metadata: Some(json!({
            "synthesizedBy": "jsx-render",
            "via": tag,
        })),
        line: Some(uref.line),
        column: Some(uref.column),
        provenance: Some(EdgeProvenance::Heuristic),
    })
}
