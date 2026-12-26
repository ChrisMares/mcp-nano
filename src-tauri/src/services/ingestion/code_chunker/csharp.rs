//! C# chunker. Direct port of `chunk_code_csharp.py`.

use std::collections::HashSet;

use tree_sitter::Node;

use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, collect_dependencies,
    compact_signature, field_text, find_child_of_kind, is_small_class_verbatim,
    is_trivial_member_text, new_chunk, node_text, prepend_namespace_line, signature_before_body,
    truncate_outline_text, MAX_INLINE_CTOR_CHARS,
};
use crate::services::ingestion::types::{CSharpFields, CodeChunk, CodeChunkKind, Parameter};

const NAMED_DECLARATION_TYPES: &[&str] = &[
    "method_declaration",
    "constructor_declaration",
    "destructor_declaration",
    "operator_declaration",
    "conversion_operator_declaration",
    "indexer_declaration",
    "event_declaration",
    "event_field_declaration",
    "interface_declaration",
    "class_declaration",
    "struct_declaration",
    "record_declaration",
    "enum_declaration",
    "delegate_declaration",
];

const TYPE_CONTAINER_TYPES: &[&str] = &[
    "class_declaration",
    "struct_declaration",
    "record_declaration",
];

const NESTED_TYPE_TYPES: &[&str] = &[
    "class_declaration",
    "struct_declaration",
    "record_declaration",
    "enum_declaration",
    "interface_declaration",
    "delegate_declaration",
];

pub fn extract_dependencies<'a>(root: Node<'a>, source: &[u8]) -> Vec<String> {
    collect_dependencies(root, |node, deps| {
        if node.kind() == "using_directive" {
            if let Some(dep) = normalize_csharp_using(&node_text(&node, source)) {
                deps.push(dep);
            }
        }
    })
}

fn normalize_csharp_using(using_text: &str) -> Option<String> {
    let mut t = using_text.trim().to_string();
    if let Some(stripped) = t.strip_prefix("global") {
        let rest = stripped.trim_start();
        if rest.starts_with("using") {
            t = rest.to_string();
        }
    }
    if !t.starts_with("using") {
        return None;
    }
    t = t["using".len()..].trim().to_string();
    loop {
        if let Some(stripped) = t.strip_prefix("unsafe") {
            if stripped.is_empty() || stripped.starts_with(char::is_whitespace) {
                t = stripped.trim().to_string();
                continue;
            }
        }
        if let Some(stripped) = t.strip_prefix("static") {
            if stripped.is_empty() || stripped.starts_with(char::is_whitespace) {
                t = stripped.trim().to_string();
                continue;
            }
        }
        break;
    }
    if let Some(stripped) = t.strip_suffix(';') {
        t = stripped.trim().to_string();
    }
    if let Some(idx) = t.find('=') {
        t = t[idx + 1..].trim().to_string();
    }
    if let Some(stripped) = t.strip_prefix("global::") {
        t = stripped.to_string();
    }
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

pub fn extract_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
) -> Vec<CodeChunk> {
    chunks_with_remainder(source, file_path, deps, |chunks, spans| {
        let mut inlined_ids = HashSet::new();
        extract_impl(&node, source, file_path, deps, chunks, spans, &mut inlined_ids);
    })
}

fn enclosing_namespace<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    let mut parts = Vec::new();
    let mut current = Some(*node);
    while let Some(cur) = current {
        if let Some(parent) = cur.parent() {
            if matches!(
                parent.kind(),
                "namespace_declaration" | "file_scoped_namespace_declaration"
            ) {
                if let Some(name) = field_text(&parent, "name", source) {
                    let trimmed = name.trim().to_string();
                    if !trimmed.is_empty() {
                        parts.push(trimmed);
                    }
                }
            } else if parent.kind() == "compilation_unit" {
                let mut sib = cur.prev_named_sibling();
                while let Some(s) = sib {
                    if s.kind() == "file_scoped_namespace_declaration" {
                        if let Some(name) = field_text(&s, "name", source) {
                            let trimmed = name.trim().to_string();
                            if !trimmed.is_empty() {
                                parts.push(trimmed);
                                break;
                            }
                        }
                    }
                    sib = s.prev_named_sibling();
                }
            }
            current = Some(parent);
        } else {
            break;
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    Some(parts.join("."))
}

fn namespace_prefix_line(namespace: Option<&str>) -> Option<String> {
    namespace
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|ns| format!("namespace {ns};"))
}

