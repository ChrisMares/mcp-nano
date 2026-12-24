//! End-to-end integration tests that spawn the bundled Qdrant binary and
//! (for the worker test) drive the full ingestion pipeline.
//!
//! Both tests are `#[ignore]`'d because they require:
//!   - `binaries/qdrant-x86_64-unknown-linux-gnu` (bundled Qdrant binary)
//!   - `resources/models/arctic-embed-xs/` (downloaded by `scripts/download-models.sh`)
//!   - `resources/models/minilm-l6-v2/` (for the worker pipeline test)
//!
//! Run with:
//!
//! ```sh
//! cargo test --tests -- --ignored
//! ```

mod common;

use std::time::Duration;

use common::{create_test_collection, load_embedders, models_dir, open_sqlite_pool, spawn_qdrant};
use mcp_nano_lib::services::embedders::{EncodeDocuments, EncodeQuery};
use mcp_nano_lib::services::ingestion_service::IngestionService;
use mcp_nano_lib::services::qdrant_service::{Include, QdrantService};
use mcp_nano_lib::worker;
use qdrant_client::qdrant::{Condition, Filter};
use sqlx::Row;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Spawn qdrant -> embed 3 texts -> upsert -> RRF query -> verify hits.
#[tokio::test]
#[ignore = "requires bundled qdrant binary + downloaded arctic-embed-xs model"]
async fn end_to_end_upsert_and_hybrid_query() {
    let Some((qdrant_client, _guard)) = spawn_qdrant().await else {
        eprintln!("skipping: could not spawn qdrant (binary missing)");
        return;
    };
    let embedders = match load_embedders() {
        Some(e) => e,
        None => return,
    };

    // Use a unique collection name per run to avoid collisions.
    let collection = format!("itest_{}", std::process::id());
    // Bypass ensure_collection's allow-list (test-only collection).
    create_test_collection(&qdrant_client, &collection, embedders.dense.dim())
        .await
        .expect("create_collection");

    let svc = QdrantService::new(qdrant_client.clone());
    let docs = vec![
        "Rust is a systems programming language focused on safety and speed.".to_string(),
        "Python is popular for machine learning and data science.".to_string(),
        "Qdrant is a vector database for semantic search.".to_string(),
    ];
    let doc_refs: Vec<&str> = docs.iter().map(|s| s.as_str()).collect();
    let embeddings = embedders
        .dense
        .encode_documents(&doc_refs, 4)
        .expect("encode docs");
    let ids: Vec<Uuid> = (0..docs.len()).map(|_| Uuid::new_v4()).collect();
    let metadatas: Vec<serde_json::Value> = docs
        .iter()
        .map(|d| serde_json::json!({"source": "test", "content": d}))
        .collect();

    svc.upsert_items(
        &collection,
        &ids,
        &docs,
        &embeddings,
        &metadatas,
        &embedders.bm25,
        100,
    )
    .await
    .expect("upsert");

    // Wait for the upsert to be reflected (Qdrant is eventually consistent
    // for counts; the wait=true flag on upsert handles write durability,
    // but a small delay helps the index settle for the very first query).
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Query: "programming language" should match the Rust doc best.
    let q_emb = embedders
        .dense
        .encode_query("programming language")
        .expect("encode query");
    let result = svc
        .query_items(
            &collection,
            &q_emb,
            Some("programming language"),
            3,
            None,
            Include::all(),
            Some(&embedders.bm25),
        )
        .await
        .expect("query");

    assert!(!result.is_empty(), "query should return hits");
    assert_eq!(result.ids[0].len(), 3, "should return 3 hits");
    assert!(
        !result.documents[0].is_empty(),
        "documents should be populated"
    );
    assert!(
        result.documents[0].iter().any(|d| d.contains("Rust")),
        "Rust doc should be among hits: {:?}",
        result.documents[0]
    );

    // Cleanup: delete the test collection.
    let _ = qdrant_client.delete_collection(&collection).await;
}

