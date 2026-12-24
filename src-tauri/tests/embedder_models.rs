//! Integration tests that load real model weights from
//! `src-tauri/resources/models/`. These tests silently skip if the model
//! files are absent (run `scripts/download-models.sh` to fetch them).
//!
//! Unlike the Qdrant E2E tests in `qdrant_e2e.rs`, these do not spawn any
//! external process — they only need the ONNX model files on disk — so
//! they are NOT marked `#[ignore]`. Run with:
//!
//! ```sh
//! cargo test --tests
//! ```

mod common;

use common::{cosine, dense_ready, reranker_ready};
use mcp_nano_lib::services::embedder_state::EmbedderState;
use mcp_nano_lib::services::embedders::{EncodeDocuments, EncodeQuery};

#[test]
fn encode_query_returns_expected_dimension_vector() {
    let Some(emb) = dense_ready() else {
        eprintln!("skipping: arctic-embed-xs model not downloaded; run scripts/download-models.sh");
        return;
    };
    let v = emb.encode_query("hello world").expect("encode_query");
    assert_eq!(
        v.len(),
        emb.dim(),
        "vector dimension must match model hidden_size"
    );
    assert_eq!(v.len(), 384, "arctic-embed-xs is 384-dim");
    assert!(v.iter().all(|x| x.is_finite()), "no NaN/inf in embedding");
    assert!(
        v.iter().any(|x| *x != 0.0),
        "embedding should not be all zeros"
    );
}

#[test]
fn encode_documents_batch_preserves_count_and_dimension() {
    let Some(emb) = dense_ready() else {
        eprintln!("skipping: arctic-embed-xs model not downloaded; run scripts/download-models.sh");
        return;
    };
    let docs = [
        "Rust is a systems programming language.",
        "Python is great for machine learning.",
        "Vector databases enable semantic search.",
    ];
    let vecs = emb.encode_documents(&docs, 2).expect("encode_documents");
    assert_eq!(vecs.len(), docs.len());
    for v in &vecs {
        assert_eq!(v.len(), emb.dim());
        assert!(v.iter().all(|x| x.is_finite()));
    }
}

#[test]
fn similar_texts_produce_higher_similarity_than_unrelated() {
    let Some(emb) = dense_ready() else {
        eprintln!("skipping: arctic-embed-xs model not downloaded; run scripts/download-models.sh");
        return;
    };
    let a = emb.encode_query("rust programming language").unwrap();
    let b = emb.encode_query("rust programming language").unwrap();
    let c = emb.encode_query("chocolate cake recipe").unwrap();

    let sim_same = cosine(&a, &b);
    let sim_diff = cosine(&a, &c);
    assert!(
        sim_same > 0.95,
        "same text should be near-identical: {sim_same}"
    );
    assert!(
        sim_same > sim_diff,
        "same text should be more similar than unrelated text: same={sim_same}, diff={sim_diff}"
    );
}

#[test]
fn arctic_query_prefix_and_l2_normalization_apply() {
    let Some(emb) = dense_ready() else {
        eprintln!("skipping: arctic-embed-xs model not downloaded; run scripts/download-models.sh");
        return;
    };
    let text = "how does hybrid search rank results";
    let q = emb.encode_query(text).expect("encode_query");
    let d = emb.encode_documents(&[text], 1).expect("encode_documents");
    let q_norm: f32 = q.iter().map(|x| x * x).sum::<f32>().sqrt();
    let d_norm: f32 = d[0].iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!((q_norm - 1.0).abs() < 1e-3, "query vector should be L2 normalized: {q_norm}");
    assert!((d_norm - 1.0).abs() < 1e-3, "doc vector should be L2 normalized: {d_norm}");
    assert!(
        cosine(&q, &d[0]) < 0.9999,
        "encode_query must apply the arctic query prefix and differ from encode_documents"
    );
}

#[test]
fn rerank_returns_one_score_per_document() {
    let Some(r) = reranker_ready() else {
        eprintln!("skipping: minilm-l6-v2 model not downloaded; run scripts/download-models.sh");
        return;
    };
    let docs = [
        "Rust is a systems programming language.",
        "Chocolate cake is delicious.",
        "Tokyo is the capital of Japan.",
    ];
    let scores = r.rerank("programming language", &docs, 4).expect("rerank");
    assert_eq!(scores.len(), docs.len());
    assert!(scores.iter().all(|x| x.is_finite()));
}

