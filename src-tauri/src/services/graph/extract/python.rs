use std::rc::Rc;

use tree_sitter::Node;

use super::ExtractContext;
use crate::services::graph::types::{EdgeKind, NodeKind};

const PYTHON_BUILTINS: &[&str] = &[
    "print",
    "len",
    "range",
    "str",
    "int",
    "float",
    "list",
    "dict",
    "set",
    "tuple",
    "open",
    "input",
    "type",
    "isinstance",
    "hasattr",
    "getattr",
    "setattr",
    "super",
    "enumerate",
    "zip",
    "map",
    "filter",
    "sorted",
    "min",
    "max",
    "sum",
    "any",
    "all",
    "append",
    "extend",
    "insert",
    "remove",
    "pop",
    "clear",
    "sort",
    "copy",
    "update",
    "keys",
    "values",
    "items",
    "get",
    "split",
    "join",
    "strip",
    "replace",
    "lower",
    "upper",
    "startswith",
    "endswith",
    "format",
];

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut stack: Vec<(Node<'_>, Rc<str>, Option<Rc<str>>)> = vec![(root, file_id, None)];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some((node, scope_id, enclosing_class)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_class;
        let mut children_parent: Option<Node<'_>> = Some(node);

        match node.kind() {
            "import_statement" => {
                extract_import(ctx, node);
                continue;
            }
            "import_from_statement" => {
                extract_import_from(ctx, node);
                continue;
            }
            "decorated_definition" => {
                let mut decorators = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "decorator" {
                        let dec = ctx
                            .text(&child)
                            .trim_start_matches('@')
                            .split('(')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if !dec.is_empty() {
                            decorators.push(dec);
                        }
                    } else if matches!(child.kind(), "class_definition" | "function_definition") {
                        if let Some((body, def_scope, def_enclosing)) = extract_def(
                            ctx,
                            child,
                            &next_scope,
                            next_enclosing.as_deref(),
                            decorators.clone(),
                        ) {
                            stack.push((body, def_scope, def_enclosing));
                        }
                    }
                }
                continue;
            }
            "class_definition" | "function_definition" => {
                if let Some((body, def_scope, def_enclosing)) =
                    extract_def(ctx, node, &next_scope, next_enclosing.as_deref(), Vec::new())
                {
                    next_scope = def_scope;
                    next_enclosing = def_enclosing;
                    children_parent = Some(body);
                } else {
                    continue;
                }
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(ref_name) = extract_py_callee(ctx, func) {
                        let tail = ref_name.rsplit('.').next().unwrap_or(&ref_name);
                        if !PYTHON_BUILTINS.contains(&tail) {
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

fn extract_def<'a>(
    ctx: &mut ExtractContext<'_>,
    node: Node<'a>,
    scope_id: &str,
    enclosing_class: Option<&str>,
    decorators: Vec<String>,
) -> Option<(Node<'a>, Rc<str>, Option<Rc<str>>)> {
    let name_node = node.child_by_field_name("name")?;
    let name = ctx.text(&name_node);
    if name.is_empty() {
        return None;
    }

    if node.kind() == "class_definition" {
        let qname = match enclosing_class {
            Some(c) => format!("{c}.{name}"),
            None => name.clone(),
        };
        let cls_id = ctx.add_node(
            scope_id,
            NodeKind::Class,
            &name,
            &qname,
            &node,
            !name.starts_with('_'),
            false,
            false,
            None,
            decorators.clone(),
        );
        for dec in &decorators {
            ctx.add_ref(
                &cls_id,
                dec,
                EdgeKind::Decorates,
                ctx.line_of(&node),
                0,
                Vec::new(),
            );
        }
        if let Some(bases) = node.child_by_field_name("superclasses") {
            let mut bc = bases.walk();
            for base in bases.named_children(&mut bc) {
                let bname = ctx.text(&base);
                if !bname.is_empty() && bname != "object" {
                    ctx.add_ref(
                        &cls_id,
                        &bname,
                        EdgeKind::Extends,
                        ctx.line_of(&base),
                        ctx.col_of(&base),
                        Vec::new(),
                    );
                }
            }
        }
        node.child_by_field_name("body")
            .map(|b| (b, Rc::from(cls_id), Some(Rc::from(name))))
    } else {
        let (kind, qname) = match enclosing_class {
            Some(c) => (NodeKind::Method, format!("{c}.{name}")),
            None => (NodeKind::Function, name.clone()),
        };
        let is_async = ctx.text(&node).trim_start().starts_with("async ");
        let ret = node
            .child_by_field_name("return_type")
            .map(|r| ctx.text(&r).trim().to_string());
        let fn_id = ctx.add_node(
            scope_id,
            kind,
            &name,
            &qname,
            &node,
            enclosing_class.is_none() && !name.starts_with('_'),
            is_async,
            decorators.iter().any(|d| d == "staticmethod"),
            ret,
            decorators.clone(),
        );
        for dec in &decorators {
            ctx.add_ref(
                &fn_id,
                dec,
                EdgeKind::Decorates,
                ctx.line_of(&node),
                0,
                Vec::new(),
            );
        }
        node.child_by_field_name("body")
            .map(|b| (b, Rc::from(fn_id), enclosing_class.map(Rc::from)))
    }
}

fn extract_import(ctx: &mut ExtractContext<'_>, node: Node<'_>) {
    let line = ctx.line_of(&node);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "dotted_name" => {
                let spec = ctx.text(&child);
                let local = spec.split('.').next().unwrap_or(&spec).to_string();
                ctx.add_import(&spec, "*", &local, false, true, line);
            }
            "aliased_import" => {
                let spec = child
                    .child_by_field_name("name")
                    .map(|n| ctx.text(&n))
                    .unwrap_or_default();
                let alias = child
                    .child_by_field_name("alias")
                    .map(|n| ctx.text(&n))
                    .unwrap_or_else(|| spec.clone());
                if !spec.is_empty() {
                    ctx.add_import(&spec, "*", &alias, false, true, line);
                }
            }
            _ => {}
        }
    }
}

fn extract_import_from(ctx: &mut ExtractContext<'_>, node: Node<'_>) {
    let line = ctx.line_of(&node);
    let module = node
        .child_by_field_name("module_name")
        .map(|n| ctx.text(&n))
        .unwrap_or_default();
    if module.is_empty() {
        return;
    }
    let mut recorded = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "dotted_name" && Some(child) != node.child_by_field_name("module_name") {
            let name = ctx.text(&child);
            ctx.add_import(&module, &name, &name, false, false, line);
            recorded = true;
        } else if child.kind() == "aliased_import" {
            let name = child
                .child_by_field_name("name")
                .map(|n| ctx.text(&n))
                .unwrap_or_default();
            let alias = child
                .child_by_field_name("alias")
                .map(|n| ctx.text(&n))
                .unwrap_or_else(|| name.clone());
            if !name.is_empty() {
                ctx.add_import(&module, &name, &alias, false, false, line);
                recorded = true;
            }
        } else if child.kind() == "wildcard_import" {
            ctx.add_import(&module, "*", "*", false, true, line);
            recorded = true;
        }
    }
    if !recorded {
        ctx.add_import(&module, "*", "*", false, true, line);
    }
}

fn extract_py_callee(ctx: &ExtractContext<'_>, func: Node<'_>) -> Option<String> {
    match func.kind() {
        "identifier" => Some(ctx.text(&func)),
        "attribute" => {
            let obj = func.child_by_field_name("object")?;
            let attr = func.child_by_field_name("attribute")?;
            let attr_name = ctx.text(&attr);
            if obj.kind() == "identifier" {
                Some(format!("{}.{attr_name}", ctx.text(&obj)))
            } else {
                Some(attr_name)
            }
        }
        _ => None,
    }
}
