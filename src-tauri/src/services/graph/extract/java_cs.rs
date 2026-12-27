use std::collections::HashMap;
use std::rc::Rc;

use tree_sitter::Node;

use super::ExtractContext;
use crate::services::graph::types::{EdgeKind, NodeKind};

const CS_JAVA_TYPE_BUILTINS: &[&str] = &[
    "void",
    "bool",
    "boolean",
    "byte",
    "sbyte",
    "char",
    "short",
    "ushort",
    "int",
    "uint",
    "long",
    "ulong",
    "float",
    "double",
    "decimal",
    "string",
    "object",
    "var",
    "dynamic",
    "nint",
    "nuint",
    "String",
    "Object",
    "Boolean",
    "Byte",
    "Character",
    "Short",
    "Integer",
    "Long",
    "Float",
    "Double",
    "Void",
    "Class",
    "Enum",
    "Number",
    "Task",
    "ValueTask",
    "List",
    "IList",
    "ArrayList",
    "LinkedList",
    "IEnumerable",
    "ICollection",
    "IReadOnlyList",
    "IReadOnlyCollection",
    "IReadOnlyDictionary",
    "IQueryable",
    "IOrderedQueryable",
    "IAsyncEnumerable",
    "Dictionary",
    "IDictionary",
    "ConcurrentDictionary",
    "HashSet",
    "ISet",
    "Map",
    "HashMap",
    "Set",
    "Collection",
    "Collections",
    "Optional",
    "Stream",
    "KeyValuePair",
    "Nullable",
    "Tuple",
    "Action",
    "Func",
    "Predicate",
    "CancellationToken",
    "CancellationTokenSource",
    "DateTime",
    "DateTimeOffset",
    "DateOnly",
    "TimeOnly",
    "TimeSpan",
    "Guid",
    "Uri",
    "Type",
    "Exception",
    "Attribute",
    "HttpContext",
    "HttpRequest",
    "HttpResponse",
    "HttpClient",
    "IActionResult",
    "ActionResult",
    "IResult",
    "ILogger",
    "IConfiguration",
    "IServiceCollection",
    "IServiceProvider",
    "IOptions",
    "IHost",
    "IWebHostEnvironment",
    "DbContext",
    "DbSet",
    "MemoryStream",
    "JsonElement",
    "JsonDocument",
    "TKey",
    "TValue",
    "TResult",
    "TEntity",
    "TModel",
    "TRequest",
    "TResponse",
    "TItem",
    "TOut",
    "TIn",
];

pub fn extract_java(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    visit_iter(ctx, root);
}

pub fn extract_csharp(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    visit_iter(ctx, root);
}

type PendingNode<'tree> = (Node<'tree>, Rc<str>, Option<Rc<str>>, usize);

