//! JavaScript chunker. Direct port of `chunk_code_js.py`.
//!
//! Extracts `function_declaration`/`generator_function_declaration` and
//! `method_definition` nodes. Variable declarators bound to a function
//! expression produce a separate chunk whose span is the whole enclosing
//! declaration (mirrors Python's `get_declarator_removal_span`).
//!
//! The TypeScript chunker shares this walk via [`Dialect::TypeScript`].

use std::collections::HashSet;

use tree_sitter::Node;

use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, collect_dependencies,
    compact_signature, get_declarator_removal_span, has_child_of_kind, is_small_class_verbatim,
    is_trivial_member_text, new_chunk, node_text, signature_before_body, span_with_export,
    strip_js_import_source, MAX_CLASS_OUTLINE_CHARS, MAX_INLINE_CTOR_CHARS,
};
use crate::services::ingestion::types::{CodeChunk, CodeChunkKind, JavaScriptFields, Parameter};

const FUNCTION_DECLARATION_TYPES: &[&str] =
    &["function_declaration", "generator_function_declaration"];
const FUNCTION_EXPRESSION_TYPES: &[&str] = &[
    "arrow_function",
    "function_expression",
    "generator_function",
];
const METHOD_TYPES: &[&str] = &["method_definition"];

/// Import sources, shared by the JavaScript, TypeScript, and React chunkers.
pub fn extract_dependencies<'a>(root: Node<'a>, source: &[u8]) -> Vec<String> {
    collect_dependencies(root, |node, deps| {
        if matches!(
            node.kind(),
            "import_statement" | "export_statement" | "import_require_clause"
        ) {
            if let Some(src) = node.child_by_field_name("source") {
                let dep = strip_js_import_source(node_text(&src, source).trim());
                if !dep.is_empty() {
                    deps.push(dep);
                }
            }
        }
    })
}

/// Grammar-specific parts of the JavaScript/TypeScript chunk walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    JavaScript,
    TypeScript,
}

impl Dialect {
    fn parameters<'a>(self, parameters_node: Option<&Node<'a>>, source: &[u8]) -> Vec<Parameter> {
        match self {
            Dialect::JavaScript => extract_parameters(parameters_node, source),
            Dialect::TypeScript => super::ts::extract_parameters(parameters_node, source),
        }
    }

    fn return_type<'a>(
        self,
        node: &Node<'a>,
        parameters_node: Option<&Node<'a>>,
        source: &[u8],
    ) -> Option<String> {
        match self {
            Dialect::JavaScript => None,
            Dialect::TypeScript => super::ts::get_return_type(node, parameters_node, source),
        }
    }

    fn chunk(
        self,
        file_path: &str,
        fields: JavaScriptFields,
        code: String,
        chunk_type: &str,
        deps: &[String],
    ) -> CodeChunk {
        let identifier = fields
            .function_name
            .clone()
            .or_else(|| fields.class_name.clone())
            .unwrap_or_else(|| "Unknown".to_string());
        let kind = match self {
            Dialect::JavaScript => CodeChunkKind::JavaScript(fields),
            Dialect::TypeScript => CodeChunkKind::TypeScript(fields),
        };
        new_chunk(file_path, &identifier, code, chunk_type, deps, kind)
    }
}

fn extract_parameters<'a>(parameters_node: Option<&Node<'a>>, source: &[u8]) -> Vec<Parameter> {
    let mut params = Vec::new();
    let Some(node) = parameters_node else {
        return params;
    };
    if node.kind() == "identifier" {
        let name = node_text(node, source);
        if !name.is_empty() {
            params.push(Parameter::new(name, String::new()));
        }
        return params;
    }
    let mut cursor = node.walk();
    for param in node.named_children(&mut cursor) {
        if param.is_extra() || param.kind() == "comment" {
            continue;
        }
        let name = get_param_name(&param, source);
        if !name.is_empty() {
            params.push(Parameter::new(name, String::new()));
        }
    }
    params
}

