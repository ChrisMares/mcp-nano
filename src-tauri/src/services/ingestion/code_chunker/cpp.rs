//! C++ chunker. Direct port of `chunk_code_cpp.py`.

use tree_sitter::Node;

use super::c::{
    extract_declarator_name, extract_parameters, extract_return_type, find_parameters_node,
};
use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, compact_signature,
    find_child_of_kind, has_child_of_kind, member_chunk, nearest_ancestor_name, node_text,
    signature_before_body, walk_preorder,
};
use crate::services::ingestion::types::{CodeChunk, CodeChunkKind, CppFields};

const FUNCTION_NODE_TYPES: &[&str] = &["function_definition"];
const TYPE_NODE_TYPES: &[&str] = &["class_specifier", "struct_specifier"];

pub use super::c::extract_dependencies;

fn enclosing_template<'a>(node: &Node<'a>) -> Node<'a> {
    if let Some(parent) = node.parent() {
        if parent.kind() == "template_declaration" {
            return parent;
        }
    }
    *node
}

fn is_class_macro_misparse(node: &Node<'_>) -> bool {
    has_child_of_kind(node, TYPE_NODE_TYPES)
        && find_parameters_node(node.child_by_field_name("declarator").as_ref()).is_none()
}

pub fn extract_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
) -> Vec<CodeChunk> {
    chunks_with_remainder(source, file_path, deps, |chunks, spans| {
        walk_preorder(node, |node| {
            extract_node(&node, source, file_path, deps, chunks, spans);
        });
    })
}

fn extract_node<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    chunks: &mut Vec<CodeChunk>,
    spans: &mut Vec<(usize, usize)>,
) {
    // Skip misparse: `class MACRO RealName {...}` produces a function_definition
    // whose first child is a class_specifier and has no parameter_list.
    if FUNCTION_NODE_TYPES.contains(&node.kind()) && !is_class_macro_misparse(node) {
        let declarator = node.child_by_field_name("declarator");
        let (function_name, qualified_class) =
            parse_qualified_name_from_declarator(declarator.as_ref(), source);
        let parameters_node = find_parameters_node(declarator.as_ref());
        let return_type = extract_return_type(node, source);
        let span_node = enclosing_template(node);
        let fields = CppFields {
            function_name: function_name
                .or_else(|| extract_declarator_name(declarator.as_ref(), source)),
            class_name: find_enclosing_class_name(node, source).or(qualified_class),
            parameters: extract_parameters(parameters_node.as_ref(), source),
            return_type,
            namespace: find_nearest_namespace(node, source),
        };
        chunks.push(member_chunk(
            file_path,
            fields,
            node_text(&span_node, source),
            node.kind(),
            deps,
            CodeChunkKind::Cpp,
        ));
        spans.push((span_node.start_byte(), span_node.end_byte()));
    }

    if TYPE_NODE_TYPES.contains(&node.kind()) {
        if let Some((type_name, code, span)) = type_name_and_code(node, source) {
            let fields = CppFields {
                class_name: Some(type_name),
                namespace: find_nearest_namespace(node, source),
                ..Default::default()
            };
            chunks.push(member_chunk(
                file_path,
                fields,
                code,
                node.kind(),
                deps,
                CodeChunkKind::Cpp,
            ));
            spans.push(span);
        }
    }
}

/// Name and code of a class/struct definition. Handles the misparse where
/// `class MACRO RealName { ... }` is wrapped by a parent `function_definition`
/// whose identifier child carries the real class name. Forward declarations
/// (no `body`) and unnamed types return `None`.
fn type_name_and_code<'a>(
    node: &Node<'a>,
    source: &[u8],
) -> Option<(String, String, (usize, usize))> {
    if let Some(parent) = node.parent() {
        if parent.kind() == "function_definition" && is_class_macro_misparse(&parent) {
            if let Some(id) = find_child_of_kind(&parent, "identifier") {
                let span_node = enclosing_template(&parent);
                return Some((
                    node_text(&id, source),
                    node_text(&span_node, source),
                    (span_node.start_byte(), span_node.end_byte()),
                ));
            }
        }
    }
    let body = node.child_by_field_name("body")?;
    let name = node_text(&node.child_by_field_name("name")?, source);
    if name.is_empty() {
        return None;
    }
    let span_node = enclosing_template(node);
    let outline = cpp_class_outline(node, &body, source);
    let code = if span_node.id() != node.id() {
        let tpl_prefix = byte_slice_text(source, span_node.start_byte(), node.start_byte());
        format!("{}\n{outline}", tpl_prefix.trim_end())
    } else {
        outline
    };
    Some((name, code, (span_node.start_byte(), span_node.end_byte())))
}

