pub mod c_cpp;
pub mod java_cs;
pub mod metrics;
pub mod python;
pub mod rust_lang;
pub mod ts_js_react;

use std::collections::HashSet;

use sha2::{Digest, Sha256};
use tree_sitter::Node;

use super::ids::{file_node_id, node_id};
use super::types::{
    reference_name_tail, EdgeKind, EdgeProvenance, FileExtraction, GraphEdge, GraphFile,
    GraphImport, GraphNode, NodeKind, RefStatus, UnresolvedRef,
};
use crate::services::ingestion::code_chunker::{parse_source, Language};

pub const JSX_RENDER_MARKER: &str = "jsx-render";

pub fn language_label(lang: Language, file_path: &str) -> &'static str {
    match lang {
        Language::C => "c",
        Language::Cpp => "cpp",
        Language::CSharp => "csharp",
        Language::Java => "java",
        Language::JavaScript => {
            if file_path.ends_with(".jsx") {
                "jsx"
            } else {
                "javascript"
            }
        }
        Language::TypeScript => "typescript",
        Language::TypeScriptTsx => {
            if file_path.ends_with(".jsx") {
                "jsx"
            } else {
                "tsx"
            }
        }
        Language::Rust => "rust",
        Language::Python => "python",
        Language::Sql => "sql",
    }
}

pub fn extract_file(
    repo_name: &str,
    file_path: &str,
    lang: Language,
    source: &str,
) -> FileExtraction {
    if lang == Language::Sql || source.is_empty() {
        return FileExtraction::default();
    }
    let Some(tree) = parse_source(lang, source) else {
        return FileExtraction::default();
    };
    extract_file_from_tree(repo_name, file_path, lang, source, &tree)
}

/// Extract graph nodes/edges from a tree already parsed with `lang`.
pub fn extract_file_from_tree(
    repo_name: &str,
    file_path: &str,
    lang: Language,
    source: &str,
    tree: &tree_sitter::Tree,
) -> FileExtraction {
    if lang == Language::Sql || source.is_empty() {
        return FileExtraction::default();
    }

    let bytes = source.as_bytes();
    let lang_str = language_label(lang, file_path);
    let mut ctx = ExtractContext::new(repo_name, file_path, lang_str, bytes);
    let root = tree.root_node();

    match lang {
        Language::JavaScript | Language::TypeScript | Language::TypeScriptTsx => {
            ts_js_react::extract(&mut ctx, root, matches!(lang, Language::TypeScriptTsx));
        }
        Language::Rust => rust_lang::extract(&mut ctx, root),
        Language::Python => python::extract(&mut ctx, root),
        Language::Java => java_cs::extract_java(&mut ctx, root),
        Language::CSharp => java_cs::extract_csharp(&mut ctx, root),
        Language::C | Language::Cpp => c_cpp::extract(&mut ctx, root),
        Language::Sql => unreachable!("early return above"),
    }

    let has_callable = ctx.nodes.iter().skip(1).any(|n| n.kind.is_callable());
    if let Some(file_node) = ctx.nodes.first_mut() {
        if has_callable {
            file_node.metrics.sloc = metrics::count_sloc(&root, bytes);
        } else {
            file_node.metrics = metrics::compute_file_script_metrics(&root, bytes);
        }
    }

    ctx.finish()
}

pub struct ExtractContext<'a> {
    pub repo_name: String,
    pub file_path: String,
    pub language: String,
    pub source: &'a [u8],
    pub file_id: String,
    pub now_ms: i64,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub imports: Vec<GraphImport>,
    pub unresolved_refs: Vec<UnresolvedRef>,
    seen_nodes: HashSet<String>,
    seen_refs: HashSet<(String, String, EdgeKind, i64, i64, bool)>,
}

impl<'a> ExtractContext<'a> {
    pub fn new(repo_name: &str, file_path: &str, language: &str, source: &'a [u8]) -> Self {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let fid = file_node_id(repo_name, file_path);
        let file_name = file_path
            .rsplit('/')
            .next()
            .unwrap_or(file_path)
            .to_string();
        let trimmed_source = source.strip_suffix(b"\n").unwrap_or(source);
        let line_count = if source.is_empty() {
            1
        } else {
            trimmed_source.iter().filter(|&&b| b == b'\n').count() as i64 + 1
        };

        let file_node = GraphNode {
            id: fid.clone(),
            repo_name: repo_name.to_string(),
            kind: NodeKind::File,
            name: file_name,
            qualified_name: file_path.to_string(),
            file_path: file_path.to_string(),
            language: language.to_string(),
            start_line: 1,
            end_line: line_count,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_default_export: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: now_ms,
            metrics: super::types::NodeMetrics::default(),
            semantic_cluster: None,
            semantic_label: None,
            semantic_x: None,
            semantic_y: None,
        };

        let mut seen_nodes = HashSet::new();
        seen_nodes.insert(fid.clone());

        Self {
            repo_name: repo_name.to_string(),
            file_path: file_path.to_string(),
            language: language.to_string(),
            source,
            file_id: fid,
            now_ms,
            nodes: vec![file_node],
            edges: Vec::new(),
            imports: Vec::new(),
            unresolved_refs: Vec::new(),
            seen_nodes,
            seen_refs: HashSet::new(),
        }
    }