fn get_param_name<'a>(node: &Node<'a>, source: &[u8]) -> String {
    let name_node = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("pattern"))
        .or_else(|| node.child_by_field_name("left"))
        .or_else(|| node.child_by_field_name("argument"));
    if let Some(n) = name_node {
        return node_text(&n, source);
    }
    node_text(node, source)
}

fn node_is_async<'a>(node: &Node<'a>) -> bool {
    matches!(node.kind(), "async_function" | "async_function_declaration")
        || has_child_of_kind(node, &["async"])
}

fn node_is_generator<'a>(node: &Node<'a>) -> bool {
    matches!(
        node.kind(),
        "generator_function" | "generator_function_declaration"
    ) || has_child_of_kind(node, &["*"])
}

fn find_enclosing_class_name<'a>(node: &Node<'a>, source: &[u8]) -> Option<String> {
    let mut current = node.parent();
    while let Some(parent) = current {
        if matches!(parent.kind(), "class_declaration" | "class") {
            if let Some(name) = parent.child_by_field_name("name") {
                return Some(node_text(&name, source));
            }
        }
        current = parent.parent();
    }
    None
}

fn function_fields<'a>(
    function: &Node<'a>,
    function_name: String,
    class_name: Option<String>,
    is_method: bool,
    source: &[u8],
    dialect: Dialect,
) -> JavaScriptFields {
    let parameters_node = function
        .child_by_field_name("parameters")
        .or_else(|| function.child_by_field_name("parameter"));
    JavaScriptFields {
        function_name: Some(function_name),
        class_name,
        parameters: dialect.parameters(parameters_node.as_ref(), source),
        return_type: dialect.return_type(function, parameters_node.as_ref(), source),
        is_method,
        is_async: node_is_async(function),
        is_generator: node_is_generator(function),
    }
}

pub fn extract_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
) -> Vec<CodeChunk> {
    extract_dialect_chunks(node, source, file_path, deps, Dialect::JavaScript)
}

