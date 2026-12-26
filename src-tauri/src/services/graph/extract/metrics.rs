use tree_sitter::Node;

use super::super::types::{NodeKind, NodeMetrics};

const MAX_AST_DEPTH: usize = 128;

pub fn compute_node_ast_metrics(
    kind: NodeKind,
    name: &str,
    ts_node: &Node<'_>,
    source: &[u8],
) -> NodeMetrics {
    let sloc = count_sloc(ts_node, source);

    if !kind.is_callable() {
        return NodeMetrics {
            sloc,
            ..NodeMetrics::default()
        };
    }

    let fn_node = unwrap_callable_node(*ts_node);
    let param_count = count_parameters(&fn_node, source);

    let mut walker = ComplexityWalker {
        source,
        fn_name: name,
        cyclomatic: 1,
        cognitive: 0,
        max_nesting: 0,
        saw_recursion: false,
    };

    let mut cursor = fn_node.walk();
    for child in fn_node.children(&mut cursor) {
        if is_parameter_container(child.kind()) {
            continue;
        }
        walker.visit(child, 0, None, 0);
    }

    NodeMetrics {
        sloc,
        cyclomatic: walker.cyclomatic,
        cognitive: walker.cognitive,
        max_nesting: walker.max_nesting,
        param_count,
        symbol_count: 1,
        total_cyclomatic: walker.cyclomatic,
        total_cognitive: walker.cognitive,
        ..NodeMetrics::default()
    }
}

pub fn compute_file_script_metrics(root: &Node<'_>, source: &[u8]) -> NodeMetrics {
    let sloc = count_sloc(root, source);
    let mut walker = ComplexityWalker {
        source,
        fn_name: "",
        cyclomatic: 1,
        cognitive: 0,
        max_nesting: 0,
        saw_recursion: false,
    };
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        walker.visit(child, 0, None, 0);
    }
    if walker.cyclomatic == 1 && walker.cognitive == 0 {
        NodeMetrics {
            sloc,
            ..NodeMetrics::default()
        }
    } else {
        NodeMetrics {
            sloc,
            cyclomatic: walker.cyclomatic,
            cognitive: walker.cognitive,
            max_nesting: walker.max_nesting,
            total_cyclomatic: walker.cyclomatic,
            total_cognitive: walker.cognitive,
            ..NodeMetrics::default()
        }
    }
}

pub fn count_sloc(node: &Node<'_>, source: &[u8]) -> i64 {
    let start = node.start_byte().min(source.len());
    let end = node.end_byte().min(source.len());
    if start >= end {
        return 0;
    }

    let mut comment_ranges: Vec<(usize, usize)> = Vec::new();
    collect_comment_ranges(*node, &mut comment_ranges, 0);
    comment_ranges.sort_unstable_by_key(|r| r.0);

    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(comment_ranges.len());
    for (cs, ce) in comment_ranges {
        if let Some(last) = merged.last_mut() {
            if cs <= last.1 {
                last.1 = last.1.max(ce);
                continue;
            }
        }
        merged.push((cs, ce));
    }

    let slice = &source[start..end];
    let mut sloc = 0i64;
    let mut line_has_code = false;
    let mut comment_idx = 0usize;

    for (rel_idx, &b) in slice.iter().enumerate() {
        let abs_idx = start + rel_idx;
        if b == b'\n' {
            if line_has_code {
                sloc += 1;
                line_has_code = false;
            }
            continue;
        }
        if line_has_code || b.is_ascii_whitespace() {
            continue;
        }
        while comment_idx < merged.len() && merged[comment_idx].1 <= abs_idx {
            comment_idx += 1;
        }
        let in_comment = comment_idx < merged.len()
            && abs_idx >= merged[comment_idx].0
            && abs_idx < merged[comment_idx].1;
        if !in_comment {
            line_has_code = true;
        }
    }
    if line_has_code {
        sloc += 1;
    }
    sloc
}

