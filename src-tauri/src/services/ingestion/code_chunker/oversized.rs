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

use super::helpers::SMALL_CLASS_MAX_CHARS;
use crate::services::ingestion::types::{hard_split_chars, CodeChunk};

const MAX_CODE_CHUNK_CHARS: usize = 6_000;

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
        for new_code in splits {
            for piece in hard_split_chars(&new_code, MAX_CODE_CHUNK_CHARS) {
                let new_id = uuid::Uuid::new_v4().to_string();
                out.push(chunk.split(new_id, piece));
            }
        }
    }
    out
}