#[test]
fn relevant_doc_scores_higher_than_irrelevant() {
    let Some(r) = reranker_ready() else {
        eprintln!("skipping: minilm-l6-v2 model not downloaded; run scripts/download-models.sh");
        return;
    };
    let docs = [
        "Rust is a systems programming language.",
        "Chocolate cake is delicious.",
    ];
    let scores = r.rerank("programming language", &docs, 4).expect("rerank");
    assert!(
        scores[0] > scores[1],
        "relevant doc should score higher: prog={}, cake={}",
        scores[0],
        scores[1]
    );
}

#[test]
fn rerank_truncates_very_long_documents() {
    let Some(r) = reranker_ready() else {
        eprintln!("skipping: minilm-l6-v2 model not downloaded; run scripts/download-models.sh");
        return;
    };
    // Far beyond 512 tokens — previously OOMed the CUDA EP (~28GB alloc).
    let long_doc = "fn foo() { let x = 1; }\n".repeat(50_000);
    let docs = [long_doc.as_str(), "short relevant rust function"];
    let scores = r
        .rerank("rust function", &docs, 2)
        .expect("rerank long docs");
    assert_eq!(scores.len(), 2);
    assert!(scores.iter().all(|x| x.is_finite()));
}

#[test]
fn empty_documents_returns_empty_scores() {
    let Some(r) = reranker_ready() else {
        eprintln!("skipping: minilm-l6-v2 model not downloaded; run scripts/download-models.sh");
        return;
    };
    let scores = r.rerank("anything", &[], 4).expect("rerank empty");
    assert!(scores.is_empty());
}

#[test]
fn embedder_state_reports_selected_device() {
    let models_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/models");
    if !models_dir.join("arctic-embed-xs/model.onnx").exists()
        || !models_dir.join("minilm-l6-v2/model.onnx").exists()
    {
        eprintln!("skipping: embedding models not downloaded; run scripts/download-models.sh");
        return;
    }

    let executable = std::path::Path::new(env!("CARGO_BIN_EXE_mcp-nano"));
    let state = EmbedderState::load_with_worker(&models_dir, Some(executable))
        .expect("load embedder state");
    eprintln!("embedder device_mode={}", state.device_mode());
    let statuses = state.model_statuses();
    let forced_cpu =
        std::env::var("MCP_NANO_DEVICE").is_ok_and(|v| v.trim().eq_ignore_ascii_case("cpu"));
    for status in &statuses[1..] {
        eprintln!(
            "{}: {}, reason={:?}",
            status.role, status.device, status.cpu_reason
        );
        assert_eq!(status.device == "CPU", status.cpu_reason.is_some());
        if forced_cpu {
            assert_eq!(status.device, "CPU");
            assert!(status
                .cpu_reason
                .as_deref()
                .unwrap()
                .contains("MCP_NANO_DEVICE"));
        }
    }
    assert_eq!(statuses[1].device, state.dense.device().label());
    assert_eq!(statuses[2].device, state.reranker.device().label());
    assert!(
        state.device_mode().starts_with("CPU")
            || state.device_mode() == "CUDA (GPU)"
            || state.device_mode() == "DirectML (GPU)",
        "unexpected device_mode: {}",
        state.device_mode()
    );
    let embedding = state
        .dense
        .encode_query("GPU device selection test")
        .expect("encode query");
    assert_eq!(embedding.len(), state.dense.dim());
    let docs = [
        "Rust programming language",
        "A recipe for chocolate cake with icing",
    ];
    let vectors = state.dense.encode_documents(&docs, 2).unwrap();
    let scores = state.reranker.rerank("Rust programming", &docs, 2).unwrap();
    assert_eq!(vectors.len(), docs.len());
    assert_eq!(scores.len(), docs.len());
    assert!(scores[0] > scores[1]);
    if state.dense.device().is_gpu() {
        let cpu = dense_ready().unwrap();
        let reference = cpu.encode_documents(&docs, 2).unwrap();
        for (actual, expected) in vectors.iter().zip(reference) {
            assert!(cosine(actual, &expected) > 0.999);
        }
    }
    if state.reranker.device().is_gpu() {
        let cpu = reranker_ready().unwrap();
        let reference = cpu.rerank("Rust programming", &docs, 2).unwrap();
        for (actual, expected) in scores.iter().zip(reference) {
            assert!((actual - expected).abs() < 0.1, "{actual} vs {expected}");
        }
    }
}