fn collect_comment_ranges(node: Node<'_>, out: &mut Vec<(usize, usize)>, depth: usize) {
    if depth > MAX_AST_DEPTH {
        return;
    }
    let kind = node.kind();
    if kind.contains("comment") {
        out.push((node.start_byte(), node.end_byte()));
        return;
    }
    if node.child_count() == 0 {
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_comment_ranges(child, out, depth + 1);
    }
}

fn unwrap_callable_node<'a>(node: Node<'a>) -> Node<'a> {
    if matches!(
        node.kind(),
        "variable_declarator" | "pair" | "assignment_expression" | "public_field_definition"
    ) {
        if let Some(val) = node
            .child_by_field_name("value")
            .or_else(|| node.child_by_field_name("right"))
        {
            if is_callable_ast_kind(val.kind()) {
                return val;
            }
        }
    }
    node
}

fn is_callable_ast_kind(kind: &str) -> bool {
    matches!(
        kind,
        "arrow_function"
            | "function_expression"
            | "function_declaration"
            | "generator_function"
            | "generator_function_declaration"
            | "method_definition"
            | "function_item"
            | "function_definition"
            | "method_declaration"
            | "constructor_declaration"
            | "local_function_statement"
            | "closure_expression"
            | "lambda"
            | "lambda_expression"
    )
}

fn is_parameter_container(kind: &str) -> bool {
    matches!(
        kind,
        "formal_parameters" | "parameters" | "parameter_list" | "lambda_parameters"
    )
}

fn find_parameter_list<'a>(node: &Node<'a>) -> Option<Node<'a>> {
    if let Some(p) = node.child_by_field_name("parameters") {
        return Some(p);
    }
    if let Some(decl) = node.child_by_field_name("declarator") {
        return find_declarator_params(decl, 0);
    }
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find(|child| is_parameter_container(child.kind()));
    found
}

fn find_declarator_params<'a>(node: Node<'a>, depth: usize) -> Option<Node<'a>> {
    if depth > 12 {
        return None;
    }
    if node.kind() == "function_declarator" {
        if let Some(p) = node.child_by_field_name("parameters") {
            return Some(p);
        }
    }
    if let Some(inner) = node.child_by_field_name("declarator") {
        if let Some(found) = find_declarator_params(inner, depth + 1) {
            return Some(found);
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "function_declarator" {
            if let Some(p) = child.child_by_field_name("parameters") {
                return Some(p);
            }
        }
    }
    None
}

fn count_parameters(fn_node: &Node<'_>, source: &[u8]) -> i64 {
    let Some(param_list) = find_parameter_list(fn_node) else {
        if fn_node.child_by_field_name("parameter").is_some() {
            return 1;
        }
        return 0;
    };

    let mut count = 0i64;
    let mut first_param = true;
    let mut cursor = param_list.walk();
    for child in param_list.named_children(&mut cursor) {
        let kind = child.kind();
        if kind.contains("comment") || kind == "self_parameter" || kind == "this_parameter" {
            continue;
        }
        let text = child.utf8_text(source).unwrap_or("").trim();
        if text == "void" || text.is_empty() {
            continue;
        }
        if first_param && matches!(text, "self" | "cls" | "&self" | "&mut self" | "mut self") {
            first_param = false;
            continue;
        }
        first_param = false;
        count += 1;
    }
    count
}

struct ComplexityWalker<'a> {
    source: &'a [u8],
    fn_name: &'a str,
    cyclomatic: i64,
    cognitive: i64,
    max_nesting: i64,
    saw_recursion: bool,
}

impl<'a> ComplexityWalker<'a> {
    fn record_nesting(&mut self, next_nesting: i64) {
        if next_nesting > self.max_nesting {
            self.max_nesting = next_nesting;
        }
    }

