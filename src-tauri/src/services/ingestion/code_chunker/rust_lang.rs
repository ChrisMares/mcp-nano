//! Rust chunker. Direct port of `chunk_code_rust.py`.
//!
//! Recursively walks the AST, emits one chunk per `function_item`,
//! `struct_item`, `enum_item`, and `trait_item`. Enclosing `impl` types
//! and `mod` names become `class_name` and `namespace` respectively.

use std::collections::HashSet;

use tree_sitter::Node;

use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, collect_dependencies,
    compact_signature, field_text, find_child_of_kind, is_small_class_verbatim,
    is_trivial_member_text, member_chunk, nearest_ancestor_name, node_text, normalize_type_text,
    signature_before_body, MAX_CLASS_OUTLINE_CHARS, MAX_INLINE_CTOR_CHARS,
};
use crate::services::ingestion::types::{CodeChunk, CodeChunkKind, Parameter, RustFields};

const FUNCTION_NODE_TYPES: &[&str] = &["function_item"];
const TYPE_NODE_TYPES: &[&str] = &["struct_item", "enum_item", "trait_item", "type_item"];

pub fn extract_dependencies<'a>(root: Node<'a>, source: &[u8]) -> Vec<String> {
    collect_dependencies(root, |node, deps| {
        if matches!(node.kind(), "use_declaration" | "extern_crate_declaration") {
            let dep = normalize_rust_dependency(&node_text(&node, source));
            if !dep.is_empty() {
                deps.push(dep);
            }
        }
    })
}

fn normalize_rust_dependency(text: &str) -> String {
    let mut t = text.trim().to_string();
    if let Some(stripped) = t.strip_prefix("pub ") {
        t = stripped.trim().to_string();
    }
    if let Some(stripped) = t.strip_prefix("use ") {
        t = stripped.trim().to_string();
    }
    if let Some(stripped) = t.strip_prefix("extern crate ") {
        t = stripped.trim().to_string();
    }
    if let Some(stripped) = t.strip_suffix(';') {
        t = stripped.trim().to_string();
    }
    t
}

fn extract_parameters<'a>(parameters_node: Option<&Node<'a>>, source: &[u8]) -> Vec<Parameter> {
    let mut params = Vec::new();
    let Some(node) = parameters_node else {
        return params;
    };
    let mut cursor = node.walk();
    for param in node.named_children(&mut cursor) {
        if param.kind() == "self_parameter" {
            let receiver = node_text(&param, source);
            params.push(Parameter::new(
                "self",
                receiver.trim_end_matches("self").trim(),
            ));
            continue;
        }
        if param.kind() == "parameter" {
            let name_node = param
                .child_by_field_name("pattern")
                .or_else(|| param.child_by_field_name("name"));
            let type_node = param
                .child_by_field_name("type")
                .or_else(|| param.child_by_field_name("type_annotation"));
            let name = name_node
                .map(|n| node_text(&n, source).trim().to_string())
                .unwrap_or_default();
            let param_type = type_node
                .map(|n| normalize_type_text(&node_text(&n, source)))
                .unwrap_or_default();
            if !name.is_empty() {
                params.push(Parameter::new(name, param_type));
            } else if !param_type.is_empty() {
                params.push(Parameter::new(param_type, String::new()));
            }
        }
    }
    params
}

fn get_return_type<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    node.child_by_field_name("return_type")
        .or_else(|| node.child_by_field_name("type"))
        .map(|n| node_text(&n, source))
}

fn find_enclosing_impl_type<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "impl_item" {
            if let Some(tn) = parent.child_by_field_name("type") {
                return Some(node_text(&tn, source));
            }
            let mut cursor = parent.walk();
            for child in parent.named_children(&mut cursor) {
                if child.kind() == "type_identifier" || child.kind() == "identifier" {
                    return Some(node_text(&child, source));
                }
            }
        }
        if parent.kind() == "trait_item" {
            if let Some(name) = parent.child_by_field_name("name") {
                return Some(node_text(&name, source));
            }
        }
        current = parent.parent();
    }
    None
}

fn find_nearest_module<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    nearest_ancestor_name(
        node,
        source,
        &["mod_item"],
        &["identifier", "type_identifier"],
    )
}

pub fn extract_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    dependencies: &[String],
) -> Vec<CodeChunk> {
    chunks_with_remainder(source, file_path, dependencies, |chunks, spans| {
        let mut inlined_ids = HashSet::new();
        extract_impl(
            &node,
            source,
            file_path,
            dependencies,
            chunks,
            spans,
            &mut inlined_ids,
        )
    })
}