fn extract_impl<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    chunks: &mut Vec<CodeChunk>,
    spans: &mut Vec<(usize, usize)>,
    inlined_ids: &mut HashSet<usize>,
) {
    let kind = node.kind();
    if inlined_ids.contains(&node.id()) {
        spans.push((node.start_byte(), node.end_byte()));
        return;
    }

    if kind == "interface_declaration" {
        if let Some(mut chunk) = declaration_chunk(node, source, file_path, deps, inlined_ids) {
            chunk.keep_whole = true;
            chunks.push(chunk);
            spans.push((node.start_byte(), node.end_byte()));
        }
        return;
    }

    if TYPE_CONTAINER_TYPES.contains(&kind) {
        let full_text = node_text(node, source);
        let small = is_small_class_verbatim(&full_text);
        if let Some(chunk) = declaration_chunk(node, source, file_path, deps, inlined_ids) {
            chunks.push(chunk);
            spans.push((node.start_byte(), node.end_byte()));
        }
        if small {
            return;
        }
    } else if NAMED_DECLARATION_TYPES.contains(&kind) {
        if let Some(chunk) = declaration_chunk(node, source, file_path, deps, inlined_ids) {
            chunks.push(chunk);
            spans.push((node.start_byte(), node.end_byte()));
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_impl(&child, source, file_path, deps, chunks, spans, inlined_ids);
    }
}

fn enclosing_csharp_type<'a>(node: &Node<'a>, source: &[u8]) -> (Option<String>, Option<String>) {
    let mut current = node.parent();
    while let Some(parent) = current {
        if matches!(
            parent.kind(),
            "class_declaration" | "struct_declaration" | "record_declaration"
        ) {
            return (field_text(&parent, "name", source), None);
        }
        if parent.kind() == "interface_declaration" {
            return (None, field_text(&parent, "name", source));
        }
        current = parent.parent();
    }
    (None, None)
}