fn visit_iter(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let var_types = collect_java_cs_var_types(ctx, root);
    let mut stack: Vec<PendingNode<'_>> =
        vec![(root, file_id, None, root.id())];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    while let Some((node, scope_id, enclosing_type, scope_key)) = stack.pop() {
        let mut next_scope = scope_id;
        let mut next_enclosing = enclosing_type;
        let mut next_scope_key = scope_key;
        let mut children_parent: Option<Node<'_>> = Some(node);

        match node.kind() {
            "import_declaration" => {
                let mut raw = ctx.text(&node).trim().trim_end_matches(';').trim().to_string();
                if let Some(rest) = raw.strip_prefix("import") {
                    raw = rest.trim().to_string();
                }
                if let Some(rest) = raw.strip_prefix("static") {
                    raw = rest.trim().to_string();
                }
                if !raw.is_empty() {
                    let tail = raw.rsplit('.').next().unwrap_or(&raw).to_string();
                    let is_ns = tail == "*";
                    let local = if is_ns { "*" } else { tail.as_str() };
                    ctx.add_import(&raw, &tail, local, false, is_ns, ctx.line_of(&node));
                }
                continue;
            }
            "using_directive" => {
                let mut raw = ctx.text(&node).trim().trim_end_matches(';').trim().to_string();
                let is_global = if let Some(rest) = raw.strip_prefix("global") {
                    raw = rest.trim().to_string();
                    true
                } else {
                    false
                };
                if let Some(rest) = raw.strip_prefix("using") {
                    raw = rest.trim().to_string();
                }
                if let Some(rest) = raw.strip_prefix("static") {
                    raw = rest.trim().to_string();
                }
                if let Some(rest) = raw.strip_prefix("unsafe") {
                    raw = rest.trim().to_string();
                }
                if let Some(rest) = raw.strip_prefix("global::") {
                    raw = rest.trim().to_string();
                }
                if !raw.is_empty() {
                    if let Some((alias, target)) = raw.split_once('=') {
                        let alias = alias.trim();
                        let target = target
                            .trim()
                            .strip_prefix("global::")
                            .unwrap_or(target.trim());
                        let imported = target.rsplit('.').next().unwrap_or(target);
                        if !alias.is_empty() && !target.is_empty() {
                            ctx.add_import(
                                target,
                                imported,
                                alias,
                                false,
                                false,
                                ctx.line_of(&node),
                            );
                        }
                    } else {
                        let local = if is_global { "**" } else { "*" };
                        ctx.add_import(&raw, "*", local, false, true, ctx.line_of(&node));
                    }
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
                        if let Some(params) = node.child_by_field_name("parameters") {
                            extract_param_list_type_refs(ctx, params, &type_id);
                        }
                        let mut nc = node.walk();
                        for ch in node.named_children(&mut nc) {
                            match ch.kind() {
                                "parameter_list" => {
                                    extract_param_list_type_refs(ctx, ch, &type_id);
                                }
                                "type_parameter_constraints_clause"
                                | "type_parameters"
                                | "type_parameter_list" => {
                                    extract_type_refs_under(ctx, ch, &type_id);
                                }
                                _ => {}
                            }
                        }
                        next_scope = Rc::from(type_id);
                        next_enclosing = Some(Rc::from(qname));
                        next_scope_key = node.id();
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "field_declaration" | "property_declaration" => {
                extract_field_or_property_type_refs(ctx, node, &next_scope);
            }
            "variable_declaration" | "local_variable_declaration" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    extract_type_refs_under(ctx, ty, &next_scope);
                }
            }
            "foreach_statement"
            | "enhanced_for_statement"
            | "cast_expression"
            | "as_expression"
            | "typeof_expression"
            | "default_expression"
            | "declaration_pattern"
            | "type_pattern"
            | "instanceof_expression" => {
                if let Some(ty) = node
                    .child_by_field_name("type")
                    .or_else(|| node.child_by_field_name("right"))
                {
                    extract_type_refs_under(ctx, ty, &next_scope);
                } else if matches!(
                    node.kind(),
                    "typeof_expression" | "as_expression" | "type_pattern"
                ) {
                    let mut tc = node.walk();
                    for ch in node.named_children(&mut tc) {
                        extract_type_refs_under(ctx, ch, &next_scope);
                    }
                }
            }
            "member_access_expression" | "field_access" => {
                let expr = node
                    .child_by_field_name("expression")
                    .or_else(|| node.child_by_field_name("object"));
                if let Some(e) = expr {
                    if e.kind() == "identifier" {
                        let recv = ctx.text(&e);
                        if is_user_type_name(&recv) {
                            ctx.add_ref(
                                &next_scope,
                                &recv,
                                EdgeKind::References,
                                ctx.line_of(&e),
                                ctx.col_of(&e),
                                Vec::new(),
                            );
                        }
                    }
                }
            }
            "method_declaration" | "constructor_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    if !name.is_empty() {
                        let is_ctor = node.kind() == "constructor_declaration";
                        let enclosing_scope = Rc::clone(&next_scope);
                        let qname = match next_enclosing.as_deref() {
                            Some(parent) => format!("{parent}.{name}"),
                            None => name.clone(),
                        };
                        let return_type_node = node
                            .child_by_field_name("returns")
                            .or_else(|| node.child_by_field_name("type"));
                        let method_id = ctx.add_node(
                            &enclosing_scope,
                            NodeKind::Method,
                            &name,
                            &qname,
                            &node,
                            true,
                            false,
                            false,
                            return_type_node.map(|t| ctx.text(&t)),
                            Vec::new(),
                        );

                        let param_owner = if is_ctor {
                            enclosing_scope.as_ref()
                        } else {
                            method_id.as_str()
                        };
                        if let Some(params) = node.child_by_field_name("parameters") {
                            extract_param_list_type_refs(ctx, params, param_owner);
                        }
                        if let Some(ret_node) = return_type_node {
                            extract_type_refs_under(ctx, ret_node, &method_id);
                        }
                        let mut mc = node.walk();
                        for ch in node.named_children(&mut mc) {
                            if matches!(
                                ch.kind(),
                                "throws"
                                    | "type_parameter_constraints_clause"
                                    | "type_parameters"
                                    | "type_parameter_list"
                            ) {
                                extract_type_refs_under(ctx, ch, &method_id);
                            }
                        }

                        next_scope = Rc::from(method_id);
                        next_scope_key = node.id();
                        children_parent = node.child_by_field_name("body");
                    }
                }
            }
            "method_invocation" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = ctx.text(&name_node);
                    let mut candidates = Vec::new();
                    let ref_name = match node.child_by_field_name("object") {
                        Some(obj) if matches!(obj.kind(), "identifier" | "this" | "super") => {
                            if obj.kind() == "identifier" {
                                let recv = ctx.text(&obj);
                                if let Some(ty) = var_types.get(next_scope_key, recv.as_str()) {
                                    candidates.push(format!("{ty}.{name}"));
                                }
                            }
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
                        candidates,
                    );
                }
                if let Some(type_args) = node.child_by_field_name("type_arguments") {
                    extract_type_refs_under(ctx, type_args, &next_scope);
                }
            }
            "invocation_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    let mut candidates = Vec::new();
                    let ref_name = match func.kind() {
                        "identifier" => ctx.text(&func),
                        "generic_name" => {
                            extract_generic_name_type_args(ctx, func, &next_scope);
                            generic_base_identifier(ctx, func)
                        }
                        "member_access_expression" => {
                            let expr = func.child_by_field_name("expression");
                            let name_node = func.child_by_field_name("name");
                            let name = match name_node {
                                Some(n) if n.kind() == "generic_name" => {
                                    extract_generic_name_type_args(ctx, n, &next_scope);
                                    generic_base_identifier(ctx, n)
                                }
                                Some(n) => ctx.text(&n),
                                None => String::new(),
                            };
                            match expr {
                                Some(e)
                                    if matches!(e.kind(), "identifier" | "this_expression") =>
                                {
                                    if e.kind() == "identifier" {
                                        let recv = ctx.text(&e);
                                        if let Some(ty) =
                                            var_types.get(next_scope_key, recv.as_str())
                                        {
                                            candidates.push(format!("{ty}.{name}"));
                                        }
                                    }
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
                            candidates,
                        );
                    }
                }
            }
            "object_creation_expression" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    let raw = strip_generics(&ctx.text(&ty));
                    let name = raw.rsplit('.').next().unwrap_or(&raw).trim();
                    if !name.is_empty() && is_user_type_name(name) {
                        ctx.add_ref(
                            &next_scope,
                            name,
                            EdgeKind::Instantiates,
                            ctx.line_of(&node),
                            ctx.col_of(&node),
                            Vec::new(),
                        );
                    }
                    extract_generic_args_under(ctx, ty, &next_scope);
                }
            }
            _ => {}
        }

        if let Some(parent) = children_parent {
            child_buf.clear();
            let mut cursor = parent.walk();
            child_buf.extend(parent.named_children(&mut cursor));
            for child in child_buf.drain(..).rev() {
                stack.push((
                    child,
                    Rc::clone(&next_scope),
                    next_enclosing.clone(),
                    next_scope_key,
                ));
            }
        }
    }
}

