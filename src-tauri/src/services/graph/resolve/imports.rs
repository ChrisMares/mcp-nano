use std::collections::HashSet;

use super::{ResolutionIndex, ResolvedImport};
use crate::services::graph::types::{GraphNode, NodeKind};

const TS_EXTS: &[&str] = &[
    ".ts",
    ".tsx",
    ".mts",
    ".cts",
    ".d.ts",
    ".js",
    ".jsx",
    ".mjs",
    ".cjs",
    "/index.ts",
    "/index.tsx",
    "/index.js",
    "/index.jsx",
];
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
    let resolved = match language {
        "typescript" | "tsx" | "javascript" | "jsx" => {
            resolve_js_ts_import(spec, from_file, idx)
        }
        "rust" => resolve_rust_import(spec, from_file, idx),
        "python" => resolve_python_import(spec, from_file, idx),
        "c" | "cpp" => resolve_c_include(spec, from_file, idx),
        "java" | "csharp" => resolve_fqn_import(spec, language, idx),
        _ => resolve_basename_fallback(spec, from_file, language, idx),
    };
    if resolved.is_some() {
        return resolved;
    }
    if idx.file_paths.contains(spec) && spec != from_file {
        return Some(spec.to_string());
    }
    None
}

fn resolve_js_ts_import(
    spec: &str,
    from_file: &str,
    idx: &ResolutionIndex,
) -> Option<String> {
    let exts = TS_EXTS;

    if spec.starts_with('.') {
        let base_dir = parent_dir(from_file);
        let normalized = normalize_rel_path(&base_dir, spec)?;
        if let Some(hit) = probe_extensions(&normalized, exts, idx) {
            return Some(hit);
        }
        return None;
    }

    let roots = js_project_roots(from_file);

    if let Some(stripped) = spec
        .strip_prefix("@/")
        .or_else(|| spec.strip_prefix("~/"))
        .or_else(|| spec.strip_prefix("#/"))
    {
        for root in &roots {
            for sub in ["src/", ""] {
                let candidate = join_root_path(root, &format!("{sub}{stripped}"));
                if let Some(hit) = probe_extensions(&candidate, exts, idx) {
                    return Some(hit);
                }
            }
        }
    }

    if spec.starts_with("src/") {
        for root in &roots {
            let candidate = join_root_path(root, spec);
            if let Some(hit) = probe_extensions(&candidate, exts, idx) {
                return Some(hit);
            }
        }
    }

    if spec.contains('/') && !spec.starts_with('@') {
        for root in &roots {
            for sub in ["src/", ""] {
                let candidate = join_root_path(root, &format!("{sub}{spec}"));
                if let Some(hit) = probe_extensions(&candidate, exts, idx) {
                    return Some(hit);
                }
            }
        }
    }

    None
}

fn js_project_roots(from_file: &str) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    let mut search = from_file;
    while let Some(pos) = search.rfind("/src/") {
        let root = &search[..pos];
        if !root.is_empty() && !roots.iter().any(|r| r == root) {
            roots.push(root.to_string());
        }
        search = root;
    }
    roots.push(String::new());
    roots
}

fn join_root_path(root: &str, rel: &str) -> String {
    if root.is_empty() {
        rel.to_string()
    } else {
        format!("{root}/{rel}")
    }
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

    resolve_basename_fallback(parts.last().copied().unwrap_or(""), from_file, "rust", idx)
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
    if dot_count == 0 && !rest.contains('.') {
        return resolve_basename_fallback(rest, from_file, "python", idx);
    }
    None
}

fn resolve_c_include(spec: &str, from_file: &str, idx: &ResolutionIndex) -> Option<String> {
    let base_dir = parent_dir(from_file);
    if let Some(rel) = normalize_rel_path(&base_dir, spec) {
        if idx.file_paths.contains(&rel) && rel != from_file {
            return Some(rel);
        }
        if let Some(hit) = probe_extensions(&rel, C_EXTS, idx) {
            if hit != from_file {
                return Some(hit);
            }
        }
    }
    if idx.file_paths.contains(spec) && spec != from_file {
        return Some(spec.to_string());
    }
    // Avoid matching system headers like <vector> or <sys/types.h> to unrelated local files.
    let tail = spec.rsplit(['/', '\\']).next().unwrap_or(spec);
    if !tail.contains('.') {
        return None;
    }
    if spec.contains('/') || spec.contains('\\') {
        let suffix = format!("/{spec}");
        let mut hit: Option<&String> = None;
        let mut count = 0usize;
        for fp in &idx.file_paths {
            if fp != from_file && fp.ends_with(&suffix) {
                hit = Some(fp);
                count += 1;
                if count > 1 {
                    break;
                }
            }
        }
        return if count == 1 { hit.cloned() } else { None };
    }
    resolve_basename_fallback(spec, from_file, "cpp", idx)
}

