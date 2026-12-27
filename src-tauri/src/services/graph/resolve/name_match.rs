use super::ResolutionIndex;
use crate::services::graph::types::{
    reference_name_tail, EdgeKind, EdgeProvenance, GraphNode, NodeKind, UnresolvedRef,
};

pub const AMBIGUOUS_NAME_CEILING: usize = 500;

pub fn allowed_target_kinds(edge_kind: EdgeKind) -> &'static [NodeKind] {
    match edge_kind {
        EdgeKind::Calls => &[
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Component,
            NodeKind::Class,
            NodeKind::Struct,
        ],
        EdgeKind::Instantiates => &[
            NodeKind::Class,
            NodeKind::Struct,
            NodeKind::Component,
            NodeKind::Function,
        ],
        EdgeKind::Extends => &[
            NodeKind::Class,
            NodeKind::Interface,
            NodeKind::Struct,
            NodeKind::Trait,
            NodeKind::Protocol,
        ],
        EdgeKind::Implements => &[
            NodeKind::Interface,
            NodeKind::Trait,
            NodeKind::Protocol,
            NodeKind::Class,
        ],
        EdgeKind::Decorates => &[
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Class,
        ],
        _ => &[
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Component,
            NodeKind::Class,
            NodeKind::Struct,
            NodeKind::Interface,
            NodeKind::Trait,
            NodeKind::Enum,
            NodeKind::TypeAlias,
            NodeKind::Module,
            NodeKind::Constant,
            NodeKind::Variable,
        ],
    }
}

pub fn same_language_family(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    language_family(a) == language_family(b)
}

fn language_family(lang: &str) -> &str {
    match lang {
        "typescript" | "tsx" | "javascript" | "jsx" => "web",
        "c" | "cpp" => "c",
        "java" | "kotlin" | "scala" => "jvm",
        "csharp" => "dotnet",
        other => other,
    }
}

pub fn resolve_same_file<'a>(
    uref: &UnresolvedRef,
    idx: &'a ResolutionIndex,
) -> Option<&'a GraphNode> {
    let kinds = allowed_target_kinds(uref.reference_kind);
    let raw = uref.reference_name.as_str();

    if let Some(member) = raw
        .strip_prefix("this.")
        .or_else(|| raw.strip_prefix("self."))
        .or_else(|| raw.strip_prefix("Self::"))
    {
        if let Some(&from_idx) = idx.nodes_by_id.get(&uref.from_node_id) {
            let from_node = &idx.nodes[from_idx];
            if let Some(owner) = owner_prefix(&from_node.qualified_name) {
                if let Some(by_qname) = idx.nodes_by_file_and_qname.get(&uref.file_path) {
                    let dot_q = format!("{owner}.{member}");
                    if let Some(indices) = by_qname.get(&dot_q) {
                        if let Some(hit) = indices
                            .iter()
                            .map(|&i| &idx.nodes[i])
                            .find(|n| n.id != uref.from_node_id && kinds.contains(&n.kind))
                        {
                            return Some(hit);
                        }
                    }
                    let colon_q = format!("{owner}::{member}");
                    if let Some(indices) = by_qname.get(&colon_q) {
                        if let Some(hit) = indices
                            .iter()
                            .map(|&i| &idx.nodes[i])
                            .find(|n| n.id != uref.from_node_id && kinds.contains(&n.kind))
                        {
                            return Some(hit);
                        }
                    }
                }
            }
        }
        return None;
    }

    if raw.contains("::") || raw.contains('.') {
        if let Some(indices) = idx
            .nodes_by_file_and_qname
            .get(&uref.file_path)
            .and_then(|m| m.get(raw))
        {
            if let Some(hit) = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.id != uref.from_node_id && kinds.contains(&n.kind))
            {
                return Some(hit);
            }
        }
        return None;
    }

    let tail = reference_name_tail(raw);
    idx.nodes_by_file_and_name
        .get(&uref.file_path)
        .and_then(|by_name| by_name.get(tail))
        .and_then(|indices| {
            indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.id != uref.from_node_id && kinds.contains(&n.kind))
        })
}

