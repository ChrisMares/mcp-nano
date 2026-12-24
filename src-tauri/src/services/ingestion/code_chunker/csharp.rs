//! C# chunker. Direct port of `chunk_code_csharp.py`.

use tree_sitter::Node;

use super::helpers::{
    assemble_class_outline, byte_slice_text, chunks_with_remainder, collect_dependencies,
    compact_signature, field_text, find_child_of_kind, new_chunk, node_text,
    signature_before_body, truncate_outline_text,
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
        extract_impl(&node, source, file_path, deps, chunks, spans);
    })
}

fn extract_impl<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    chunks: &mut Vec<CodeChunk>,
    spans: &mut Vec<(usize, usize)>,
) {
    if NAMED_DECLARATION_TYPES.contains(&node.kind()) {
        if let Some(chunk) = declaration_chunk(node, source, file_path, deps) {
            chunks.push(chunk);
            spans.push((node.start_byte(), node.end_byte()));
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_impl(&child, source, file_path, deps, chunks, spans);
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
) -> Option<CodeChunk> {
    let mut fields = CSharpFields::default();
    let mut chunk_code = node_text(node, source);
    let name = field_text(node, "name", source);

    match node.kind() {
        "method_declaration" => {
            fields.function_name = name;
            // Return type is the `returns` field (e.g. `generic_name` Task<T>),
            // not `type` (which is a parameter field).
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
        "interface_declaration" => fields.interface_name = name,
        "class_declaration" => {
            fields.class_name = name;
            let body = find_child_of_kind(node, "declaration_list");
            let declarations = property_declarations(body.as_ref().unwrap_or(node));
            fields.properties = typed_properties(&declarations, source);
            chunk_code = csharp_type_outline(node, body.as_ref(), source);
        }
        "struct_declaration" => {
            fields.class_name = name;
            let body = find_child_of_kind(node, "declaration_list");
            if let Some(ref b) = body {
                let declarations = property_declarations(b);
                fields.properties = typed_properties(&declarations, source);
                if has_csharp_methods(b) {
                    chunk_code = csharp_type_outline(node, Some(b), source);
                }
            }
        }
        "record_declaration" => {
            fields.class_name = name;
            if let Some(pl) = find_child_of_kind(node, "parameter_list") {
                fields.properties = parameter_list(Some(pl), source);
            }
            if let Some(body) = find_child_of_kind(node, "declaration_list") {
                let body_props = typed_properties(&property_declarations(&body), source);
                for bp in body_props {
                    if !fields.properties.iter().any(|p| p.name == bp.name) {
                        fields.properties.push(bp);
                    }
                }
                if has_csharp_methods(&body) {
                    chunk_code = csharp_type_outline(node, Some(&body), source);
                }
            }
        }
        "delegate_declaration" => {
            fields.class_name = name;
            fields.return_type =
                field_text(node, "returns", source).or_else(|| field_text(node, "type", source));
            fields.parameters = parameter_list(node.child_by_field_name("parameters"), source);
        }
        _ => fields.class_name = name,
    }

    if fields.interface_name.is_some() && fields.function_name.is_some() {
        return None;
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

fn csharp_type_outline<'a>(node: &Node<'a>, body: Option<&Node<'a>>, source: &[u8]) -> String {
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

    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "field_declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    always_lines.push(text);
                }
            }
            "property_declaration" | "event_declaration" | "event_field_declaration" => {
                let text = compact_signature(&node_text(&child, source));
                if !text.is_empty() {
                    always_lines.push(truncate_outline_text(&text, 240));
                }
            }
            "constructor_declaration"
            | "destructor_declaration"
            | "method_declaration"
            | "operator_declaration"
            | "indexer_declaration" => {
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
