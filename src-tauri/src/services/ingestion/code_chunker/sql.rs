//! SQL chunker. Direct port of `chunk_code_sql.py`.
//!
//! Multi-phase pipeline:
//! 1. tree-sitter extracts what it can parse (Phase 1 of the Python code).
//! 2. Each chunk is regex re-split to recover DDL the tree-sitter fragment
//!    may have buried inside an ERROR node (Phase 2).
//! 3. The remainder text is regex-split too (Phase 3).
//! 4. ALTER TABLE chunks are merged per `object_name` (Phase 4).
//! 5. Junk chunks with unrecognized statement types are filtered (Phase 5).

use regex::Regex;
use tree_sitter::Node;

use super::helpers::{
    build_remainder_code, byte_slice_text, collect_dependencies, new_chunk, node_text,
};
use crate::services::ingestion::types::{CodeChunk, CodeChunkKind, SqlFields};

// Tree-sitter statement types that get their own chunk (Phase 1).
const STATEMENT_NODE_TYPES: &[&str] = &[
    "create_table",
    "create_view",
    "create_index",
    "create_function",
    "create_procedure",
    "create_trigger",
    "create_type",
    "create_sequence",
    "create_schema",
    "create_database",
    "create_extension",
    "create_role",
    "create_policy",
    "create_materialized_view",
    "alter_table",
    "alter_view",
    "alter_index",
    "alter_schema",
    "alter_sequence",
    "alter_type",
    "alter_role",
    "alter_policy",
    "alter_database",
    "alter_materialized_view",
    "drop_table",
    "drop_view",
    "drop_index",
    "drop_function",
    "drop_procedure",
    "drop_type",
    "drop_extension",
    "drop_sequence",
    "drop_schema",
    "drop_database",
    "drop_role",
    "drop_materialized_view",
    "insert",
    "select",
    "update",
    "delete",
    "merge",
    "grant",
    "revoke",
    "transaction",
];

// Regex pattern that finds a position where a SQL DDL object begins.
//
// The Python original uses a zero-width lookahead (`(?=(?:CREATE ... |ALTER
// ... |...)`) so the regex consumes only `^|\n\s*` and the matched position
// aligns with the DDL keyword. The Rust `regex` crate doesn't support
// lookahead, so we restructure the pattern to actually consume the DDL
// keyword and use capture group 2 (`m.get(2)`) to recover the true DDL
// start byte. Capture group 1 is the leading whitespace; group 2 is the
// DDL prefix itself.
fn sql_object_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)(?:^|\n)(\s*)((?:CREATE\s+(?:OR\s+REPLACE\s+)?(?:PUBLIC\s+)?(?:MATERIALIZED\s+VIEW|UNIQUE\s+INDEX|TABLE|VIEW|INDEX|FUNCTION|PROCEDURE|TRIGGER|TYPE\s+BODY|TYPE|SEQUENCE|SCHEMA|DATABASE|EXTENSION|ROLE|POLICY|TABLESPACE|SYNONYM|PACKAGE\s+BODY|PACKAGE)\b|CREATE\s+(?:VIRTUAL\s+)?TABLE\b|CREATE\s+PROCEDURE\S|ALTER\s+(?:TABLE|VIEW|INDEX|SCHEMA|SEQUENCE|TYPE|ROLE|POLICY|DATABASE|MATERIALIZED\s+VIEW)\b|DROP\s+(?:TABLE|VIEW|FUNCTION|PROCEDURE|INDEX|TYPE|SEQUENCE|EXTENSION|SCHEMA|TRIGGER|DATABASE|ROLE|MATERIALIZED\s+VIEW)\b|GRANT\s|REVOKE\s))",
        )
        .expect("sql_object_re must compile")
    })
}

fn dollar_tag_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\$(?:[A-Za-z_]\w*)?\$").expect("dollar tag regex must compile"))
}

pub fn extract_dependencies<'a>(root: Node<'a>, source: &[u8]) -> Vec<String> {
    collect_dependencies(root, |node, deps| {
        let follows_references = node.kind() == "object_reference"
            && prev_named_sibling(&node).is_some_and(|prev| prev.kind() == "keyword_references");
        if follows_references {
            if let Some(name) = extract_object_name(&node, source) {
                deps.push(name);
            }
        }
    })
}

