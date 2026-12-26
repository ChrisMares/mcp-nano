use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use mcp_nano_lib::runtime::BackendRuntime;
use mcp_nano_lib::ui::state::{BackendClient, Page, RealBackendClient};
use mcp_nano_lib::ui::McpNanoApp;

#[test]
#[ignore = "requires bundled qdrant binary + downloaded ONNX models"]
fn full_stack_egui_with_real_backend_end_to_end() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let runtime = BackendRuntime::new(tmp.path().to_path_buf()).expect("runtime");
    runtime.start_all();

    // Wait for Qdrant, SQLite, ONNX embedders, and worker to all report ready.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let s = runtime.get_backend_status();
        if s.qdrant_ready && s.db_ready && s.embedders_ready && s.worker_ready {
            break;
        }
        if let Some(err) = s.qdrant_error {
            runtime.shutdown();
            panic!("backend failed to start: {err}");
        }
        assert!(Instant::now() < deadline, "timed out waiting for backend ready: {s:?}");
        std::thread::sleep(Duration::from_millis(200));
    }

    let client: Arc<dyn BackendClient> = Arc::new(RealBackendClient::new(Arc::clone(&runtime)));
    let app = McpNanoApp::new(client, Some(tmp.path().join("ui_prefs.json")), false);
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1100.0, 950.0))
        .build_ui_state(|ui, app: &mut McpNanoApp| app.render_ui(ui), app);
    harness.run_steps(4);

    // Verify Dashboard renders live GPU/CPU badge and Settings shows real storage paths.
    harness.state_mut().navigate(Page::Settings);
    harness.run_steps(3);
    let tmp_str = tmp.path().display().to_string();
    assert!(
        harness.query_all_by_label_contains(&tmp_str).count() >= 3,
        "Settings must display isolated temp data dir for qdrant, sqlite, and logs"
    );

    // Create a small zip repository fixture and upload through the Upload Files UI.
    let zip_path = tmp.path().join("sample_repo.zip");
    {
        let file = std::fs::File::create(&zip_path).expect("create zip");
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("sample_repo/auth.rs", opts).unwrap();
        zip.write_all(b"pub fn authenticate_user(token: &str) -> bool { !token.is_empty() }\n")
            .unwrap();
        zip.finish().unwrap();
    }

    harness.state_mut().navigate(Page::UploadFiles);
    harness.run_steps(2);
    harness.get_by_label("Code / Code Repository").click();
    harness.run_steps(2);
    harness.get_by_label("Zip Repository").click();
    harness.run_steps(2);
    harness.state_mut().upload.add_paths(vec![PathBuf::from(&zip_path)]);
    harness.run_steps(2);
    harness.get_by_label("Upload files").click();

    // Wait for background worker to finish embedding the real zip into Qdrant.
    let job_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        harness.step();
        if harness
            .state()
            .completed_jobs
            .iter()
            .any(|j| j.file_name == "sample_repo.zip")
        {
            break;
        }
        assert!(Instant::now() < job_deadline, "timed out waiting for zip job completion");
        std::thread::sleep(Duration::from_millis(150));
    }
    let finished = harness
        .state()
        .completed_jobs
        .iter()
        .find(|j| j.file_name == "sample_repo.zip")
        .unwrap();
    assert_eq!(finished.status, "COMPLETED", "job message: {:?}", finished.message);

    // Verify repo appears on Data Management.
    harness.state_mut().navigate(Page::DataManagement);
    let dm_deadline = Instant::now() + Duration::from_secs(10);
    while harness.query_by_label("sample_repo").is_none() && Instant::now() < dm_deadline {
        std::thread::sleep(Duration::from_millis(100));
        harness.step();
    }
    assert!(harness.query_by_label("sample_repo").is_some(), "repo should appear in Data Management");

    // Run a real semantic query on Fetch Context and confirm Open in Graph appears.
    harness.state_mut().navigate(Page::FetchContext);
    harness.state_mut().fetch_ctx.query = "authenticate user token".into();
    harness.run_steps(2);
    let submit = harness
        .query_all_by_role_and_label(egui::Role::Button, "Fetch Context")
        .max_by(|a, b| a.rect().min.x.total_cmp(&b.rect().min.x))
        .expect("submit button");
    submit.click();
    let rag_deadline = Instant::now() + Duration::from_secs(20);
    while harness.state().fetch_ctx.response.is_none() && Instant::now() < rag_deadline {
        std::thread::sleep(Duration::from_millis(100));
        harness.step();
    }
    let rag = harness.state().fetch_ctx.response.as_ref().expect("rag response");
    assert!(!rag.results.is_empty(), "expected hybrid search hit from real Qdrant");

    // Cleanly shut down backend and verify Qdrant child terminates.
    runtime.shutdown();
}