    fn visit(
        &mut self,
        node: Node<'_>,
        nesting: i64,
        parent_logic_op: Option<&'static str>,
        depth: usize,
    ) {
        if depth > MAX_AST_DEPTH {
            return;
        }

        let kind = node.kind();
        if kind.contains("comment") {
            return;
        }

        match kind {
            "if_statement" | "if_expression" => {
                self.cyclomatic += 1;
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_if_children(node, nesting, depth);
                return;
            }
            "elif_clause" | "else_if_clause" => {
                self.cyclomatic += 1;
                self.cognitive += 1;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "else_clause" => {
                if let Some(else_if) = direct_else_if_child(node) {
                    self.cyclomatic += 1;
                    self.cognitive += 1;
                    self.record_nesting(nesting + 1);
                    self.visit_if_children(else_if, nesting, depth + 1);
                    return;
                }
                self.cognitive += 1;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "for_statement"
            | "for_in_statement"
            | "for_of_statement"
            | "for_expression"
            | "for_range_loop"
            | "enhanced_for_statement"
            | "foreach_statement"
            | "for_each_statement"
            | "while_statement"
            | "while_expression"
            | "do_statement"
            | "loop_expression" => {
                self.cyclomatic += 1;
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "for_in_clause" => {
                self.cyclomatic += 1;
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "if_clause" => {
                self.cyclomatic += 1;
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "switch_statement" | "switch_expression" | "match_expression" | "match_statement" => {
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "switch_case"
            | "case_clause"
            | "case_statement"
            | "switch_section"
            | "switch_expression_arm"
            | "match_arm" => {
                if !is_default_switch_arm(node, self.source) {
                    self.cyclomatic += 1;
                }
                if has_match_guard(node) {
                    self.cyclomatic += 1;
                }
                self.visit_children(node, nesting, None, depth);
                return;
            }
            "catch_clause" | "except_clause" => {
                self.cyclomatic += 1;
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "ternary_expression" | "conditional_expression" => {
                self.cyclomatic += 1;
                self.cognitive += 1 + nesting;
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "binary_expression" | "boolean_operator" | "logical_expression" => {
                if let Some(op) = logical_operator_of(node, self.source) {
                    self.cyclomatic += 1;
                    if parent_logic_op != Some(op) {
                        self.cognitive += 1;
                    }
                    self.visit_children(node, nesting, Some(op), depth);
                    return;
                }
                self.visit_children(node, nesting, None, depth);
                return;
            }
            "goto_statement" => {
                self.cognitive += 1;
                return;
            }
            "break_statement" | "continue_statement" | "break_expression" | "continue_expression" => {
                if has_jump_label(node) {
                    self.cognitive += 1;
                }
                return;
            }
            "arrow_function"
            | "function_expression"
            | "closure_expression"
            | "lambda"
            | "lambda_expression"
            | "anonymous_method_expression" => {
                self.record_nesting(nesting + 1);
                self.visit_children(node, nesting + 1, None, depth);
                return;
            }
            "call_expression" | "call" | "invocation_expression" | "method_invocation" => {
                if !self.saw_recursion && !self.fn_name.is_empty() && is_direct_self_call(node, self.fn_name, self.source) {
                    self.saw_recursion = true;
                    self.cognitive += 1;
                }
                self.visit_children(node, nesting, None, depth);
                return;
            }
            _ => {}
        }

        self.visit_children(node, nesting, None, depth);
    }

    fn visit_if_children(&mut self, if_node: Node<'_>, outer_nesting: i64, depth: usize) {
        let condition_id = if_node.child_by_field_name("condition").map(|n| n.id());
        let alternative_id = if_node.child_by_field_name("alternative").map(|n| n.id());

        let mut cursor = if_node.walk();
        for child in if_node.children(&mut cursor) {
            let ck = child.kind();
            if Some(child.id()) == condition_id
                || matches!(ck, "elif_clause" | "else_if_clause" | "else_clause")
            {
                self.visit(child, outer_nesting, None, depth + 1);
            } else if Some(child.id()) == alternative_id {
                if matches!(ck, "if_statement" | "if_expression") {
                    self.cyclomatic += 1;
                    self.cognitive += 1;
                    self.record_nesting(outer_nesting + 1);
                    self.visit_if_children(child, outer_nesting, depth + 1);
                } else {
                    self.cognitive += 1;
                    self.record_nesting(outer_nesting + 1);
                    self.visit(child, outer_nesting + 1, None, depth + 1);
                }
            } else {
                self.visit(child, outer_nesting + 1, None, depth + 1);
            }
        }
    }

    fn visit_children(
        &mut self,
        node: Node<'_>,
        nesting: i64,
        logic_op: Option<&'static str>,
        depth: usize,
    ) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.visit(child, nesting, logic_op, depth + 1);
        }
    }
}

fn direct_else_if_child<'a>(else_node: Node<'a>) -> Option<Node<'a>> {
    let mut cursor = else_node.walk();
    for child in else_node.named_children(&mut cursor) {
        if matches!(child.kind(), "if_statement" | "if_expression") {
            return Some(child);
        }
    }
    None
}

fn logical_operator_of(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    if let Some(op_node) = node.child_by_field_name("operator") {
        let op = op_node.utf8_text(source).unwrap_or("").trim();
        return normalize_logic_op(op);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named() {
            let op = child.utf8_text(source).unwrap_or("").trim();
            if let Some(norm) = normalize_logic_op(op) {
                return Some(norm);
            }
        }
    }
    None
}

fn normalize_logic_op(op: &str) -> Option<&'static str> {
    match op {
        "&&" | "and" => Some("&&"),
        "||" | "or" => Some("||"),
        "??" => Some("??"),
        _ => None,
    }
}

fn is_default_switch_arm(node: Node<'_>, source: &[u8]) -> bool {
    let kind = node.kind();
    let text = node.utf8_text(source).unwrap_or("").trim_start();
    match kind {
        "switch_default" => true,
        "case_statement" | "switch_section" => text.starts_with("default"),
        "match_arm" => {
            if let Some(pat) = node.child_by_field_name("pattern") {
                pat.utf8_text(source).unwrap_or("").trim() == "_"
            } else {
                false
            }
        }
        "switch_expression_arm" => text.starts_with("_ =>") || text.starts_with("_=>"),
        "case_clause" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "case_pattern" {
                    let pt = child.utf8_text(source).unwrap_or("").trim();
                    return pt == "_";
                }
            }
            false
        }
        _ => false,
    }
}

fn has_match_guard(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "match_pattern" | "when_clause" | "case_pattern"
        ) && child.child_by_field_name("condition").is_some()
        {
            return true;
        }
        if child.kind() == "if_clause" || child.kind() == "when_clause" {
            return true;
        }
    }
    false
}