/// End-to-end: insert PENDING job -> worker claims -> ingestion runs ->
/// Qdrant has the upserted point. Requires the bundled Qdrant binary +
/// downloaded arctic-embed-xs model.
#[tokio::test]
#[ignore = "requires bundled qdrant binary + downloaded arctic-embed-xs model"]
async fn end_to_end_job_pipeline_upserts_to_qdrant() {
    let embedders = match load_embedders() {
        Some(e) => e,
        None => return,
    };
    let Some((qdrant_client, _guard)) = spawn_qdrant().await else {
        eprintln!("skipping: could not spawn qdrant (binary missing)");
        return;
    };

    // Use the "general" collection (auto-create allow-list) with a unique
    // group tag so we can clean up by filter without affecting other tests.
    let collection = "general";
    let test_group = format!("itest_worker_{}", std::process::id());
    create_test_collection(&qdrant_client, collection, 384)
        .await
        .ok(); // already-exists is fine

    let db_dir = tempfile::tempdir().expect("db tempdir");
    let pool = open_sqlite_pool(db_dir.path()).await;

    let qdrant_service = QdrantService::new(qdrant_client.clone());
    let ingestion = std::sync::Arc::new(
        IngestionService::new(embedders.clone(), qdrant_service, pool.clone(), &models_dir())
            .expect("build ingestion service"),
    );
    let registry = ingestion.build_task_registry();

    // Create a temp text file to ingest.
    let doc_dir = tempfile::tempdir().expect("doc tempdir");
    let doc_path = doc_dir.path().join("notes.txt");
    std::fs::write(
        &doc_path,
        "Rust is a systems programming language focused on safety and performance.",
    )
    .unwrap();

    let job_id = format!("job-{}", uuid::Uuid::new_v4());
    let now = mcp_nano_lib::worker::progress::now_iso();
    let params = serde_json::json!({
        "path": doc_path.to_string_lossy(),
        "collection": collection,
        "group": test_group,
    });
    sqlx::query(
        "INSERT INTO job_status (job_id, status, created_at, updated_at, progress_percentage, task_name, task_params) \
         VALUES (?, 'PENDING', ?, ?, 0, 'process_documents_upload', ?)",
    )
    .bind(&job_id)
    .bind(&now)
    .bind(&now)
    .bind(params.to_string())
    .execute(&pool)
    .await
    .unwrap();

    // Start the worker.
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let handle = worker::start(
        pool.clone(),
        registry,
        cancel,
        None,
        worker::JobCancellation::new(),
    );

    // Wait for FINISHED (up to 15s — ingestion involves a model forward pass).
    let mut final_status = String::new();
    for _ in 0..150 {
        let row = sqlx::query("SELECT status FROM job_status WHERE job_id = ?")
            .bind(&job_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let status: String = row.get(0);
        if status == "FINISHED" || status == "FAILED" {
            final_status = status;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    cancel_clone.cancel();
    let _ = handle.await;

    if final_status != "FINISHED" {
        let row = sqlx::query("SELECT error_message, result FROM job_status WHERE job_id = ?")
            .bind(&job_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let err: Option<String> = row.get(0);
        let res: Option<String> = row.get(1);
        panic!("job should reach FINISHED, got {final_status}\nerror: {err:?}\nresult: {res:?}");
    }
    assert_eq!(final_status, "FINISHED");

    // Verify the Qdrant collection now has at least one point.
    tokio::time::sleep(Duration::from_millis(300)).await; // let the index settle
    let svc = QdrantService::new(qdrant_client.clone());
    let count = svc.count_items(collection).await.expect("count");
    assert!(
        count > 0,
        "Qdrant collection should have at least 1 point, got {count}"
    );

    // Query to verify the content is searchable, filtered to our test group.
    let q_emb = embedders
        .dense
        .encode_query("systems programming language")
        .expect("encode query");
    let filter = Filter::must([Condition::matches("group", test_group.clone())]);
    let result = svc
        .query_items(
            collection,
            &q_emb,
            Some("systems programming language"),
            5,
            Some(filter),
            Include::all(),
            Some(&embedders.bm25),
        )
        .await
        .expect("query");
    assert!(!result.is_empty(), "query should return hits");
    assert!(
        result.documents[0].iter().any(|d| d.contains("Rust")),
        "Rust doc should be in hits: {:?}",
        result.documents[0]
    );

    // Cleanup: delete all points tagged with our test group.
    let cleanup_filter = Filter::must([Condition::matches("group", test_group)]);
    let _ = svc
        .delete_items(collection, None, Some(cleanup_filter))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires local zip file via LLAMA_ZIP_PATH + bundled qdrant + models"]
async fn end_to_end_zip_code_graph_and_embeddings() {
    use mcp_nano_lib::services::graph::GraphService;
    use mcp_nano_lib::worker::progress::ProgressCallback;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    let zip_src = std::env::var("LLAMA_ZIP_PATH")
        .unwrap_or_else(|_| "/home/chris/Downloads/llama.cpp-master.zip".to_string());
    let src_path = std::path::Path::new(&zip_src);
    assert!(src_path.exists(), "zip file not found at {zip_src}");

    let embedders = load_embedders().expect("models must exist");
    let (qdrant_client, _guard) = spawn_qdrant().await.expect("spawn qdrant");

    create_test_collection(&qdrant_client, "codebase", embedders.dense.dim())
        .await
        .expect("create codebase collection");

    let work_dir = tempfile::tempdir().expect("work tempdir");
    let zip_copy = work_dir.path().join("llama.cpp-master.zip");
    std::fs::copy(src_path, &zip_copy).expect("copy zip to temp dir");

    let pool = open_sqlite_pool(work_dir.path()).await;
    let qdrant_service = QdrantService::new(qdrant_client.clone());
    let ingestion = IngestionService::new(
        embedders.clone(),
        qdrant_service.clone(),
        pool.clone(),
        &models_dir(),
    )
    .expect("build ingestion service");

    let total_t0 = Instant::now();
    let graph_start: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let graph_start_cb = Arc::clone(&graph_start);
    let last_pct = Arc::new(std::sync::atomic::AtomicI32::new(-1));
    let progress: ProgressCallback = Arc::new(move |pct, msg| {
        let graph_start_cb = Arc::clone(&graph_start_cb);
        let last_pct = Arc::clone(&last_pct);
        Box::pin(async move {
            let prev = last_pct.swap(pct, std::sync::atomic::Ordering::SeqCst);
            if msg
                .as_deref()
                .is_some_and(|m| m.contains("Resolving code graph"))
            {
                let mut guard = graph_start_cb.lock().unwrap();
                if guard.is_none() {
                    *guard = Some(Instant::now());
                    eprintln!(
                        "[{:.2}s] >>> ENTERED: Resolving code graph... (99%)",
                        total_t0.elapsed().as_secs_f64()
                    );
                }
            } else if pct != prev && (pct % 10 == 0 || pct >= 98) {
                eprintln!(
                    "[{:.2}s] progress {pct}%: {}",
                    total_t0.elapsed().as_secs_f64(),
                    msg.unwrap_or_default()
                );
            }
        })
    });

    let params = serde_json::json!({
        "zip_path": zip_copy.to_string_lossy(),
        "zip_filename": "llama.cpp-master.zip",
        "embedding_options": {
            "collection": "codebase",
            "repo_name": "llama.cpp-master",
        },
    });

    let msg = ingestion
        .process_zip_upload(params, progress, CancellationToken::new())
        .await
        .expect("process_zip_upload should succeed");

    let total_elapsed = total_t0.elapsed();
    let graph_elapsed = graph_start
        .lock()
        .unwrap()
        .map(|t| t.elapsed())
        .unwrap_or_default();

    let graph = GraphService::new(pool.clone());
    let stats = graph
        .get_repo_stats("llama.cpp-master")
        .await
        .expect("repo graph stats");
    let qdrant_count = qdrant_service.count_items("codebase").await.expect("count");

    eprintln!(
        "DONE: {msg}\n  total={:.2}s | graph_phase={:.2}s | qdrant_points={qdrant_count}\n  graph_files={} nodes={} edges={} pending={} failed={}",
        total_elapsed.as_secs_f64(),
        graph_elapsed.as_secs_f64(),
        stats.files,
        stats.nodes,
        stats.edges,
        stats.unresolved_pending,
        stats.unresolved_failed
    );

    assert!(stats.files > 1000, "expected >1000 graph files");
    assert!(stats.nodes > 10000, "expected >10000 graph nodes");
    assert!(stats.edges > 50000, "expected >50000 graph edges (contains + resolved)");
    assert_eq!(stats.unresolved_pending, 0, "no refs should remain pending");
    assert!(
        graph_elapsed.as_secs() < 30,
        "graph resolution + sqlite commit should finish in <30s, took {graph_elapsed:?}"
    );
    assert!(qdrant_count > 10000, "expected >10000 Qdrant points");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires local zip file via LLAMA_ZIP_PATH"]
async fn llama_cpp_zip_graph_extraction_and_resolution() {
    use mcp_nano_lib::services::file_filters::IngestFilter;
    use mcp_nano_lib::services::graph::{extract_file, GraphService};
    use mcp_nano_lib::services::ingestion::code_chunker::{
        is_code_file, language_for_file, read_file_text,
    };
    use rayon::prelude::*;
    use std::time::Instant;

    let zip_src = std::env::var("LLAMA_ZIP_PATH")
        .unwrap_or_else(|_| "/home/chris/Downloads/llama.cpp-master.zip".to_string());
    let src_path = std::path::Path::new(&zip_src);
    assert!(src_path.exists(), "zip file not found at {zip_src}");

    let t0 = Instant::now();
    let work_dir = tempfile::tempdir().expect("tempdir");
    let extract_dir = work_dir.path().join("extracted");
    std::fs::create_dir_all(&extract_dir).unwrap();

    let file = std::fs::File::open(src_path).expect("open zip");
    let mut archive = zip::ZipArchive::new(file).expect("read zip");
    archive.extract(&extract_dir).expect("extract zip");
    let unzip_s = t0.elapsed().as_secs_f64();

    let filter = IngestFilter::new(true, false);
    let mut code_files: Vec<(std::path::PathBuf, String)> = Vec::new();
    for entry in walkdir::WalkDir::new(&extract_dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
    {
        let p = entry.path();
        let rel_path = p.strip_prefix(&extract_dir).unwrap_or(p);
        if !filter.allows(p, rel_path) || !is_code_file(p) {
            continue;
        }
        let rel = rel_path.to_string_lossy().replace('\\', "/");
        let rel = rel
            .strip_prefix("llama.cpp-master/")
            .unwrap_or(&rel)
            .to_string();
        code_files.push((p.to_path_buf(), rel));
    }

    let t_ext = Instant::now();
    let extractions: Vec<_> = code_files
        .par_iter()
        .filter_map(|(path, rel)| {
            let src = read_file_text(path).ok()?;
            let lang = language_for_file(path, Some(&src))?;
            let ext = extract_file("llama.cpp-master", rel, lang, &src);
            if ext.nodes.is_empty() {
                None
            } else {
                Some(ext)
            }
        })
        .collect();
    let ext_s = t_ext.elapsed().as_secs_f64();

    let pool = open_sqlite_pool(work_dir.path()).await;
    let graph = GraphService::new(pool);

    let t_graph = Instant::now();
    let summary = graph
        .index_repo_extractions_with_cancel(
            "llama.cpp-master",
            extractions,
            &CancellationToken::new(),
        )
        .await
        .expect("index_repo_extractions_with_cancel");
    let graph_s = t_graph.elapsed().as_secs_f64();

    let stats = graph.get_repo_stats("llama.cpp-master").await.unwrap();
    eprintln!(
        "llama.cpp-master graph benchmark:\n  unzip={unzip_s:.2}s | tree-sitter extract={ext_s:.2}s | resolve+sqlite={graph_s:.2}s\n  files={} nodes={} edges={} resolved={} failed={} pending={}",
        stats.files,
        stats.nodes,
        stats.edges,
        summary.resolved,
        summary.failed,
        stats.unresolved_pending
    );

    assert!(stats.files > 1000);
    assert!(stats.nodes > 20000);
    assert!(summary.resolved > 50000);
    assert_eq!(stats.unresolved_pending, 0);
    assert!(
        graph_s < 20.0,
        "resolve + sqlite commit took too long: {graph_s:.2}s"
    );
}