fn prev_named_sibling<'a>(node: &Node<'a>) -> Option<Node<'a>> {
    let parent = node.parent()?;
    let mut cursor = parent.walk();
    let mut prev: Option<Node<'a>> = None;
    for child in parent.children(&mut cursor) {
        if child == *node {
            return prev;
        }
        if child.is_named() {
            prev = Some(child);
        }
    }
    None
}

fn strip_brackets(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('[') && trimmed.ends_with(']'))
            || (trimmed.starts_with('`') && trimmed.ends_with('`'))
            || (trimmed.starts_with('"') && trimmed.ends_with('"')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

/// First table `object_reference` in pre-order: one whose parent is a
/// `relation`/`from`/statement node, not a `field` (`u.username`) or
/// `invocation` (`COUNT(...)`) — those reuse the kind for column prefixes.
fn find_first_object_reference<'a>(node: &Node<'a>) -> Option<Node<'a>> {
    if node.kind() == "object_reference" {
        let parent_kind = node.parent().map(|p| p.kind());
        if !matches!(parent_kind, Some("field") | Some("invocation")) {
            return Some(*node);
        }
    }
    for i in 0..node.child_count() as u32 {
        if let Some(child) = node.child(i) {
            if let Some(found) = find_first_object_reference(&child) {
                return Some(found);
            }
        }
    }
    None
}

/// `REFERENCES <name>` targets in `code`, de-duplicated in order — the
/// per-statement counterpart of [`extract_dependencies`].
fn infer_reference_deps(code: &str) -> Vec<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)\bREFERENCES\s+([^\s(]+)").unwrap());
    let mut deps = Vec::new();
    let mut quoted = None;
    for caps in re.captures_iter(code) {
        if inside_spans(
            caps.get(0).unwrap().start(),
            quoted.get_or_insert_with(|| find_quoted_spans(code)),
        ) {
            continue;
        }
        let dep = caps[1]
            .trim_end_matches([';', ',', ')'])
            .replace(['[', ']', '`', '"'], "");
        if !dep.is_empty() && !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    deps
}

fn identifier_children<'a>(obj_ref: &Node<'a>) -> Vec<Node<'a>> {
    let mut cursor = obj_ref.walk();
    let identifiers = obj_ref
        .children(&mut cursor)
        .filter(|c| c.kind() == "identifier")
        .collect();
    identifiers
}

/// Whole text of `obj_ref` without brackets, or `None` when empty.
fn raw_object_name<'a>(obj_ref: &Node<'a>, source: &[u8]) -> Option<String> {
    let raw = strip_brackets(&node_text(obj_ref, source));
    if raw.is_empty() {
        None
    } else {
        Some(raw)
    }
}

fn extract_object_name<'a>(obj_ref: &Node<'a>, source: &[u8]) -> Option<String> {
    let identifiers = identifier_children(obj_ref);
    if identifiers.is_empty() {
        return raw_object_name(obj_ref, source);
    }
    Some(
        identifiers
            .iter()
            .map(|n| strip_brackets(&node_text(n, source)))
            .collect::<Vec<_>>()
            .join("."),
    )
}

fn extract_schema_and_name<'a>(
    obj_ref: &Node<'a>,
    source: &[u8],
) -> (Option<String>, Option<String>) {
    let identifiers = identifier_children(obj_ref);
    if identifiers.len() >= 2 {
        let schema = strip_brackets(&node_text(&identifiers[0], source));
        let name = strip_brackets(&node_text(identifiers.last().unwrap(), source));
        (Some(schema), Some(name))
    } else if identifiers.len() == 1 {
        (
            None,
            Some(strip_brackets(&node_text(&identifiers[0], source))),
        )
    } else {
        (None, raw_object_name(obj_ref, source))
    }
}

fn get_statement_label(node_type: &str) -> String {
    node_type.replace('_', " ").to_uppercase()
}

