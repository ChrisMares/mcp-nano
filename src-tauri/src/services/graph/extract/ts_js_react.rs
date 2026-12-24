use std::rc::Rc;

use tree_sitter::Node;

use super::{is_pascal_case, strip_quotes, ExtractContext, JSX_RENDER_MARKER};
use crate::services::graph::types::{EdgeKind, NodeKind};

const JS_BUILTINS: &[&str] = &[
    "console",
    "window",
    "document",
    "global",
    "process",
    "Promise",
    "Array",
    "Object",
    "String",
    "Number",
    "Boolean",
    "Date",
    "Math",
    "JSON",
    "RegExp",
    "Error",
    "Map",
    "Set",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    "fetch",
    "require",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURIComponent",
    "decodeURIComponent",
    "useState",
    "useEffect",
    "useContext",
    "useReducer",
    "useCallback",
    "useMemo",
    "useRef",
    "useLayoutEffect",
    "useImperativeHandle",
    "useDebugValue",
    "useId",
    "useTransition",
    "useDeferredValue",
];

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>, is_jsx: bool) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut stack: Vec<(Node<'_>, Rc<str>, Option<Rc<str>>)> = vec![(root, file_id, None)];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some((node, scope_id, enclosing_class)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_class;
        let mut children_parent: Option<Node<'_>> = Some(node);

        match node.kind() {
            "import_statement" => {
                extract_import_statement(ctx, node);
                continue;
            }
            "export_statement" => {
                if node.child_by_field_name("source").is_some() {
                    extract_reexport_statement(ctx, node);
                }
            }
            "class_declaration" | "abstract_class_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let qname = qualified(next_enclosing.as_deref(), &name);
                        let cls_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Class,
                            &name,
                            &qname,
                            &node,
                            is_exported(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        extract_class_heritage(ctx, node, &cls_id);
                        next_scope = Rc::from(cls_id);
                        next_enclosing = Some(Rc::from(name));
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "interface_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let iface_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Interface,
                            &name,
                            &name,
                            &node,
                            is_exported(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        extract_interface_extends(ctx, node, &iface_id);
                        continue;
                    }
                }
            }
            "type_alias_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        ctx.add_node(
                            &next_scope,
                            NodeKind::TypeAlias,
                            &name,
                            &name,
                            &node,
                            is_exported(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        continue;
                    }
                }
            }
            "enum_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        ctx.add_node(
                            &next_scope,
                            NodeKind::Enum,
                            &name,
                            &name,
                            &node,
                            is_exported(&node),
                            false,
                            false,
                            None,
                            Vec::new(),
                        );
                        continue;
                    }
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let has_jsx = contains_jsx(&node);
                        let kind = if (is_jsx || has_jsx) && is_pascal_case(&name) && has_jsx {
                            NodeKind::Component
                        } else {
                            NodeKind::Function
                        };
                        let qname = qualified(next_enclosing.as_deref(), &name);
                        let fn_id = ctx.add_node(
                            &next_scope,
                            kind,
                            &name,
                            &qname,
                            &node,
                            is_exported(&node),
                            has_async_child(&node),
                            false,
                            extract_return_type(ctx, &node),
                            Vec::new(),
                        );
                        next_scope = Rc::from(fn_id);
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "method_definition" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let qname = qualified(next_enclosing.as_deref(), &name);
                        let mut cursor = node.walk();
                        let is_static = node.children(&mut cursor).any(|c| c.kind() == "static");
                        let method_id = ctx.add_node(
                            &next_scope,
                            NodeKind::Method,
                            &name,
                            &qname,
                            &node,
                            false,
                            has_async_child(&node),
                            is_static,
                            extract_return_type(ctx, &node),
                            Vec::new(),
                        );
                        next_scope = Rc::from(method_id);
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "variable_declarator" => {
                if let (Some(name_node), Some(value_node)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    if name_node.kind() == "identifier" {
                        if let Some(fn_node) = unwrap_function_value(value_node) {
                            let name = ctx.text(&name_node);
                            if !name.is_empty() {
                                let has_jsx = contains_jsx(&fn_node);
                                let kind =
                                    if (is_jsx || has_jsx) && is_pascal_case(&name) && has_jsx {
                                        NodeKind::Component
                                    } else {
                                        NodeKind::Function
                                    };
                                let qname = qualified(next_enclosing.as_deref(), &name);
                                let fn_id = ctx.add_node(
                                    &next_scope,
                                    kind,
                                    &name,
                                    &qname,
                                    &node,
                                    is_exported(&node),
                                    has_async_child(&fn_node),
                                    false,
                                    extract_return_type(ctx, &fn_node),
                                    Vec::new(),
                                );
                                next_scope = Rc::from(fn_id);
                                children_parent =
                                    Some(fn_node.child_by_field_name("body").unwrap_or(fn_node));
                            }
                        }
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some(ref_name) = extract_callee_name(ctx, func) {
                        if !is_builtin_call(&ref_name) {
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
            "new_expression" => {
                if let Some(ctor) = node.child_by_field_name("constructor") {
                    if let Some(ref_name) = extract_callee_name(ctx, ctor) {
                        if !is_builtin_call(&ref_name) {
                            ctx.add_ref(
                                &next_scope,
                                &ref_name,
                                EdgeKind::Instantiates,
                                ctx.line_of(&node),
                                ctx.col_of(&node),
                                Vec::new(),
                            );
                        }
                    }
                }
            }
            "jsx_opening_element" | "jsx_self_closing_element" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let raw = ctx.text(&name_node);
                    let first = raw.split('.').next().unwrap_or("");
                    if is_pascal_case(first) {
                        ctx.add_ref(
                            &next_scope,
                            &raw,
                            EdgeKind::Calls,
                            ctx.line_of(&node),
                            ctx.col_of(&node),
                            vec![JSX_RENDER_MARKER.to_string()],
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

fn is_exported(node: &Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if p.kind() == "export_statement" {
            return true;
        }
        if !matches!(
            p.kind(),
            "variable_declarator" | "lexical_declaration" | "variable_declaration"
        ) {
            break;
        }
        cur = p.parent();
    }
    false
}

fn has_async_child(node: &Node<'_>) -> bool {
    let mut cursor = node.walk();
    let res = node.children(&mut cursor).any(|c| c.kind() == "async");
    res
}

fn contains_jsx(root: &Node<'_>) -> bool {
    let mut stack = vec![*root];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "jsx_element" | "jsx_self_closing_element" | "jsx_fragment"
        ) {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

fn unwrap_function_value<'a>(node: Node<'a>) -> Option<Node<'a>> {
    match node.kind() {
        "arrow_function" | "function_expression" | "generator_function" => Some(node),
        "call_expression" => {
            let args = node.child_by_field_name("arguments")?;
            let mut cursor = args.walk();
            for arg in args.named_children(&mut cursor) {
                if matches!(
                    arg.kind(),
                    "arrow_function" | "function_expression" | "generator_function"
                ) {
                    return Some(arg);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_import_statement(ctx: &mut ExtractContext<'_>, node: Node<'_>) {
    let Some(src_node) = node.child_by_field_name("source") else {
        return;
    };
    let spec = strip_quotes(&ctx.text(&src_node));
    if spec.is_empty() {
        return;
    }
    let line = ctx.line_of(&node);
    let mut recorded = false;

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "import_clause" {
            let mut ic = child.walk();
            for clause in child.named_children(&mut ic) {
                match clause.kind() {
                    "identifier" => {
                        let local = ctx.text(&clause);
                        ctx.add_import(&spec, "default", &local, true, false, line);
                        recorded = true;
                    }
                    "namespace_import" => {
                        let mut nc = clause.walk();
                        for nchild in clause.named_children(&mut nc) {
                            if nchild.kind() == "identifier" {
                                let local = ctx.text(&nchild);
                                ctx.add_import(&spec, "*", &local, false, true, line);
                                recorded = true;
                            }
                        }
                    }
                    "named_imports" => {
                        let mut sc = clause.walk();
                        for spec_node in clause.named_children(&mut sc) {
                            if spec_node.kind() == "import_specifier" {
                                let imported = spec_node
                                    .child_by_field_name("name")
                                    .map(|n| ctx.text(&n))
                                    .unwrap_or_default();
                                let local = spec_node
                                    .child_by_field_name("alias")
                                    .map(|n| ctx.text(&n))
                                    .unwrap_or_else(|| imported.clone());
                                if !imported.is_empty() {
                                    ctx.add_import(&spec, &imported, &local, false, false, line);
                                    recorded = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if !recorded {
        ctx.add_import(&spec, "*", "*", false, true, line);
    }
}

fn extract_reexport_statement(ctx: &mut ExtractContext<'_>, node: Node<'_>) {
    let Some(src_node) = node.child_by_field_name("source") else {
        return;
    };
    let spec = strip_quotes(&ctx.text(&src_node));
    if spec.is_empty() {
        return;
    }
    let line = ctx.line_of(&node);
    let mut recorded = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "export_clause" {
            let mut sc = child.walk();
            for spec_node in child.named_children(&mut sc) {
                if spec_node.kind() == "export_specifier" {
                    let imported = spec_node
                        .child_by_field_name("name")
                        .map(|n| ctx.text(&n))
                        .unwrap_or_default();
                    let local = spec_node
                        .child_by_field_name("alias")
                        .map(|n| ctx.text(&n))
                        .unwrap_or_else(|| imported.clone());
                    if !imported.is_empty() {
                        ctx.add_import(&spec, &imported, &local, false, false, line);
                        recorded = true;
                    }
                }
            }
        }
    }
    if !recorded {
        ctx.add_import(&spec, "*", "*", false, true, line);
    }
}

fn extract_class_heritage(ctx: &mut ExtractContext<'_>, node: Node<'_>, class_id: &str) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "class_heritage" {
            let mut hc = child.walk();
            for clause in child.named_children(&mut hc) {
                match clause.kind() {
                    "extends_clause" => {
                        if let Some(val) = clause.child_by_field_name("value").or_else(|| clause.named_child(0)) {
                            let base = strip_generics(&ctx.text(&val));
                            ctx.add_ref(
                                class_id,
                                &base,
                                EdgeKind::Extends,
                                ctx.line_of(&clause),
                                ctx.col_of(&clause),
                                Vec::new(),
                            );
                        }
                    }
                    "implements_clause" => {
                        let mut ic = clause.walk();
                        for iface in clause.named_children(&mut ic) {
                            let base = strip_generics(&ctx.text(&iface));
                            ctx.add_ref(
                                class_id,
                                &base,
                                EdgeKind::Implements,
                                ctx.line_of(&iface),
                                ctx.col_of(&iface),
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

fn extract_interface_extends(ctx: &mut ExtractContext<'_>, node: Node<'_>, iface_id: &str) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "extends_type_clause" {
            let mut ec = child.walk();
            for base_node in child.named_children(&mut ec) {
                let base = strip_generics(&ctx.text(&base_node));
                ctx.add_ref(
                    iface_id,
                    &base,
                    EdgeKind::Extends,
                    ctx.line_of(&base_node),
                    ctx.col_of(&base_node),
                    Vec::new(),
                );
            }
        }
    }
}

fn extract_return_type(ctx: &ExtractContext<'_>, node: &Node<'_>) -> Option<String> {
    node.child_by_field_name("return_type").map(|rt| {
        ctx.text(&rt)
            .trim_start_matches(':')
            .trim()
            .to_string()
    })
}

fn extract_callee_name(ctx: &ExtractContext<'_>, func: Node<'_>) -> Option<String> {
    match func.kind() {
        "identifier" => Some(ctx.text(&func)),
        "member_expression" => {
            let obj = func.child_by_field_name("object")?;
            let prop = func.child_by_field_name("property")?;
            let prop_name = ctx.text(&prop);
            match obj.kind() {
                "identifier" | "this" | "super" => {
                    let obj_name = ctx.text(&obj);
                    Some(format!("{obj_name}.{prop_name}"))
                }
                _ => Some(prop_name),
            }
        }
        _ => None,
    }
}

fn is_builtin_call(name: &str) -> bool {
    let head = name.split('.').next().unwrap_or(name);
    JS_BUILTINS.contains(&head) || JS_BUILTINS.contains(&name)
}

fn strip_generics(raw: &str) -> String {
    raw.split('<').next().unwrap_or(raw).trim().to_string()
}

fn qualified(enclosing: Option<&str>, name: &str) -> String {
    match enclosing {
        Some(cls) if !cls.is_empty() => format!("{cls}.{name}"),
        _ => name.to_string(),
    }
}
