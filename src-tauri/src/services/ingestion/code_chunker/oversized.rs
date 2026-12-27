//! Split oversized code chunks into smaller pieces preserving their
//! language-specific subtype and metadata. Direct port of
//! `embed_code.split_oversized_code_chunks`.
//!
//! Chunks whose `code` exceeds `max_chunk_tokens` (see
//! [`crate::services::ingestion::CODE_CHUNK_SIZE`]) are re-chunked by the shared text-splitter;
//! each child becomes a `CodeChunk::split` of the original, carrying the
//! same `kind`, `repo_name`, `file_name`, `dependencies`, and `created_at`.

use text_splitter::TextSplitter;
use tokenizers::Tokenizer;

use super::helpers::{stable_hash8, SMALL_CLASS_MAX_CHARS};
use crate::services::ingestion::types::{hard_split_chars, CodeChunk};

const MAX_CODE_CHUNK_CHARS: usize = 6_000;

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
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

fn is_small_verbatim_container(chunk: &CodeChunk) -> bool {
    matches!(
        chunk.r#type.as_str(),
        "class_declaration"
            | "abstract_class_declaration"
            | "class_definition"
            | "class_specifier"
            | "struct_declaration"
            | "struct_specifier"
            | "struct_item"
            | "record_declaration"
            | "enum_declaration"
            | "enum_item"
            | "impl_item"
            | "class_component"
            | "interface_declaration"
            | "annotation_type_declaration"
            | "trait_item"
    ) && chunk.code.chars().count() <= SMALL_CLASS_MAX_CHARS
}

pub fn split_oversized_code_chunks(
    chunks: Vec<CodeChunk>,
    splitter: &TextSplitter<Tokenizer>,
) -> Vec<CodeChunk> {
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        if chunk.keep_whole || is_small_verbatim_container(&chunk) {
            out.push(chunk);
            continue;
        }
        let splits: Vec<String> = splitter.chunks(&chunk.code).map(String::from).collect();
        let splits = if splits.is_empty() {
            vec![chunk.code.clone()]
        } else {
            splits
        };
        let keep_original_id = splits.len() == 1
            && splits[0].chars().count() == chunk.code.chars().count()
            && chunk.code.chars().count() <= MAX_CODE_CHUNK_CHARS;
        if keep_original_id {
            out.push(chunk);
            continue;
        }
        let mut part_idx = 0usize;
        let parent_start = chunk.start_line;
        let parent_end = chunk.end_line;
        let parent_has_span = chunk.start_line > 0 && chunk.end_line >= chunk.start_line;
        let parent_code = chunk.code.as_str();
        let parent_starts = line_starts(parent_code);
        let mut split_cursor = 0usize;
        for new_code in splits {
            let split_start = parent_code
                .get(split_cursor..)
                .and_then(|rest| rest.find(&new_code).map(|p| split_cursor + p))
                .or_else(|| parent_code.find(&new_code))
                .unwrap_or(split_cursor);
            let mut piece_cursor = split_start;
            for piece in hard_split_chars(&new_code, MAX_CODE_CHUNK_CHARS) {
                let piece_start = parent_code
                    .get(piece_cursor..)
                    .and_then(|rest| rest.find(&piece).map(|p| piece_cursor + p))
                    .or_else(|| parent_code.find(&piece))
                    .unwrap_or(piece_cursor);
                let piece_end = piece_start.saturating_add(piece.len());
                part_idx += 1;
                let new_id = format!("{}-part-{part_idx}-{}", chunk.id, stable_hash8(&piece));
                let mut child = chunk.split(new_id, piece.clone());
                if parent_has_span {
                    let local_start =
                        line_for_byte(&parent_starts, piece_start.min(parent_code.len()));
                    let local_end = if piece.is_empty() {
                        local_start
                    } else {
                        line_for_byte(
                            &parent_starts,
                            piece_end
                                .saturating_sub(1)
                                .min(parent_code.len().saturating_sub(1)),
                        )
                    };
                    let start = (parent_start + local_start - 1).clamp(parent_start, parent_end);
                    let end = (parent_start + local_end - 1).clamp(start, parent_end);
                    child.start_line = start;
                    child.end_line = end;
                }
                piece_cursor = piece_end;
                out.push(child);
            }
            split_cursor = new_code
                .char_indices()
                .nth(1)
                .map(|(i, _)| split_start + i)
                .unwrap_or(split_start + new_code.len());
        }
    }
    out
}
