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
];

struct PyFrame<'a> {
    node: Node<'a>,
    scope_id: Rc<str>,
    enclosing_qname: Option<Rc<str>>,
    in_class: bool,
}

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut stack: Vec<PyFrame<'_>> = vec![PyFrame {
        node: root,
        scope_id: file_id,
        enclosing_qname: None,
        in_class: false,
    }];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some(PyFrame {
        node,
        scope_id,
        enclosing_qname,
        in_class,
    }) = stack.pop()
    {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_qname;
        let mut next_in_class = in_class;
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
                        if let Some(frame) = extract_def(
                            ctx,
                            child,
                            &next_scope,
                            next_enclosing.as_deref(),
                            next_in_class,
                            decorators.clone(),
                        ) {
                            stack.push(frame);
                        }
                    }
                }
                continue;
            }
            "class_definition" | "function_definition" => {
                if let Some(frame) = extract_def(
                    ctx,
                    node,
                    &next_scope,
                    next_enclosing.as_deref(),
                    next_in_class,
                    Vec::new(),
                ) {
                    next_scope = frame.scope_id;
                    next_enclosing = frame.enclosing_qname;
                    next_in_class = frame.in_class;
                    children_parent = Some(frame.node);
                } else {
                    continue;
                }
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(ref_name) = extract_py_callee(ctx, func) {
                        if ref_name.contains('.') || !PYTHON_BUILTINS.contains(&ref_name.as_str()) {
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
                stack.push(PyFrame {
                    node: child,
                    scope_id: Rc::clone(&next_scope),
                    enclosing_qname: next_enclosing.clone(),
                    in_class: next_in_class,
                });
            }
        }
    }
}

fn extract_def<'a>(
    ctx: &mut ExtractContext<'_>,
    node: Node<'a>,
    scope_id: &str,
    enclosing_qname: Option<&str>,
    in_class: bool,
    decorators: Vec<String>,
) -> Option<PyFrame<'a>> {
    let name_node = node.child_by_field_name("name")?;
    let name = ctx.text(&name_node);
    if name.is_empty() {
        return None;
    }

    let is_top_level = scope_id == ctx.file_id;
    if node.kind() == "class_definition" {
        let qname = match enclosing_qname {
            Some(c) if !c.is_empty() => format!("{c}.{name}"),
            _ => name.clone(),
        };
        let cls_id = ctx.add_node(
            scope_id,
            NodeKind::Class,
            &name,
            &qname,
            &node,
            is_top_level && !name.starts_with('_'),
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
                match base.kind() {
                    "keyword_argument" => {
                        if let Some(val) = base.child_by_field_name("value") {
                            let vname = ctx.text(&val);
                            if !vname.is_empty() && vname != "object" {
                                ctx.add_ref(
                                    &cls_id,
                                    &vname,
                                    EdgeKind::References,
                                    ctx.line_of(&val),
                                    ctx.col_of(&val),
                                    Vec::new(),
                                );
                            }
                        }
                    }
                    "subscript" => {
                        if let Some(val) = base.child_by_field_name("value") {
                            let bname = ctx.text(&val);
                            if !bname.is_empty() && bname != "object" {
                                ctx.add_ref(
                                    &cls_id,
                                    &bname,
                                    EdgeKind::Extends,
                                    ctx.line_of(&val),
                                    ctx.col_of(&val),
                                    Vec::new(),
                                );
                            }
                        }
                        let mut sc = base.walk();
                        for sub in base.named_children(&mut sc) {
                            if base.child_by_field_name("value") == Some(sub) {
                                continue;
                            }
                            let tname = ctx.text(&sub);
                            if !tname.is_empty() && tname != "object" {
                                ctx.add_ref(
                                    &cls_id,
                                    &tname,
                                    EdgeKind::References,
                                    ctx.line_of(&sub),
                                    ctx.col_of(&sub),
                                    Vec::new(),
                                );
                            }
                        }
                    }
                    _ => {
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
            }
        }
        node.child_by_field_name("body").map(|b| PyFrame {
            node: b,
            scope_id: Rc::from(cls_id),
            enclosing_qname: Some(Rc::from(qname)),
            in_class: true,
        })
    } else {
        let kind = if in_class {
            NodeKind::Method
        } else {
            NodeKind::Function
        };
        let qname = match enclosing_qname {
            Some(c) if !c.is_empty() => format!("{c}.{name}"),
            _ => name.clone(),
        };
        let mut ac = node.walk();
        let is_async = node.children(&mut ac).any(|c| c.kind() == "async");
        let ret = node
            .child_by_field_name("return_type")
            .map(|r| ctx.text(&r).trim().to_string());
        let fn_id = ctx.add_node(
            scope_id,
            kind,
            &name,
            &qname,
            &node,
            is_top_level && !name.starts_with('_'),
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
        node.child_by_field_name("body").map(|b| PyFrame {
            node: b,
            scope_id: Rc::from(fn_id),
            enclosing_qname: Some(Rc::from(qname)),
            in_class: false,
        })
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