/// Chunk for one named declaration. Methods inside interfaces return `None`
/// (parity with Python).
fn declaration_chunk<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    inlined_ids: &mut HashSet<usize>,
) -> Option<CodeChunk> {
    let mut fields = CSharpFields::default();
    let namespace = enclosing_namespace(node, source);
    let ns_line = namespace_prefix_line(namespace.as_deref());
    fields.namespace = namespace;
    let mut chunk_code = node_text(node, source);
    let name = field_text(node, "name", source);
    let mut is_top_level_type = false;

    match node.kind() {
        "method_declaration" => {
            fields.function_name = name;
            fields.return_type =
                field_text(node, "returns", source).or_else(|| field_text(node, "type", source));
            fields.parameters = parameter_list(node.child_by_field_name("parameters"), source);
            let (cls, iface) = enclosing_csharp_type(node, source);
            fields.class_name = cls;
            fields.interface_name = iface;
        }
        "constructor_declaration" | "destructor_declaration" => {
            fields.function_name = name.map(|n| {
                if node.kind() == "destructor_declaration" && !n.starts_with('~') {
                    format!("~{n}")
                } else {
                    n
                }
            });
            fields.parameters = parameter_list(node.child_by_field_name("parameters"), source);
            let (cls, iface) = enclosing_csharp_type(node, source);
            fields.class_name = cls;
            fields.interface_name = iface;
        }
        "operator_declaration" | "conversion_operator_declaration" => {
            let op_name = field_text(node, "operator", source)
                .map(|op| format!("operator {op}"))
                .or_else(|| {
                    field_text(node, "type", source).map(|t| format!("operator {t}"))
                })
                .or(name);
            fields.function_name = op_name;
            fields.return_type = field_text(node, "type", source);
            fields.parameters = parameter_list(node.child_by_field_name("parameters"), source);
            let (cls, iface) = enclosing_csharp_type(node, source);
            fields.class_name = cls;
            fields.interface_name = iface;
        }
        "indexer_declaration" => {
            fields.function_name = Some("this[]".to_string());
            fields.return_type = field_text(node, "type", source);
            fields.parameters = parameter_list(node.child_by_field_name("parameters"), source);
            let (cls, iface) = enclosing_csharp_type(node, source);
            fields.class_name = cls;
            fields.interface_name = iface;
        }
        "event_declaration" | "event_field_declaration" => {
            fields.function_name = name.or_else(|| {
                find_child_of_kind(node, "variable_declaration")
                    .and_then(|vd| find_child_of_kind(&vd, "variable_declarator"))
                    .and_then(|v| field_text(&v, "name", source).or_else(|| {
                        find_child_of_kind(&v, "identifier").map(|id| node_text(&id, source))
                    }))
            });
            fields.return_type = field_text(node, "type", source).or_else(|| {
                find_child_of_kind(node, "variable_declaration")
                    .and_then(|vd| field_text(&vd, "type", source))
            });
            let (cls, iface) = enclosing_csharp_type(node, source);
            fields.class_name = cls;
            fields.interface_name = iface;
        }
        "interface_declaration" => {
            fields.interface_name = name;
            is_top_level_type = true;
        }
        "class_declaration" => {
            fields.class_name = name;
            is_top_level_type = true;
            if let Some(pl) = node
                .child_by_field_name("parameters")
                .or_else(|| find_child_of_kind(node, "parameter_list"))
            {
                fields.parameters = parameter_list(Some(pl), source);
            }
            let body = find_child_of_kind(node, "declaration_list");
            let declarations = property_declarations(body.as_ref().unwrap_or(node));
            fields.properties = typed_properties(&declarations, source);
            if !is_small_class_verbatim(&chunk_code) {
                chunk_code = csharp_type_outline(node, body.as_ref(), source, inlined_ids);
            }
        }
        "struct_declaration" => {
            fields.class_name = name;
            is_top_level_type = true;
            if let Some(pl) = node
                .child_by_field_name("parameters")
                .or_else(|| find_child_of_kind(node, "parameter_list"))
            {
                fields.parameters = parameter_list(Some(pl), source);
            }
            let body = find_child_of_kind(node, "declaration_list");
            if let Some(ref b) = body {
                let declarations = property_declarations(b);
                fields.properties = typed_properties(&declarations, source);
                if !is_small_class_verbatim(&chunk_code) && has_csharp_methods(b) {
                    chunk_code = csharp_type_outline(node, Some(b), source, inlined_ids);
                }
            }
        }
        "record_declaration" => {
            fields.class_name = name;
            is_top_level_type = true;
            if let Some(pl) = node
                .child_by_field_name("parameters")
                .or_else(|| find_child_of_kind(node, "parameter_list"))
            {
                let params = parameter_list(Some(pl), source);
                fields.parameters = params.clone();
                fields.properties = params;
            }
            if let Some(body) = find_child_of_kind(node, "declaration_list") {
                let body_props = typed_properties(&property_declarations(&body), source);
                for bp in body_props {
                    if !fields.properties.iter().any(|p| p.name == bp.name) {
                        fields.properties.push(bp);
                    }
                }
                if !is_small_class_verbatim(&chunk_code) && has_csharp_methods(&body) {
                    chunk_code = csharp_type_outline(node, Some(&body), source, inlined_ids);
                }
            }
        }
        "delegate_declaration" => {
            fields.class_name = name;
            is_top_level_type = true;
            fields.return_type =
                field_text(node, "returns", source).or_else(|| field_text(node, "type", source));
            fields.parameters = parameter_list(node.child_by_field_name("parameters"), source);
        }
        _ => {
            fields.class_name = name;
            is_top_level_type = true;
        }
    }

    if fields.interface_name.is_some() && fields.function_name.is_some() {
        return None;
    }
    if is_top_level_type {
        chunk_code = prepend_namespace_line(chunk_code, ns_line.as_deref());
    }
    let identifier = fields
        .class_name
        .clone()
        .or_else(|| fields.interface_name.clone())
        .or_else(|| fields.function_name.clone())
        .unwrap_or_else(|| "Unknown".to_string());
    Some(new_chunk(
        file_path,
        &identifier,
        chunk_code,
        node.kind(),
        deps,
        CodeChunkKind::CSharp(fields),
    ))
}

/// `parameter` children of a parameter list that have both a name and a type.
fn parameter_list<'a>(list: Option<Node<'a>>, source: &[u8]) -> Vec<Parameter> {
    let mut parameters = Vec::new();
    let Some(list) = list else {
        return parameters;
    };
    let mut cursor = list.walk();
    for pn in list.children(&mut cursor) {
        if pn.kind() == "parameter" {
            if let (Some(n), Some(t)) = (
                field_text(&pn, "name", source),
                field_text(&pn, "type", source),
            ) {
                parameters.push(Parameter::new(n, t));
            }
        }
    }
    parameters
}

fn has_csharp_methods<'a>(body: &Node<'a>) -> bool {
    let mut cursor = body.walk();
    let found = body.named_children(&mut cursor).any(|c| {
        matches!(
            c.kind(),
            "method_declaration"
                | "constructor_declaration"
                | "destructor_declaration"
                | "operator_declaration"
                | "indexer_declaration"
        )
    });
    found
}