fn resolve_fqn_import(spec: &str, language: &str, idx: &ResolutionIndex) -> Option<String> {
    let ext = if language == "java" { ".java" } else { ".cs" };
    let clean = spec.trim().trim_end_matches(".*").trim();
    if clean.is_empty() {
        return None;
    }
    let parts: Vec<&str> = clean.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }

    // Try progressively shorter prefixes so `com.foo.Outer.Inner` or
    // `com.foo.Bar.staticMethod` resolves to `com/foo/Outer.java` / `com/foo/Bar.java`.
    for len in (1..=parts.len()).rev() {
        let prefix = &parts[..len];
        let tail = prefix[len - 1];
        let target_basename = format!("{tail}{ext}");
        let Some(candidates) = idx.files_by_basename.get(&target_basename) else {
            continue;
        };
        let as_path = format!("{}{ext}", prefix.join("/"));
        let suffix = format!("/{as_path}");
        for fp in candidates {
            if fp == &as_path || fp.ends_with(&suffix) {
                return Some(fp.clone());
            }
        }
        if parts.len() == 1 && candidates.len() == 1 {
            return Some(candidates[0].clone());
        }
        // If package segments exist and there is a unique candidate whose parent
        // directory matches the last package segment, allow it.
        if len >= 2 && candidates.len() == 1 {
            let pkg_seg = prefix[len - 2].to_lowercase();
            let fp_lower = candidates[0].to_lowercase();
            let dir = parent_dir(&fp_lower);
            if dir.split('/').any(|segment| segment == pkg_seg) {
                return Some(candidates[0].clone());
            }
        }
    }
    None
}

pub fn resolve_namespace_files(
    specifier: &str,
    language: &str,
    idx: &ResolutionIndex,
) -> Vec<String> {
    let ext = match language {
        "csharp" => ".cs",
        "java" => ".java",
        _ => return Vec::new(),
    };
    let clean = specifier.trim().trim_end_matches(".*").trim();
    if clean.is_empty() {
        return Vec::new();
    }
    let norm = clean
        .split(['.', '/'])
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(".");
    if norm.is_empty() {
        return Vec::new();
    }
    let key = format!("{ext}:{norm}");
    idx.namespace_files.get(&key).cloned().unwrap_or_default()
}

fn path_matches_language(file_path: &str, language: &str) -> bool {
    let lower = file_path.to_ascii_lowercase();
    match language {
        "typescript" | "tsx" | "javascript" | "jsx" => {
            TS_EXTS.iter().any(|e| lower.ends_with(e))
        }
        "rust" => lower.ends_with(".rs"),
        "python" => lower.ends_with(".py"),
        "c" | "cpp" => {
            C_EXTS.iter().any(|e| lower.ends_with(e))
                || lower.ends_with(".hh")
                || lower.ends_with(".inl")
        }
        "java" => lower.ends_with(".java"),
        "csharp" => lower.ends_with(".cs"),
        _ => true,
    }
}