    pub fn text(&self, node: &Node<'_>) -> String {
        node.utf8_text(self.source).unwrap_or("").to_string()
    }

    pub fn line_of(&self, node: &Node<'_>) -> i64 {
        node.start_position().row as i64 + 1
    }

    pub fn end_line_of(&self, node: &Node<'_>) -> i64 {
        node.end_position().row as i64 + 1
    }

    pub fn col_of(&self, node: &Node<'_>) -> i64 {
        node.start_position().column as i64
    }

    pub fn end_col_of(&self, node: &Node<'_>) -> i64 {
        node.end_position().column as i64
    }

    pub fn signature_of(&self, node: &Node<'_>) -> Option<String> {
        let raw = self.text(node);
        let first_line = raw.lines().next().unwrap_or("").trim();
        if first_line.is_empty() {
            return None;
        }
        let capped: String = first_line.chars().take(200).collect();
        Some(capped)
    }

    pub fn docstring_of(&self, ts_node: &Node<'_>) -> Option<String> {
        let text = std::str::from_utf8(self.source).ok()?;
        let before = text.get(..ts_node.start_byte())?;
        let mut collected: Vec<&str> = Vec::new();
        for line in before.lines().rev().take(10) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                if collected.is_empty() {
                    continue;
                }
                break;
            }
            let is_doc = trimmed.starts_with("///")
                || trimmed.starts_with("//!")
                || trimmed.starts_with("//")
                || trimmed.starts_with("/**")
                || trimmed.starts_with('*')
                || (trimmed.starts_with('#')
                    && !trimmed.starts_with("#[")
                    && !trimmed.starts_with("#!"));
            let is_attribute = trimmed.starts_with("#[")
                || trimmed.starts_with('@')
                || (trimmed.starts_with('[') && trimmed.ends_with(']'));
            if is_attribute {
                continue;
            }
            if is_doc {
                collected.push(
                    trimmed
                        .trim_start_matches(['/', '*', '#', ' '])
                        .trim_end_matches("*/")
                        .trim(),
                );
            } else {
                break;
            }
        }
        if collected.is_empty() {
            return None;
        }
        collected.reverse();
        let joined = collected.join(" ");
        if joined.is_empty() {
            None
        } else {
            Some(joined.chars().take(300).collect())
        }
    }

    pub fn type_parameters_of(&self, ts_node: &Node<'_>) -> Vec<String> {
        let tp = ts_node
            .child_by_field_name("type_parameters")
            .or_else(|| ts_node.child_by_field_name("type_parameter_list"));
        let Some(tp) = tp else {
            return Vec::new();
        };
        let raw = self.text(&tp);
        let inner = raw
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim();
        if inner.is_empty() {
            return Vec::new();
        }
        inner
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_node(
        &mut self,
        parent_id: &str,
        kind: NodeKind,
        name: &str,
        qualified_name: &str,
        ts_node: &Node<'_>,
        is_exported: bool,
        is_async: bool,
        is_static: bool,
        return_type: Option<String>,
        decorators: Vec<String>,
    ) -> String {
        let start_line = self.line_of(ts_node);
        let start_col = self.col_of(ts_node);
        let mut id = node_id(&self.repo_name, &self.file_path, kind, name, start_line);
        if self.seen_nodes.contains(&id) {
            let disambig_name = format!("{name}@{start_col}");
            id = node_id(&self.repo_name, &self.file_path, kind, &disambig_name, start_line);
            let mut occ = 1usize;
            while self.seen_nodes.contains(&id) {
                let occ_name = format!("{name}@{start_col}#{occ}");
                id = node_id(&self.repo_name, &self.file_path, kind, &occ_name, start_line);
                occ += 1;
            }
        }
        if self.seen_nodes.insert(id.clone()) {
            let node_metrics =
                metrics::compute_node_ast_metrics(kind, name, ts_node, self.source);
            let raw_text = self.text(ts_node);
            let is_abstract = raw_text
                .split_whitespace()
                .take(4)
                .any(|token| token == "abstract")
                || raw_text.trim_start().starts_with("abstract ");
            self.nodes.push(GraphNode {
                id: id.clone(),
                repo_name: self.repo_name.clone(),
                kind,
                name: name.to_string(),
                qualified_name: qualified_name.to_string(),
                file_path: self.file_path.clone(),
                language: self.language.clone(),
                start_line,
                end_line: self.end_line_of(ts_node),
                start_column: start_col,
                end_column: self.end_col_of(ts_node),
                docstring: self.docstring_of(ts_node),
                signature: self.signature_of(ts_node),
                visibility: Some(if is_exported { "public" } else { "private" }.to_string()),
                is_exported,
                is_default_export: false,
                is_async,
                is_static,
                is_abstract,
                decorators,
                type_parameters: self.type_parameters_of(ts_node),
                return_type,
                updated_at: self.now_ms,
                metrics: node_metrics,
                semantic_cluster: None,
                semantic_label: None,
                semantic_x: None,
                semantic_y: None,
            });
            self.add_contains(parent_id, &id);
        }
        id
    }

    pub fn mark_default_export(&mut self, target_node_id: &str) {
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == target_node_id) {
            node.is_exported = true;
            node.is_default_export = true;
        }
    }

    pub fn add_contains(&mut self, parent_id: &str, child_id: &str) {
        self.edges.push(GraphEdge {
            repo_name: self.repo_name.clone(),
            source: parent_id.to_string(),
            target: child_id.to_string(),
            kind: EdgeKind::Contains,
            metadata: None,
            line: None,
            column: None,
            provenance: Some(EdgeProvenance::TreeSitter),
        });
    }

    pub fn add_import(
        &mut self,
        source_specifier: &str,
        imported_name: &str,
        local_name: &str,
        is_default: bool,
        is_namespace: bool,
        line: i64,
    ) {
        self.add_import_impl(
            source_specifier,
            imported_name,
            local_name,
            is_default,
            is_namespace,
            false,
            line,
        );
    }

    pub fn add_reexport(
        &mut self,
        source_specifier: &str,
        imported_name: &str,
        local_name: &str,
        is_default: bool,
        is_namespace: bool,
        line: i64,
    ) {
        self.add_import_impl(
            source_specifier,
            imported_name,
            local_name,
            is_default,
            is_namespace,
            true,
            line,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn add_import_impl(
        &mut self,
        source_specifier: &str,
        imported_name: &str,
        local_name: &str,
        is_default: bool,
        is_namespace: bool,
        is_reexport: bool,
        line: i64,
    ) {
        let spec = source_specifier.trim();
        if spec.is_empty() {
            return;
        }
        self.imports.push(GraphImport {
            repo_name: self.repo_name.clone(),
            file_path: self.file_path.clone(),
            source_specifier: spec.to_string(),
            imported_name: imported_name.trim().to_string(),
            local_name: local_name.trim().to_string(),
            is_default,
            is_namespace,
            is_reexport,
            line,
        });
        let file_id = self.file_id.clone();
        self.add_ref(&file_id, spec, EdgeKind::Imports, line, 0, Vec::new());
    }

    pub fn add_ref(
        &mut self,
        from_node_id: &str,
        reference_name: &str,
        reference_kind: EdgeKind,
        line: i64,
        column: i64,
        candidates: Vec<String>,
    ) {
        let name = reference_name.trim();
        if name.is_empty() {
            return;
        }
        let is_jsx = candidates.iter().any(|c| c == JSX_RENDER_MARKER);
        let key = (
            from_node_id.to_string(),
            name.to_string(),
            reference_kind,
            line,
            column,
            is_jsx,
        );
        if !self.seen_refs.insert(key) {
            return;
        }
        self.unresolved_refs.push(UnresolvedRef {
            id: None,
            repo_name: self.repo_name.clone(),
            from_node_id: from_node_id.to_string(),
            reference_name: name.to_string(),
            reference_kind,
            line,
            column,
            candidates,
            file_path: self.file_path.clone(),
            language: self.language.clone(),
            status: RefStatus::Pending,
            name_tail: reference_name_tail(name).to_string(),
        });
    }

    pub fn finish(self) -> FileExtraction {
        let mut hasher = Sha256::new();
        hasher.update(self.source);
        let digest = hasher.finalize();
        let mut hash_hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hash_hex, "{b:02x}");
        }

        let file = GraphFile {
            repo_name: self.repo_name,
            path: self.file_path,
            content_hash: hash_hex,
            language: self.language,
            size: self.source.len() as i64,
            modified_at: self.now_ms,
            indexed_at: self.now_ms,
            node_count: self.nodes.len() as i64,
            errors: Vec::new(),
        };

        FileExtraction {
            file: Some(file),
            nodes: self.nodes,
            edges: self.edges,
            imports: self.imports,
            unresolved_refs: self.unresolved_refs,
        }
    }
}

pub fn strip_quotes(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '<' | '>'))
        .to_string()
}

pub fn is_pascal_case(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}