fn generic_base_identifier(ctx: &ExtractContext<'_>, generic_node: Node<'_>) -> String {
    let mut cursor = generic_node.walk();
    for child in generic_node.named_children(&mut cursor) {
        if child.kind() == "identifier" {
            return ctx.text(&child);
        }
    }
    strip_generics(&ctx.text(&generic_node))
}

fn extract_generic_name_type_args(
    ctx: &mut ExtractContext<'_>,
    generic_node: Node<'_>,
    scope_id: &str,
) {
    let mut cursor = generic_node.walk();
    for child in generic_node.named_children(&mut cursor) {
        if matches!(child.kind(), "type_argument_list" | "type_arguments") {
            extract_type_refs_under(ctx, child, scope_id);
        }
    }
}

fn extract_generic_args_under(ctx: &mut ExtractContext<'_>, node: Node<'_>, scope_id: &str) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if matches!(cur.kind(), "type_argument_list" | "type_arguments") {
            extract_type_refs_under(ctx, cur, scope_id);
            continue;
        }
        let mut c = cur.walk();
        for ch in cur.named_children(&mut c) {
            stack.push(ch);
        }
    }
}

fn extract_field_or_property_type_refs(
    ctx: &mut ExtractContext<'_>,
    node: Node<'_>,
    scope_id: &str,
) {
    if let Some(ty) = node.child_by_field_name("type") {
        extract_type_refs_under(ctx, ty, scope_id);
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "variable_declaration" {
            if let Some(ty) = child.child_by_field_name("type") {
                extract_type_refs_under(ctx, ty, scope_id);
            }
        }
    }
}

