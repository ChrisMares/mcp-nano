use std::rc::Rc;

use tree_sitter::Node;

use super::ExtractContext;
use crate::services::graph::types::{EdgeKind, NodeKind};

pub fn extract_java(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    visit_iter(ctx, root);
}

pub fn extract_csharp(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    visit_iter(ctx, root);
}

fn visit_iter(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut stack: Vec<(Node<'_>, Rc<str>, Option<Rc<str>>)> = vec![(root, file_id, None)];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some((node, scope_id, enclosing_type)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_type;
        let mut children_parent: Option<Node<'_>> = Some(node);

        match node.kind() {
            "import_declaration" => {
                let raw = ctx
                    .text(&node)
                    .trim_start_matches("import")
                    .trim_start_matches("static")
                    .trim()
                    .trim_end_matches(';')
                    .trim()
                    .to_string();
                if !raw.is_empty() {
                    let tail = raw.rsplit('.').next().unwrap_or(&raw).to_string();
                    let is_ns = tail == "*";
                    ctx.add_import(&raw, &tail, &tail, false, is_ns, ctx.line_of(&node));
                }
                continue;
            }
            "using_directive" => {
                let raw = ctx
                    .text(&node)
                    .trim_start_matches("using")
                    .trim()
                    .trim_end_matches(';')
                    .trim()
                    .to_string();
                if !raw.is_empty() {
                    let tail = raw.rsplit('.').next().unwrap_or(&raw).to_string();
                    ctx.add_import(&raw, "*", &tail, false, true, ctx.line_of(&node));
                }
                continue;
            }
            "class_declaration"
            | "record_declaration"
            | "struct_declaration"
            | "interface_declaration"
            | "enum_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let kind = match node.kind() {
                            "interface_declaration" => NodeKind::Interface,
                            "struct_declaration" => NodeKind::Struct,
                            "enum_declaration" => NodeKind::Enum,
                            _ => NodeKind::Class,
                        };
                        let qname = match next_enclosing.as_deref() {
                            Some(parent) => format!("{parent}.{name}"),
                            None => name.clone(),
                        };
                        let type_id = ctx.add_node(
                            &next_scope,
                            kind,
                            &name,
                            &qname,
                            &node,
                            true,
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        extract_bases(ctx, node, &type_id);
                        next_scope = Rc::from(type_id);
                        next_enclosing = Some(Rc::from(name));
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "method_declaration" | "constructor_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let qname = match next_enclosing.as_deref() {
                            Some(parent) => format!("{parent}.{name}"),
                            None => name.clone(),
                        };
                        let method_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Method,
                            &name,
                            &qname,
                            &node,
                            true,
                            false,
                            false,
                            node.child_by_field_name("type").map(|t| ctx.text(&t)),
                            Vec::new(),
                        );
                        next_scope = Rc::from(method_id);
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "method_invocation" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    let ref_name = match node.child_by_field_name("object") {
                        Some(obj) if matches!(obj.kind(), "identifier" | "this" | "super") => {
                            format!("{}.{name}", ctx.text(&obj))
                        }
                        _ => name,
                    };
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
            "invocation_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let ref_name = match func.kind() {
                        "identifier" => ctx.text(&func),
                        "member_access_expression" => {
                            let expr = func.child_by_field_name("expression");
                            let name = func
                                .child_by_field_name("name")
                                .map(|n| ctx.text(&n))
                                .unwrap_or_default();
                            match expr {
                                Some(e)
                                    if matches!(e.kind(), "identifier" | "this_expression") =>
                                {
                                    format!("{}.{name}", ctx.text(&e))
                                }
                                _ => name,
                            }
                        }
                        _ => String::new(),
                    };
                    if !ref_name.is_empty() {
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
            "object_creation_expression" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    let name = ctx
                        .text(&ty)
                        .split('<')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if !name.is_empty() {
                        ctx.add_ref(
                            &next_scope,
                            &name,
                            EdgeKind::Instantiates,
                            ctx.line_of(&node),
                            ctx.col_of(&node),
                            Vec::new(),
                        );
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

fn extract_bases(ctx: &mut ExtractContext<'_>, node: Node<'_>, type_id: &str) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "superclass" => {
                if let Some(t) = child.named_child(0) {
                    let base = strip_generics(&ctx.text(&t));
                    ctx.add_ref(
                        type_id,
                        &base,
                        EdgeKind::Extends,
                        ctx.line_of(&t),
                        ctx.col_of(&t),
                        Vec::new(),
                    );
                }
            }
            "super_interfaces" | "extends_interfaces" => {
                let kind = if child.kind() == "extends_interfaces" {
                    EdgeKind::Extends
                } else {
                    EdgeKind::Implements
                };
                let mut ic = child.walk();
                for list_or_type in child.named_children(&mut ic) {
                    if list_or_type.kind() == "type_list" {
                        let mut tc = list_or_type.walk();
                        for t in list_or_type.named_children(&mut tc) {
                            let base = strip_generics(&ctx.text(&t));
                            ctx.add_ref(type_id, &base, kind, ctx.line_of(&t), ctx.col_of(&t), Vec::new());
                        }
                    } else {
                        let base = strip_generics(&ctx.text(&list_or_type));
                        ctx.add_ref(
                            type_id,
                            &base,
                            kind,
                            ctx.line_of(&list_or_type),
                            ctx.col_of(&list_or_type),
                            Vec::new(),
                        );
                    }
                }
            }
            "base_list" => {
                let mut bc = child.walk();
                for t in child.named_children(&mut bc) {
                    let base = strip_generics(&ctx.text(&t));
                    ctx.add_ref(
                        type_id,
                        &base,
                        EdgeKind::Extends,
                        ctx.line_of(&t),
                        ctx.col_of(&t),
                        Vec::new(),
                    );
                }
            }
            _ => {}
        }
    }
}

fn strip_generics(raw: &str) -> String {
    raw.split('<').next().unwrap_or(raw).trim().to_string()
}
