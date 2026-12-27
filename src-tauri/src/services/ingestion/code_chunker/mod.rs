//! Code-aware chunker dispatch. Direct port of
//! `embedding/code_embedder/chunk_code_base.py`.
//!
//! Each language lives in its own submodule (`c.rs`, `cpp.rs`, ...) and
//! exposes `extract_dependencies(root, src) -> Vec<String>` plus
//! `extract_chunks(root, src, file_path, deps) -> Vec<CodeChunk>` names
//! (Java also takes its package, SQL its `USE` database).
//! The [`Language`] enum + `match` in [`extract_for`] maps a file extension
//! to its chunker pair.
//!
//! The shared entry point is [`chunk_single_code_file`]: parse one file,
//! dispatch by extension.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use tree_sitter::{Language as TsLanguage, Node, Parser, Tree};

use super::types::{CodeChunk, DocumentChunk};

pub mod c;
pub mod calls;
pub mod cpp;
pub mod csharp;
pub mod helpers;
pub mod java;
pub mod js;
pub mod oversized;
pub mod python;
pub mod react;
pub mod rust_lang;
pub mod sql;
pub mod ts;

/// Per-language dispatch enum. Avoids the higher-ranked trait-bound
/// explosion that comes with `fn(Node<'_>, &[u8]) -> Vec<String>` function
/// pointers; we dispatch on this enum via a match instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    C,
    Cpp,
    CSharp,
    Java,
    JavaScript,
    TypeScript,
    TypeScriptTsx,
    Rust,
    Python,
    Sql,
}

impl Language {
    pub fn tree_sitter_language(self) -> TsLanguage {
        match self {
            Language::C => TsLanguage::from(tree_sitter_c::LANGUAGE),
            Language::Cpp => TsLanguage::from(tree_sitter_cpp::LANGUAGE),
            Language::CSharp => TsLanguage::from(tree_sitter_c_sharp::LANGUAGE),
            Language::Java => TsLanguage::from(tree_sitter_java::LANGUAGE),
            Language::JavaScript => TsLanguage::from(tree_sitter_javascript::LANGUAGE),
            Language::TypeScript => TsLanguage::from(tree_sitter_typescript::LANGUAGE_TYPESCRIPT),
            Language::TypeScriptTsx => TsLanguage::from(tree_sitter_typescript::LANGUAGE_TSX),
            Language::Rust => TsLanguage::from(tree_sitter_rust::LANGUAGE),
            Language::Python => TsLanguage::from(tree_sitter_python::LANGUAGE),
            Language::Sql => TsLanguage::from(tree_sitter_sequel::LANGUAGE),
        }
    }

    pub fn extract_dependencies<'a>(self, root: Node<'a>, source: &[u8]) -> Vec<String> {
        match self {
            Language::C => c::extract_dependencies(root, source),
            Language::Cpp => cpp::extract_dependencies(root, source),
            Language::CSharp => csharp::extract_dependencies(root, source),
            Language::Java => java::extract_dependencies(root, source),
            Language::JavaScript => js::extract_dependencies(root, source),
            Language::TypeScript => ts::extract_dependencies(root, source),
            Language::TypeScriptTsx => react::extract_dependencies(root, source),
            Language::Rust => rust_lang::extract_dependencies(root, source),
            Language::Python => python::extract_dependencies(root, source),
            Language::Sql => sql::extract_dependencies(root, source),
        }
    }

    /// `database_name` is the SQL `USE` database; other languages ignore it.
    pub fn extract_chunks<'a>(
        self,
        root: Node<'a>,
        source: &[u8],
        file_path: &str,
        deps: &[String],
        database_name: Option<&str>,
    ) -> Vec<CodeChunk> {
        match self {
            Language::C => c::extract_chunks(root, source, file_path, deps),
            Language::Cpp => cpp::extract_chunks(root, source, file_path, deps),
            Language::CSharp => csharp::extract_chunks(root, source, file_path, deps),
            Language::Java => java::extract_chunks(
                root,
                source,
                file_path,
                deps,
                java::extract_package(&root, source).as_deref(),
            ),
            Language::JavaScript => js::extract_chunks(root, source, file_path, deps),
            Language::TypeScript => ts::extract_chunks(root, source, file_path, deps),
            Language::TypeScriptTsx => react::extract_chunks(root, source, file_path, deps),
            Language::Rust => rust_lang::extract_chunks(root, source, file_path, deps),
            Language::Python => python::extract_chunks(root, source, file_path, deps),
            Language::Sql => sql::extract_chunks(root, source, file_path, deps, database_name),
        }
    }
}