fn impl_target_name<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    if let Some(tn) = node.child_by_field_name("type") {
        return Some(node_text(&tn, source));
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "type_identifier" || child.kind() == "identifier" {
            return Some(node_text(&child, source));
        }
    }
    None
}

fn is_rust_constructor_name(name: Option<&str>) -> bool {
    let Some(n) = name else {
        return false;
    };
    n == "new"
        || n == "default"
        || n.starts_with("from_")
        || n.starts_with("with_")
        || n.starts_with("try_from")
        || n.starts_with("new_")
}

fn rust_impl_outline<'a>(
    node: &Node<'a>,
    source: &[u8],
    inlined_ids: &mut HashSet<usize>,
) -> String {
    let Some(body) = node
        .child_by_field_name("body")
        .or_else(|| find_child_of_kind(node, "declaration_list"))
    else {
        return node_text(node, source);
    };
    let header = compact_signature(&byte_slice_text(source, node.start_byte(), body.start_byte()));
    let mut always_lines: Vec<String> = Vec::new();
    let mut member_lines: Vec<String> = Vec::new();
    let mut budget_used = header.chars().count() + 4;

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "const_item" | "type_item" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    let cost = text.chars().count() + 5;
                    if child.kind() == "type_item" && budget_used + cost <= MAX_CLASS_OUTLINE_CHARS {
                        inlined_ids.insert(child.id());
                    }
                    budget_used += cost;
                    always_lines.push(text);
                }
            }
            "function_item" => {
                let text = node_text(&child, source);
                let fn_name = field_text(&child, "name", source);
                let cost = text.chars().count() + 5;
                let is_ctor = is_rust_constructor_name(fn_name.as_deref());
                let inline_ctor = is_ctor
                    && text.chars().count() <= MAX_INLINE_CTOR_CHARS
                    && (always_lines.is_empty() || budget_used + cost <= MAX_CLASS_OUTLINE_CHARS);
                let inline_trivial = is_trivial_member_text(&text)
                    && budget_used + cost <= MAX_CLASS_OUTLINE_CHARS;
                if inline_ctor || inline_trivial {
                    budget_used += cost;
                    always_lines.push(text);
                    inlined_ids.insert(child.id());
                } else {
                    let sig =
                        signature_before_body(&child, child.child_by_field_name("body"), source);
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
            _ => {}
        }
    }

    assemble_class_outline(&header, &always_lines, &member_lines, Some(" {"), Some("}"), "//")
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
    if inlined_ids.contains(&node.id()) {
        spans.push((node.start_byte(), node.end_byte()));
        return;
    }

    if node.kind() == "trait_item" {
        let fields = RustFields {
            class_name: field_text(node, "name", source),
            namespace: find_nearest_module(node, source),
            ..Default::default()
        };
        let mut chunk = member_chunk(
            file_path,
            fields,
            node_text(node, source),
            "trait_item",
            deps,
            CodeChunkKind::Rust,
        );
        chunk.keep_whole = true;
        chunks.push(chunk);
        spans.push((node.start_byte(), node.end_byte()));
        return;
    }

    if node.kind() == "impl_item" {
        let full_text = node_text(node, source);
        let small = is_small_class_verbatim(&full_text);
        let class_name = impl_target_name(node, source);
        let code = if small {
            full_text
        } else {
            rust_impl_outline(node, source, inlined_ids)
        };
        let fields = RustFields {
            class_name,
            namespace: find_nearest_module(node, source),
            ..Default::default()
        };
        chunks.push(member_chunk(
            file_path,
            fields,
            code,
            "impl_item",
            deps,
            CodeChunkKind::Rust,
        ));
        spans.push((node.start_byte(), node.end_byte()));
        if small {
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            extract_impl(&child, source, file_path, deps, chunks, spans, inlined_ids);
        }
        return;
    }

    let is_function = FUNCTION_NODE_TYPES.contains(&node.kind());
    if is_function || TYPE_NODE_TYPES.contains(&node.kind()) {
        let fields = if is_function {
            let parameters_node = node.child_by_field_name("parameters");
            RustFields {
                function_name: field_text(node, "name", source),
                class_name: find_enclosing_impl_type(node, source),
                parameters: extract_parameters(parameters_node.as_ref(), source),
                return_type: get_return_type(node, source),
                namespace: find_nearest_module(node, source),
            }
        } else {
            RustFields {
                class_name: field_text(node, "name", source),
                namespace: find_nearest_module(node, source),
                ..Default::default()
            }
        };
        chunks.push(member_chunk(
            file_path,
            fields,
            node_text(node, source),
            node.kind(),
            deps,
            CodeChunkKind::Rust,
        ));
        spans.push((node.start_byte(), node.end_byte()));
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_impl(&child, source, file_path, deps, chunks, spans, inlined_ids);
    }
}