pub(super) fn extract_dialect_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    dialect: Dialect,
) -> Vec<CodeChunk> {
    chunks_with_remainder(source, file_path, deps, |chunks, spans| {
        let mut inlined_ids = HashSet::new();
        extract_impl(
            &node,
            source,
            file_path,
            deps,
            dialect,
            chunks,
            spans,
            &mut inlined_ids,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn extract_impl<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    dialect: Dialect,
    chunks: &mut Vec<CodeChunk>,
    spans: &mut Vec<(usize, usize)>,
    inlined_ids: &mut HashSet<usize>,
) {
    if inlined_ids.contains(&node.id()) {
        spans.push(span_with_export(node));
        return;
    }

    let kind = node.kind();
    let is_method = METHOD_TYPES.contains(&kind);
    if is_method || FUNCTION_DECLARATION_TYPES.contains(&kind) {
        if let Some(name_node) = node.child_by_field_name("name") {
            let class_name = if is_method {
                find_enclosing_class_name(node, source)
            } else if matches!(dialect, Dialect::TypeScript) {
                let mut current = node.parent();
                let mut found = None;
                while let Some(parent) = current {
                    if parent.kind() == "internal_module" {
                        found = parent
                            .child_by_field_name("name")
                            .map(|n| node_text(&n, source));
                        break;
                    }
                    current = parent.parent();
                }
                found
            } else {
                None
            };
            let name = node_text(&name_node, source);
            let fields = function_fields(node, name, class_name, is_method, source, dialect);
            chunks.push(dialect.chunk(file_path, fields, node_text(node, source), kind, deps));
            spans.push(span_with_export(node));
        }
    }

    if kind == "variable_declarator" {
        let name_node = node.child_by_field_name("name");
        let initializer = node.child_by_field_name("value");
        if let (Some(name_node), Some(init)) = (name_node, initializer) {
            if FUNCTION_EXPRESSION_TYPES.contains(&init.kind()) {
                let name = node_text(&name_node, source);
                let fields = function_fields(&init, name, None, false, source, dialect);
                let code = node_text(node, source);
                chunks.push(dialect.chunk(file_path, fields, code, init.kind(), deps));
                spans.push(get_declarator_removal_span(node));
            }
        }
    }

    if matches!(kind, "class_declaration" | "abstract_class_declaration") {
        if let Some(name_node) = node.child_by_field_name("name") {
            let name = node_text(&name_node, source);
            if !name.is_empty() {
                let full_text = node_text(node, source);
                let small = is_small_class_verbatim(&full_text);
                let fields = JavaScriptFields {
                    class_name: Some(name),
                    ..Default::default()
                };
                let code = if small {
                    full_text
                } else {
                    js_class_outline(node, source, inlined_ids)
                };
                chunks.push(dialect.chunk(file_path, fields, code, kind, deps));
                spans.push(span_with_export(node));
                if small {
                    return;
                }
            }
        }
    }

    if dialect == Dialect::TypeScript && super::ts::TYPE_DECLARATION_TYPES.contains(&kind) {
        if let Some(name_node) = node.child_by_field_name("name") {
            let fields = JavaScriptFields {
                class_name: Some(node_text(&name_node, source)),
                ..Default::default()
            };
            let mut chunk = dialect.chunk(file_path, fields, node_text(node, source), kind, deps);
            if kind == "interface_declaration" {
                chunk.keep_whole = true;
                chunks.push(chunk);
                spans.push(span_with_export(node));
                return;
            }
            chunks.push(chunk);
            spans.push(span_with_export(node));
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_impl(
            &child,
            source,
            file_path,
            deps,
            dialect,
            chunks,
            spans,
            inlined_ids,
        );
    }
}

pub(super) fn js_class_outline<'a>(
    node: &Node<'a>,
    source: &[u8],
    inlined_ids: &mut HashSet<usize>,
) -> String {
    let Some(body) = node.child_by_field_name("body") else {
        return node_text(node, source);
    };
    let header = compact_signature(&byte_slice_text(source, node.start_byte(), body.start_byte()));
    let mut always_lines: Vec<String> = Vec::new();
    let mut member_lines: Vec<String> = Vec::new();
    let mut budget_used = header.chars().count() + 4;

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "public_field_definition"
            | "field_definition"
            | "property_signature"
            | "index_signature" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    let line = if text.ends_with(';') {
                        text
                    } else {
                        format!("{text};")
                    };
                    budget_used += line.chars().count() + 5;
                    always_lines.push(line);
                }
            }
            "class_static_block" => {
                let text = node_text(&child, source);
                if !text.trim().is_empty() {
                    let cost = text.chars().count() + 5;
                    if cost <= MAX_INLINE_CTOR_CHARS
                        && (always_lines.is_empty()
                            || budget_used + cost <= MAX_CLASS_OUTLINE_CHARS)
                    {
                        budget_used += cost;
                        always_lines.push(text);
                    } else {
                        always_lines.push(compact_signature(&text));
                    }
                }
            }
            "method_definition" => {
                let text = node_text(&child, source);
                let is_ctor = child
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(&n, source).trim() == "constructor");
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
            "abstract_method_signature" | "method_signature" => {
                let is_ctor_sig = child
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(&n, source).trim() == "constructor");
                let sig = signature_before_body(&child, child.child_by_field_name("body"), source);
                if !sig.is_empty() {
                    let line = if sig.ends_with(';') {
                        sig
                    } else {
                        format!("{sig};")
                    };
                    if is_ctor_sig {
                        budget_used += line.chars().count() + 5;
                        always_lines.push(line);
                    } else {
                        member_lines.push(line);
                    }
                }
            }
            _ => {}
        }
    }

    assemble_class_outline(&header, &always_lines, &member_lines, Some(" {"), Some("}"), "//")
}
