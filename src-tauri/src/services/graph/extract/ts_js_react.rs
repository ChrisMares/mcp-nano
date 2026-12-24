use std::collections::HashSet;
use std::rc::Rc;

use tree_sitter::Node;

use super::{is_pascal_case, strip_quotes, ExtractContext, JSX_RENDER_MARKER};
use crate::services::graph::types::{EdgeKind, NodeKind};

const JS_BUILTINS: &[&str] = &[
    "console",
    "window",
    "document",
    "global",
    "globalThis",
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
    "TypeError",
    "RangeError",
    "SyntaxError",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Symbol",
    "BigInt",
    "Proxy",
    "Reflect",
    "Intl",
    "URL",
    "URLSearchParams",
    "FormData",
    "Headers",
    "Request",
    "Response",
    "Blob",
    "File",
    "FileReader",
    "Buffer",
    "AbortController",
    "WebSocket",
    "EventSource",
    "Worker",
    "CustomEvent",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    "requestAnimationFrame",
    "cancelAnimationFrame",
    "fetch",
    "require",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURIComponent",
    "decodeURIComponent",
    "React",
    "Fragment",
    "Suspense",
    "StrictMode",
    "Profiler",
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

const HOC_WRAPPERS: &[&str] = &[
    "memo",
    "React.memo",
    "forwardRef",
    "React.forwardRef",
    "observer",
    "withRouter",
    "withStyles",
    "withTheme",
    "connect",
];

const TS_TYPE_BUILTINS: &[&str] = &[
    "string",
    "number",
    "boolean",
    "void",
    "any",
    "unknown",
    "never",
    "null",
    "undefined",
    "object",
    "symbol",
    "bigint",
    "Array",
    "ReadonlyArray",
    "Promise",
    "Record",
    "Partial",
    "Required",
    "Readonly",
    "Pick",
    "Omit",
    "Exclude",
    "Extract",
    "NonNullable",
    "ReturnType",
    "Parameters",
    "InstanceType",
    "Awaited",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Date",
    "RegExp",
    "Error",
    "Function",
    "Object",
    "String",
    "Number",
    "Boolean",
    "React",
    "FC",
    "FunctionComponent",
    "ReactNode",
    "ReactElement",
    "JSX",
    "HTMLElement",
    "HTMLInputElement",
    "HTMLButtonElement",
    "HTMLDivElement",
    "Event",
    "MouseEvent",
    "ChangeEvent",
    "FormEvent",
    "KeyboardEvent",
];

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>, is_jsx: bool) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let mut stack: Vec<(Node<'_>, Rc<str>, Option<Rc<str>>)> =
        vec![(root, Rc::clone(&file_id), None)];
    let mut child_buf: Vec<Node<'_>> = Vec::new();
    let mut imported_locals: HashSet<String> = HashSet::new();
    let mut exported_names: HashSet<String> = HashSet::new();
    let mut default_exported_names: HashSet<String> = HashSet::new();

    while let Some((node, scope_id, enclosing_class)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_class;
        let mut children_parent: Option<Node<'_>> = Some(node);
        let is_top_level = next_scope.as_ref() == file_id.as_ref();

        match node.kind() {
            "import_statement" | "import_alias" => {
                extract_import_statement(ctx, node, &mut imported_locals);
                continue;
            }
            "export_statement" => {
                if node.child_by_field_name("source").is_some() {
                    extract_reexport_statement(ctx, node);
                    continue;
                }
                collect_local_exports(ctx, node, &mut exported_names, &mut default_exported_names);
                if has_default_child(&node) {
                    if let Some(val) = node
                        .child_by_field_name("value")
                        .or_else(|| node.child_by_field_name("declaration"))
                    {
                        let is_named_decl = matches!(
                            val.kind(),
                            "function_declaration"
                                | "generator_function_declaration"
                                | "class_declaration"
                                | "abstract_class_declaration"
                                | "interface_declaration"
                                | "type_alias_declaration"
                                | "enum_declaration"
                        ) && val.child_by_field_name("name").is_some();

                        if is_named_decl {
                            if let Some(name_node) = val.child_by_field_name("name") {
                                let name = ctx.text(&name_node);
                                if !name.is_empty() {
                                    default_exported_names.insert(name);
                                }
                            }
                        } else if is_top_level {
                            if let Some(fn_node) = unwrap_hoc_function(ctx, val) {
                                let name = derive_default_export_name(&ctx.file_path);
                                if !name.is_empty() {
                                    let has_jsx = contains_jsx(&fn_node);
                                    let kind = if is_pascal_case(&name) && has_jsx {
                                        NodeKind::Component
                                    } else {
                                        NodeKind::Function
                                    };
                                    let fn_id = ctx.add_node(
                                        &next_scope,
                                        kind,
                                        &name,
                                        &name,
                                        &node,
                                        true,
                                        has_async_child(&fn_node),
                                        false,
                                        extract_return_type(ctx, &fn_node),
                                        Vec::new(),
                                    );
                                    ctx.mark_default_export(&fn_id);
                                    extract_hoc_type_args(ctx, val, &fn_id);
                                    if let Some(params) = fn_node.child_by_field_name("parameters")
                                    {
                                        extract_ts_type_refs(ctx, params, &fn_id);
                                    }
                                    if let Some(ret) = fn_node.child_by_field_name("return_type") {
                                        extract_ts_type_refs(ctx, ret, &fn_id);
                                    }
                                    next_scope = Rc::from(fn_id);
                                    children_parent = Some(
                                        fn_node.child_by_field_name("body").unwrap_or(fn_node),
                                    );
                                }
                            } else if val.kind() == "call_expression"
                                && is_jsx
                                && contains_jsx(&val)
                            {
                                let name = derive_default_export_name(&ctx.file_path);
                                if !name.is_empty() && is_pascal_case(&name) {
                                    let comp_id = ctx.add_node(
                                        &next_scope,
                                        NodeKind::Component,
                                        &name,
                                        &name,
                                        &node,
                                        true,
                                        false,
                                        false,
                                        None,
                                        Vec::new(),
                                    );
                                    ctx.mark_default_export(&comp_id);
                                    next_scope = Rc::from(comp_id);
                                    children_parent = Some(val);
                                }
                            }
                        }
                    }
                }
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let explicit_name = node
                    .child_by_field_name("name")
                    .map(|n| ctx.text(&n))
                    .filter(|s| !s.is_empty());
                let is_default_class = node.parent().is_some_and(|p| {
                    p.kind() == "export_statement" && has_default_child(&p)
                });
                let name = explicit_name.or_else(|| {
                    if is_default_class {
                        let stem = ctx
                            .file_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&ctx.file_path)
                            .split('.')
                            .next()
                            .unwrap_or("DefaultClass");
                        if !stem.is_empty() {
                            Some(stem.to_string())
                        } else {
                            Some("DefaultClass".to_string())
                        }
                    } else {
                        None
                    }
                });
                if let Some(name) = name {
                    let qname = qualified(next_enclosing.as_deref(), &name);
                    let cls_id = ctx.add_node(
                        &next_scope,
                        NodeKind::Class,
                        &name,
                        &qname,
                        &node,
                        is_exported(&node) || is_default_class,
                        false,
                        false,
                        None,
                        Vec::new(),
                    );
                    if is_default_class {
                        ctx.mark_default_export(&cls_id);
                    }
                    if let Some(tp) = node.child_by_field_name("type_parameters") {
                        extract_ts_type_refs(ctx, tp, &cls_id);
                    }
                    extract_class_heritage(ctx, node, &cls_id);
                    next_scope = Rc::from(cls_id);
                    next_enclosing = Some(Rc::from(qname));
                    children_parent = node.child_by_field_name("body");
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
                        if let Some(tp) = node.child_by_field_name("type_parameters") {
                            extract_ts_type_refs(ctx, tp, &iface_id);
                        }
                        if let Some(body) = node.child_by_field_name("body") {
                            extract_ts_type_refs(ctx, body, &iface_id);
                        }
                        continue;
                    }
                }
            }
            "type_alias_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let alias_id = ctx.add_node(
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
                        if let Some(tp) = node.child_by_field_name("type_parameters") {
                            extract_ts_type_refs(ctx, tp, &alias_id);
                        }
                        if let Some(val) = node.child_by_field_name("value") {
                            extract_ts_type_refs(ctx, val, &alias_id);
                        }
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
                    if !name.is_empty() && is_top_level {
                        let has_jsx = contains_jsx(&node);
                        let kind = if has_jsx && is_pascal_case(&name) {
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
                        if let Some(tp) = node.child_by_field_name("type_parameters") {
                            extract_ts_type_refs(ctx, tp, &fn_id);
                        }
                        if let Some(params) = node.child_by_field_name("parameters") {
                            extract_ts_type_refs(ctx, params, &fn_id);
                        }
                        if let Some(ret) = node.child_by_field_name("return_type") {
                            extract_ts_type_refs(ctx, ret, &fn_id);
                        }
                        next_scope = Rc::from(fn_id);
                        children_parent = node.child_by_field_name("body");
                    } else {
                        if let Some(tp) = node.child_by_field_name("type_parameters") {
                            extract_ts_type_refs(ctx, tp, &next_scope);
                        }
                        if let Some(params) = node.child_by_field_name("parameters") {
                            extract_ts_type_refs(ctx, params, &next_scope);
                        }
                        if let Some(ret) = node.child_by_field_name("return_type") {
                            extract_ts_type_refs(ctx, ret, &next_scope);
                        }
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "method_definition" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let enclosing_scope = Rc::clone(&next_scope);
                        let qname = qualified(next_enclosing.as_deref(), &name);
                        let mut cursor = node.walk();
                        let is_static = node.children(&mut cursor).any(|c| c.kind() == "static");
                        let method_id = ctx.add_node(
                            &enclosing_scope,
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
                        let param_owner = if name == "constructor" {
                            enclosing_scope.as_ref()
                        } else {
                            method_id.as_str()
                        };
                        if let Some(tp) = node.child_by_field_name("type_parameters") {
                            extract_ts_type_refs(ctx, tp, &method_id);
                        }
                        if let Some(params) = node.child_by_field_name("parameters") {
                            extract_ts_type_refs(ctx, params, param_owner);
                        }
                        if let Some(ret) = node.child_by_field_name("return_type") {
                            extract_ts_type_refs(ctx, ret, &method_id);
                        }
                        next_scope = Rc::from(method_id);
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "public_field_definition" | "field_definition" => {
                if let Some(ann) = node.child_by_field_name("type") {
                    extract_ts_type_refs(ctx, ann, &next_scope);
                }
                if let (Some(name_node), Some(val_node)) = (
                    node.child_by_field_name("name").or_else(|| node.child_by_field_name("property")),
                    node.child_by_field_name("value"),
                ) {
                    if matches!(val_node.kind(), "arrow_function" | "function_expression") {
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
                                has_async_child(&val_node),
                                is_static,
                                extract_return_type(ctx, &val_node),
                                Vec::new(),
                            );
                            if let Some(tp) = val_node.child_by_field_name("type_parameters") {
                                extract_ts_type_refs(ctx, tp, &method_id);
                            }
                            if let Some(params) = val_node.child_by_field_name("parameters") {
                                extract_ts_type_refs(ctx, params, &method_id);
                            }
                            if let Some(ret) = val_node.child_by_field_name("return_type") {
                                extract_ts_type_refs(ctx, ret, &method_id);
                            }
                            next_scope = Rc::from(method_id);
                            children_parent = val_node.child_by_field_name("body");
                        }
                    }
                }
            }
            "variable_declarator" => {
                if node.child_by_field_name("value").is_none() {
                    if let Some(ann) = node.child_by_field_name("type") {
                        extract_ts_type_refs(ctx, ann, &next_scope);
                    }
                } else if let (Some(name_node), Some(value_node)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    if name_node.kind() == "identifier" && is_top_level {
                        let name = ctx.text(&name_node);
                        if let Some(fn_node) = unwrap_hoc_function(ctx, value_node) {
                            if !name.is_empty() {
                                let has_jsx = contains_jsx(&fn_node);
                                let kind = if has_jsx && is_pascal_case(&name) {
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
                                if let Some(ann) = node.child_by_field_name("type") {
                                    extract_ts_type_refs(ctx, ann, &fn_id);
                                }
                                extract_hoc_type_args(ctx, value_node, &fn_id);
                                if let Some(params) = fn_node.child_by_field_name("parameters") {
                                    extract_ts_type_refs(ctx, params, &fn_id);
                                }
                                if let Some(ret) = fn_node.child_by_field_name("return_type") {
                                    extract_ts_type_refs(ctx, ret, &fn_id);
                                }
                                next_scope = Rc::from(fn_id);
                                children_parent =
                                    Some(fn_node.child_by_field_name("body").unwrap_or(fn_node));
                            }
                        } else if !name.is_empty()
                            && is_jsx
                            && is_pascal_case(&name)
                            && value_node.kind() == "call_expression"
                            && contains_jsx(&value_node)
                        {
                            let qname = qualified(next_enclosing.as_deref(), &name);
                            let comp_id = ctx.add_node(
                                &next_scope,
                                NodeKind::Component,
                                &name,
                                &qname,
                                &node,
                                is_exported(&node),
                                false,
                                false,
                                None,
                                Vec::new(),
                            );
                            if let Some(ann) = node.child_by_field_name("type") {
                                extract_ts_type_refs(ctx, ann, &comp_id);
                            }
                            next_scope = Rc::from(comp_id);
                            children_parent = Some(value_node);
                        } else {
                            if let Some(ann) = node.child_by_field_name("type") {
                                extract_ts_type_refs(ctx, ann, &next_scope);
                            }
                            extract_value_symbol_refs(ctx, value_node, &next_scope, &imported_locals);
                        }
                    } else {
                        if let Some(ann) = node.child_by_field_name("type") {
                            extract_ts_type_refs(ctx, ann, &next_scope);
                        }
                        extract_value_symbol_refs(ctx, value_node, &next_scope, &imported_locals);
                    }
                }
            }
            "call_expression" => {
                if let Some(type_args) = node.child_by_field_name("type_arguments") {
                    extract_ts_type_refs(ctx, type_args, &next_scope);
                }
                if let Some(func) = node.child_by_field_name("function") {
                    let is_dynamic_import = func.kind() == "import"
                        || (func.kind() == "identifier" && ctx.text(&func) == "require");
                    if is_dynamic_import {
                        extract_dynamic_import(ctx, node, &mut imported_locals);
                    } else if let Some(ref_name) = extract_callee_name(ctx, func) {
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
                if let Some(args) = node.child_by_field_name("arguments") {
                    let mut ac = args.walk();
                    for arg in args.named_children(&mut ac) {
                        extract_value_symbol_refs(ctx, arg, &next_scope, &imported_locals);
                    }
                }
            }
            "new_expression" => {
                if let Some(ta) = node.child_by_field_name("type_arguments") {
                    extract_ts_type_refs(ctx, ta, &next_scope);
                }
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
                    if is_pascal_case(first) && !is_builtin_call(first) {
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
            "jsx_expression" => {
                let mut jc = node.walk();
                for child in node.named_children(&mut jc) {
                    extract_value_symbol_refs(ctx, child, &next_scope, &imported_locals);
                }
            }
            "pair" => {
                if let Some(val) = node.child_by_field_name("value") {
                    extract_value_symbol_refs(ctx, val, &next_scope, &imported_locals);
                }
            }
            "return_statement" => {
                let mut rc = node.walk();
                for child in node.named_children(&mut rc) {
                    extract_value_symbol_refs(ctx, child, &next_scope, &imported_locals);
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

    if !exported_names.is_empty() || !default_exported_names.is_empty() {
        for node in &mut ctx.nodes {
            if node.kind != NodeKind::File && node.qualified_name == node.name {
                if exported_names.contains(&node.name) {
                    node.is_exported = true;
                }
                if default_exported_names.contains(&node.name) {
                    node.is_exported = true;
                    node.is_default_export = true;
                }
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

fn has_default_child(node: &Node<'_>) -> bool {
    let mut cursor = node.walk();
    let res = node.children(&mut cursor).any(|c| c.kind() == "default");
    res
}

fn collect_local_exports(
    ctx: &ExtractContext<'_>,
    export_node: Node<'_>,
    exported_names: &mut HashSet<String>,
    default_exported_names: &mut HashSet<String>,
) {
    let mut cursor = export_node.walk();
    for child in export_node.named_children(&mut cursor) {
        if child.kind() == "export_clause" {
            let mut sc = child.walk();
            for spec_node in child.named_children(&mut sc) {
                if spec_node.kind() == "export_specifier" {
                    if let Some(name_node) = spec_node.child_by_field_name("name") {
                        let name = ctx.text(&name_node);
                        if !name.is_empty() {
                            exported_names.insert(name.clone());
                            if let Some(alias_node) = spec_node.child_by_field_name("alias") {
                                let alias = ctx.text(&alias_node);
                                if alias == "default" {
                                    default_exported_names.insert(name);
                                } else if !alias.is_empty() {
                                    exported_names.insert(alias);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if has_default_child(&export_node) {
        if let Some(val) = export_node
            .child_by_field_name("value")
            .or_else(|| export_node.child_by_field_name("declaration"))
        {
            match val.kind() {
                "identifier" => {
                    let name = ctx.text(&val);
                    if !name.is_empty() {
                        exported_names.insert(name.clone());
                        default_exported_names.insert(name);
                    }
                }
                "call_expression" => {
                    // For HOC wrappers like `export default connect(mapState)(MyComp)`
                    // or `export default memo(MyComp)`, only the outermost call's arguments
                    // contain the wrapped component/symbol being exported.
                    if let Some(args) = val.child_by_field_name("arguments") {
                        let mut ac = args.walk();
                        for arg in args.named_children(&mut ac) {
                            if arg.kind() == "identifier" {
                                let name = ctx.text(&arg);
                                if !name.is_empty() {
                                    exported_names.insert(name.clone());
                                    default_exported_names.insert(name);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn derive_default_export_name(file_path: &str) -> String {
    let fname = file_path.rsplit('/').next().unwrap_or(file_path);
    let stem = fname.split('.').next().unwrap_or(fname);
    if stem.eq_ignore_ascii_case("index") {
        let mut parts = file_path.rsplit('/');
        let _ = parts.next();
        if let Some(parent) = parts.next() {
            if !parent.is_empty() {
                return parent.to_string();
            }
        }
    }
    stem.to_string()
}

fn unwrap_hoc_function<'a>(ctx: &ExtractContext<'_>, node: Node<'a>) -> Option<Node<'a>> {
    unwrap_hoc_function_depth(ctx, node, 0)
}

fn unwrap_hoc_function_depth<'a>(
    ctx: &ExtractContext<'_>,
    node: Node<'a>,
    depth: usize,
) -> Option<Node<'a>> {
    if depth > 3 {
        return None;
    }
    match node.kind() {
        "arrow_function" | "function_expression" | "generator_function" => Some(node),
        "parenthesized_expression" => {
            let inner = node.named_child(0)?;
            unwrap_hoc_function_depth(ctx, inner, depth + 1)
        }
        "call_expression" => {
            let func = node.child_by_field_name("function")?;
            let callee = extract_callee_name(ctx, func)?;
            if !HOC_WRAPPERS.contains(&callee.as_str()) {
                return None;
            }
            let args = node.child_by_field_name("arguments")?;
            let mut cursor = args.walk();
            for arg in args.named_children(&mut cursor) {
                if let Some(found) = unwrap_hoc_function_depth(ctx, arg, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_hoc_type_args(ctx: &mut ExtractContext<'_>, node: Node<'_>, scope_id: &str) {
    let mut cur = node;
    for _ in 0..3 {
        if cur.kind() != "call_expression" {
            break;
        }
        if let Some(type_args) = cur.child_by_field_name("type_arguments") {
            extract_ts_type_refs(ctx, type_args, scope_id);
        }
        let mut next = None;
        if let Some(args) = cur.child_by_field_name("arguments") {
            let mut ac = args.walk();
            for arg in args.named_children(&mut ac) {
                if arg.kind() == "call_expression" {
                    next = Some(arg);
                    break;
                }
            }
        }
        match next {
            Some(n) => cur = n,
            None => break,
        }
    }
}

fn extract_dynamic_import(
    ctx: &mut ExtractContext<'_>,
    call_node: Node<'_>,
    imported_locals: &mut HashSet<String>,
) {
    let Some(args) = call_node.child_by_field_name("arguments") else {
        return;
    };
    let mut ac = args.walk();
    let Some(first_str) = args
        .named_children(&mut ac)
        .find(|n| matches!(n.kind(), "string" | "template_string"))
    else {
        return;
    };
    let spec = strip_quotes(&ctx.text(&first_str));
    if spec.is_empty() || spec.contains("${") {
        return;
    }

    let mut assigned_name: Option<String> = None;
    let mut cur = call_node.parent();
    for _ in 0..6 {
        let Some(p) = cur else {
            break;
        };
        match p.kind() {
            "variable_declarator" => {
                if let Some(name_node) = p.child_by_field_name("name") {
                    if name_node.kind() == "identifier" {
                        let name = ctx.text(&name_node);
                        if !name.is_empty() {
                            assigned_name = Some(name);
                        }
                    }
                }
                break;
            }
            "statement_block" | "program" | "function_declaration" | "method_definition" => {
                break;
            }
            _ => {
                cur = p.parent();
            }
        }
    }

    let line = ctx.line_of(&call_node);
    if let Some(local) = assigned_name {
        imported_locals.insert(local.clone());
        ctx.add_import(&spec, "default", &local, true, false, line);
    } else {
        ctx.add_import(&spec, "*", "*", false, true, line);
    }
}

fn is_pascal_component_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

fn extract_value_symbol_refs(
    ctx: &mut ExtractContext<'_>,
    expr: Node<'_>,
    scope_id: &str,
    imported_locals: &HashSet<String>,
) {
    extract_value_symbol_refs_depth(ctx, expr, scope_id, imported_locals, 0);
}

fn extract_value_symbol_refs_depth(
    ctx: &mut ExtractContext<'_>,
    expr: Node<'_>,
    scope_id: &str,
    imported_locals: &HashSet<String>,
    depth: usize,
) {
    if depth > 4 {
        return;
    }
    match expr.kind() {
        "identifier" => {
            let name = ctx.text(&expr);
            if !name.is_empty()
                && !is_builtin_call(&name)
                && !TS_TYPE_BUILTINS.contains(&name.as_str())
                && (imported_locals.contains(&name) || is_pascal_component_ident(&name))
            {
                ctx.add_ref(
                    scope_id,
                    &name,
                    EdgeKind::References,
                    ctx.line_of(&expr),
                    ctx.col_of(&expr),
                    Vec::new(),
                );
            }
        }
        "member_expression" => {
            if let (Some(obj), Some(prop)) = (
                expr.child_by_field_name("object"),
                expr.child_by_field_name("property"),
            ) {
                if obj.kind() == "identifier" {
                    let obj_name = ctx.text(&obj);
                    let prop_name = ctx.text(&prop);
                    if !obj_name.is_empty()
                        && !prop_name.is_empty()
                        && !is_builtin_call(&obj_name)
                        && !TS_TYPE_BUILTINS.contains(&obj_name.as_str())
                        && (imported_locals.contains(&obj_name)
                            || is_pascal_component_ident(&obj_name))
                    {
                        ctx.add_ref(
                            scope_id,
                            &format!("{obj_name}.{prop_name}"),
                            EdgeKind::References,
                            ctx.line_of(&expr),
                            ctx.col_of(&expr),
                            Vec::new(),
                        );
                    }
                }
            }
        }
        "ternary_expression" => {
            if let Some(cons) = expr.child_by_field_name("consequence") {
                extract_value_symbol_refs_depth(ctx, cons, scope_id, imported_locals, depth + 1);
            }
            if let Some(alt) = expr.child_by_field_name("alternative") {
                extract_value_symbol_refs_depth(ctx, alt, scope_id, imported_locals, depth + 1);
            }
        }
        "binary_expression" => {
            if let Some(left) = expr.child_by_field_name("left") {
                extract_value_symbol_refs_depth(ctx, left, scope_id, imported_locals, depth + 1);
            }
            if let Some(right) = expr.child_by_field_name("right") {
                extract_value_symbol_refs_depth(ctx, right, scope_id, imported_locals, depth + 1);
            }
        }
        "parenthesized_expression"
        | "as_expression"
        | "satisfies_expression"
        | "non_null_expression" => {
            if let Some(inner) = expr.named_child(0) {
                extract_value_symbol_refs_depth(ctx, inner, scope_id, imported_locals, depth + 1);
            }
        }
        "array" | "spread_element" | "object" | "pair" | "shorthand_property_identifier" => {
            if expr.kind() == "shorthand_property_identifier" {
                let name = ctx.text(&expr);
                if imported_locals.contains(&name) {
                    ctx.add_ref(
                        scope_id,
                        &name,
                        EdgeKind::References,
                        ctx.line_of(&expr),
                        ctx.col_of(&expr),
                        Vec::new(),
                    );
                }
            } else if expr.kind() == "pair" {
                if let Some(val) = expr.child_by_field_name("value") {
                    extract_value_symbol_refs_depth(ctx, val, scope_id, imported_locals, depth + 1);
                }
            } else {
                let mut c = expr.walk();
                for ch in expr.named_children(&mut c) {
                    extract_value_symbol_refs_depth(ctx, ch, scope_id, imported_locals, depth + 1);
                }
            }
        }
        _ => {}
    }
}

fn extract_import_statement(
    ctx: &mut ExtractContext<'_>,
    node: Node<'_>,
    imported_locals: &mut HashSet<String>,
) {
    let line = ctx.line_of(&node);
    // TypeScript `import Foo = require("./foo")`
    let mut rcur = node.walk();
    for child in node.named_children(&mut rcur) {
        if child.kind() == "import_require_clause" {
            if let Some(src_node) = child.child_by_field_name("source") {
                let spec = strip_quotes(&ctx.text(&src_node));
                if !spec.is_empty() {
                    let local = child
                        .named_child(0)
                        .filter(|n| n.kind() == "identifier")
                        .map(|n| ctx.text(&n))
                        .unwrap_or_default();
                    if !local.is_empty() {
                        imported_locals.insert(local.clone());
                        ctx.add_import(&spec, "default", &local, true, false, line);
                    } else {
                        ctx.add_import(&spec, "*", "*", false, true, line);
                    }
                }
            }
            return;
        }
    }

    let Some(src_node) = node.child_by_field_name("source") else {
        return;
    };
    let spec = strip_quotes(&ctx.text(&src_node));
    if spec.is_empty() {
        return;
    }
    let mut recorded = false;

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "import_clause" {
            let mut ic = child.walk();
            for clause in child.named_children(&mut ic) {
                match clause.kind() {
                    "identifier" => {
                        let local = ctx.text(&clause);
                        if !local.is_empty() {
                            imported_locals.insert(local.clone());
                        }
                        ctx.add_import(&spec, "default", &local, true, false, line);
                        recorded = true;
                    }
                    "namespace_import" => {
                        let mut nc = clause.walk();
                        for nchild in clause.named_children(&mut nc) {
                            if nchild.kind() == "identifier" {
                                let local = ctx.text(&nchild);
                                if !local.is_empty() {
                                    imported_locals.insert(local.clone());
                                }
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
                                    if !local.is_empty() {
                                        imported_locals.insert(local.clone());
                                    }
                                    let is_default = imported == "default";
                                    ctx.add_import(
                                        &spec, &imported, &local, is_default, false, line,
                                    );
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
        match child.kind() {
            "export_clause" => {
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
                            let is_default = imported == "default";
                            ctx.add_reexport(&spec, &imported, &local, is_default, false, line);
                            recorded = true;
                        }
                    }
                }
            }
            "namespace_export" => {
                let mut nc = child.walk();
                for nchild in child.named_children(&mut nc) {
                    if nchild.kind() == "identifier" {
                        let local = ctx.text(&nchild);
                        if !local.is_empty() {
                            ctx.add_reexport(&spec, "*", &local, false, true, line);
                            recorded = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !recorded {
        ctx.add_reexport(&spec, "*", "*", false, true, line);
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
                        let mut ec = clause.walk();
                        for val in clause.named_children(&mut ec) {
                            match val.kind() {
                                "type_arguments" => {
                                    extract_ts_type_refs(ctx, val, class_id);
                                }
                                "call_expression" => {
                                    if let Some(func) = val.child_by_field_name("function") {
                                        if let Some(ref_name) = extract_callee_name(ctx, func) {
                                            ctx.add_ref(
                                                class_id,
                                                &ref_name,
                                                EdgeKind::Calls,
                                                ctx.line_of(&val),
                                                ctx.col_of(&val),
                                                Vec::new(),
                                            );
                                        }
                                    }
                                    if let Some(args) = val.child_by_field_name("arguments") {
                                        let mut ac = args.walk();
                                        for arg in args.named_children(&mut ac) {
                                            if matches!(arg.kind(), "identifier" | "member_expression")
                                            {
                                                let base = strip_generics(&ctx.text(&arg));
                                                if !base.is_empty() {
                                                    ctx.add_ref(
                                                        class_id,
                                                        &base,
                                                        EdgeKind::Extends,
                                                        ctx.line_of(&arg),
                                                        ctx.col_of(&arg),
                                                        Vec::new(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {
                                    let base = strip_generics(&ctx.text(&val));
                                    if !base.is_empty() {
                                        ctx.add_ref(
                                            class_id,
                                            &base,
                                            EdgeKind::Extends,
                                            ctx.line_of(&val),
                                            ctx.col_of(&val),
                                            Vec::new(),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    "implements_clause" => {
                        let mut ic = clause.walk();
                        for iface in clause.named_children(&mut ic) {
                            let base = strip_generics(&ctx.text(&iface));
                            if !base.is_empty() {
                                ctx.add_ref(
                                    class_id,
                                    &base,
                                    EdgeKind::Implements,
                                    ctx.line_of(&iface),
                                    ctx.col_of(&iface),
                                    Vec::new(),
                                );
                            }
                            if let Some(ta) = iface.child_by_field_name("type_arguments") {
                                extract_ts_type_refs(ctx, ta, class_id);
                            }
                        }
                    }
                    // In tree-sitter-javascript, `class Child extends Base {}` puts
                    // the base identifier/member_expression directly under `class_heritage`.
                    "identifier" | "member_expression" => {
                        let base = strip_generics(&ctx.text(&clause));
                        if !base.is_empty() {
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
                if let Some(ta) = base_node.child_by_field_name("type_arguments") {
                    extract_ts_type_refs(ctx, ta, iface_id);
                }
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

fn extract_ts_type_refs(ctx: &mut ExtractContext<'_>, root: Node<'_>, scope_id: &str) {
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        match cur.kind() {
            "type_identifier" => {
                let name = ctx.text(&cur);
                if name.len() > 1 && !TS_TYPE_BUILTINS.contains(&name.as_str()) {
                    ctx.add_ref(
                        scope_id,
                        &name,
                        EdgeKind::References,
                        ctx.line_of(&cur),
                        ctx.col_of(&cur),
                        Vec::new(),
                    );
                }
            }
            "nested_type_identifier" => {
                let raw = ctx.text(&cur);
                let tail = raw.rsplit('.').next().unwrap_or(&raw).trim();
                if tail.len() > 1 && !TS_TYPE_BUILTINS.contains(&tail) {
                    ctx.add_ref(
                        scope_id,
                        tail,
                        EdgeKind::References,
                        ctx.line_of(&cur),
                        ctx.col_of(&cur),
                        Vec::new(),
                    );
                }
            }
            _ => {
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    stack.push(ch);
                }
            }
        }
    }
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