pub fn extract_chunks<'a>(
    node: Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    database_name: Option<&str>,
) -> Vec<CodeChunk> {
    let mut raw_chunks: Vec<(CodeChunk, bool)> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    extract_chunks_impl(
        &node,
        source,
        file_path,
        deps,
        database_name,
        &mut raw_chunks,
        &mut spans,
    );

    // Phase 2: regex re-split each chunk to recover DDL buried inside. Junk
    // ERROR-node chunks with nothing recognizable are dropped.
    let mut resplit: Vec<CodeChunk> = Vec::new();
    for (chunk, is_error) in raw_chunks {
        let sub = regex_split_sql_text(&chunk.code, file_path, deps, database_name, is_error);
        if is_error || sub.len() > 1 {
            resplit.extend(sub);
        } else {
            resplit.push(chunk);
        }
    }

    // Phase 3: regex-split the remainder (tree-sitter didn't touch this).
    let remainder_code = build_remainder_code(source, &spans);
    if !remainder_code.trim().is_empty() {
        resplit.extend(regex_split_sql_text(
            &remainder_code,
            file_path,
            deps,
            database_name,
            false,
        ));
    }

    // Phase 4: merge ALTER TABLE chunks by object_name.
    let merged = merge_alter_table_chunks(resplit, file_path, deps, database_name);

    // Phase 5: filter junk chunks.
    filter_junk_chunks(merged)
}

/// Collect statement chunks and root-level ERROR chunks (flagged `true`).
fn extract_chunks_impl<'a>(
    node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    deps: &[String],
    database_name: Option<&str>,
    chunks: &mut Vec<(CodeChunk, bool)>,
    spans: &mut Vec<(usize, usize)>,
) {
    if node.kind() == "statement" {
        let mut cursor = node.walk();
        let mut primary: Option<Node<'a>> = None;
        for child in node.named_children(&mut cursor) {
            let ck = child.kind();
            if STATEMENT_NODE_TYPES.contains(&ck) {
                primary = Some(child);
                break;
            }
        }
        if let Some(inner) = primary {
            let end = statement_end(node);
            let chunk = statement_chunk(node, &inner, source, file_path, deps, database_name, end);
            chunks.push((chunk, false));
            spans.push((node.start_byte(), end));
            return;
        }
    }

    // ERROR at root level (T-SQL procedures with @ params, Oracle PL/SQL blocks).
    if node.kind() == "ERROR" {
        if let Some(parent) = node.parent() {
            if parent.kind() == "program" {
                let end = node.end_byte();
                let chunk = inferred_chunk(
                    byte_slice_text(source, node.start_byte(), end),
                    file_path,
                    deps,
                    database_name,
                );
                chunks.push((chunk, true));
                spans.push((node.start_byte(), end));
                return;
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        extract_chunks_impl(
            &child,
            source,
            file_path,
            deps,
            database_name,
            chunks,
            spans,
        );
    }
}

/// End byte of a statement, including a trailing `;` sibling.
fn statement_end<'a>(stmt_node: &Node<'a>) -> usize {
    match stmt_node.next_sibling() {
        Some(next_sib) if next_sib.kind() == ";" => next_sib.end_byte(),
        _ => stmt_node.end_byte(),
    }
}

pub(super) fn parse_script(
    parser: &mut tree_sitter::Parser,
    text: &str,
    file_path: &str,
    database_name: Option<&str>,
) -> Vec<CodeChunk> {
    static BATCH: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let batch = BATCH.get_or_init(|| Regex::new(r"(?im)^[ \t]*(GO|/)[ \t]*\r?$").unwrap());
    let mut chunks = Vec::new();
    let mut start = 0;
    let quoted = find_quoted_spans(text);
    for delimiter in batch.find_iter(text) {
        if inside_spans(delimiter.start(), &quoted) {
            continue;
        }
        let segment = text[start..delimiter.start()]
            .trim()
            .trim_start_matches('\u{feff}')
            .trim();
        start = delimiter.end();
        let kind = infer_statement_type(segment);
        if matches!(
            kind.strip_prefix("CREATE OR REPLACE ")
                .or_else(|| kind.strip_prefix("CREATE ")),
            Some("PROCEDURE" | "FUNCTION" | "TRIGGER" | "PACKAGE BODY" | "TYPE BODY")
        ) || (kind == "CREATE VIEW" && delimiter.as_str().trim().eq_ignore_ascii_case("GO"))
        {
            chunks.push(inferred_chunk(
                segment.to_string(),
                file_path,
                &[],
                database_name,
            ));
        } else {
            parse_segment(
                parser,
                segment,
                file_path,
                database_name,
                &mut chunks,
                delimiter.as_str().trim() == "/",
            );
        }
    }
    parse_segment(
        parser,
        &text[start..],
        file_path,
        database_name,
        &mut chunks,
        false,
    );
    merge_alter_table_chunks(chunks, file_path, &[], database_name)
}

fn parse_segment(
    parser: &mut tree_sitter::Parser,
    text: &str,
    file_path: &str,
    database_name: Option<&str>,
    chunks: &mut Vec<CodeChunk>,
    slash_terminated: bool,
) {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?im)\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:FUNCTION|PROCEDURE|TRIGGER)\b|^(?:GRANT|REVOKE)\b")
            .expect("routine create regex must compile")
    });
    let mut parse = |segment: &str, chunks: &mut Vec<CodeChunk>| {
        if !segment.trim().is_empty() {
            if let Some(tree) = parser.parse(segment, None) {
                chunks.extend(extract_chunks(
                    tree.root_node(),
                    segment.as_bytes(),
                    file_path,
                    &[],
                    database_name,
                ));
            }
        }
    };
    let mut start = 0;
    let mut pos = 0;
    let quoted = find_quoted_spans(text);
    while let Some(m) = re.find_at(text, pos) {
        pos = m.end();
        if inside_spans(m.start(), &quoted) {
            continue;
        }
        let end = if slash_terminated && matches!(text.as_bytes()[m.start()], b'C' | b'c') {
            Some(text.len())
        } else {
            routine_end(text, pos, &quoted)
        };
        if let Some(end) = end {
            parse(&text[start..m.start()], chunks);
            pos = end;
            chunks.push(inferred_chunk(
                text[m.start()..pos].to_string(),
                file_path,
                &[],
                database_name,
            ));
            start = pos;
        }
    }
    parse(&text[start..], chunks);
}

