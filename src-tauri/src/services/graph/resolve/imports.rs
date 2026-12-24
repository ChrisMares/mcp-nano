use std::collections::HashSet;

use super::{ResolutionIndex, ResolvedImport};
use crate::services::graph::types::{GraphNode, NodeKind};

const TS_EXTS: &[&str] = &[
    ".ts",
    ".tsx",
    ".d.ts",
    ".js",
    ".jsx",
    "/index.ts",
    "/index.tsx",
    "/index.js",
    "/index.jsx",
];
const JS_EXTS: &[&str] = &[".js", ".jsx", ".mjs", ".cjs", "/index.js", "/index.jsx"];
const PY_EXTS: &[&str] = &[".py", "/__init__.py"];
const RUST_EXTS: &[&str] = &[".rs", "/mod.rs"];
const C_EXTS: &[&str] = &[".h", ".hpp", ".hxx", ".c", ".cpp", ".cc", ".cxx"];
const MAX_IMPORT_VISITED_FILES: usize = 24;

pub fn resolve_import_path(
    specifier: &str,
    from_file: &str,
    language: &str,
    idx: &ResolutionIndex,
) -> Option<String> {
    let spec = specifier.trim();
    if spec.is_empty() {
        return None;
    }

    match language {
        "typescript" | "tsx" | "javascript" | "jsx" => {
            resolve_js_ts_import(spec, from_file, language, idx)
        }
        "rust" => resolve_rust_import(spec, from_file, idx),
        "python" => resolve_python_import(spec, from_file, idx),
        "c" | "cpp" => resolve_c_include(spec, from_file, idx),
        "java" | "csharp" => resolve_fqn_import(spec, language, idx),
        _ => resolve_basename_fallback(spec, from_file, idx),
    }
}

fn resolve_js_ts_import(
    spec: &str,
    from_file: &str,
    language: &str,
    idx: &ResolutionIndex,
) -> Option<String> {
    let exts = if matches!(language, "javascript" | "jsx") {
        JS_EXTS
    } else {
        TS_EXTS
    };

    if spec.starts_with('.') {
        let base_dir = parent_dir(from_file);
        let normalized = normalize_rel_path(&base_dir, spec);
        if let Some(hit) = probe_extensions(&normalized, exts, idx) {
            return Some(hit);
        }
        return resolve_basename_fallback(spec, from_file, idx);
    }

    if let Some(stripped) = spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
        for prefix in ["src/", ""] {
            let candidate = format!("{prefix}{stripped}");
            if let Some(hit) = probe_extensions(&candidate, exts, idx) {
                return Some(hit);
            }
        }
    }

    if spec.starts_with("src/") {
        if let Some(hit) = probe_extensions(spec, exts, idx) {
            return Some(hit);
        }
    }

    None
}

fn resolve_rust_import(spec: &str, from_file: &str, idx: &ResolutionIndex) -> Option<String> {
    let mut parts: Vec<&str> = spec.split("::").filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }

    let (base_dir, start_idx) = match parts[0] {
        "crate" => (rust_crate_root(from_file, idx), 1),
        "self" => (rust_module_dir(from_file), 1),
        "super" => {
            let mut dir = rust_module_dir(from_file);
            let mut i = 0;
            while i < parts.len() && parts[i] == "super" {
                dir = parent_dir(&dir);
                i += 1;
            }
            (dir, i)
        }
        _ => return None,
    };

    parts = parts[start_idx..].to_vec();
    if parts.is_empty() {
        return None;
    }

    for len in (1..=parts.len()).rev() {
        let rel = parts[..len].join("/");
        let full = if base_dir.is_empty() {
            rel
        } else {
            format!("{base_dir}/{rel}")
        };
        if let Some(hit) = probe_extensions(&full, RUST_EXTS, idx) {
            return Some(hit);
        }
    }

    resolve_basename_fallback(parts.last().copied().unwrap_or(""), from_file, idx)
}

