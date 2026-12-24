use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tree_sitter::Node;

use super::{strip_quotes, ExtractContext};
use crate::services::graph::types::{EdgeKind, NodeKind};

const C_BUILTINS: &[&str] = &[
    "printf", "fprintf", "sprintf", "snprintf", "malloc", "calloc", "realloc", "free", "memcpy",
    "memmove", "memset", "memcmp", "strlen", "strcpy", "strncpy", "strcmp", "strncmp", "exit",
    "abort", "assert", "sizeof",
];

struct CppFrame<'a> {
    node: Node<'a>,
    scope_id: Rc<str>,
    enclosing_prefix: Option<Rc<str>>,
    in_type: bool,
}

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut type_ids: HashMap<String, String> = HashMap::new();
    let mut namespace_names: HashSet<String> = HashSet::new();
    let mut stack: Vec<CppFrame<'_>> = vec![CppFrame {
        node: root,
        scope_id: file_id,
        enclosing_prefix: None,
        in_type: false,
    }];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some(CppFrame {
        node,
        scope_id,
        enclosing_prefix,
        in_type,
    }) = stack.pop()
    {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_prefix;
        let mut next_in_type = in_type;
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
                        let qname = match next_enclosing.as_deref() {
                            Some(p) if !p.is_empty() => format!("{p}::{name}"),
                            _ => name.clone(),
                        };
                        let ns_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Namespace,
                            &name,
                            &qname,
                            &node,
                            true,
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        namespace_names.insert(name);
                        namespace_names.insert(qname.clone());
                        next_scope = Rc::from(ns_id);
                        next_enclosing = Some(Rc::from(qname));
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
                        let qname = match next_enclosing.as_deref() {
                            Some(p) if !p.is_empty() => format!("{p}::{name}"),
                            _ => name.clone(),
                        };
                        let cls_id = ctx.add_node(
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
                        extract_base_classes(ctx, node, &cls_id);
                        type_ids.insert(qname.clone(), cls_id.clone());
                        type_ids.entry(name).or_insert_with(|| cls_id.clone());
                        next_scope = Rc::from(cls_id);
                        next_enclosing = Some(Rc::from(qname));
                        next_in_type = true;
                        children_parent = Some(body);
                    }
                }
            }
            "function_definition" => {
                if let Some(decl) = node.child_by_field_name("declarator") {
                    if let Some((name, qual, has_explicit_qual)) =
                        extract_function_name(ctx, decl, next_enclosing.as_deref())
                    {
                        let owner_prefix = qual.rsplit_once("::").map(|(p, _)| p);
                        let matched_type_scope = if !next_in_type && has_explicit_qual {
                            owner_prefix.and_then(|p| {
                                type_ids
                                    .get(p)
                                    .or_else(|| {
                                        p.rsplit("::").next().and_then(|t| type_ids.get(t))
                                    })
                                    .cloned()
                            })
                        } else {
                            None
                        };
                        let kind = if next_in_type || matched_type_scope.is_some() {
                            NodeKind::Method
                        } else if has_explicit_qual {
                            let is_known_ns = owner_prefix.is_some_and(|p| {
                                namespace_names.contains(p)
                                    || p.rsplit("::").next().is_some_and(|t| namespace_names.contains(t))
                            });
                            let owner_looks_like_type = owner_prefix
                                .and_then(|p| p.rsplit("::").next())
                                .and_then(|t| t.chars().next())
                                .is_some_and(|c| c.is_ascii_uppercase());
                            if !is_known_ns && (owner_looks_like_type || name.starts_with('~')) {
                                NodeKind::Method
                            } else {
                                NodeKind::Function
                            }
                        } else {
                            NodeKind::Function
                        };
                        let parent_scope = matched_type_scope
                            .as_deref()
                            .unwrap_or(next_scope.as_ref());
                        let fn_id = ctx.add_node(
                            parent_scope,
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
                        let fn_scope: Rc<str> = Rc::from(fn_id);
                        let mut ic = node.walk();
                        for ch in node.named_children(&mut ic) {
                            if ch.kind() == "field_initializer_list" {
                                stack.push(CppFrame {
                                    node: ch,
                                    scope_id: Rc::clone(&fn_scope),
                                    enclosing_prefix: None,
                                    in_type: false,
                                });
                            }
                        }
                        next_scope = fn_scope;
                        next_enclosing = None;
                        next_in_type = false;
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
                stack.push(CppFrame {
                    node: child,
                    scope_id: Rc::clone(&next_scope),
                    enclosing_prefix: next_enclosing.clone(),
                    in_type: next_in_type,
                });
            }
        }
    }
}

fn extract_base_classes(ctx: &mut ExtractContext<'_>, class_node: Node<'_>, cls_id: &str) {
    let mut cursor = class_node.walk();
    for child in class_node.named_children(&mut cursor) {
        if child.kind() == "base_class_clause" {
            let mut bc = child.walk();
            for item in child.named_children(&mut bc) {
                match item.kind() {
                    "type_identifier" | "qualified_identifier" | "template_type" => {
                        let raw = ctx.text(&item);
                        let clean = raw.split('<').next().unwrap_or(&raw).trim();
                        if !clean.is_empty() {
                            ctx.add_ref(
                                cls_id,
                                clean,
                                EdgeKind::Extends,
                                ctx.line_of(&item),
                                ctx.col_of(&item),
                                Vec::new(),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn extract_function_name(
    ctx: &ExtractContext<'_>,
    decl: Node<'_>,
    enclosing_type: Option<&str>,
) -> Option<(String, String, bool)> {
    let mut cur = decl;
    loop {
        match cur.kind() {
            "function_declarator" | "pointer_declarator" | "attributed_declarator" => {
                cur = cur
                    .child_by_field_name("declarator")
                    .or_else(|| cur.named_child(0))?;
            }
            "reference_declarator" | "parenthesized_declarator" => {
                cur = cur
                    .child_by_field_name("declarator")
                    .or_else(|| cur.named_child(0))?;
            }
            "identifier"
            | "field_identifier"
            | "destructor_name"
            | "operator_name"
            | "operator_cast" => {
                let name = ctx.text(&cur);
                let qual = match enclosing_type {
                    Some(c) if !c.is_empty() => format!("{c}::{name}"),
                    _ => name.clone(),
                };
                return Some((name, qual, false));
            }
            "qualified_identifier" => {
                let full = ctx.text(&cur);
                let name = full.rsplit("::").next().unwrap_or(&full).to_string();
                let qual = match enclosing_type {
                    Some(c) if !c.is_empty() && !full.starts_with(&format!("{c}::")) => {
                        format!("{c}::{full}")
                    }
                    _ => full,
                };
                return Some((name, qual, true));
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