fn routine_end(text: &str, start: usize, quoted: &[(usize, usize)]) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0;
    let mut quoted_body = false;
    let mut quotes = quoted[quoted.partition_point(|&(_, end)| end <= start)..]
        .iter()
        .peekable();
    let mut i = start;
    while i < bytes.len() {
        if let Some(&&(begin, end)) = quotes.peek() {
            if i == begin {
                quoted_body |= bytes[i] == b'$';
                i = end;
                quotes.next();
                continue;
            }
        }
        match bytes[i] {
            b';' if depth == 0 => return Some(i + 1),
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let word_start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &text[word_start..i];
                if depth == 0 && word.eq_ignore_ascii_case("CREATE") {
                    return None;
                }
                if word.eq_ignore_ascii_case("BEGIN") {
                    if !matches!(
                        next_word(bytes, i).as_deref(),
                        Some("TRAN") | Some("TRANSACTION")
                    ) {
                        depth += 1;
                    }
                } else if word.eq_ignore_ascii_case("CASE") && depth > 0 {
                    depth += 1;
                } else if word.eq_ignore_ascii_case("END") && depth > 0 {
                    let next = next_word(bytes, i);
                    if !matches!(next.as_deref(), Some("IF" | "LOOP" | "WHILE" | "REPEAT")) {
                        depth -= 1;
                        if next.as_deref() == Some("CASE") {
                            i = text.len() - text[i..].trim_start().len() + 4;
                        }
                        if depth == 0 {
                            let tail = text[i..].trim_start();
                            let end = text.len() - tail.len();
                            if tail.starts_with(';') {
                                return Some(end + 1);
                            } else if tail.starts_with("$$") || tail.starts_with("//") {
                                return Some(end + 2);
                            } else if let Some(label_end) = optional_end_label(bytes, end) {
                                let after_label = text[label_end..].trim_start();
                                let after_pos = text.len() - after_label.len();
                                if after_label.starts_with(';') {
                                    return Some(after_pos + 1);
                                } else if after_label.starts_with("$$")
                                    || after_label.starts_with("//")
                                {
                                    return Some(after_pos + 2);
                                }
                                return Some(label_end);
                            } else {
                                return Some(i);
                            }
                        }
                    }
                }
                continue;
            }
            _ => i += 1,
        }
    }
    quoted_body.then_some(text.trim_end().len())
}

/// Next word after byte `i` (skipping whitespace), uppercased, if any.
fn next_word(bytes: &[u8], mut i: usize) -> Option<String> {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        let s = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        return Some(String::from_utf8_lossy(&bytes[s..i]).to_uppercase());
    }
    None
}

/// If `bytes[pos..]` starts with an optional routine label (e.g. `END proc_name;`)
/// followed by a terminator, return the byte offset right after the label.
fn optional_end_label(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos < bytes.len() && (bytes[pos].is_ascii_alphabetic() || bytes[pos] == b'_') {
        let mut j = pos;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'$')
        {
            j += 1;
        }
        let word = String::from_utf8_lossy(&bytes[pos..j]).to_uppercase();
        if !matches!(
            word.as_str(),
            "CREATE" | "ALTER" | "DROP" | "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "BEGIN"
        ) {
            return Some(j);
        }
    }
    None
}

