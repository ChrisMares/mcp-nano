use std::collections::HashMap;
use std::rc::Rc;

use tree_sitter::Node;

use super::ExtractContext;
use crate::services::graph::types::{EdgeKind, NodeKind};

const RUST_COMMON_CALLS: &[&str] = &[
    "new",
    "default",
    "from",
    "into",
    "clone",
    "to_string",
    "to_owned",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "expect",
    "ok",
    "err",
    "is_some",
    "is_none",
    "is_ok",
    "is_err",
    "as_str",
    "as_ref",
    "as_deref",
    "iter",
    "into_iter",
    "collect",
    "len",
    "is_empty",
    "push",
    "pop",
    "insert",
    "remove",
    "contains",
    "get",
    "get_mut",
    "map",
    "map_err",
    "and_then",
    "ok_or",
    "ok_or_else",
    "Some",
    "Ok",
    "Err",
    "Box",
    "Vec",
    "String",
    "format",
    "join",
    "split",
    "trim",
    "context",
    "with_context",
];

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut type_ids: HashMap<String, String> = HashMap::new();
    let mut stack: Vec<(Node<'_>, Rc<str>, Option<Rc<str>>)> = vec![(root, file_id, None)];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some((node, scope_id, enclosing_type)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_type;
        let mut children_parent: Option<Node<'_>> = Some(node);

        match node.kind() {
            "use_declaration" => {
                extract_use_declaration(ctx, node);
                continue;
            }
            "mod_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        if let Some(body) = node.child_by_field_name("body") {
                            let mod_id = ctx.add_node(
                                &next_scope,
                                NodeKind::Module,
                                &name,
                                &name,
                                &node,
                                is_pub(&node),
                                false,
                                false,
                                None,
                                Vec::new(),
                            );
                            next_scope = Rc::from(mod_id);
                            children_parent = Some(body);
                        } else {
                            let spec = format!("self::{name}");
                            ctx.add_import(&spec, &name, &name, false, true, ctx.line_of(&node));
                            continue;
                        }
                    }
                }
            }
            "struct_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let id = ctx.add_node(
                            &next_scope,
                            NodeKind::Struct,
                            &name,
                            &name,
                            &node,
                            is_pub(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        type_ids.insert(name, id);
                        continue;
                    }
                }
            }
            "enum_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let id = ctx.add_node(
                            &next_scope,
                            NodeKind::Enum,
                            &name,
                            &name,
                            &node,
                            is_pub(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        type_ids.insert(name, id);
                        continue;
                    }
                }
            }
            "trait_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let trait_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Trait,
                            &name,
                            &name,
                            &node,
                            is_pub(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        type_ids.insert(name.clone(), trait_id.clone());
                        next_scope = Rc::from(trait_id);
                        next_enclosing = Some(Rc::from(name));
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "type_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        ctx.add_node(
                            &next_scope,
                            NodeKind::TypeAlias,
                            &name,
                            &name,
                            &node,
                            is_pub(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        continue;
                    }
                }
            }
            "impl_item" => {
                let target_type = node
                    .child_by_field_name("type")
                    .map(|n| strip_rust_generics(&ctx.text(&n)));
                let trait_name = node
                    .child_by_field_name("trait")
                    .map(|n| strip_rust_generics(&ctx.text(&n)));

                let owner_id: Rc<str> = target_type
                    .as_deref()
                    .and_then(|t| type_ids.get(t).map(|s| Rc::from(s.as_str())))
                    .unwrap_or_else(|| Rc::clone(&next_scope));

                if let Some(ref tr) = trait_name {
                    if !tr.is_empty() {
                        ctx.add_ref(
                            &owner_id,
                            tr,
                            EdgeKind::Implements,
                            ctx.line_of(&node),
                            ctx.col_of(&node),
                            Vec::new(),
                        );
                    }
                }

                next_scope = owner_id;
                next_enclosing = target_type.map(Rc::from);
                children_parent = node.child_by_field_name("body");
            }
            "function_item" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let (kind, qname) = match next_enclosing.as_deref() {
                            Some(ty) if !ty.is_empty() => {
                                (NodeKind::Method, format!("{ty}::{name}"))
                            }
                            _ => (NodeKind::Function, name.clone()),
                        };
                        let ret = node
                            .child_by_field_name("return_type")
                            .map(|n| ctx.text(&n).trim().to_string());
                        let fn_id = ctx.add_node(
                            &next_scope,
                            kind,
                            &name,
                            &qname,
                            &node,
                            is_pub(&node),
                            is_async(&node),
                            false,
                            ret,
                            Vec::new(),
                        );
                        next_scope = Rc::from(fn_id);
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(ref_name) = extract_rust_callee(ctx, func) {
                        let tail = ref_name.rsplit(['.', ':']).next().unwrap_or(&ref_name);
                        if !RUST_COMMON_CALLS.contains(&tail) || ref_name.contains("::") {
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
            "struct_expression" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = strip_rust_generics(&ctx.text(&name_node));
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

fn is_pub(node: &Node<'_>) -> bool {
    let mut cursor = node.walk();
    let res = node
        .children(&mut cursor)
        .any(|c| c.kind() == "visibility_modifier");
    res
}

fn is_async(node: &Node<'_>) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "function_modifiers" {
            let mut mc = child.walk();
            if child.children(&mut mc).any(|m| m.kind() == "async") {
                return true;
            }
        }
    }
    false
}

