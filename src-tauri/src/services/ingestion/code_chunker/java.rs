//! Java chunker. Direct port of `chunk_code_java.py`.
//!
//! Methods/classes/interfaces/enums each become their own chunk. The
//! enclosing `package` declaration becomes the `namespace` field. Methods
//! are *also* chunked when nested inside a class — the class chunk doesn't
//! reserve a removable span so we still descend into it.

use std::collections::HashSet;

use tree_sitter::Node;

use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, collect_dependencies,
    compact_signature, field_text, is_small_class_verbatim, is_trivial_member_text, member_chunk,
    nearest_ancestor_name, node_text, prepend_namespace_line, signature_before_body,
    MAX_CLASS_OUTLINE_CHARS, MAX_INLINE_CTOR_CHARS,
};
use crate::services::ingestion::types::{CodeChunk, CodeChunkKind, JavaFields, Parameter};

const FUNCTION_NODE_TYPES: &[&str] = &[
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
];
const INTERFACE_NODE_TYPES: &[&str] = &["interface_declaration", "annotation_type_declaration"];
const TYPE_NODE_TYPES: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "annotation_type_declaration",
];

pub fn extract_dependencies<'a>(root: Node<'a>, source: &[u8]) -> Vec<String> {
    collect_dependencies(root, |node, deps| {
        if node.kind() == "import_declaration" {
            let dep = normalize_java_import(&node_text(&node, source));
            if !dep.is_empty() {
                deps.push(dep);
            }
        }
    })
}

pub fn extract_package<'a>(root: &Node<'a>, source: &[u8]) -> Option<String> {
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if child.kind() == "package_declaration" {
            let raw = node_text(&child, source);
            let trimmed = raw.trim();
            let without_kw = trimmed.strip_prefix("package").unwrap_or(trimmed).trim();
            return Some(
                without_kw
                    .strip_suffix(';')
                    .unwrap_or(without_kw)
                    .trim()
                    .to_string(),
            );
        }
    }
    None
}

fn normalize_java_import(text: &str) -> String {
    let mut t = text.trim().to_string();
    if let Some(stripped) = t.strip_prefix("import ") {
        t = stripped.trim().to_string();
    }
    if let Some(stripped) = t.strip_prefix("static ") {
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
        if param.kind() == "formal_parameter" {
            let name_s = field_text(&param, "name", source).unwrap_or_default();
            let type_s = field_text(&param, "type", source).unwrap_or_default();
            if !name_s.is_empty() {
                params.push(Parameter::new(name_s, type_s));
            } else if !type_s.is_empty() {
                params.push(Parameter::new(type_s, String::new()));
            }
        } else if param.kind() == "spread_parameter" {
            let mut name_s = String::new();
            let mut type_s = String::new();
            let mut pc = param.walk();
            for ch in param.named_children(&mut pc) {
                if ch.kind() == "variable_declarator" {
                    name_s = field_text(&ch, "name", source)
                        .unwrap_or_else(|| node_text(&ch, source));
                } else if !matches!(ch.kind(), "modifiers" | "marker_annotation" | "annotation")
                    && type_s.is_empty()
                {
                    type_s = format!("{}...", node_text(&ch, source));
                }
            }
            if !name_s.is_empty() {
                params.push(Parameter::new(name_s, type_s));
            } else if !type_s.is_empty() {
                params.push(Parameter::new(type_s, String::new()));
            }
        }
    }
    params
}

pub fn extract_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    namespace: Option<&str>,
) -> Vec<CodeChunk> {
    chunks_with_remainder(source, file_path, deps, |chunks, spans| {
        let mut inlined_ids = HashSet::new();
        extract_impl(
            &node,
            source,
            file_path,
            deps,
            namespace,
            chunks,
            spans,
            &mut inlined_ids,
        )
    })
}

fn package_prefix(namespace: Option<&str>) -> Option<String> {
    namespace
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|ns| format!("package {ns};"))
}