fn statement_chunk<'a>(
    stmt_node: &Node<'a>,
    inner_node: &Node<'a>,
    source: &[u8],
    file_path: &str,
    _deps: &[String],
    database_name: Option<&str>,
    end: usize,
) -> CodeChunk {
    let code = byte_slice_text(source, stmt_node.start_byte(), end);

    let mut schema_name: Option<String> = None;
    let mut object_name: Option<String> = None;
    // Search the whole `statement`: `from` (and its `relation`) is a sibling
    // of `select`/`delete` under `statement`, not a child of the inner node.
    if let Some(obj_ref) = find_first_object_reference(stmt_node) {
        let (s, n) = extract_schema_and_name(&obj_ref, source);
        schema_name = s;
        object_name = n;
    }

    // Per-statement dependencies (REFERENCES targets in this statement only),
    // not the file-wide set.
    let stmt_deps = extract_dependencies(*inner_node, source);

    let mut stmt_label = get_statement_label(inner_node.kind());
    let upper_prefix: String = code
        .split_whitespace()
        .take(5)
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase();
    if stmt_label == "CREATE TABLE" && upper_prefix.starts_with("CREATE VIRTUAL TABLE") {
        stmt_label = "CREATE VIRTUAL TABLE".to_string();
    } else if stmt_label.starts_with("CREATE ") && upper_prefix.starts_with("CREATE OR REPLACE ") {
        stmt_label = format!("CREATE OR REPLACE {}", &stmt_label["CREATE ".len()..]);
    }

    let identifier = object_name
        .clone()
        .unwrap_or_else(|| inner_node.kind().to_string());
    let fields = SqlFields {
        statement_type: Some(stmt_label),
        object_name,
        schema_name,
        database_name: database_name.map(str::to_string),
    };
    sql_chunk(file_path, &identifier, code, &stmt_deps, fields)
}

fn sql_chunk(
    file_path: &str,
    identifier: &str,
    code: String,
    deps: &[String],
    fields: SqlFields,
) -> CodeChunk {
    new_chunk(
        file_path,
        identifier,
        code,
        "sql_statement",
        deps,
        CodeChunkKind::Sql(fields),
    )
}

/// Chunk whose statement type and object name are inferred from `code`.
fn inferred_chunk(
    code: String,
    file_path: &str,
    _deps: &[String],
    database_name: Option<&str>,
) -> CodeChunk {
    let (schema_name, object_name) = infer_schema_and_object_name(&code);
    let stmt_deps = infer_reference_deps(&code);
    let identifier = object_name.clone().unwrap_or_else(|| "unknown".to_string());
    let fields = SqlFields {
        statement_type: Some(infer_statement_type(&code)),
        object_name,
        schema_name,
        database_name: database_name.map(str::to_string),
    };
    sql_chunk(file_path, &identifier, code, &stmt_deps, fields)
}

fn regex_split_sql_text(
    text: &str,
    file_path: &str,
    deps: &[String],
    database_name: Option<&str>,
    allow_dml_fallback: bool,
) -> Vec<CodeChunk> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let dollar_spans = find_quoted_spans(trimmed);
    let re = sql_object_re();
    let mut positions: Vec<usize> = Vec::new();
    for caps in re.captures_iter(trimmed) {
        if let Some(m) = caps.get(2) {
            let p = m.start();
            if !inside_spans(p, &dollar_spans) {
                positions.push(p);
            }
        }
    }
    if positions.is_empty() {
        if allow_dml_fallback {
            let inferred = infer_statement_type(trimmed);
            if KNOWN_STATEMENT_PREFIXES
                .iter()
                .any(|p| inferred.starts_with(p))
            {
                return vec![inferred_chunk(
                    trimmed.to_string(),
                    file_path,
                    deps,
                    database_name,
                )];
            }
        }
        return Vec::new();
    }
    positions.sort();
    positions.dedup();

    let mut chunks = Vec::new();
    if positions[0] > 0 {
        let leading = trimmed[..positions[0]].trim();
        if !leading.is_empty() {
            let inferred = infer_statement_type(leading);
            if KNOWN_STATEMENT_PREFIXES
                .iter()
                .any(|p| inferred.starts_with(p))
            {
                chunks.push(inferred_chunk(
                    leading.to_string(),
                    file_path,
                    deps,
                    database_name,
                ));
            }
        }
    }
    for (i, start) in positions.iter().enumerate() {
        let end = if i + 1 < positions.len() {
            positions[i + 1]
        } else {
            trimmed.len()
        };
        let segment = trimmed[*start..end].trim();
        if segment.is_empty() {
            continue;
        }
        chunks.push(inferred_chunk(
            segment.to_string(),
            file_path,
            deps,
            database_name,
        ));
    }
    chunks
}