fn has_jump_label(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "statement_identifier" | "label" | "lifetime" | "identifier"
        ) {
            return true;
        }
    }
    false
}

fn is_direct_self_call(node: Node<'_>, fn_name: &str, source: &[u8]) -> bool {
    let callee = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("name"));
    let Some(callee) = callee else {
        return false;
    };
    let text = callee.utf8_text(source).unwrap_or("").trim();
    if text == fn_name {
        return true;
    }
    if let Some(tail) = text.rsplit(['.', ':']).next() {
        if tail == fn_name
            && (text.starts_with("self.")
                || text.starts_with("this.")
                || text.starts_with("Self::"))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::super::extract_file;
    use crate::services::graph::NodeKind;
    use crate::services::ingestion::code_chunker::Language;

    #[test]
    fn computes_cyclomatic_cognitive_nesting_sloc_and_params_across_languages() {
        let ts_src = r#"
// comment-only line should not count in SLOC
export function complexTs(a: number, b: number, c: boolean) {
    if (a > 0 && b > 0 || c) {
        for (let i = 0; i < a; i++) {
            if (i % 2 === 0) {
                return i;
            } else if (i === 3) {
                return -1;
            }
        }
    } else {
        switch (a) {
            case 1: return 10;
            case 2: return 20;
            default: return 0;
        }
    }
    return 0;
}

export function trivialTs(x: number) {
    return x + 1;
}
"#;
        let ts_ext = extract_file("r", "src/a.ts", Language::TypeScript, ts_src);
        let complex = ts_ext
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "complexTs")
            .unwrap();
        let trivial = ts_ext
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "trivialTs")
            .unwrap();
        assert_eq!(complex.metrics.param_count, 3);
        assert!(complex.metrics.cyclomatic >= 8, "cyc={}", complex.metrics.cyclomatic);
        assert!(complex.metrics.cognitive >= 10, "cog={}", complex.metrics.cognitive);
        assert!(complex.metrics.max_nesting >= 3, "nest={}", complex.metrics.max_nesting);
        assert!(complex.metrics.sloc >= 14, "sloc={}", complex.metrics.sloc);
        assert_eq!(trivial.metrics.cyclomatic, 1);
        assert_eq!(trivial.metrics.cognitive, 0);
        assert_eq!(trivial.metrics.max_nesting, 0);
        assert_eq!(trivial.metrics.param_count, 1);

        let py_src = r#"