fn rust_crate_root(from_file: &str, idx: &ResolutionIndex) -> String {
    if let Some(pos) = from_file.rfind("/src/") {
        return format!("{}/src", &from_file[..pos]);
    }
    if from_file.starts_with("src/") {
        return "src".to_string();
    }
    if idx.file_paths.contains("src-tauri/src/lib.rs")
        || idx.file_paths.contains("src-tauri/src/main.rs")
    {
        return "src-tauri/src".to_string();
    }
    if idx.file_paths.contains("src/lib.rs") || idx.file_paths.contains("src/main.rs") {
        return "src".to_string();
    }
    String::new()
}

fn rust_module_dir(from_file: &str) -> String {
    let dir = parent_dir(from_file);
    let fname = from_file.rsplit('/').next().unwrap_or(from_file);
    if matches!(fname, "mod.rs" | "lib.rs" | "main.rs") {
        dir
    } else {
        let stem = fname.strip_suffix(".rs").unwrap_or(fname);
        if dir.is_empty() {
            stem.to_string()
        } else {
            format!("{dir}/{stem}")
        }
    }
}

fn resolve_python_import(spec: &str, from_file: &str, idx: &ResolutionIndex) -> Option<String> {
    let dot_count = spec.chars().take_while(|&c| c == '.').count();
    let rest = &spec[dot_count..];
    let rel_path = rest.replace('.', "/");

    if dot_count > 0 {
        let mut dir = parent_dir(from_file);
        for _ in 1..dot_count {
            dir = parent_dir(&dir);
        }
        let candidate = if rel_path.is_empty() {
            dir
        } else if dir.is_empty() {
            rel_path
        } else {
            format!("{dir}/{rel_path}")
        };
        if let Some(hit) = probe_extensions(&candidate, PY_EXTS, idx) {
            return Some(hit);
        }
    } else if !rel_path.is_empty() {
        for prefix in ["", "src/"] {
            let candidate = format!("{prefix}{rel_path}");
            if let Some(hit) = probe_extensions(&candidate, PY_EXTS, idx) {
                return Some(hit);
            }
        }
    }
    resolve_basename_fallback(rest.rsplit('.').next().unwrap_or(spec), from_file, idx)
}

fn resolve_c_include(spec: &str, from_file: &str, idx: &ResolutionIndex) -> Option<String> {
    let base_dir = parent_dir(from_file);
    let rel = normalize_rel_path(&base_dir, spec);
    if idx.file_paths.contains(&rel) {
        return Some(rel);
    }
    if idx.file_paths.contains(spec) {
        return Some(spec.to_string());
    }
    if let Some(hit) = probe_extensions(&rel, C_EXTS, idx) {
        return Some(hit);
    }
    resolve_basename_fallback(spec, from_file, idx)
}

fn resolve_fqn_import(spec: &str, language: &str, idx: &ResolutionIndex) -> Option<String> {
    let ext = if language == "java" { ".java" } else { ".cs" };
    let tail = spec.rsplit('.').next()?;
    let target_basename = format!("{tail}{ext}");
    let candidates = idx.files_by_basename.get(&target_basename)?;

    let as_path = format!("{}{ext}", spec.replace('.', "/"));
    let suffix = format!("/{as_path}");
    for fp in candidates {
        if fp == &as_path || fp.ends_with(&suffix) {
            return Some(fp.clone());
        }
    }
    if candidates.len() == 1 {
        return Some(candidates[0].clone());
    }
    None
}

fn resolve_basename_fallback(
    spec: &str,
    from_file: &str,
    idx: &ResolutionIndex,
) -> Option<String> {
    let tail = spec.rsplit(['/', '\\']).next().unwrap_or(spec);
    if tail.is_empty() || tail == "." || tail == ".." {
        return None;
    }

    if let Some(exact_matches) = idx.files_by_basename.get(tail) {
        let mut hit: Option<&String> = None;
        let mut count = 0usize;
        for fp in exact_matches {
            if fp.as_str() != from_file {
                hit = Some(fp);
                count += 1;
                if count > 1 {
                    break;
                }
            }
        }
        if count == 1 {
            return hit.cloned();
        }
    }

    let stem = tail
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(tail);

    if let Some(stem_matches) = idx.files_by_stem.get(stem) {
        let mut hit: Option<&String> = None;
        let mut count = 0usize;
        for fp in stem_matches {
            if fp.as_str() != from_file {
                hit = Some(fp);
                count += 1;
                if count > 1 {
                    break;
                }
            }
        }
        if count == 1 {
            return hit.cloned();
        }
    }

    None
}