fn extract_param_list_type_refs(
    ctx: &mut ExtractContext<'_>,
    params_node: Node<'_>,
    scope_id: &str,
) {
    let mut cursor = params_node.walk();
    for param in params_node.named_children(&mut cursor) {
        if matches!(param.kind(), "parameter" | "formal_parameter" | "spread_parameter") {
            if let Some(ty) = param.child_by_field_name("type") {
                extract_type_refs_under(ctx, ty, scope_id);
            }
        }
    }
}

fn extract_type_refs_under(ctx: &mut ExtractContext<'_>, root: Node<'_>, scope_id: &str) {
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        match cur.kind() {
            "identifier" | "type_identifier" => {
                let name = ctx.text(&cur);
                if is_user_type_name(&name) {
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
            "qualified_name" | "scoped_type_identifier" => {
                let raw = ctx.text(&cur);
                let tail_raw = raw.rsplit('.').next().unwrap_or(&raw).trim();
                let tail = strip_generics(tail_raw);
                if is_user_type_name(&tail) {
                    ctx.add_ref(
                        scope_id,
                        &tail,
                        EdgeKind::References,
                        ctx.line_of(&cur),
                        ctx.col_of(&cur),
                        Vec::new(),
                    );
                }
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    if matches!(ch.kind(), "generic_name" | "generic_type" | "type_argument_list" | "type_arguments") {
                        stack.push(ch);
                    }
                }
            }
            "generic_name" | "generic_type" => {
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    stack.push(ch);
                }
            }
            "type_parameter_constraints_clause"
            | "type_parameter_constraint"
            | "nullable_type"
            | "array_type"
            | "annotated_type"
            | "type_argument_list"
            | "type_arguments"
            | "type_parameters"
            | "type_parameter"
            | "type_bound"
            | "throws"
            | "tuple_type"
            | "tuple_element"
            | "pointer_type"
            | "ref_type"
            | "wildcard"
            | "parameter"
            | "formal_parameter"
            | "spread_parameter"
            | "parameter_list" => {
                if matches!(cur.kind(), "parameter" | "formal_parameter") {
                    if let Some(ty) = cur.child_by_field_name("type") {
                        stack.push(ty);
                    }
                } else if cur.kind() == "spread_parameter" {
                    let mut c = cur.walk();
                    for ch in cur.named_children(&mut c) {
                        if ch.kind() != "variable_declarator" {
                            stack.push(ch);
                        }
                    }
                } else {
                    let mut c = cur.walk();
                    for ch in cur.named_children(&mut c) {
                        stack.push(ch);
                    }
                }
            }
            "block" | "expression_statement" | "string_literal" | "comment" => {}
            _ => {
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    stack.push(ch);
                }
            }
        }
    }
}

