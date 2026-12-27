use std::collections::HashMap;
use std::rc::Rc;

use tree_sitter::Node;

use super::ExtractContext;
use crate::services::graph::types::{EdgeKind, NodeKind};

type PendingNode<'tree> = (Node<'tree>, Rc<str>, Option<Rc<str>>, usize);

const RUST_COMMON_CALLS: &[&str] = &[
    "to_string",
    "to_owned",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "expect",
    "is_some",
    "is_none",
    "is_ok",
    "is_err",
    "as_str",
    "as_ref",
    "as_deref",
    "into_iter",
    "collect",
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
    "with_context",
];

const RUST_TYPE_BUILTINS: &[&str] = &[
    "Self",
    "self",
    "bool",
    "char",
    "str",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "f32",
    "f64",
    "String",
    "Vec",
    "Option",
    "Result",
    "Box",
    "Arc",
    "Rc",
    "Cell",
    "RefCell",
    "Mutex",
    "RwLock",
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "VecDeque",
    "Cow",
    "Pin",
    "PhantomData",
    "Path",
    "PathBuf",
    "OsStr",
    "OsString",
    "Duration",
    "Instant",
    "Error",
    "Send",
    "Sync",
    "Clone",
    "Copy",
    "Debug",
    "Display",
    "Default",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "Hash",
    "Drop",
    "Fn",
    "FnMut",
    "FnOnce",
    "Future",
    "Iterator",
    "IntoIterator",
    "From",
    "Into",
    "TryFrom",
    "TryInto",
    "AsRef",
    "AsMut",
    "Deref",
    "DerefMut",
    "Sized",
    "Unpin",
    "Serialize",
    "Deserialize",
];