fn probe_extensions(base: &str, exts: &[&str], idx: &ResolutionIndex) -> Option<String> {
    if idx.file_paths.contains(base) {
        return Some(base.to_string());
    }
    for ext in exts {
        let candidate = format!("{base}{ext}");
        if idx.file_paths.contains(&candidate) {
            return Some(candidate);
        }
    }
    if let Some(stem) = base
        .strip_suffix(".js")
        .or_else(|| base.strip_suffix(".jsx"))
        .or_else(|| base.strip_suffix(".mjs"))
    {
        for ext in exts {
            let candidate = format!("{stem}{ext}");
            if idx.file_paths.contains(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn parent_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(pos) => path[..pos].to_string(),
        None => String::new(),
    }
}

fn normalize_rel_path(base_dir: &str, rel: &str) -> String {
    let mut stack: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub fn resolve_symbol_via_import<'a>(
    ref_name: &str,
    from_file: &str,
    idx: &'a ResolutionIndex,
    allowed_kinds: Option<&[NodeKind]>,
) -> Option<&'a GraphNode> {
    let (head, member) = split_receiver_and_member(ref_name);

    if let Some(named_map) = idx.named_imports_by_file.get(from_file) {
        if let Some(imps) = named_map.get(ref_name) {
            for resolved in imps {
                if let Some(node) =
                    match_resolved_import(resolved, ref_name, member, idx, allowed_kinds)
                {
                    return Some(node);
                }
            }
        }
        if head != ref_name {
            if let Some(imps) = named_map.get(head) {
                for resolved in imps {
                    if let Some(node) =
                        match_resolved_import(resolved, ref_name, member, idx, allowed_kinds)
                    {
                        return Some(node);
                    }
                }
            }
        }
    }

    if let Some(wildcards) = idx.wildcard_imports_by_file.get(from_file) {
        for resolved in wildcards {
            if let Some(node) =
                match_resolved_import(resolved, ref_name, member, idx, allowed_kinds)
            {
                return Some(node);
            }
        }
    }

    None
}

fn match_resolved_import<'a>(
    resolved: &'a ResolvedImport,
    ref_name: &str,
    member: Option<&str>,
    idx: &'a ResolutionIndex,
    allowed_kinds: Option<&[NodeKind]>,
) -> Option<&'a GraphNode> {
    let imp = &resolved.import;
    let target_file = resolved.target_file.as_str();

    let wanted_symbol = if imp.is_namespace {
        member.unwrap_or(ref_name)
    } else if imp.is_default {
        member.unwrap_or(&imp.local_name)
    } else {
        member.unwrap_or(&imp.imported_name)
    };

    if let Some(member_name) = member {
        if !imp.is_namespace {
            let owner_name = if imp.is_default {
                &imp.local_name
            } else {
                &imp.imported_name
            };
            if let Some(node) =
                find_member_in_file(idx, target_file, owner_name, member_name, allowed_kinds)
            {
                return Some(node);
            }
        }
    }

    let mut visited_files: HashSet<&'a str> = HashSet::new();
    find_exported_in_file(
        idx,
        target_file,
        wanted_symbol,
        imp.is_default && member.is_none(),
        allowed_kinds,
        &mut visited_files,
        0,
    )
}

fn split_receiver_and_member(name: &str) -> (&str, Option<&str>) {
    if let Some((head, tail)) = name.split_once("::") {
        return (head, Some(tail));
    }
    if let Some((head, tail)) = name.split_once('.') {
        return (head, Some(tail));
    }
    (name, None)
}