fn find_quoted_spans(text: &str) -> Vec<(usize, usize)> {
    let re = dollar_tag_re();
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"--") || bytes[i..].starts_with(b"/*") {
            let marker = if bytes[i] == b'-' { "\n" } else { "*/" };
            let end = text[i + 2..]
                .find(marker)
                .map_or(bytes.len(), |n| i + 2 + n + marker.len());
            spans.push((i, end));
            i = end;
            continue;
        }
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let start = i;
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == quote && bytes.get(i + 1) == Some(&quote) {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            spans.push((start, i));
            continue;
        }
        if bytes[i] == b'$' {
            if let Some(m) = re.find(&text[i..]) {
                let tag = m.as_str();
                // `DELIMITER $$` is a client directive, not a quoted body.
                if text[..i]
                    .split_whitespace()
                    .next_back()
                    .is_some_and(|w| w.eq_ignore_ascii_case("DELIMITER"))
                    || bytes[..i].last().is_some_and(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'\'' | b';')
                    })
                {
                    i += tag.len();
                    continue;
                }
                let body_start = i + tag.len();
                if let Some(close) = text[tag.len() + i..].find(tag) {
                    let close_byte = body_start + close;
                    i = close_byte + tag.len();
                    spans.push((body_start - tag.len(), i));
                    continue;
                }
            }
        }
        i += 1;
    }
    spans
}

fn inside_spans(pos: usize, spans: &[(usize, usize)]) -> bool {
    spans
        .get(spans.partition_point(|&(_, end)| end <= pos))
        .is_some_and(|&(start, _)| start <= pos)
}

fn merge_alter_table_chunks(
    chunks: Vec<CodeChunk>,
    file_path: &str,
    _deps: &[String],
    database_name: Option<&str>,
) -> Vec<CodeChunk> {
    let mut slots: Vec<Option<CodeChunk>> = Vec::with_capacity(chunks.len());
    let mut groups: Vec<(String, usize, Vec<CodeChunk>)> = Vec::new();

    for chunk in chunks {
        let key = match &chunk.kind {
            CodeChunkKind::Sql(f) if f.statement_type.as_deref() == Some("ALTER TABLE") => {
                let schema = f.schema_name.as_deref().unwrap_or("").to_lowercase();
                let obj = f.object_name.as_deref().unwrap_or("").to_lowercase();
                if schema.is_empty() {
                    obj
                } else {
                    format!("{schema}.{obj}")
                }
            }
            _ => {
                slots.push(Some(chunk));
                continue;
            }
        };
        match groups.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, _, group)) => group.push(chunk),
            None => {
                let slot_idx = slots.len();
                slots.push(None);
                groups.push((key, slot_idx, vec![chunk]));
            }
        }
    }

    for (key, slot_idx, group) in groups {
        let codes: Vec<&str> = group.iter().map(|c| c.code.as_str()).collect();
        let (object_name, schema_name) = match &group[0].kind {
            CodeChunkKind::Sql(f) => (f.object_name.clone(), f.schema_name.clone()),
            _ => (None, None),
        };
        let fields = SqlFields {
            statement_type: Some("ALTER TABLE".to_string()),
            object_name,
            schema_name,
            database_name: database_name.map(str::to_string),
        };
        let joined = codes.join("\n\n");
        let merged_deps = infer_reference_deps(&joined);
        slots[slot_idx] = Some(sql_chunk(file_path, &key, joined, &merged_deps, fields));
    }
    slots.into_iter().flatten().collect()
}