fn is_user_type_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.len() <= 1 || CS_JAVA_TYPE_BUILTINS.contains(&trimmed) {
        return false;
    }
    trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase())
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
                    extract_generic_args_under(ctx, t, type_id);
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
                            ctx.add_ref(
                                type_id,
                                &base,
                                kind,
                                ctx.line_of(&t),
                                ctx.col_of(&t),
                                Vec::new(),
                            );
                            extract_generic_args_under(ctx, t, type_id);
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
                        extract_generic_args_under(ctx, list_or_type, type_id);
                    }
                }
            }
            "base_list" => {
                let mut bc = child.walk();
                for t in child.named_children(&mut bc) {
                    if t.kind() == "argument_list" {
                        continue;
                    }
                    // C# primary constructor base call: `record R(int x) : Base(x)` or
                    // `class C(int x) : Base(x) {}` has `primary_constructor_base_type`.
                    let base_node = if t.kind() == "primary_constructor_base_type" {
                        t.child_by_field_name("type").unwrap_or(t)
                    } else {
                        t
                    };
                    let raw = ctx.text(&base_node);
                    let without_args = raw.split('(').next().unwrap_or(&raw).trim();
                    let base = strip_generics(without_args);
                    if !base.is_empty() {
                        ctx.add_ref(
                            type_id,
                            &base,
                            EdgeKind::Extends,
                            ctx.line_of(&base_node),
                            ctx.col_of(&base_node),
                            Vec::new(),
                        );
                    }
                    extract_generic_args_under(ctx, base_node, type_id);
                }
            }
            _ => {}
        }
    }
}

fn strip_generics(raw: &str) -> String {
    raw.split('<').next().unwrap_or(raw).trim().to_string()
}

struct ScopedVarTypes {
    by_scope: HashMap<usize, HashMap<String, String>>,
    parent: HashMap<usize, usize>,
}

impl ScopedVarTypes {
    fn get(&self, scope: usize, name: &str) -> Option<&str> {
        let mut current = Some(scope);
        while let Some(key) = current {
            if let Some(vars) = self.by_scope.get(&key) {
                if let Some(ty) = vars.get(name) {
                    return Some(ty.as_str());
                }
            }
            current = self.parent.get(&key).copied();
        }
        None
    }
}

fn collect_java_cs_var_types(
    ctx: &ExtractContext<'_>,
    root: Node<'_>,
) -> ScopedVarTypes {
    let mut result = ScopedVarTypes {
        by_scope: HashMap::new(),
        parent: HashMap::new(),
    };
    let mut stack: Vec<(Node<'_>, usize)> = vec![(root, root.id())];
    while let Some((node, scope)) = stack.pop() {
        let mut current_scope = scope;
        if matches!(
            node.kind(),
            "class_declaration"
                | "record_declaration"
                | "struct_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "method_declaration"
                | "constructor_declaration"
        ) {
            let key = node.id();
            if key != scope {
                result.parent.insert(key, scope);
            }
            current_scope = key;
        }
        match node.kind() {
            "variable_declaration" | "local_variable_declaration" => {
                let explicit = node
                    .child_by_field_name("type")
                    .map(|t| strip_generics(&ctx.text(&t)))
                    .filter(|t| !t.is_empty() && t != "var" && t != "dynamic");
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "variable_declarator" {
                        continue;
                    }
                    let Some(name_node) = child
                        .child_by_field_name("name")
                        .or_else(|| child.named_child(0))
                    else {
                        continue;
                    };
                    let var = ctx.text(&name_node).to_string();
                    let ty = explicit
                        .clone()
                        .or_else(|| infer_java_cs_declarator_type(ctx, child));
                    if !var.is_empty() {
                        if let Some(ty) = ty.filter(|t| !t.is_empty()) {
                            result
                                .by_scope
                                .entry(current_scope)
                                .or_default()
                                .insert(var, ty);
                        }
                    }
                }
            }
            "formal_parameter" | "parameter" => {
                if let (Some(ty), Some(name_node)) = (
                    node.child_by_field_name("type"),
                    node.child_by_field_name("name"),
                ) {
                    let raw = strip_generics(&ctx.text(&ty));
                    let ty = raw.rsplit('.').next().unwrap_or(&raw).trim().to_string();
                    let var = ctx.text(&name_node).to_string();
                    if !var.is_empty() && !ty.is_empty() {
                        result
                            .by_scope
                            .entry(current_scope)
                            .or_default()
                            .insert(var, ty);
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push((child, current_scope));
        }
    }
    result
}

fn infer_java_cs_declarator_type(ctx: &ExtractContext<'_>, declarator: Node<'_>) -> Option<String> {
    let mut stack = vec![declarator];
    while let Some(node) = stack.pop() {
        if node.kind() == "object_creation_expression" {
            if let Some(ty) = node.child_by_field_name("type") {
                let raw = strip_generics(&ctx.text(&ty));
                let name = raw.rsplit('.').next().unwrap_or(&raw).trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    None
}