fn find_member_in_file<'a>(
    idx: &'a ResolutionIndex,
    file_path: &str,
    owner_name: &str,
    member_name: &str,
    allowed_kinds: Option<&[NodeKind]>,
) -> Option<&'a GraphNode> {
    let by_qname = idx.nodes_by_file_and_qname.get(file_path)?;
    let dot_qname = format!("{owner_name}.{member_name}");
    if let Some(indices) = by_qname.get(&dot_qname) {
        if let Some(hit) = indices
            .iter()
            .map(|&i| &idx.nodes[i])
            .find(|n| n.kind != NodeKind::File && allowed_kinds.is_none_or(|k| k.contains(&n.kind)))
        {
            return Some(hit);
        }
    }
    let colon_qname = format!("{owner_name}::{member_name}");
    if let Some(indices) = by_qname.get(&colon_qname) {
        if let Some(hit) = indices
            .iter()
            .map(|&i| &idx.nodes[i])
            .find(|n| n.kind != NodeKind::File && allowed_kinds.is_none_or(|k| k.contains(&n.kind)))
        {
            return Some(hit);
        }
    }
    None
}

fn find_exported_in_file<'a>(
    idx: &'a ResolutionIndex,
    file_path: &'a str,
    symbol: &str,
    prefer_default: bool,
    allowed_kinds: Option<&[NodeKind]>,
    visited_files: &mut HashSet<&'a str>,
    depth: usize,
) -> Option<&'a GraphNode> {
    if depth > 2
        || visited_files.len() >= MAX_IMPORT_VISITED_FILES
        || !visited_files.insert(file_path)
    {
        return None;
    }

    if let Some(by_name) = idx.nodes_by_file_and_name.get(file_path) {
        if let Some(indices) = by_name.get(symbol) {
            if let Some(hit) = indices.iter().map(|&i| &idx.nodes[i]).find(|n| {
                n.kind != NodeKind::File
                    && n.is_exported
                    && allowed_kinds.is_none_or(|k| k.contains(&n.kind))
            }) {
                return Some(hit);
            }
            if let Some(hit) = indices.iter().map(|&i| &idx.nodes[i]).find(|n| {
                n.kind != NodeKind::File && allowed_kinds.is_none_or(|k| k.contains(&n.kind))
            }) {
                return Some(hit);
            }
        }
    }

    if prefer_default {
        if let Some(indices) = idx.nodes_by_file.get(file_path) {
            if let Some(hit) = indices.iter().map(|&i| &idx.nodes[i]).find(|n| {
                n.is_exported
                    && matches!(
                        n.kind,
                        NodeKind::Component | NodeKind::Function | NodeKind::Class | NodeKind::Struct
                    )
                    && allowed_kinds.is_none_or(|k| k.contains(&n.kind))
            }) {
                return Some(hit);
            }
        }
    }

    if depth < 2 {
        if let Some(named) = idx.reexports_by_file.get(file_path) {
            if let Some(reexports) = named.get(symbol) {
                for resolved in reexports {
                    let next_sym = if resolved.import.imported_name == "*" {
                        symbol
                    } else {
                        &resolved.import.imported_name
                    };
                    if let Some(hit) = find_exported_in_file(
                        idx,
                        &resolved.target_file,
                        next_sym,
                        false,
                        allowed_kinds,
                        visited_files,
                        depth + 1,
                    ) {
                        return Some(hit);
                    }
                }
            }
        }

        if let Some(wildcards) = idx.wildcard_imports_by_file.get(file_path) {
            for resolved in wildcards {
                if visited_files.len() >= MAX_IMPORT_VISITED_FILES {
                    break;
                }
                if let Some(hit) = find_exported_in_file(
                    idx,
                    &resolved.target_file,
                    symbol,
                    false,
                    allowed_kinds,
                    visited_files,
                    depth + 1,
                ) {
                    return Some(hit);
                }
            }
        }
    }

    None
}
