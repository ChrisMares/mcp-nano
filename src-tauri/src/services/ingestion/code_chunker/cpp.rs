//! C++ chunker. Direct port of `chunk_code_cpp.py`.

use std::collections::HashSet;

use tree_sitter::Node;

use super::c::{
    extract_declarator_name, extract_parameters, extract_return_type, find_parameters_node,
};
use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, compact_signature,
    find_child_of_kind, has_child_of_kind, is_small_class_verbatim, is_trivial_member_text,
    member_chunk, nearest_ancestor_name, node_text, prepend_namespace_line, signature_before_body,
    MAX_CLASS_OUTLINE_CHARS, MAX_INLINE_CTOR_CHARS,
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
        let mut inlined_ids = HashSet::new();
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            let skip_children = extract_node(
                &current,
                source,
                file_path,
                deps,
                chunks,
                spans,
                &mut inlined_ids,
            );
            if !skip_children {
                let mut cursor = current.walk();
                let start = stack.len();
                stack.extend(current.children(&mut cursor));
                stack[start..].reverse();
            }
        }
    })
}

fn cpp_namespace_prefix(namespace: Option<&str>) -> Option<String> {
    namespace
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|ns| format!("namespace {ns};"))
}

fn is_pure_virtual_interface<'a>(class_name: &str, body: &Node<'a>, source: &[u8]) -> bool {
    let mut saw_pure_virtual = false;
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "field_declaration" => {
                let text = node_text(&child, source);
                let trimmed = text.trim();
                let is_fn_decl = trimmed.contains('(') && trimmed.contains(')');
                if is_fn_decl {
                    if trimmed.contains("= 0") || trimmed.contains("=0") {
                        saw_pure_virtual = true;
                    } else if trimmed.contains("virtual")
                        && (trimmed.contains(&format!("~{class_name}"))
                            || trimmed.contains("= default")
                            || trimmed.contains("=default")
                            || trimmed.contains("= delete")
                            || trimmed.contains("=delete"))
                    {
                        continue;
                    } else {
                        return false;
                    }
                }
            }
            "function_definition" => {
                let text = node_text(&child, source);
                let trimmed = text.trim();
                let compact = compact_signature(trimmed);
                let is_virtual_dtor = compact.contains("virtual")
                    && compact.contains(&format!("~{class_name}"))
                    && (compact.ends_with("{}")
                        || compact.ends_with("{ }")
                        || compact.contains("= default")
                        || compact.contains("=default"));
                if !is_virtual_dtor {
                    return false;
                }
            }
            _ => {}
        }
    }
    saw_pure_virtual
}

fn is_cpp_constructor<'a>(fn_node: &Node<'a>, class_name: &str, source: &[u8]) -> bool {
    let declarator = fn_node.child_by_field_name("declarator");
    let (fn_name, _) = parse_qualified_name_from_declarator(declarator.as_ref(), source);
    fn_name
        .or_else(|| extract_declarator_name(declarator.as_ref(), source))
        .is_some_and(|n| n == class_name)
}

fn extract_node<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    chunks: &mut Vec<CodeChunk>,
    spans: &mut Vec<(usize, usize)>,
    inlined_ids: &mut HashSet<usize>,
) -> bool {
    if inlined_ids.contains(&node.id()) {
        spans.push((node.start_byte(), node.end_byte()));
        return true;
    }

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
        if let Some(extracted) = type_name_and_code(node, source, inlined_ids) {
            let namespace = find_nearest_namespace(node, source);
            let ns_line = cpp_namespace_prefix(namespace.as_deref());
            let fields = CppFields {
                class_name: Some(extracted.name),
                namespace,
                ..Default::default()
            };
            let mut chunk = member_chunk(
                file_path,
                fields,
                prepend_namespace_line(extracted.code, ns_line.as_deref()),
                node.kind(),
                deps,
                CodeChunkKind::Cpp,
            );
            chunk.keep_whole = extracted.keep_whole;
            chunks.push(chunk);
            spans.push(extracted.span);
            if extracted.skip_children {
                return true;
            }
        }
    }

    false
}

struct CppTypeExtraction {
    name: String,
    code: String,
    span: (usize, usize),
    keep_whole: bool,
    skip_children: bool,
}

fn type_name_and_code<'a>(
    node: &Node<'a>,
    source: &[u8],
    inlined_ids: &mut HashSet<usize>,
) -> Option<CppTypeExtraction> {
    if let Some(parent) = node.parent() {
        if parent.kind() == "function_definition" && is_class_macro_misparse(&parent) {
            if let Some(id) = find_child_of_kind(&parent, "identifier") {
                let span_node = enclosing_template(&parent);
                let text = node_text(&span_node, source);
                let small = is_small_class_verbatim(&text);
                return Some(CppTypeExtraction {
                    name: node_text(&id, source),
                    code: text,
                    span: (span_node.start_byte(), span_node.end_byte()),
                    keep_whole: false,
                    skip_children: small,
                });
            }
        }
    }
    let body = node.child_by_field_name("body")?;
    let name = node_text(&node.child_by_field_name("name")?, source);
    if name.is_empty() {
        return None;
    }
    let span_node = enclosing_template(node);
    let full_text = node_text(&span_node, source);
    let is_iface = is_pure_virtual_interface(&name, &body, source);
    if is_iface || is_small_class_verbatim(&full_text) {
        return Some(CppTypeExtraction {
            name,
            code: full_text,
            span: (span_node.start_byte(), span_node.end_byte()),
            keep_whole: is_iface,
            skip_children: true,
        });
    }
    let outline = cpp_class_outline(node, &body, &name, source, inlined_ids);
    let code = if span_node.id() != node.id() {
        let tpl_prefix = byte_slice_text(source, span_node.start_byte(), node.start_byte());
        format!("{}\n{outline}", tpl_prefix.trim_end())
    } else {
        outline
    };
    Some(CppTypeExtraction {
        name,
        code,
        span: (span_node.start_byte(), span_node.end_byte()),
        keep_whole: false,
        skip_children: false,
    })
}

fn cpp_class_outline<'a>(
    node: &Node<'a>,
    body: &Node<'a>,
    class_name: &str,
    source: &[u8],
    inlined_ids: &mut HashSet<usize>,
) -> String {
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
    let mut budget_used = header.chars().count() + 4;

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
            "field_declaration"
            | "alias_declaration"
            | "type_definition"
            | "using_declaration"
            | "static_assert_declaration"
            | "friend_declaration"
            | "declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    budget_used += text.chars().count() + 5;
                    always_lines.push(text);
                }
            }
            "template_declaration" => {
                let inner_fn = find_child_of_kind(&child, "function_definition");
                let body_node = inner_fn.as_ref().and_then(|f| f.child_by_field_name("body"));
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
            "class_specifier" | "struct_specifier" | "enum_specifier" => {
                let sig = signature_before_body(&child, child.child_by_field_name("body"), source);
                if !sig.is_empty() {
                    member_lines.push(format!("{sig} {{ ... }};"));
                }
            }
            kind if FUNCTION_NODE_TYPES.contains(&kind) => {
                let text = node_text(&child, source);
                let is_ctor = is_cpp_constructor(&child, class_name, source);
                let cost = text.chars().count() + 5;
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