thread_local! {
    static PARSERS: RefCell<HashMap<Language, Parser>> = RefCell::new(HashMap::new());
}

fn with_parser<R>(lang: Language, f: impl FnOnce(&mut Parser) -> R) -> R {
    PARSERS.with(|cell| {
        let mut map = cell.borrow_mut();
        let parser = map.entry(lang).or_insert_with(|| {
            let mut parser = Parser::new();
            if let Err(e) = parser.set_language(&lang.tree_sitter_language()) {
                tracing::error!("tree-sitter parser init failed for {lang:?}: {e}");
            }
            parser
        });
        f(parser)
    })
}

/// Parse `source` with a reusable per-thread parser for `lang`.
pub fn parse_source(lang: Language, source: &str) -> Option<Tree> {
    with_parser(lang, |parser| parser.parse(source.as_bytes(), None))
}

/// Map a file extension to its chunker `Language`. Returns `None` for
/// extensions with no dedicated chunker (they fall back to the generic
/// token-based splitter in [`chunk_single_code_file`]).
pub fn language_for_extension(ext: &str) -> Option<Language> {
    Some(match ext {
        "c" | "h" => Language::C,
        "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" => Language::Cpp,
        "cs" => Language::CSharp,
        "java" => Language::Java,
        "ts" => Language::TypeScript,
        "tsx" | "jsx" => Language::TypeScriptTsx,
        "js" | "mjs" | "cjs" => Language::JavaScript,
        "py" | "pyi" => Language::Python,
        "rs" => Language::Rust,
        "sql" => Language::Sql,
        _ => return None,
    })
}

/// Language of `path`, refining the extension mapping for headers: `.H`
/// (uppercase) is always C++, and a `.h` file is C++ when its source has
/// C++-only declarations. `source` is the file text when already loaded.
pub fn language_for_file(path: &Path, source: Option<&str>) -> Option<Language> {
    let raw_ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if raw_ext == "H" {
        return Some(Language::Cpp);
    }
    let ext = raw_ext.to_lowercase();
    let lang = language_for_extension(&ext)?;
    if ext != "h" {
        return Some(lang);
    }
    let is_cpp = match source {
        Some(text) => header_is_cpp(text),
        None => read_file_text(path)
            .map(|text| header_is_cpp(&text))
            .unwrap_or(false),
    };
    Some(if is_cpp { Language::Cpp } else { Language::C })
}

/// True when a `.h` header uses C++: a line starting with a class,
/// namespace, template, or access-specifier declaration, or any `std::`.
/// C headers wrapped in `extern "C"` for C++ callers do not match.
fn header_is_cpp(source: &str) -> bool {
    const LINE_STARTS: [&str; 11] = [
        "class ",
        "namespace ",
        "template<",
        "template <",
        "public:",
        "private:",
        "protected:",
        "using namespace ",
        "using ",
        "enum class ",
        "enum struct ",
    ];
    for line in source.lines() {
        let line = line.trim_start();
        if line.contains("std::") {
            return true;
        }
        for start in LINE_STARTS {
            if line.starts_with(start) {
                if start == "using " && !line.contains('=') {
                    continue;
                }
                return true;
            }
        }
    }
    false
}

/// True if the extension has a dedicated tree-sitter chunker.
pub fn is_code_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| language_for_extension(&e.to_lowercase()).is_some())
}