#[allow(clippy::too_many_arguments)]
fn extract_impl<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    namespace: Option<&str>,
    chunks: &mut Vec<CodeChunk>,
    spans: &mut Vec<(usize, usize)>,
    inlined_ids: &mut HashSet<usize>,
) {
    if inlined_ids.contains(&node.id()) {
        spans.push((node.start_byte(), node.end_byte()));
        return;
    }

    let pkg_line = package_prefix(namespace);

    if INTERFACE_NODE_TYPES.contains(&node.kind()) {
        let fields = JavaFields {
            class_name: field_text(node, "name", source),
            namespace: namespace.map(str::to_string),
            ..Default::default()
        };
        let code = prepend_namespace_line(node_text(node, source), pkg_line.as_deref());
        let mut chunk = member_chunk(
            file_path,
            fields,
            code,
            node.kind(),
            deps,
            CodeChunkKind::Java,
        );
        chunk.keep_whole = true;
        chunks.push(chunk);
        spans.push((node.start_byte(), node.end_byte()));
        return;
    }

    if FUNCTION_NODE_TYPES.contains(&node.kind()) {
        let parameters_node = node.child_by_field_name("parameters");
        let return_type = if matches!(
            node.kind(),
            "constructor_declaration" | "compact_constructor_declaration"
        ) {
            None
        } else {
            field_text(node, "type", source)
        };
        let fields = JavaFields {
            function_name: field_text(node, "name", source),
            class_name: nearest_ancestor_name(node, source, TYPE_NODE_TYPES, &[]),
            parameters: extract_parameters(parameters_node.as_ref(), source),
            return_type,
            namespace: namespace.map(str::to_string),
        };
        chunks.push(member_chunk(
            file_path,
            fields,
            node_text(node, source),
            node.kind(),
            deps,
            CodeChunkKind::Java,
        ));
        spans.push((node.start_byte(), node.end_byte()));
    }

    if TYPE_NODE_TYPES.contains(&node.kind()) {
        let full_text = node_text(node, source);
        let small = is_small_class_verbatim(&full_text);
        let fields = JavaFields {
            class_name: field_text(node, "name", source),
            parameters: if node.kind() == "record_declaration" {
                extract_parameters(node.child_by_field_name("parameters").as_ref(), source)
            } else {
                Vec::new()
            },
            namespace: namespace.map(str::to_string),
            ..Default::default()
        };
        let body_code = if small {
            full_text
        } else {
            java_class_outline(node, source, inlined_ids)
        };
        let code = prepend_namespace_line(body_code, pkg_line.as_deref());
        chunks.push(member_chunk(
            file_path,
            fields,
            code,
            node.kind(),
            deps,
            CodeChunkKind::Java,
        ));
        spans.push((node.start_byte(), node.end_byte()));
        if small {
            return;
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_impl(
            &child,
            source,
            file_path,
            deps,
            namespace,
            chunks,
            spans,
            inlined_ids,
        );
    }
}

fn java_class_outline<'a>(
    node: &Node<'a>,
    source: &[u8],
    inlined_ids: &mut HashSet<usize>,
) -> String {
    let Some(body) = node.child_by_field_name("body") else {
        return node_text(node, source);
    };

    let mut has_method_bodies = false;
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        if FUNCTION_NODE_TYPES.contains(&child.kind()) && child.child_by_field_name("body").is_some()
        {
            has_method_bodies = true;
            break;
        }
    }
    if !has_method_bodies {
        return node_text(node, source);
    }

    let header = compact_signature(&byte_slice_text(source, node.start_byte(), body.start_byte()));
    let mut always_lines: Vec<String> = Vec::new();
    let mut member_lines: Vec<String> = Vec::new();
    let mut budget_used = header.chars().count() + 4;

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "field_declaration" | "constant_declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    budget_used += text.chars().count() + 5;
                    always_lines.push(text);
                }
            }
            "constructor_declaration" | "compact_constructor_declaration" | "static_initializer" => {
                let text = node_text(&child, source);
                let cost = text.chars().count() + 5;
                if text.chars().count() <= MAX_INLINE_CTOR_CHARS
                    && (always_lines.is_empty() || budget_used + cost <= MAX_CLASS_OUTLINE_CHARS)
                {
                    budget_used += cost;
                    always_lines.push(text);
                    if child.kind() != "static_initializer" {
                        inlined_ids.insert(child.id());
                    }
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
            "method_declaration" => {
                let text = node_text(&child, source);
                let cost = text.chars().count() + 5;
                if is_trivial_member_text(&text) && budget_used + cost <= MAX_CLASS_OUTLINE_CHARS {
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
            kind if TYPE_NODE_TYPES.contains(&kind) => {
                let sig = signature_before_body(&child, child.child_by_field_name("body"), source);
                if !sig.is_empty() {
                    member_lines.push(format!("{sig} {{ ... }}"));
                }
            }
            _ => {}
        }
    }

    assemble_class_outline(&header, &always_lines, &member_lines, Some(" {"), Some("}"), "//")
}