pub fn extract(ctx: &mut ExtractContext<'_>, root: Node<'_>) {
    let file_id: Rc<str> = Rc::from(ctx.file_id.as_str());
    let var_types = collect_rust_var_types(ctx, root);
    let mut type_ids_by_scope: HashMap<(String, String), String> = HashMap::new();
    let mut type_ids_by_name: HashMap<String, Vec<String>> = HashMap::new();
    let mut deferred_impls: Vec<(Node<'_>, Rc<str>, usize)> = Vec::new();
    let mut stack: Vec<PendingNode<'_>> = vec![(root, file_id, None, root.id())];
    let mut child_buf: Vec<Node<'_>> = Vec::new();

    for pass in 0..2 {
        if pass == 1 {
            for (impl_node, scope_id, scope_key) in deferred_impls.drain(..).rev() {
                stack.push((impl_node, scope_id, None, scope_key));
            }
        }
        while let Some((node, scope_id, enclosing_type, scope_key)) = stack.pop() {
            let mut next_scope = scope_id;
            let mut next_enclosing = enclosing_type;
            let mut next_scope_key = scope_key;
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
                            extract_rust_type_refs(ctx, node, &id, &name);
                            type_ids_by_scope
                                .insert((next_scope.to_string(), name.clone()), id.clone());
                            type_ids_by_name.entry(name).or_default().push(id);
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
                            extract_rust_type_refs(ctx, node, &id, &name);
                            type_ids_by_scope
                                .insert((next_scope.to_string(), name.clone()), id.clone());
                            type_ids_by_name.entry(name).or_default().push(id);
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
                            if let Some(bounds) = node.child_by_field_name("bounds") {
                                extract_rust_type_refs(ctx, bounds, &trait_id, &name);
                            }
                            if let Some(tp) = node.child_by_field_name("type_parameters") {
                                extract_rust_type_refs(ctx, tp, &trait_id, &name);
                            }
                            extract_where_clauses(ctx, node, &trait_id, &name);
                            type_ids_by_scope
                                .insert((next_scope.to_string(), name.clone()), trait_id.clone());
                            type_ids_by_name
                                .entry(name.clone())
                                .or_default()
                                .push(trait_id.clone());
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
                            let id = ctx.add_node(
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
                            if let Some(ty) = node.child_by_field_name("type") {
                                extract_rust_type_refs(ctx, ty, &id, &name);
                            }
                            if let Some(tp) = node.child_by_field_name("type_parameters") {
                                extract_rust_type_refs(ctx, tp, &id, &name);
                            }
                            extract_where_clauses(ctx, node, &id, &name);
                            continue;
                        }
                    }
                }
                "impl_item" => {
                    if pass == 0 {
                        deferred_impls.push((node, Rc::clone(&next_scope), next_scope_key));
                        continue;
                    }
                    let target_type = node
                        .child_by_field_name("type")
                        .map(|n| strip_rust_generics(&ctx.text(&n)));
                    let trait_name = node
                        .child_by_field_name("trait")
                        .map(|n| strip_rust_generics(&ctx.text(&n)));

                    let owner_id: Rc<str> = target_type
                        .as_deref()
                        .and_then(|t| {
                            let tail = t.rsplit("::").next().unwrap_or(t);
                            type_ids_by_scope
                                .get(&(next_scope.to_string(), t.to_string()))
                                .or_else(|| {
                                    type_ids_by_scope
                                        .get(&(next_scope.to_string(), tail.to_string()))
                                })
                                .or_else(|| {
                                    type_ids_by_name
                                        .get(tail)
                                        .filter(|ids| ids.len() == 1)
                                        .and_then(|ids| ids.first())
                                })
                                .map(|s| Rc::from(s.as_str()))
                        })
                        .unwrap_or_else(|| Rc::clone(&next_scope));

                    let self_name = target_type
                        .as_deref()
                        .map(|t| t.rsplit("::").next().unwrap_or(t))
                        .unwrap_or("");
                    if let Some(tp) = node.child_by_field_name("type_parameters") {
                        extract_rust_type_refs(ctx, tp, &owner_id, self_name);
                    }
                    if let Some(ty_node) = node.child_by_field_name("type") {
                        extract_rust_type_refs(ctx, ty_node, &owner_id, self_name);
                    }
                    extract_where_clauses(ctx, node, &owner_id, self_name);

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
                "function_item" | "function_signature_item" => {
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
                            if let Some(params) = node.child_by_field_name("parameters") {
                                extract_rust_type_refs(ctx, params, &fn_id, &name);
                            }
                            if let Some(ret_node) = node.child_by_field_name("return_type") {
                                extract_rust_type_refs(ctx, ret_node, &fn_id, &name);
                            }
                            if let Some(tp) = node.child_by_field_name("type_parameters") {
                                extract_rust_type_refs(ctx, tp, &fn_id, &name);
                            }
                            extract_where_clauses(ctx, node, &fn_id, &name);
                            next_scope = Rc::from(fn_id);
                            next_enclosing = None;
                            next_scope_key = node.id();
                            children_parent = node.child_by_field_name("body");
                        }
                    }
                }
                "call_expression" => {
                    if let Some(func) = node.child_by_field_name("function") {
                        if let Some(ref_name) = extract_rust_callee(ctx, func) {
                            let is_self_or_path = ref_name.starts_with("self.")
                                || ref_name.starts_with("Self::")
                                || ref_name.contains("::");
                            let tail = ref_name.rsplit(['.', ':']).next().unwrap_or(&ref_name);
                            if is_self_or_path || !RUST_COMMON_CALLS.contains(&tail) {
                                let mut candidates = Vec::new();
                                if let Some((recv, member)) = ref_name.split_once('.') {
                                    if let Some(ty) = var_types.get(next_scope_key, recv) {
                                        candidates.push(format!("{ty}::{member}"));
                                    }
                                }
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
}

fn extract_where_clauses(
    ctx: &mut ExtractContext<'_>,
    node: Node<'_>,
    scope_id: &str,
    self_name: &str,
) {
    let mut wc = node.walk();
    for ch in node.named_children(&mut wc) {
        if ch.kind() == "where_clause" {
            extract_rust_type_refs(ctx, ch, scope_id, self_name);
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
    let reexport = is_pub(&node);
    let mut paths: Vec<(String, String, String)> = Vec::new();
    collect_use_paths(ctx, arg, "", &mut paths);
    for (spec, imported, local) in paths {
        let is_ns = imported == "*";
        if reexport {
            ctx.add_reexport(&spec, &imported, &local, false, is_ns, line);
        } else {
            ctx.add_import(&spec, &imported, &local, false, is_ns, line);
        }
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
    let clean = raw
        .trim()
        .trim_start_matches('&')
        .trim();
    let without_turbo = clean.replace("::<", "<");
    let mut out = String::with_capacity(without_turbo.len());
    let mut depth = 0usize;
    let mut prev = '\0';
    for ch in without_turbo.chars() {
        match ch {
            '<' => depth += 1,
            '>' if depth > 0 && prev != '-' => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
        prev = ch;
    }
    let trimmed = out.trim();
    // Strip leading lifetime/mut tokens from `&'a mut Foo`.
    let stripped = trimmed
        .strip_prefix("mut ")
        .unwrap_or(trimmed)
        .trim();
    if stripped.starts_with('\'') {
        let rest = stripped
            .split_once(char::is_whitespace)
            .map(|(_, r)| r.trim())
            .unwrap_or(stripped);
        rest.strip_prefix("mut ").unwrap_or(rest).trim().to_string()
    } else {
        stripped.to_string()
    }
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

fn collect_rust_var_types(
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
        if matches!(node.kind(), "function_item" | "function_signature_item") {
            let key = node.id();
            if key != scope {
                result.parent.insert(key, scope);
            }
            current_scope = key;
        }
        match node.kind() {
            "let_declaration" => {
                if let Some(pattern) = node.child_by_field_name("pattern") {
                    if pattern.kind() == "identifier" {
                        let var = ctx.text(&pattern).to_string();
                        if var != "_" {
                            let ty = node
                                .child_by_field_name("type")
                                .map(|t| strip_rust_generics(&ctx.text(&t)))
                                .or_else(|| {
                                    node.child_by_field_name("value")
                                        .and_then(|v| infer_rust_expr_type(ctx, v))
                                });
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
            }
            "parameter" => {
                if let (Some(pattern), Some(ty)) = (
                    node.child_by_field_name("pattern"),
                    node.child_by_field_name("type"),
                ) {
                    if pattern.kind() == "identifier" {
                        let var = ctx.text(&pattern).to_string();
                        let ty = strip_rust_generics(&ctx.text(&ty));
                        if !var.is_empty() && !ty.is_empty() {
                            result
                                .by_scope
                                .entry(current_scope)
                                .or_default()
                                .insert(var, ty);
                        }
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

fn infer_rust_expr_type(ctx: &ExtractContext<'_>, expr: Node<'_>) -> Option<String> {
    match expr.kind() {
        "identifier" => {
            let name = ctx.text(&expr);
            if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                Some(name.to_string())
            } else {
                None
            }
        }
        "struct_expression" => expr
            .child_by_field_name("name")
            .map(|n| strip_rust_generics(&ctx.text(&n)))
            .filter(|s| !s.is_empty()),
        "call_expression" => {
            let func = expr.child_by_field_name("function")?;
            let raw = strip_rust_generics(&ctx.text(&func));
            let parts: Vec<&str> = raw
                .split("::")
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() >= 2 && matches!(*parts.last()?, "new" | "default") {
                Some(parts[parts.len() - 2].to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn extract_rust_type_refs(
    ctx: &mut ExtractContext<'_>,
    root: Node<'_>,
    scope_id: &str,
    self_name: &str,
) {
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        match cur.kind() {
            "type_identifier" => {
                let name = ctx.text(&cur);
                if name.len() > 1
                    && name != self_name
                    && !RUST_TYPE_BUILTINS.contains(&name.as_str())
                {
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
            "scoped_type_identifier" => {
                let raw = strip_rust_generics(&ctx.text(&cur));
                let tail = raw.rsplit("::").next().unwrap_or(&raw).trim();
                if tail.len() > 1 && tail != self_name && !RUST_TYPE_BUILTINS.contains(&tail) {
                    ctx.add_ref(
                        scope_id,
                        &raw,
                        EdgeKind::References,
                        ctx.line_of(&cur),
                        ctx.col_of(&cur),
                        Vec::new(),
                    );
                }
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    if matches!(ch.kind(), "type_arguments" | "generic_type") {
                        stack.push(ch);
                    }
                }
            }
            "attribute_item" | "block" => {}
            _ => {
                let mut c = cur.walk();
                for ch in cur.named_children(&mut c) {
                    stack.push(ch);
                }
            }
        }
    }
}