fn csharp_type_outline<'a>(
    node: &Node<'a>,
    body: Option<&Node<'a>>,
    source: &[u8],
    inlined_ids: &mut HashSet<usize>,
) -> String {
    let header = match body {
        Some(b) if b.start_byte() > node.start_byte() => {
            compact_signature(&byte_slice_text(source, node.start_byte(), b.start_byte()))
        }
        _ => {
            let full = node_text(node, source);
            match full.find('{') {
                Some(i) => compact_signature(&full[..i]),
                None => compact_signature(&full),
            }
        }
    };

    let Some(body) = body else {
        return header;
    };

    let mut always_lines: Vec<String> = Vec::new();
    let mut member_lines: Vec<String> = Vec::new();
    let mut budget_used = header.chars().count() + 4;

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "field_declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    budget_used += text.chars().count() + 5;
                    always_lines.push(text);
                }
            }
            "event_field_declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    let cost = text.chars().count() + 5;
                    if budget_used + cost <= super::helpers::MAX_CLASS_OUTLINE_CHARS {
                        budget_used += cost;
                        inlined_ids.insert(child.id());
                    }
                    always_lines.push(text);
                }
            }
            "property_declaration" | "event_declaration" => {
                let text = node_text(&child, source);
                if !text.trim().is_empty() {
                    let compacted = truncate_outline_text(&compact_signature(&text), 240);
                    let cost = compacted.chars().count() + 5;
                    if child.kind() == "event_declaration"
                        && is_trivial_member_text(&text)
                        && budget_used + cost <= super::helpers::MAX_CLASS_OUTLINE_CHARS
                    {
                        inlined_ids.insert(child.id());
                    }
                    budget_used += cost;
                    always_lines.push(compacted);
                }
            }
            "constructor_declaration" => {
                let text = node_text(&child, source);
                let cost = text.chars().count() + 5;
                if text.chars().count() <= MAX_INLINE_CTOR_CHARS
                    && (always_lines.is_empty()
                        || budget_used + cost <= super::helpers::MAX_CLASS_OUTLINE_CHARS)
                {
                    budget_used += cost;
                    always_lines.push(text);
                    inlined_ids.insert(child.id());
                } else {
                    let body_node = child
                        .child_by_field_name("body")
                        .or_else(|| find_child_of_kind(&child, "arrow_expression_clause"));
                    let sig = signature_before_body(&child, body_node, source);
                    if !sig.is_empty() {
                        let line = if sig.ends_with(';') {
                            sig
                        } else {
                            format!("{sig};")
                        };
                        member_lines.push(line);
                    }
                }
            }
            "destructor_declaration"
            | "method_declaration"
            | "operator_declaration"
            | "conversion_operator_declaration"
            | "indexer_declaration" => {
                let text = node_text(&child, source);
                let cost = text.chars().count() + 5;
                if is_trivial_member_text(&text)
                    && budget_used + cost <= super::helpers::MAX_CLASS_OUTLINE_CHARS
                {
                    budget_used += cost;
                    always_lines.push(text);
                    inlined_ids.insert(child.id());
                } else {
                    let body_node = child
                        .child_by_field_name("body")
                        .or_else(|| find_child_of_kind(&child, "arrow_expression_clause"));
                    let sig = signature_before_body(&child, body_node, source);
                    if !sig.is_empty() {
                        let line = if sig.ends_with(';') {
                            sig
                        } else {
                            format!("{sig};")
                        };
                        member_lines.push(line);
                    }
                }
            }
            kind if NESTED_TYPE_TYPES.contains(&kind) => {
                let body_node = find_child_of_kind(&child, "declaration_list");
                let sig = signature_before_body(&child, body_node, source);
                if !sig.is_empty() {
                    let line = if kind == "delegate_declaration" || sig.ends_with(';') {
                        sig
                    } else {
                        format!("{sig} {{ ... }}")
                    };
                    member_lines.push(line);
                }
            }
            _ => {}
        }
    }

    assemble_class_outline(&header, &always_lines, &member_lines, Some(" {"), Some("}"), "//")
}

fn property_declarations<'a>(parent: &Node<'a>) -> Vec<Node<'a>> {
    let mut declarations = Vec::new();
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if child.kind() == "property_declaration" {
            declarations.push(child);
        }
    }
    declarations
}

/// Properties of `declarations` that have both a name and a type.
fn typed_properties<'a>(declarations: &[Node<'a>], source: &[u8]) -> Vec<Parameter> {
    let mut properties = Vec::new();
    for declaration in declarations {
        if let (Some(n), Some(t)) = (
            field_text(declaration, "name", source),
            field_text(declaration, "type", source),
        ) {
            properties.push(Parameter::new(n, t));
        }
    }
    properties
}