fn extract_use_declaration(ctx: &mut ExtractContext<'_>, node: Node<'_>) {
    let Some(arg) = node.child_by_field_name("argument") else {
        return;
    };
    let line = ctx.line_of(&node);
    let mut paths: Vec<(String, String, String)> = Vec::new();
    collect_use_paths(ctx, arg, "", &mut paths);
    for (spec, imported, local) in paths {
        let is_ns = imported == "*";
        ctx.add_import(&spec, &imported, &local, false, is_ns, line);
    }
}

fn collect_use_paths(
    ctx: &ExtractContext<'_>,
    node: Node<'_>,
    prefix: &str,
    out: &mut Vec<(String, String, String)>,
) {
    match node.kind() {
        "scoped_identifier" | "identifier" | "crate" | "super" | "self" => {
            let full = join_rust_path(prefix, &ctx.text(&node));
            let tail = full.rsplit("::").next().unwrap_or(&full).to_string();
            out.push((full, tail.clone(), tail));
        }
        "use_as_clause" => {
            let path = node
                .child_by_field_name("path")
                .map(|n| join_rust_path(prefix, &ctx.text(&n)))
                .unwrap_or_default();
            let alias = node
                .child_by_field_name("alias")
                .map(|n| ctx.text(&n))
                .unwrap_or_default();
            if !path.is_empty() && !alias.is_empty() {
                let imported = path.rsplit("::").next().unwrap_or(&path).to_string();
                out.push((path, imported, alias));
            }
        }
        "use_wildcard" => {
            let base = node
                .named_child(0)
                .map(|n| join_rust_path(prefix, &ctx.text(&n)))
                .unwrap_or_else(|| prefix.to_string());
            if !base.is_empty() {
                out.push((base, "*".to_string(), "*".to_string()));
            }
        }
        "scoped_use_list" => {
            let next_prefix = node
                .child_by_field_name("path")
                .map(|n| join_rust_path(prefix, &ctx.text(&n)))
                .unwrap_or_else(|| prefix.to_string());
            if let Some(list) = node.child_by_field_name("list") {
                let mut cursor = list.walk();
                for child in list.named_children(&mut cursor) {
                    collect_use_paths(ctx, child, &next_prefix, out);
                }
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_use_paths(ctx, child, prefix, out);
            }
        }
        _ => {}
    }
}

fn join_rust_path(prefix: &str, seg: &str) -> String {
    let seg = seg.trim();
    if prefix.is_empty() {
        seg.to_string()
    } else if seg == "self" {
        prefix.to_string()
    } else {
        format!("{prefix}::{seg}")
    }
}

fn extract_rust_callee(ctx: &ExtractContext<'_>, func: Node<'_>) -> Option<String> {
    match func.kind() {
        "identifier" => Some(ctx.text(&func)),
        "scoped_identifier" => Some(strip_rust_generics(&ctx.text(&func))),
        "generic_function" => func
            .child_by_field_name("function")
            .and_then(|f| extract_rust_callee(ctx, f)),
        "field_expression" => {
            let val = func.child_by_field_name("value")?;
            let field = func.child_by_field_name("field")?;
            let method = ctx.text(&field);
            if matches!(val.kind(), "self" | "identifier") {
                let recv = ctx.text(&val);
                Some(format!("{recv}.{method}"))
            } else {
                Some(method)
            }
        }
        _ => None,
    }
}

fn strip_rust_generics(raw: &str) -> String {
    let clean = raw.trim().trim_start_matches('&').trim();
    let without_turbo = clean.replace("::<", "<");
    without_turbo
        .split('<')
        .next()
        .unwrap_or(&without_turbo)
        .trim()
        .to_string()
}