/// Chunk a single source file. Mirrors `chunk_single_code_file`.
///
/// Returns a list of language-specific `CodeChunk`s (or generic
/// `CodeChunkGeneric` chunks for unknown extensions). On a parse error
/// for a known extension, falls back to the generic splitter.
pub fn chunk_single_code_file(
    file_path: &Path,
    repo_name: &str,
    file_name_override: Option<&str>,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    max_chunk_tokens: usize,
) -> Vec<CodeChunk> {
    let Ok(source) = read_file_text(file_path) else {
        return Vec::new();
    };
    let lang = language_for_file(file_path, Some(&source));
    chunk_single_code_source(
        file_path,
        &source,
        lang,
        repo_name,
        file_name_override,
        splitter,
        max_chunk_tokens,
    )
}

fn chunk_single_code_source(
    file_path: &Path,
    source: &str,
    lang: Option<Language>,
    repo_name: &str,
    file_name_override: Option<&str>,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    max_chunk_tokens: usize,
) -> Vec<CodeChunk> {
    chunk_single_code_source_with_tree(
        file_path,
        source,
        lang,
        repo_name,
        file_name_override,
        splitter,
        max_chunk_tokens,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn chunk_single_code_source_with_tree(
    file_path: &Path,
    source: &str,
    lang: Option<Language>,
    repo_name: &str,
    file_name_override: Option<&str>,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    max_chunk_tokens: usize,
    tree: Option<&Tree>,
) -> Vec<CodeChunk> {
    let mut chunks: Vec<CodeChunk> = if let Some(lang) = lang {
        chunk_with_language(file_path, source, lang, tree)
    } else {
        Vec::new()
    };

    if chunks.is_empty() {
        chunks = chunk_generic_source(file_path, source, repo_name, splitter, max_chunk_tokens);
    }

    assign_chunk_line_spans(&mut chunks, source);

    let final_name = file_name_override
        .map(|s| s.to_string())
        .or_else(|| {
            file_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    for chunk in &mut chunks {
        chunk.repo_name = repo_name.to_string();
        chunk.file_name = final_name.clone();
        chunk.code = super::types::clean_code(&chunk.code);
    }
    chunks
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn line_for_byte(starts: &[usize], byte: usize) -> i64 {
    match starts.binary_search(&byte) {
        Ok(i) => i as i64 + 1,
        Err(i) => i.max(1) as i64,
    }
}

fn normalize_newlines(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\r') {
        std::borrow::Cow::Owned(
            text.replace("\r\n", "\n").replace('\r', "\n"),
        )
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Leading synthetic `package`/`namespace` line (plus blank separator) that a
/// chunker prepends to a chunk but that is not part of the node's source span.
fn synthetic_prefix_lines(code: &str) -> (usize, &str) {
    let mut offset = 0usize;
    let mut lines_removed = 0usize;
    let mut in_prefix = false;
    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_decl = (trimmed.starts_with("package ") || trimmed.starts_with("namespace "))
            && trimmed.trim_end().ends_with(';');
        if is_decl {
            in_prefix = true;
            offset += line.len();
            lines_removed += 1;
            continue;
        }
        if in_prefix && trimmed.trim().is_empty() {
            offset += line.len();
            lines_removed += 1;
            continue;
        }
        break;
    }
    (lines_removed, &code[offset..])
}

fn assign_chunk_line_spans(chunks: &mut [CodeChunk], source: &str) {
    let source_norm = normalize_newlines(source);
    let source_norm = source_norm.as_ref();
    let starts = line_starts(source_norm);
    let source_lines: Vec<&str> = source_norm.split('\n').collect();
    let trimmed_source_lines: Vec<&str> = source_lines.iter().map(|l| l.trim()).collect();
    let mut line_index: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, line) in trimmed_source_lines.iter().enumerate() {
        if !line.is_empty() {
            line_index.entry(*line).or_default().push(i);
        }
    }
    let mut cursor = 0usize;

    for chunk in chunks.iter_mut() {
        if chunk.code.is_empty() {
            continue;
        }
        let code_norm = normalize_newlines(&chunk.code);
        let code_norm = code_norm.as_ref();
        let (prefix_lines, body) = synthetic_prefix_lines(code_norm);
        let body = if prefix_lines > 0 && !body.trim().is_empty() {
            body
        } else {
            code_norm
        };

        let find_exact = |needle: &str| {
            source_norm
                .get(cursor..)
                .and_then(|rest| {
                    rest.find(needle)
                        .map(|p| (cursor + p, cursor + p + needle.len()))
                })
                .or_else(|| {
                    source_norm
                        .find(needle)
                        .map(|p| (p, p + needle.len()))
                })
        };

        if let Some((start, end)) = find_exact(body) {
            chunk.start_line = line_for_byte(&starts, start);
            let last = end.saturating_sub(1).max(start);
            chunk.end_line = line_for_byte(&starts, last);
            cursor = end;
            continue;
        }

        // Fallback for chunks whose code was normalized, trimmed, or wrapped
        // with synthetic headers: align a line sequence against the source.
        let body_lines: Vec<&str> = body.split('\n').collect();
        let trimmed_body: Vec<&str> = body_lines.iter().map(|l| l.trim()).collect();
        let cursor_line = if starts.len() <= 1 {
            0
        } else {
            (line_for_byte(&starts, cursor.min(source_norm.len())) as usize).saturating_sub(1)
        };
        let body_line_count = body
            .trim_end_matches('\n')
            .split('\n')
            .count()
            .max(1);
        // (in_order, score, chunk_line_idx, source_line_idx)
        let mut best: Option<(bool, usize, usize, usize)> = None;
        for (ci, line) in trimmed_body.iter().enumerate() {
            let line = *line;
            if line.len() < 2 {
                continue;
            }
            let Some(candidates) = line_index.get(line) else {
                continue;
            };
            let after_cursor = candidates
                .iter()
                .copied()
                .filter(|&si| si >= cursor_line)
                .take(8);
            let before_cursor = candidates
                .iter()
                .rev()
                .copied()
                .filter(|&si| si < cursor_line)
                .take(4);
            for si in after_cursor.chain(before_cursor) {
                let in_order = si >= cursor_line;
                let mut score = 1usize;
                let mut sj = si + 1;
                for cl in trimmed_body.iter().skip(ci + 1) {
                    if cl.is_empty() {
                        continue;
                    }
                    while sj < trimmed_source_lines.len()
                        && trimmed_source_lines[sj].is_empty()
                    {
                        sj += 1;
                    }
                    if sj < trimmed_source_lines.len() && trimmed_source_lines[sj] == *cl {
                        score += 1;
                        sj += 1;
                    } else {
                        break;
                    }
                }
                let better = match best {
                    None => true,
                    Some((best_in_order, best_score, best_ci, best_si)) => {
                        score > best_score
                            || (score == best_score
                                && ((in_order && !best_in_order)
                                    || (in_order == best_in_order
                                        && (si < best_si
                                            || (si == best_si && ci < best_ci)))))
                    }
                };
                if better {
                    best = Some((in_order, score, ci, si));
                }
            }
        }
        if let Some((_in_order, _score, ci, si)) = best {
            let start_line = si.saturating_sub(ci) as i64 + 1;
            let start_line = start_line.max(1).min(source_lines.len() as i64);
            let end_line = (start_line + body_line_count as i64 - 1)
                .max(start_line)
                .min(source_lines.len() as i64);
            chunk.start_line = start_line;
            chunk.end_line = end_line;
            cursor = starts
                .get(end_line as usize)
                .copied()
                .unwrap_or(source_norm.len());
        }
    }
}

fn chunk_with_language(
    file_path: &Path,
    source: &str,
    lang: Language,
    tree: Option<&Tree>,
) -> Vec<CodeChunk> {
    let mut database_name: Option<String> = None;
    let processed_source: std::borrow::Cow<'_, str> = if lang == Language::Sql {
        let (clean, db) = helpers::sql_boilerplate(source, true);
        database_name = db;
        std::borrow::Cow::Owned(helpers::strip_sql_comments(&clean))
    } else {
        std::borrow::Cow::Borrowed(source)
    };

    if lang == Language::Sql {
        return with_parser(lang, |parser| {
            sql::parse_script(
                parser,
                &processed_source,
                file_path.to_str().unwrap_or(""),
                database_name.as_deref(),
            )
        });
    }
    let source_bytes = processed_source.as_bytes();
    let owned_tree = if tree.is_none() {
        match parse_source(lang, &processed_source) {
            Some(parsed) => Some(parsed),
            None => return Vec::new(),
        }
    } else {
        None
    };
    let parsed_tree = tree.or(owned_tree.as_ref()).expect("tree or owned tree");
    let root = parsed_tree.root_node();
    let deps = lang.extract_dependencies(root, source_bytes);
    lang.extract_chunks(
        root,
        source_bytes,
        file_path.to_str().unwrap_or(""),
        &deps,
        database_name.as_deref(),
    )
}

/// Generic fallback: token-based chunking (mirrors Python `_parse_generic_file`).
fn chunk_generic_source(
    file_path: &Path,
    code: &str,
    repo_name: &str,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    _max_chunk_tokens: usize,
) -> Vec<CodeChunk> {
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    if code.is_empty() || code.contains('\u{0}') {
        return Vec::new();
    }
    splitter
        .chunks(code)
        .map(|c| {
            let id = super::code_chunker::helpers::generate_chunk_id(
                file_path.to_str().unwrap_or(&file_name),
                &format!("generic-{}", super::code_chunker::helpers::stable_hash8(c)),
            );
            CodeChunk::generic(id, repo_name, &file_name, c.to_string())
        })
        .collect()
}

/// Detect a file's encoding from its BOM or first 4 bytes. Mirrors
/// `_detect_encoding`.
pub fn detect_encoding(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] == 0xfe {
        return "utf-16-le";
    }
    if bytes.len() >= 2 && bytes[0] == 0xfe && bytes[1] == 0xff {
        return "utf-16-be";
    }
    if bytes.len() >= 3 && bytes[0] == 0xef && bytes[1] == 0xbb && bytes[2] == 0xbf {
        return "utf-8";
    }
    if bytes.len() >= 4 && bytes[1] == 0x00 && bytes[3] == 0x00 {
        return "utf-16-le";
    }
    "utf-8"
}

/// Read a file with the auto-detected encoding. Mirrors `_read_file_text`.
pub fn read_file_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let enc = detect_encoding(&bytes);
    let text = match enc {
        "utf-16-le" => decode_utf16(&bytes, true),
        "utf-16-be" => decode_utf16(&bytes, false),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    };
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs
        .iter()
        .map(|&pair| {
            if little_endian {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// Convert a `CodeChunk` list into `DocumentChunk`s for the uniform
/// embed+upsert pipeline. The language-specific metadata is folded into the
/// per-chunk `metadata` map, together with the `calls` made by the chunk's
/// code, parsed as `lang` (the file's detected language; `None` for files
/// without a grammar). Used by `IngestionService::ingest_code_file`.
pub fn code_chunks_to_document_chunks(
    code_chunks: Vec<CodeChunk>,
    lang: Option<Language>,
) -> Vec<DocumentChunk> {
    build_code_documents(code_chunks, lang, None)
}

/// Same as [`code_chunks_to_document_chunks`], but reuses one file-level parse
/// tree and call-site list instead of re-parsing every chunk.
pub fn code_chunks_to_document_chunks_with_tree(
    code_chunks: Vec<CodeChunk>,
    lang: Option<Language>,
    source: &str,
    tree: Option<&Tree>,
) -> Vec<DocumentChunk> {
    let call_sites = lang.and_then(|lang| {
        if lang == Language::Sql || source.is_empty() {
            return None;
        }
        let owned_tree = if tree.is_none() {
            parse_source(lang, source)
        } else {
            None
        };
        let parsed = tree.or(owned_tree.as_ref())?;
        Some(calls::extract_call_sites(lang, source, parsed.root_node()))
    });
    build_code_documents(code_chunks, lang, call_sites.as_deref())
}

fn build_code_documents(
    code_chunks: Vec<CodeChunk>,
    lang: Option<Language>,
    call_sites: Option<&[(i64, String)]>,
) -> Vec<DocumentChunk> {
    let mut out = Vec::with_capacity(code_chunks.len());
    for (chunk_index, cc) in code_chunks.into_iter().enumerate() {
        let ext = Path::new(&cc.file_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("txt")
            .to_lowercase();
        let mut metadata = cc.chunk_metadata();
        metadata.remove("code");
        if cc.start_line > 0 && cc.end_line >= cc.start_line {
            metadata.insert(
                "start_line".into(),
                serde_json::Value::from(cc.start_line),
            );
            metadata.insert("end_line".into(), serde_json::Value::from(cc.end_line));
        }
        if let Some(lang) = lang {
            let calls = match call_sites {
                Some(sites) if cc.start_line > 0 && cc.end_line >= cc.start_line => {
                    calls::names_for_span(sites, cc.start_line, cc.end_line)
                }
                _ => calls::extract_calls(lang, &cc.code),
            };
            if !calls.is_empty() {
                let values = calls.into_iter().map(serde_json::Value::String).collect();
                metadata.insert("calls".into(), serde_json::Value::Array(values));
            }
        }
        out.push(DocumentChunk {
            code_header: Some(cc.embedding_header()),
            id: cc.id,
            file_name: cc.file_name,
            content: cc.code,
            doc_type: ext,
            chunk_index: chunk_index as i64,
            page: None,
            metadata,
            created_at: cc.created_at,
        });
    }
    out
}

/// Chunked + oversized-split path that returns `DocumentChunk`s ready for
/// embedding. Used by `IngestionService::ingest_code_file`.
pub fn chunk_file_to_documents(
    file_path: &Path,
    repo_name: &str,
    file_name_override: Option<&str>,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    max_chunk_tokens: usize,
) -> Vec<DocumentChunk> {
    let Ok(source) = read_file_text(file_path) else {
        return Vec::new();
    };
    let lang = language_for_file(file_path, Some(&source));
    chunk_source_to_documents(
        file_path,
        &source,
        lang,
        repo_name,
        file_name_override,
        splitter,
        max_chunk_tokens,
    )
}

pub fn chunk_source_to_documents(
    file_path: &Path,
    source: &str,
    lang: Option<Language>,
    repo_name: &str,
    file_name_override: Option<&str>,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    max_chunk_tokens: usize,
) -> Vec<DocumentChunk> {
    let tree = lang.and_then(|lang| {
        if lang == Language::Sql {
            None
        } else {
            parse_source(lang, source)
        }
    });
    chunk_source_to_documents_with_tree(
        file_path,
        source,
        lang,
        repo_name,
        file_name_override,
        splitter,
        max_chunk_tokens,
        tree.as_ref(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn chunk_source_to_documents_with_tree(
    file_path: &Path,
    source: &str,
    lang: Option<Language>,
    repo_name: &str,
    file_name_override: Option<&str>,
    splitter: &text_splitter::TextSplitter<tokenizers::Tokenizer>,
    max_chunk_tokens: usize,
    tree: Option<&Tree>,
) -> Vec<DocumentChunk> {
    let path_s = file_path.display().to_string();
    let t0 = std::time::Instant::now();
    let chunks = chunk_single_code_source_with_tree(
        file_path,
        source,
        lang,
        repo_name,
        file_name_override,
        splitter,
        max_chunk_tokens,
        tree,
    );
    let parse_ms = t0.elapsed().as_millis();
    let t1 = std::time::Instant::now();
    let split = oversized::split_oversized_code_chunks(chunks, splitter);
    let split_ms = t1.elapsed().as_millis();
    tracing::debug!(
        "code chunk {path_s}: parse_ms={parse_ms} split_ms={split_ms} chunks={}",
        split.len()
    );
    code_chunks_to_document_chunks_with_tree(split, lang, source, tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_encoding_handles_bom() {
        assert_eq!(detect_encoding(&[0xef, 0xbb, 0xbf, b'x']), "utf-8");
        assert_eq!(detect_encoding(&[0xff, 0xfe, 0x00, 0x00]), "utf-16-le");
        assert_eq!(detect_encoding(&[0xfe, 0xff, 0x00, 0x00]), "utf-16-be");
        assert_eq!(detect_encoding(b"plain ascii"), "utf-8");
    }

    #[test]
    fn is_code_file_recognizes_supported_extensions() {
        for ext in &[
            "py", "rs", "ts", "tsx", "c", "h", "cpp", "cs", "java", "sql", "js",
        ] {
            assert!(is_code_file(Path::new(&format!("foo.{ext}"))), "{ext}");
        }
        assert!(!is_code_file(Path::new("foo.txt")));
        assert!(!is_code_file(Path::new("foo.md")));
    }

    #[test]
    fn language_for_extension_maps_all_variants() {
        assert_eq!(language_for_extension("c"), Some(Language::C));
        assert_eq!(language_for_extension("h"), Some(Language::C));
        assert_eq!(language_for_extension("ts"), Some(Language::TypeScript));
        assert_eq!(language_for_extension("tsx"), Some(Language::TypeScriptTsx));
        assert_eq!(language_for_extension("sql"), Some(Language::Sql));
        assert_eq!(language_for_extension("java"), Some(Language::Java));
        assert_eq!(language_for_extension("nope"), None);
    }

    #[test]
    fn headers_are_detected_as_cpp_by_content_or_uppercase_extension() {
        let cpp = "#pragma once\nnamespace BitTorrent {\nclass SessionImpl : public Session\n{\npublic:\n  void run();\n};\n}\n";
        let c = "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint stbi_info(char const *f, int *x);\n/* the class of images */\n";
        assert!(header_is_cpp(cpp));
        assert!(!header_is_cpp(c));
        assert_eq!(
            language_for_file(Path::new("a/session.h"), Some(cpp)),
            Some(Language::Cpp)
        );
        assert_eq!(
            language_for_file(Path::new("stb_image.h"), Some(c)),
            Some(Language::C)
        );
        assert_eq!(
            language_for_file(Path::new("FL/Fl_Button.H"), Some(c)),
            Some(Language::Cpp)
        );
        assert_eq!(
            language_for_file(Path::new("x.hxx"), None),
            Some(Language::Cpp)
        );
        assert_eq!(
            language_for_file(Path::new("x.rs"), None),
            Some(Language::Rust)
        );
    }

    #[test]
    fn code_documents_have_sequential_chunk_indexes() {
        let chunks = vec![
            CodeChunk::generic("one", "repo", "file.txt", "first"),
            CodeChunk::generic("two", "repo", "file.txt", "second"),
        ];
        let documents = code_chunks_to_document_chunks(chunks, None);
        assert_eq!(documents[0].chunk_index, 0);
        assert_eq!(documents[1].chunk_index, 1);
    }

    #[test]
    fn line_spans_handle_crlf_and_synthetic_prefixes() {
        let source =
            "package demo;\r\n\r\nclass A {\r\n  void run() {\r\n    work();\r\n  }\r\n}\r\n";
        let mut chunks = vec![
            CodeChunk::generic(
                "a",
                "repo",
                "A.java",
                "class A {\r\n  void run() {\r\n    work();\r\n  }\r\n}",
            ),
            CodeChunk::generic(
                "b",
                "repo",
                "A.java",
                "package demo;\r\n\r\nvoid run() {\r\n    work();\r\n  }",
            ),
            CodeChunk::generic(
                "c",
                "repo",
                "A.java",
                "void run() {\n  work();\n}",
            ),
        ];
        assign_chunk_line_spans(&mut chunks, source);
        assert_eq!((chunks[0].start_line, chunks[0].end_line), (3, 7));
        assert_eq!((chunks[1].start_line, chunks[1].end_line), (4, 6));
        assert_eq!((chunks[2].start_line, chunks[2].end_line), (4, 6));
    }
}