const KNOWN_STATEMENT_PREFIXES: &[&str] = &[
    "CREATE TABLE",
    "CREATE VIRTUAL TABLE",
    "CREATE VIEW",
    "CREATE MATERIALIZED VIEW",
    "CREATE INDEX",
    "CREATE UNIQUE INDEX",
    "CREATE FUNCTION",
    "CREATE PROCEDURE",
    "CREATE TRIGGER",
    "CREATE TYPE",
    "CREATE TYPE BODY",
    "CREATE SEQUENCE",
    "CREATE SCHEMA",
    "CREATE DATABASE",
    "CREATE EXTENSION",
    "CREATE ROLE",
    "CREATE POLICY",
    "CREATE TABLESPACE",
    "CREATE SYNONYM",
    "CREATE PACKAGE",
    "CREATE PACKAGE BODY",
    "CREATE OR REPLACE",
    "ALTER TABLE",
    "ALTER VIEW",
    "ALTER INDEX",
    "ALTER SCHEMA",
    "ALTER SEQUENCE",
    "ALTER TYPE",
    "ALTER ROLE",
    "ALTER POLICY",
    "ALTER DATABASE",
    "ALTER MATERIALIZED VIEW",
    "DROP TABLE",
    "DROP VIEW",
    "DROP FUNCTION",
    "DROP PROCEDURE",
    "DROP INDEX",
    "DROP TYPE",
    "DROP SEQUENCE",
    "DROP EXTENSION",
    "DROP SCHEMA",
    "DROP TRIGGER",
    "DROP DATABASE",
    "DROP ROLE",
    "DROP MATERIALIZED VIEW",
    "INSERT",
    "SELECT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "GRANT",
    "REVOKE",
    "TRANSACTION",
    "START TRANSACTION",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
];

fn filter_junk_chunks(chunks: Vec<CodeChunk>) -> Vec<CodeChunk> {
    chunks
        .into_iter()
        .filter(|c| {
            let stmt = match &c.kind {
                CodeChunkKind::Sql(f) => f.statement_type.as_deref().unwrap_or("").to_uppercase(),
                _ => return true,
            };
            if stmt.trim().is_empty() {
                return false;
            }
            KNOWN_STATEMENT_PREFIXES.iter().any(|p| stmt.starts_with(p))
        })
        .collect()
}

fn infer_statement_type(code: &str) -> String {
    let normalized: String = code
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase();
    let prefixes = [
        "CREATE OR REPLACE MATERIALIZED VIEW",
        "CREATE OR REPLACE PACKAGE BODY",
        "CREATE OR REPLACE PACKAGE",
        "CREATE OR REPLACE PUBLIC SYNONYM",
        "CREATE OR REPLACE SYNONYM",
        "CREATE OR REPLACE TYPE BODY",
        "CREATE OR REPLACE TYPE",
        "CREATE OR REPLACE PROCEDURE",
        "CREATE OR REPLACE FUNCTION",
        "CREATE OR REPLACE TRIGGER",
        "CREATE OR REPLACE UNIQUE INDEX",
        "CREATE OR REPLACE VIEW",
        "CREATE OR REPLACE TABLE",
        "CREATE OR REPLACE INDEX",
        "CREATE OR REPLACE SEQUENCE",
        "CREATE OR REPLACE SCHEMA",
        "CREATE OR REPLACE DATABASE",
        "CREATE OR REPLACE EXTENSION",
        "CREATE OR REPLACE ROLE",
        "CREATE OR REPLACE POLICY",
        "CREATE MATERIALIZED VIEW",
        "CREATE VIRTUAL TABLE",
        "CREATE PACKAGE BODY",
        "CREATE PACKAGE",
        "CREATE TYPE BODY",
        "CREATE TABLESPACE",
        "CREATE UNIQUE INDEX",
        "CREATE PROCEDURE",
        "CREATE FUNCTION",
        "CREATE TABLE",
        "CREATE VIEW",
        "CREATE INDEX",
        "CREATE TRIGGER",
        "CREATE SEQUENCE",
        "CREATE TYPE",
        "CREATE SCHEMA",
        "CREATE DATABASE",
        "CREATE EXTENSION",
        "CREATE ROLE",
        "CREATE POLICY",
        "CREATE SYNONYM",
        "ALTER MATERIALIZED VIEW",
        "ALTER TABLE",
        "ALTER VIEW",
        "ALTER INDEX",
        "ALTER SCHEMA",
        "ALTER SEQUENCE",
        "ALTER TYPE",
        "ALTER ROLE",
        "ALTER POLICY",
        "ALTER DATABASE",
        "DROP MATERIALIZED VIEW",
        "DROP TABLE IF EXISTS",
        "DROP TABLE",
        "DROP VIEW",
        "DROP FUNCTION",
        "DROP PROCEDURE",
        "DROP INDEX",
        "DROP TYPE",
        "DROP SEQUENCE",
        "DROP EXTENSION",
        "DROP SCHEMA",
        "DROP TRIGGER",
        "DROP DATABASE",
        "DROP ROLE",
        "START TRANSACTION",
    ];
    for keyword in prefixes {
        if normalized.starts_with(keyword) {
            if keyword.contains(" IF EXISTS") || keyword.contains(" IF NOT EXISTS") {
                return keyword
                    .split(" IF ")
                    .next()
                    .unwrap_or(keyword)
                    .trim()
                    .to_string();
            }
            return keyword.to_string();
        }
    }
    // Match `CREATE PROCEDUREdbo.Name` no-space quirks.
    static CREATE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let create_re = CREATE_RE.get_or_init(|| {
        Regex::new(r"^CREATE\s+(?:TABLE|VIEW|PROCEDURE|FUNCTION|INDEX|TRIGGER)").unwrap()
    });
    if let Some(m) = create_re.find(&normalized) {
        return m.as_str().trim().to_string();
    }
    let first_token = normalized.split_whitespace().next().unwrap_or("");
    if matches!(
        first_token,
        "INSERT"
            | "SELECT"
            | "UPDATE"
            | "DELETE"
            | "MERGE"
            | "GRANT"
            | "REVOKE"
            | "COMMIT"
            | "ROLLBACK"
            | "SAVEPOINT"
    ) {
        return first_token.to_string();
    }
    let tokens: Vec<&str> = normalized.split_whitespace().take(2).collect();
    if tokens.len() >= 2 {
        tokens.join(" ")
    } else if !tokens.is_empty() {
        tokens[0].to_string()
    } else {
        "UNKNOWN".to_string()
    }
}