fn cpp_class_outline<'a>(node: &Node<'a>, body: &Node<'a>, source: &[u8]) -> String {
    let mut has_inline_bodies = false;
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        if FUNCTION_NODE_TYPES.contains(&child.kind()) && child.child_by_field_name("body").is_some()
        {
            has_inline_bodies = true;
            break;
        }
    }
    if !has_inline_bodies {
        return node_text(node, source);
    }

    let header = compact_signature(&byte_slice_text(source, node.start_byte(), body.start_byte()));
    let mut always_lines: Vec<String> = Vec::new();
    let mut member_lines: Vec<String> = Vec::new();

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "access_specifier" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    let line = if text.ends_with(':') {
                        text
                    } else {
                        format!("{text}:")
                    };
                    member_lines.push(line);
                }
            }
            "field_declaration" | "alias_declaration" | "type_definition" | "using_declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    always_lines.push(text);
                }
            }
            kind if FUNCTION_NODE_TYPES.contains(&kind) => {
                let sig = signature_before_body(&child, child.child_by_field_name("body"), source);
                if !sig.is_empty() {
                    let line = if sig.ends_with(';') {
                        sig
                    } else {
                        format!("{sig};")
                    };
                    member_lines.push(line);
                }
            }
            _ => {}
        }
    }

    assemble_class_outline(
        &header,
        &always_lines,
        &member_lines,
        Some(" {"),
        Some("};"),
        "//",
    )
}

fn parse_qualified_name_from_declarator<'a>(
    declarator: Option<&Node<'a>>,
    source: &[u8],
) -> (Option<String>, Option<String>) {
    let Some(declarator) = declarator else {
        return (None, None);
    };
    let full = node_text(declarator, source);
    let find_operator_call = |haystack: &str, needle: &str| -> Option<usize> {
        let mut offset = 0;
        while let Some(rel) = haystack[offset..].find(needle) {
            let idx = offset + rel;
            let boundary_ok = idx == 0
                || haystack[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_alphanumeric() && c != '_');
            if boundary_ok {
                return Some(idx);
            }
            offset = idx + needle.len();
        }
        None
    };
    let text = if let Some(op_idx) = find_operator_call(&full, "operator()") {
        full[..op_idx + "operator()".len()].trim()
    } else if let Some(op_idx) = find_operator_call(&full, "operator ()") {
        full[..op_idx + "operator ()".len()].trim()
    } else {
        full.split('(').next().unwrap_or("").trim()
    };
    if text.is_empty() {
        return (None, None);
    }
    let strip = |s: &str| -> String {
        let mut t = s.trim();
        while let Some(stripped) = t.strip_prefix(|c| c == '*' || c == '&') {
            t = stripped.trim();
        }
        t.to_string()
    };
    if !text.contains("::") {
        return (Some(strip(text)), None);
    }
    let parts: Vec<&str> = text.split("::").filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return (None, None);
    }
    let last = parts.last().copied().map(strip);
    let second_last = if parts.len() > 1 {
        Some(strip(parts[parts.len() - 2]))
    } else {
        None
    };
    (last, second_last)
}

fn find_enclosing_class_name<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if TYPE_NODE_TYPES.contains(&parent.kind()) {
            if let Some(name) = parent.child_by_field_name("name") {
                return Some(node_text(&name, source));
            }
            let mut cursor = parent.walk();
            for child in parent.named_children(&mut cursor) {
                if child.kind() == "type_identifier" || child.kind() == "identifier" {
                    return Some(node_text(&child, source));
                }
            }
        }
        // Misparse: function_definition with a class_specifier child is really a class.
        if parent.kind() == "function_definition" && has_child_of_kind(&parent, TYPE_NODE_TYPES) {
            if let Some(id) = find_child_of_kind(&parent, "identifier") {
                return Some(node_text(&id, source));
            }
        }
        current = parent.parent();
    }
    None
}

fn find_nearest_namespace<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    nearest_ancestor_name(
        node,
        source,
        &["namespace_definition"],
        &["namespace_identifier", "identifier"],
    )
}