fn resolve_basename_fallback(
    spec: &str,
    from_file: &str,
    language: &str,
    idx: &ResolutionIndex,
) -> Option<String> {
    if spec.contains('/') || spec.contains('\\') {
        return None;
    }
    let tail = spec;
    if tail.is_empty() || tail == "." || tail == ".." {
        return None;
    }

    if let Some(exact_matches) = idx.files_by_basename.get(tail) {
        let mut hit: Option<&String> = None;
        let mut count = 0usize;
        for fp in exact_matches {
            if fp.as_str() != from_file && path_matches_language(fp, language) {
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

    if tail.contains('.') {
        return None;
    }

    if let Some(stem_matches) = idx.files_by_stem.get(tail) {
        let mut hit: Option<&String> = None;
        let mut count = 0usize;
        for fp in stem_matches {
            if fp.as_str() != from_file && path_matches_language(fp, language) {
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
        .or_else(|| base.strip_suffix(".cjs"))
        .or_else(|| base.strip_suffix(".mts"))
        .or_else(|| base.strip_suffix(".cts"))
    {
        for ext in exts {
            let candidate = format!("{stem}{ext}");
            if idx.file_paths.contains(&candidate) {
                return Some(candidate);
            }
        }
    }
    let base_lower = base.to_lowercase();
    if let Some(hit) = idx.file_paths_lower.get(&base_lower) {
        return Some(hit.clone());
    }
    for ext in exts {
        let candidate_lower = format!("{base_lower}{ext}");
        if let Some(hit) = idx.file_paths_lower.get(&candidate_lower) {
            return Some(hit.clone());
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

fn normalize_rel_path(base_dir: &str, rel: &str) -> Option<String> {
    let mut stack: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    Some(stack.join("/"))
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
            let owner_symbol = if imp.is_default {
                &imp.local_name
            } else {
                &imp.imported_name
            };
            let mut owner_search = ExportSearch::new();
            if let Some(owner_node) = find_exported_in_file(
                idx,
                target_file,
                owner_symbol,
                imp.is_default,
                None,
                &mut owner_search,
                0,
            ) {
                if let Some(node) = find_member_in_file(
                    idx,
                    &owner_node.file_path,
                    &owner_node.qualified_name,
                    member_name,
                    allowed_kinds,
                )
                .or_else(|| {
                    find_member_in_file(
                        idx,
                        &owner_node.file_path,
                        &owner_node.name,
                        member_name,
                        allowed_kinds,
                    )
                }) {
                    return Some(node);
                }
            }
            if let Some(node) =
                find_member_in_file(idx, target_file, owner_symbol, member_name, allowed_kinds)
            {
                return Some(node);
            }
        }
    }

    let mut search = ExportSearch::new();
    find_exported_in_file(
        idx,
        target_file,
        wanted_symbol,
        imp.is_default && member.is_none(),
        allowed_kinds,
        &mut search,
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

struct ExportSearch<'a> {
    visited: HashSet<&'a str>,
    budget: usize,
}

impl<'a> ExportSearch<'a> {
    fn new() -> Self {
        Self {
            visited: HashSet::new(),
            budget: MAX_IMPORT_VISITED_FILES,
        }
    }
}

fn find_exported_in_file<'a>(
    idx: &'a ResolutionIndex,
    file_path: &'a str,
    symbol: &str,
    prefer_default: bool,
    allowed_kinds: Option<&[NodeKind]>,
    search: &mut ExportSearch<'a>,
    depth: usize,
) -> Option<&'a GraphNode> {
    if depth > 4 || search.budget == 0 || !search.visited.insert(file_path) {
        return None;
    }
    search.budget -= 1;

    let result = find_exported_in_file_inner(
        idx,
        file_path,
        symbol,
        prefer_default,
        allowed_kinds,
        search,
        depth,
    );
    search.visited.remove(file_path);
    result
}

fn find_exported_in_file_inner<'a>(
    idx: &'a ResolutionIndex,
    file_path: &'a str,
    symbol: &str,
    prefer_default: bool,
    allowed_kinds: Option<&[NodeKind]>,
    search: &mut ExportSearch<'a>,
    depth: usize,
) -> Option<&'a GraphNode> {
    if prefer_default {
        if let Some(indices) = idx.nodes_by_file.get(file_path) {
            let eligible = |n: &&GraphNode| {
                matches!(
                    n.kind,
                    NodeKind::Component | NodeKind::Function | NodeKind::Class | NodeKind::Struct
                ) && allowed_kinds.is_none_or(|k| k.contains(&n.kind))
            };
            if let Some(hit) = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.is_default_export && eligible(n))
            {
                return Some(hit);
            }
            let file_stem = file_path
                .rsplit('/')
                .next()
                .unwrap_or(file_path)
                .split('.')
                .next()
                .unwrap_or("");
            if let Some(hit) = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.is_exported && eligible(n) && n.name.eq_ignore_ascii_case(file_stem))
            {
                return Some(hit);
            }
            if let Some(hit) = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.is_exported && n.kind == NodeKind::Component && eligible(n))
            {
                return Some(hit);
            }
            if let Some(hit) = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| n.is_exported && eligible(n))
            {
                return Some(hit);
            }
            if let Some(hit) = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .find(|n| eligible(n) && n.name.eq_ignore_ascii_case(file_stem))
            {
                return Some(hit);
            }
            let components: Vec<&GraphNode> = indices
                .iter()
                .map(|&i| &idx.nodes[i])
                .filter(|n| n.kind == NodeKind::Component && eligible(n))
                .collect();
            if components.len() == 1 {
                return Some(components[0]);
            }
        }
    }

    if !prefer_default {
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
                    n.kind != NodeKind::File
                        && n.kind != NodeKind::Method
                        && allowed_kinds.is_none_or(|k| k.contains(&n.kind))
                }) {
                    return Some(hit);
                }
            }
        }
    }

    if depth < 4 {
        if let Some(named) = idx.reexports_by_file.get(file_path) {
            let lookup_key = if prefer_default { "default" } else { symbol };
            if let Some(reexports) = named.get(lookup_key).or_else(|| {
                if prefer_default {
                    named.get(symbol)
                } else {
                    None
                }
            }) {
                for resolved in reexports {
                    if search.budget == 0 {
                        break;
                    }
                    let is_default_reexport = resolved.import.is_default
                        || resolved.import.imported_name == "default";
                    let next_sym = if resolved.import.imported_name == "*" || is_default_reexport {
                        symbol
                    } else {
                        &resolved.import.imported_name
                    };
                    if let Some(hit) = find_exported_in_file(
                        idx,
                        &resolved.target_file,
                        next_sym,
                        is_default_reexport,
                        allowed_kinds,
                        search,
                        depth + 1,
                    ) {
                        return Some(hit);
                    }
                }
            }
        }

        if let Some(wildcards) = idx.wildcard_imports_by_file.get(file_path) {
            for resolved in wildcards {
                if search.budget == 0 {
                    break;
                }
                if let Some(hit) = find_exported_in_file(
                    idx,
                    &resolved.target_file,
                    symbol,
                    false,
                    allowed_kinds,
                    search,
                    depth + 1,
                ) {
                    return Some(hit);
                }
            }
        }
    }

    None
}