fn infer_schema_and_object_name(code: &str) -> (Option<String>, Option<String>) {
    static RES: std::sync::OnceLock<[Regex; 3]> = std::sync::OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            Regex::new(
                r"(?i)^(?:GRANT|REVOKE)\s+.*?\bON\s+(?:ALL\s+(?:TABLES|SEQUENCES|FUNCTIONS)\s+IN\s+SCHEMA\s+|(?:TABLE|VIEW|MATERIALIZED\s+VIEW|SCHEMA|DATABASE|SEQUENCE|FUNCTION|PROCEDURE|TYPE|DOMAIN|FOREIGN\s+TABLE)\s+)?(\S+)",
            )
            .unwrap(),
            Regex::new(
                r"(?i)^(?:CREATE|ALTER|DROP)\s+(?:OR\s+REPLACE\s+)?POLICY(?:\s+IF\s+(?:NOT\s+)?EXISTS)?\s+(\S+)",
            )
            .unwrap(),
            Regex::new(
                r"(?i)^(?:CREATE|ALTER|DROP)\s+(?:OR\s+REPLACE\s+)?(?:PUBLIC\s+)?(?:UNIQUE\s+)?(?:MATERIALIZED\s+VIEW|VIRTUAL\s+TABLE|PACKAGE\s+BODY|TYPE\s+BODY|TABLESPACE|TABLE|VIEW|FUNCTION|PROCEDURE|INDEX|TRIGGER|TYPE|SEQUENCE|SCHEMA|DATABASE|EXTENSION|ROLE|SYNONYM|PACKAGE)(?:\s+IF\s+(?:NOT\s+)?EXISTS)?\s*(\S+)",
            )
            .unwrap(),
        ]
    });
    let stripped = code.trim();
    for re in res {
        if let Some(c) = re.captures(stripped) {
            let raw = c[1].split('(').next().unwrap_or("");
            return parse_qualified_name(raw.trim_end_matches([';', ',']));
        }
    }
    (None, None)
}

fn parse_qualified_name(raw: &str) -> (Option<String>, Option<String>) {
    let clean = raw.replace(['[', ']', '`', '"'], "");
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.len() >= 2 {
        (
            Some(parts[0].to_string()),
            Some(parts.last().unwrap().to_string()),
        )
    } else if let Some(single) = parts.first() {
        if single.is_empty() {
            (None, None)
        } else {
            (None, Some((*single).to_string()))
        }
    } else {
        (None, None)
    }
}