pub fn resolve_by_name<'a>(
    uref: &UnresolvedRef,
    idx: &'a ResolutionIndex,
) -> Option<(&'a GraphNode, EdgeProvenance)> {
    let kinds = allowed_target_kinds(uref.reference_kind);
    let raw = uref.reference_name.as_str();

    for candidate in &uref.candidates {
        if candidate == crate::services::graph::extract::JSX_RENDER_MARKER || candidate.is_empty() {
            continue;
        }
        if let Some(indices) = idx.nodes_by_qname.get(candidate) {
            let filtered: Vec<&GraphNode> = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .filter(|n| {
                    n.id != uref.from_node_id
                        && kinds.contains(&n.kind)
                        && same_language_family(&n.language, &uref.language)
                })
                .collect();
            if let Some(best) = pick_best(&filtered, uref) {
                return Some((best, EdgeProvenance::Heuristic));
            }
        }
    }

    if let Some(indices) = idx.nodes_by_qname.get(raw) {
        let filtered: Vec<&GraphNode> = indices
            .iter()
            .map(|&i| &idx.nodes[i])
            .filter(|n| {
                n.id != uref.from_node_id
                    && kinds.contains(&n.kind)
                    && same_language_family(&n.language, &uref.language)
            })
            .collect();
        if let Some(best) = pick_best(&filtered, uref) {
            return Some((best, EdgeProvenance::Heuristic));
        }
    }

    if let Some((recv, member)) = split_qualified(raw) {
        let alt = if raw.contains("::") {
            format!("{recv}.{member}")
        } else {
            format!("{recv}::{member}")
        };
        if let Some(indices) = idx.nodes_by_qname.get(&alt) {
            let filtered: Vec<&GraphNode> = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .filter(|n| {
                    n.id != uref.from_node_id
                        && kinds.contains(&n.kind)
                        && same_language_family(&n.language, &uref.language)
                })
                .collect();
            if let Some(best) = pick_best(&filtered, uref) {
                return Some((best, EdgeProvenance::Heuristic));
            }
        }
    }

    if raw.contains("::")
        || raw.starts_with("this.")
        || raw.starts_with("self.")
        || raw.starts_with("super.")
    {
        return None;
    }

    // Dotted member calls (`obj.get()`, `logger.info()`) must resolve via
    // imports/same-file/qname matches above; falling back to a global bare-tail
    // Method lookup invents cross-file edges to unrelated methods.
    if raw.contains('.') {
        return None;
    }

    let tail = reference_name_tail(raw);
    find_best_candidate(uref, tail, kinds, idx).map(|n| (n, EdgeProvenance::Heuristic))
}

pub fn find_best_candidate<'a>(
    uref: &UnresolvedRef,
    name: &str,
    kinds: &[NodeKind],
    idx: &'a ResolutionIndex,
) -> Option<&'a GraphNode> {
    let indices = idx.nodes_by_name.get(name)?;

    let filtered: Vec<&GraphNode> = indices
        .iter()
        .map(|&i| &idx.nodes[i])
        .filter(|n| {
            n.id != uref.from_node_id
                && n.kind != NodeKind::Import
                && n.kind != NodeKind::File
                && kinds.contains(&n.kind)
                && same_language_family(&n.language, &uref.language)
        })
        .collect();

    if filtered.len() > AMBIGUOUS_NAME_CEILING {
        return None;
    }

    pick_best(&filtered, uref)
}

fn pick_best<'a>(candidates: &[&'a GraphNode], uref: &UnresolvedRef) -> Option<&'a GraphNode> {
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }

    let mut best = candidates[0];
    let mut best_score = i64::MIN;
    for &c in candidates {
        let mut score = path_proximity(&uref.file_path, &c.file_path);
        if c.file_path == uref.file_path {
            score += 100;
        }
        if c.is_exported {
            score += 20;
        }
        if c.language == uref.language {
            score += 10;
        }
        if uref.reference_kind == EdgeKind::References
            && matches!(
                c.kind,
                NodeKind::Interface
                    | NodeKind::Class
                    | NodeKind::Struct
                    | NodeKind::Enum
                    | NodeKind::Trait
                    | NodeKind::Protocol
                    | NodeKind::TypeAlias
            )
        {
            score += 50;
        }
        let better = score > best_score
            || (score == best_score
                && (
                    c.file_path.as_str(),
                    c.start_line,
                    c.id.as_str(),
                ) < (
                    best.file_path.as_str(),
                    best.start_line,
                    best.id.as_str(),
                ));
        if better {
            best_score = score;
            best = c;
        }
    }
    Some(best)
}

fn path_proximity(a: &str, b: &str) -> i64 {
    let a_dir = a.rfind('/').map(|p| &a[..p]).unwrap_or("");
    let b_dir = b.rfind('/').map(|p| &b[..p]).unwrap_or("");
    let mut a_iter = a_dir.split('/').filter(|s| !s.is_empty());
    let mut b_iter = b_dir.split('/').filter(|s| !s.is_empty());
    let mut common = 0i64;
    let mut a_rem = 0i64;
    let mut b_rem = 0i64;
    loop {
        match (a_iter.next(), b_iter.next()) {
            (Some(sa), Some(sb)) if a_rem == 0 && b_rem == 0 && sa == sb => {
                common += 1;
            }
            (Some(_), Some(_)) => {
                a_rem += 1;
                b_rem += 1;
            }
            (Some(_), None) => a_rem += 1,
            (None, Some(_)) => b_rem += 1,
            (None, None) => break,
        }
    }
    (common * 10) - ((a_rem + b_rem) * 3)
}

fn owner_prefix(qname: &str) -> Option<&str> {
    match (qname.rfind("::"), qname.rfind('.')) {
        (Some(c), Some(d)) => Some(if c > d { &qname[..c] } else { &qname[..d] }),
        (Some(c), None) => Some(&qname[..c]),
        (None, Some(d)) => Some(&qname[..d]),
        (None, None) => None,
    }
}

fn split_qualified(name: &str) -> Option<(&str, &str)> {
    match (name.rfind("::"), name.rfind('.')) {
        (Some(c), Some(d)) => {
            if c > d {
                Some((&name[..c], &name[c + 2..]))
            } else {
                Some((&name[..d], &name[d + 1..]))
            }
        }
        (Some(c), None) => Some((&name[..c], &name[c + 2..])),
        (None, Some(d)) => Some((&name[..d], &name[d + 1..])),
        (None, None) => None,
    }
}
