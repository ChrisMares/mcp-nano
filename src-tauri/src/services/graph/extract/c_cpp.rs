use std::rc::Rc;

use tree_sitter::Node;

use super::{strip_quotes, ExtractContext};
use crate::services::graph::types::{EdgeKind, NodeKind};

const C_BUILTINS: &[&str] = &[
    "printf", "fprintf", "sprintf", "snprintf", "malloc", "calloc", "realloc", "free", "memcpy",
    "memmove", "memset", "memcmp", "strlen", "strcpy", "strncpy", "strcmp", "strncmp", "exit",
    "abort", "assert", "sizeof",
];

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut stack: Vec<(Node<'_>, Rc<str>, Option<Rc<str>>)> = vec![(root, file_id, None)];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some((node, scope_id, enclosing_type)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_type;
        let mut children_parent: Option<Node<'_>> = Some(node);

        match node.kind() {
            "preproc_include" => {
                if let Some(path_node) = node.child_by_field_name("path") {
                    let spec = strip_quotes(&ctx.text(&path_node));
                    if !spec.is_empty() {
                        ctx.add_import(&spec, "*", "*", false, true, ctx.line_of(&node));
                    }
                }
                continue;
            }
            "namespace_definition" => {
                let name = node
                    .child_by_field_name("name")
                    .map(|n| ctx.text(&n))
                    .unwrap_or_default();
                if let Some(body) = node.child_by_field_name("body") {
                    if !name.is_empty() {
                        let ns_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Namespace,
                            &name,
                            &name,
                            &node,
                            true,
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        next_scope = Rc::from(ns_id);
                    }
                    children_parent = Some(body);
                }
            }
            "class_specifier" | "struct_specifier" => {
                if let (Some(name_node), Some(body)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("body"),
                ) {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let kind = if node.kind() == "class_specifier" {
                            NodeKind::Class
                        } else {
                            NodeKind::Struct
                        };
                        let cls_id = ctx.add_node(
                            &next_scope,
                            kind,
                            &name,
                            &name,
                            &node,
                            true,
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        next_scope = Rc::from(cls_id);
                        next_enclosing = Some(Rc::from(name));
                        children_parent = Some(body);
                    }
                }
            }
            "function_definition" => {
                if let Some(decl) = node.child_by_field_name("declarator") {
                    if let Some((name, qual)) =
                        extract_function_name(ctx, decl, next_enclosing.as_deref())
                    {
                        let kind = if qual.contains("::") {
                            NodeKind::Method
                        } else {
                            NodeKind::Function
                        };
                        let fn_id = ctx.add_node(
                            &next_scope,
                            kind,
                            &name,
                            &qual,
                            &node,
                            true,
                            false,
                            false,
                            node.child_by_field_name("type").map(|t| ctx.text(&t)),
                            Vec::new(),
                        );
                        next_scope = Rc::from(fn_id);
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(ref_name) = extract_c_callee(ctx, func) {
                        let tail = ref_name.rsplit(['.', ':', '>']).next().unwrap_or(&ref_name);
                        if !C_BUILTINS.contains(&tail) {
                            ctx.add_ref(
                                &next_scope,
                                &ref_name,
                                EdgeKind::Calls,
                                ctx.line_of(&node),
                                ctx.col_of(&node),
                                Vec::new(),
                            );
                        }
                    }
                }
            }
            _ => {}
        }

        if let Some(parent) = children_parent {
            child_buf.clear();
            let mut cursor = parent.walk();
            child_buf.extend(parent.named_children(&mut cursor));
            for child in child_buf.drain(..).rev() {
                stack.push((child, Rc::clone(&next_scope), next_enclosing.clone()));
            }
        }
    }
}

fn extract_function_name(
    ctx: &ExtractContext<'_>,
    decl: Node<'_>,
    enclosing_type: Option<&str>,
) -> Option<(String, String)> {
    let mut cur = decl;
    loop {
        match cur.kind() {
            "function_declarator" | "pointer_declarator" | "reference_declarator" => {
                cur = cur.child_by_field_name("declarator")?;
            }
            "identifier" | "field_identifier" => {
                let name = ctx.text(&cur);
                let qual = match enclosing_type {
                    Some(c) if !c.is_empty() => format!("{c}::{name}"),
                    _ => name.clone(),
                };
                return Some((name, qual));
            }
            "qualified_identifier" => {
                let full = ctx.text(&cur);
                let name = full.rsplit("::").next().unwrap_or(&full).to_string();
                return Some((name, full));
            }
            _ => return None,
        }
    }
}

fn extract_c_callee(ctx: &ExtractContext<'_>, func: Node<'_>) -> Option<String> {
    match func.kind() {
        "identifier" | "qualified_identifier" => Some(ctx.text(&func)),
        "field_expression" => {
            let field = func.child_by_field_name("field")?;
            let method = ctx.text(&field);
            if let Some(arg) = func.child_by_field_name("argument") {
                if matches!(arg.kind(), "identifier" | "this") {
                    return Some(format!("{}.{method}", ctx.text(&arg)));
                }
            }
            Some(method)
        }
        _ => None,
    }
}