def nested_py(self, items, flag):
    # comment
    total = 0
    for item in items:
        if item > 0 and flag:
            while item > 1:
                item -= 1
        elif item == 0:
            total += 1
    return total
"#;
        let py_ext = extract_file("r", "src/b.py", Language::Python, py_src);
        let py_fn = py_ext
            .nodes
            .iter()
            .find(|n| n.name == "nested_py")
            .unwrap();
        assert_eq!(py_fn.metrics.param_count, 2);
        assert!(py_fn.metrics.cyclomatic >= 5, "py cyc={}", py_fn.metrics.cyclomatic);
        assert!(py_fn.metrics.cognitive >= 7, "py cog={}", py_fn.metrics.cognitive);
        assert!(py_fn.metrics.max_nesting >= 3, "py nest={}", py_fn.metrics.max_nesting);

        let rs_src = r#"
pub fn rust_fn(n: i32, flag: bool) -> i32 {
    if n <= 0 {
        return 0;
    }
    match n {
        1 => 1,
        2 => 2,
        _ => if flag { rust_fn(n - 1, false) } else { 0 },
    }
}
"#;
        let rs_ext = extract_file("r", "src/c.rs", Language::Rust, rs_src);
        let rs_fn = rs_ext
            .nodes
            .iter()
            .find(|n| n.name == "rust_fn")
            .unwrap();
        assert_eq!(rs_fn.metrics.param_count, 2);
        assert!(rs_fn.metrics.cyclomatic >= 5, "rs cyc={}", rs_fn.metrics.cyclomatic);
        assert!(rs_fn.metrics.cognitive >= 6, "rs cog={}", rs_fn.metrics.cognitive);

        let cpp_src = r#"
int cpp_fn(int a, int b) {
    if (a > 0) {
        for (int i = 0; i < b; ++i) {
            if (i == a) return i;
        }
    }
    return 0;
}
"#;
        let cpp_ext = extract_file("r", "src/d.cpp", Language::Cpp, cpp_src);
        let cpp_fn = cpp_ext
            .nodes
            .iter()
            .find(|n| n.name == "cpp_fn")
            .unwrap();
        assert_eq!(cpp_fn.metrics.param_count, 2);
        assert!(cpp_fn.metrics.cyclomatic >= 4);
        assert!(cpp_fn.metrics.max_nesting >= 3);

        let java_src = r#"
class Calc {
    int run(int x, int y) {
        if (x > 0) {
            return x;
        } else if (y > 0) {
            return y;
        } else {
            return 0;
        }
    }
}
"#;
        let java_ext = extract_file("r", "src/Calc.java", Language::Java, java_src);
        let java_m = java_ext.nodes.iter().find(|n| n.name == "run").unwrap();
        assert_eq!(java_m.metrics.param_count, 2);
        assert_eq!(java_m.metrics.cyclomatic, 3);
        assert_eq!(java_m.metrics.cognitive, 3);
        assert_eq!(java_m.metrics.max_nesting, 1);

        let cs_src = r#"
public class Svc {
    public int Check(int a, int b, int c) {
        if (a > 0) {
            foreach (var x in new[] { b, c }) {
                if (x > 0) return x;
            }
        }
        return 0;
    }
}
"#;
        let cs_ext = extract_file("r", "src/Svc.cs", Language::CSharp, cs_src);
        let cs_m = cs_ext.nodes.iter().find(|n| n.name == "Check").unwrap();
        assert_eq!(cs_m.metrics.param_count, 3);
        assert!(cs_m.metrics.cyclomatic >= 4);
        assert!(cs_m.metrics.max_nesting >= 3);
    }
}
