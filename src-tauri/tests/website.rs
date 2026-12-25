//! Integration tests for the website crawler + section-aware scraper.
//!
//! - Offline fixture tests exercise `scrape_html` / helpers.
//! - Local HTTP server tests exercise the crawler's link discovery, the
//!   directory-trailing-slash join fix, and JavaScript rendering through a
//!   stand-in browser, all without external network.
//! - Live GoJS tests crawl/scrape/embed https://gojs.net/latest/api/ (network).

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;

use axum::response::Html;
use axum::routing::get;
use axum::Router;
use mcp_nano_lib::services::ingestion::types::DocumentChunk;
use mcp_nano_lib::services::ingestion::website;
use serde_json::Map;
use tokio::sync::oneshot;
use tokio::time::{sleep, Duration};
use tokio_util::sync::CancellationToken;

mod common;

fn website_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/test_data/website")
}

#[test]
fn scrape_html_extracts_title_and_sections() {
    let sample =
        std::fs::read_to_string(website_dir().join("section_packing_sample.html")).unwrap();
    let (title, sections) = website::scrape_html(&sample);
    assert_eq!(title, "Packing Sample");
    assert!(!sections.is_empty(), "expected at least one section");

    let heading_paths: Vec<String> = sections
        .iter()
        .map(|s| s.heading_path.join(" > "))
        .collect();
    assert!(
        heading_paths.iter().any(|p| p == "Guide"),
        "expected Guide heading: {heading_paths:?}"
    );
    for sub in [
        "Intro",
        "Install",
        "Configure",
        "Execute",
        "Validate",
        "Troubleshoot",
    ] {
        assert!(
            heading_paths.iter().any(|p| p == &format!("Guide > {sub}")),
            "expected Guide > {sub} heading: {heading_paths:?}"
        );
    }
}

#[test]
fn scrape_html_collects_section_content() {
    let sample =
        std::fs::read_to_string(website_dir().join("section_packing_sample.html")).unwrap();
    let (_title, sections) = website::scrape_html(&sample);
    let intro = sections
        .iter()
        .find(|s| s.heading_path.iter().any(|h| h == "Intro"))
        .expect("missing Intro section");
    assert!(
        intro.content.contains("intro explains the purpose"),
        "Intro section content missing: {:?}",
        intro
    );
}

#[test]
fn make_website_key_serializes_compactly() {
    let key = website::make_website_key("https://example.com/", "docs", "2026-01-02T03:04:05Z");
    assert_eq!(
        key,
        r#"["https://example.com/","docs","2026-01-02T03:04:05Z"]"#
    );
}

#[test]
fn merge_small_chunks_keeps_passthrough_for_single_chunk() {
    let out = website::merge_small_chunks(vec!["short".to_string()], 512);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0], "short");
}

#[test]
fn merge_small_chunks_batches_small_chunks_together() {
    let chunks: Vec<String> = (0..6).map(|i| format!("chunk-{i} with padding")).collect();
    let packed = website::merge_small_chunks(chunks.clone(), 384);
    assert_eq!(
        packed.len(),
        1,
        "six ~20-char chunks fit the 384-token budget"
    );
    assert_eq!(packed[0], chunks.join("\n"));

    let kept = website::merge_small_chunks(chunks, 5);
    assert_eq!(
        kept.len(),
        6,
        "a 5-token budget cannot hold two ~20-char chunks"
    );
}

#[test]
fn merge_small_chunks_respects_max_token_budget() {
    let chunk = "word ".repeat(200); // ~1000 chars (~250 tokens)
    let out = website::merge_small_chunks(vec![chunk.clone(), chunk.clone(), chunk], 384);
    assert_eq!(
        out.len(),
        3,
        "two ~250-token chunks would exceed the 384-token budget"
    );
}

fn default_options() -> website::WebsiteChunkOptions {
    website::WebsiteChunkOptions::default()
}

/// Serve a tiny multi-page site that mirrors the GoJS layout: index lives at a
/// directory URL (`/api/`) and links to relative `symbols/*.html` pages.
async fn spawn_dir_site() -> (String, oneshot::Sender<()>) {
    let index = Html(
        r#"<!doctype html><html><head><title>API Index</title></head>
        <body>
          <h1>API</h1>
          <p>Index of symbols.</p>
          <a href="symbols/Adornment.html">Adornment</a>
          <a href="symbols/Diagram.html">Diagram</a>
          <a href="symbols/Node.html">Node</a>
          <a href="../learn/">Learn</a>
        </body></html>"#,
    );
    let adornment = Html(
        r#"<!doctype html><html><head><title>Adornment</title></head>
        <body><h1>Adornment</h1><p>An Adornment is a special Part used for selection handles.</p></body></html>"#,
    );
    let diagram = Html(
        r#"<!doctype html><html><head><title>Diagram</title></head>
        <body><h1>Diagram</h1><p>A Diagram is a surface for displaying and editing nodes and links.</p></body></html>"#,
    );
    let node = Html(
        r#"<!doctype html><html><head><title>Node</title></head>
        <body><h1>Node</h1><p>A Node is a Part that may have ports and connections.</p></body></html>"#,
    );

    let app = Router::new()
        .route("/latest/api/", get(move || async move { index }))
        .route(
            "/latest/api/symbols/Adornment.html",
            get(move || async move { adornment }),
        )
        .route(
            "/latest/api/symbols/Diagram.html",
            get(move || async move { diagram }),
        )
        .route(
            "/latest/api/symbols/Node.html",
            get(move || async move { node }),
        )
        .route(
            "/latest/learn",
            get(|| async {
                Html("<html><body><h1>Learn</h1><p>Learning materials.</p></body></html>")
            }),
        )
        .route(
            "/latest/learn/",
            get(|| async {
                Html("<html><body><h1>Learn</h1><p>Learning materials.</p></body></html>")
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await
            .ok();
    });
    (format!("http://{addr}"), tx)
}

/// Serve pages listed only in a nested sitemap. The index page intentionally
/// contains no links, proving sitemap discovery supplements HTML BFS crawling.
async fn spawn_sitemap_site() -> (String, oneshot::Sender<()>) {
    let index = Html("<html><body><h1>Index</h1></body></html>");
    let guide = Html("<html><body><h1>Guide</h1><p>Sitemap-only guide.</p></body></html>");
    let reference =
        Html("<html><body><h1>Reference</h1><p>Sitemap-only reference.</p></body></html>");
    let installation =
        Html("<html><body><h1>Installation</h1><p>Extensionless sitemap page.</p></body></html>");
    let blog = Html("<html><body><h1>Blog</h1><p>Blog content.</p></body></html>");
    let docs_guide =
        Html("<html><body><h1>Docs Guide</h1><p>Documentation content.</p></body></html>");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let sitemap_index = format!(
        r#"<?xml version="1.0"?><sitemapindex><sitemap><loc>{origin}/pages.xml</loc></sitemap></sitemapindex>"#
    );
    let pages_sitemap = format!(
        r#"<?xml version="1.0"?><urlset><url><loc>{origin}/guide.html</loc></url><url><loc>{origin}/reference.html</loc></url><url><loc>{origin}/get-started-installation</loc></url></urlset>"#
    );
    let secondary_sitemap = format!(
        r#"<?xml version="1.0"?><urlset><url><loc>{origin}/blog.html</loc></url><url><loc>{origin}/docs/guide.html</loc></url></urlset>"#
    );
    let app = Router::new()
        .route("/", get(move || async move { index }))
        .route("/guide.html", get(move || async move { guide }))
        .route("/reference.html", get(move || async move { reference }))
        .route(
            "/get-started-installation",
            get(move || async move { installation }),
        )
        .route(
            "/sitemap.xml",
            get(move || {
                let sitemap_index = sitemap_index.clone();
                async move { sitemap_index }
            }),
        )
        .route(
            "/pages.xml",
            get(move || {
                let pages_sitemap = pages_sitemap.clone();
                async move { pages_sitemap }
            }),
        )
        .route(
            "/secondary.xml",
            get(move || {
                let secondary_sitemap = secondary_sitemap.clone();
                async move { secondary_sitemap }
            }),
        )
        .route(
            "/robots.txt",
            get(|| async { "Sitemap: /sitemap.xml\nSitemap: /secondary.xml\n" }),
        )
        .route("/blog.html", get(move || async move { blog }))
        .route("/docs/guide.html", get(move || async move { docs_guide }));
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await
            .ok();
    });
    (origin, tx)
}

#[tokio::test]
async fn crawl_website_resolves_relative_links_from_directory_index() {
    let (origin, shutdown) = spawn_dir_site().await;
    let start = format!("{origin}/latest/api/");
    // same_domain_only=false: the `../learn/` link intentionally leaves the
    // /latest/api/ path scope, which the scope filter would drop.
    let urls =
        website::crawl_website_with_options_and_cancellation(&start, 1, false, false, None, None)
            .await
            .expect("crawl");
    let _ = shutdown.send(());

    let set: HashSet<_> = urls.iter().cloned().collect();
    assert!(
        set.iter().any(|u| u.ends_with("/latest/api")),
        "missing index in {urls:?}"
    );
    for sym in ["Adornment", "Diagram", "Node"] {
        let suffix = format!("/latest/api/symbols/{sym}.html");
        assert!(
            set.iter().any(|u| u.ends_with(&suffix)),
            "missing {suffix} in {urls:?}"
        );
    }
    assert!(
        set.iter().any(|u| u.ends_with("/latest/learn")),
        "missing learn page in {urls:?}"
    );
    assert!(
        urls.len() >= 5,
        "expected index + 3 symbols + learn, got {} ({urls:?})",
        urls.len()
    );
}

#[tokio::test]
async fn crawl_website_discovers_urls_from_nested_sitemap() {
    let (origin, shutdown) = spawn_sitemap_site().await;
    let urls =
        website::crawl_website_with_options_and_cancellation(&origin, 0, true, false, None, None)
            .await
            .expect("crawl");
    let _ = shutdown.send(());

    let set: HashSet<_> = urls.iter().cloned().collect();
    for path in ["guide.html", "reference.html", "get-started-installation"] {
        let expected = format!("{origin}/{path}");
        assert!(set.contains(&expected), "missing {expected} in {urls:?}");
    }
    assert!(set.contains(&format!("{origin}/blog.html")));
}

#[tokio::test]
async fn crawl_website_current_site_section_excludes_sibling_paths() {
    let (origin, shutdown) = spawn_sitemap_site().await;
    let start = format!("{origin}/docs/");
    let urls =
        website::crawl_website_with_options_and_cancellation(&start, 0, true, false, None, None)
            .await
            .expect("crawl");
    let _ = shutdown.send(());

    assert!(urls.iter().any(|url| url.ends_with("/docs/guide.html")));
    assert!(!urls.iter().any(|url| url.ends_with("/blog.html")));
}

#[tokio::test]
async fn crawl_website_stops_when_cancelled() {
    let _cache_guard = CACHE_LOCK.lock().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/",
        get(|| async {
            sleep(Duration::from_secs(5)).await;
            Html("<html><body><h1>Slow page</h1></body></html>")
        }),
    );
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .ok();
    });

    let cancellation = CancellationToken::new();
    let start = format!("http://{addr}/");
    let task_cancellation = cancellation.clone();
    let task = tokio::spawn(async move {
        website::crawl_website_with_options_and_cancellation(
            &start,
            1,
            true,
            false,
            Some(task_cancellation),
            None,
        )
        .await
    });
    sleep(Duration::from_millis(100)).await;
    cancellation.cancel();

    let result = task.await.unwrap();
    let _ = shutdown.send(());
    assert!(result.unwrap_err().to_string().contains("cancelled"));
}

/// `process_website_with_progress` scrapes pages concurrently: 5 pages that
/// each take 400ms must finish well under the 2s a sequential loop would
/// need, and chunks must stay in input order.
#[tokio::test]
async fn process_website_scrapes_pages_concurrently() {
    async fn slow_page() -> Html<&'static str> {
        sleep(Duration::from_millis(400)).await;
        Html(
            "<html><head><title>Slow page</title></head>\
             <body><h1>Slow page</h1><p>Concurrent content.</p></body></html>",
        )
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/p0", get(slow_page))
        .route("/p1", get(slow_page))
        .route("/p2", get(slow_page))
        .route("/p3", get(slow_page))
        .route("/p4", get(slow_page));
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .ok();
    });

    let urls: Vec<String> = (0..5).map(|n| format!("http://{addr}/p{n}")).collect();
    let started = std::time::Instant::now();
    let chunks = website::process_website_with_progress(
        &urls,
        &Map::new(),
        None,
        &default_options(),
        None,
        None,
    )
    .await
    .expect("process website");
    let elapsed = started.elapsed();
    let _ = shutdown.send(());

    assert_eq!(chunks.len(), urls.len(), "expected one chunk per page");
    assert!(
        chunks
            .iter()
            .all(|c| c.content.contains("Concurrent content")),
        "unexpected chunk content"
    );
    for (chunk, url) in chunks.iter().zip(&urls) {
        assert_eq!(chunk.file_name, *url, "chunks must stay in input order");
    }
    assert!(
        elapsed < Duration::from_millis(1500),
        "scraping 5 x 400ms pages took {elapsed:?}; expected concurrent execution"
    );
}

/// Serve `routes` as HTML from a local server. Returns the origin and a
/// shutdown handle.
async fn spawn_static_site(routes: Vec<(&'static str, String)>) -> (String, oneshot::Sender<()>) {
    let mut app = Router::new();
    for (path, body) in routes {
        app = app.route(path, get(move || async move { Html(body.clone()) }));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await
            .ok();
    });
    (format!("http://{addr}"), tx)
}

fn heading_path(chunk: &DocumentChunk) -> String {
    chunk
        .metadata
        .get("heading_path")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// The HTML cache is process-wide and some tests clear it, so tests that
/// depend on cached pages take turns.
static CACHE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn process_website_honours_a_small_chunk_size() {
    let body = format!(
        "<html><head><title>Long</title></head><body><h1>Long</h1><p>{}</p></body></html>",
        "word ".repeat(1000)
    );
    let (origin, shutdown) = spawn_static_site(vec![("/long", body)]).await;
    let urls = vec![format!("{origin}/long")];
    let with_defaults = website::process_website_with_progress(
        &urls,
        &Map::new(),
        None,
        &default_options(),
        None,
        None,
    )
    .await
    .expect("process website with default chunk size");
    let small = website::WebsiteChunkOptions {
        chunk_size: 64,
        chunk_overlap: 0,
        ..Default::default()
    };
    let with_small =
        website::process_website_with_progress(&urls, &Map::new(), None, &small, None, None)
            .await
            .expect("process website with small chunks");
    let _ = shutdown.send(());

    let longest = |chunks: &[DocumentChunk]| {
        chunks
            .iter()
            .map(|c| c.content.chars().count())
            .max()
            .unwrap_or(0)
    };
    assert!(
        longest(&with_small) <= 64 * 4,
        "a 64-token chunk size must cap chunks near 256 characters, got {}",
        longest(&with_small)
    );
    assert!(
        longest(&with_defaults) > 64 * 4,
        "the default chunk size should produce longer chunks"
    );
    assert!(
        with_small.len() > with_defaults.len(),
        "a smaller chunk size should produce more chunks: {} vs {}",
        with_small.len(),
        with_defaults.len()
    );
}

#[tokio::test]
async fn process_website_chunks_with_the_tokenizer_splitter() {
    use text_splitter::{ChunkConfig, TextSplitter};
    use tokenizers::Tokenizer;

    let tokenizer_path = common::models_dir().join("arctic-embed-xs/tokenizer.json");
    let Ok(tokenizer) = Tokenizer::from_file(&tokenizer_path) else {
        eprintln!("skipping: {} not found", tokenizer_path.display());
        return;
    };
    let body = format!(
        "<html><head><title>Site Name</title></head><body>\
         <h1>First Topic</h1><p>{}</p><h2>Second Topic</h2><p>{}</p></body></html>",
        "alpha ".repeat(400),
        "bravo ".repeat(400)
    );
    let (origin, shutdown) = spawn_static_site(vec![("/tokenized", body)]).await;
    let urls = vec![format!("{origin}/tokenized")];

    let splitter = |size, tokenizer: &Tokenizer| {
        TextSplitter::new(
            ChunkConfig::new(size)
                .with_sizer(tokenizer.clone())
                .with_overlap(0)
                .expect("valid chunk config"),
        )
    };
    let small = website::WebsiteChunkOptions {
        chunk_size: 64,
        chunk_overlap: 0,
        ..Default::default()
    };
    let small_splitter = splitter(64, &tokenizer);
    let with_small = website::process_website_with_progress(
        &urls,
        &Map::new(),
        Some(&small_splitter),
        &small,
        None,
        None,
    )
    .await
    .expect("process website with small tokenizer chunks");
    let default_splitter = splitter(448, &tokenizer);
    let with_default = website::process_website_with_progress(
        &urls,
        &Map::new(),
        Some(&default_splitter),
        &default_options(),
        None,
        None,
    )
    .await
    .expect("process website with default tokenizer chunks");
    let _ = shutdown.send(());

    let tokens = |chunk: &DocumentChunk| {
        tokenizer
            .encode(chunk.content.clone(), false)
            .expect("tokenize chunk")
            .get_ids()
            .len()
    };
    for chunk in &with_small {
        assert!(
            tokens(chunk) <= 64,
            "chunk over 64 tokens: {:?}",
            chunk.content
        );
    }
    for chunk in &with_default {
        assert!(
            tokens(chunk) <= 448,
            "chunk over 448 tokens: {:?}",
            chunk.content
        );
    }
    assert!(
        with_small.len() > with_default.len(),
        "a smaller chunk size should produce more chunks: {} vs {}",
        with_small.len(),
        with_default.len()
    );

    for chunk in with_small.iter().chain(&with_default) {
        let heading = heading_path(chunk);
        assert!(
            heading == "First Topic" || heading == "First Topic > Second Topic",
            "chunk should carry a section heading, got {heading:?}"
        );
    }
}

#[tokio::test]
async fn process_website_attributes_chunks_to_section_headings() {
    let body = format!(
        "<html><head><title>Site Name</title></head><body>\
         <h1>First Topic</h1><p>{}</p><h2>Second Topic</h2><p>{}</p></body></html>",
        "alpha ".repeat(70),
        "bravo ".repeat(70)
    );
    let (origin, shutdown) = spawn_static_site(vec![("/headings", body)]).await;
    let urls = vec![format!("{origin}/headings")];
    let options = website::WebsiteChunkOptions {
        chunk_size: 64,
        chunk_overlap: 0,
        ..Default::default()
    };
    let chunks =
        website::process_website_with_progress(&urls, &Map::new(), None, &options, None, None)
            .await
            .expect("process website");
    let _ = shutdown.send(());

    let mut headings: Vec<String> = chunks.iter().map(heading_path).collect();
    headings.sort();
    headings.dedup();
    assert_eq!(
        headings,
        vec![
            "First Topic".to_string(),
            "First Topic > Second Topic".to_string()
        ],
        "chunks must carry section headings, never the page title"
    );
}

#[tokio::test]
async fn process_website_batches_small_sections_into_shared_chunks() {
    let sample =
        std::fs::read_to_string(website_dir().join("section_packing_sample.html")).unwrap();
    let (origin, shutdown) = spawn_static_site(vec![("/packing", sample)]).await;
    let urls = vec![format!("{origin}/packing")];
    let chunks = website::process_website_with_progress(
        &urls,
        &Map::new(),
        None,
        &default_options(),
        None,
        None,
    )
    .await
    .expect("process website");
    let _ = shutdown.send(());

    assert_eq!(
        chunks.len(),
        1,
        "short sections should be batched into one chunk: {:?}",
        chunks.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let heading = heading_path(&chunks[0]);
    assert!(
        heading.starts_with("Guide"),
        "the chunk should be attributed to a section heading, got {heading:?}"
    );
    for name in [
        "Intro",
        "Install",
        "Configure",
        "Execute",
        "Validate",
        "Troubleshoot",
    ] {
        assert!(
            chunks[0].content.contains(name),
            "section {name} missing from the shared chunk"
        );
    }
}

/// Tests that set `WEBSITE_BROWSER_PATH` to a stand-in browser take turns.
#[cfg(unix)]
static BROWSER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Write an executable stand-in for Chromium into a fresh directory, using
/// `script` to build it from that directory, and return the directory.
#[cfg(unix)]
fn write_fake_browser(script: impl FnOnce(&std::path::Path) -> String) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("fake browser dir");
    let path = dir.path().join("browser.sh");
    std::fs::write(&path, script(dir.path())).expect("write fake browser");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make fake browser executable");
    dir
}

#[cfg(unix)]
struct FakeBrowserEnv;

#[cfg(unix)]
impl Drop for FakeBrowserEnv {
    fn drop(&mut self) {
        std::env::remove_var("WEBSITE_BROWSER_PATH");
    }
}

/// Point `WEBSITE_BROWSER_PATH` at the stand-in browser in `dir` until the
/// returned guard is dropped.
#[cfg(unix)]
fn use_fake_browser(dir: &tempfile::TempDir) -> FakeBrowserEnv {
    std::env::set_var("WEBSITE_BROWSER_PATH", dir.path().join("browser.sh"));
    FakeBrowserEnv
}

#[cfg(unix)]
fn rendered_page() -> String {
    format!(
        r#"<html><head><title>Rendered App</title></head><body><h1>Rendered Heading</h1><p>{}</p><a href="/static">Static page</a><a href="/fallback">Fallback page</a></body></html>"#,
        "rendered body text ".repeat(30)
    )
}

/// With JavaScript rendering on, only a JS shell reaches the browser; a page
/// with enough server-rendered text skips it, and a failed render falls back
/// to the HTTP body. Embedding then reuses the pages cached by the crawl, so
/// nothing is fetched or rendered a second time.
#[cfg(unix)]
#[tokio::test]
async fn js_crawl_renders_only_shells_and_embed_reuses_cached_pages() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let _cache_guard = CACHE_LOCK.lock().await;
    let _browser_guard = BROWSER_LOCK.lock().await;
    let browser_dir = write_fake_browser(|dir| {
        format!(
            r#"#!/bin/sh
for arg in "$@"; do url="$arg"; done
printf '%s\n' "$url" >> '{log}'
case "$url" in
    *fallback*) echo "mock browser cannot render this page" >&2; exit 1 ;;
esac
printf '%s' '{rendered}'
"#,
            log = dir.join("renders.log").display(),
            rendered = rendered_page(),
        )
    });
    let render_log = browser_dir.path().join("renders.log");
    let _env = use_fake_browser(&browser_dir);

    let static_body = format!(
        "<html><head><title>Static</title></head><body><h1>Static Heading</h1><p>{}</p><a href=\"#\">A</a><a href=\"#\">B</a><a href=\"#\">C</a></body></html>",
        "static body text ".repeat(40)
    );
    let fallback = "<html><body><h1>Fallback Heading</h1><p>Fallback body text.</p></body></html>";
    let fallback = fallback.to_string();
    let fallback_route = get(move || {
        let fallback = fallback.clone();
        async move { Html(fallback) }
    });
    let shell_hits = Arc::new(AtomicUsize::new(0));
    let static_hits = Arc::new(AtomicUsize::new(0));
    let hits = shell_hits.clone();
    let body = JS_SHELL.to_string();
    let shell_route = get(move || {
        let hits = hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Html(body.clone())
        }
    });
    let hits = static_hits.clone();
    let static_route = get(move || {
        let hits = hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Html(static_body.clone())
        }
    });
    let app = Router::new()
        .route("/", shell_route)
        .route("/static", static_route)
        .route("/fallback", fallback_route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .ok();
    });

    let crawled = website::crawl_website_with_options_and_cancellation(
        &format!("{origin}/"),
        1,
        false,
        true,
        None,
        None,
    )
    .await
    .expect("js crawl");
    let found: HashSet<String> = crawled.iter().cloned().collect();
    assert!(
        found.contains(&format!("{origin}/fallback")),
        "the link written by the rendered page was not discovered: {crawled:?}"
    );
    assert!(
        found.contains(&format!("{origin}/static")),
        "missing static page: {crawled:?}"
    );

    let renders = std::fs::read_to_string(&render_log).expect("render log");
    let rendered: Vec<&str> = renders.lines().collect();
    assert_eq!(
        rendered.len(),
        2,
        "only the shell and the failing page should reach the browser: {rendered:?}"
    );
    assert!(
        rendered.iter().any(|url| url.ends_with('/')),
        "the shell should be rendered: {rendered:?}"
    );
    assert!(
        rendered.iter().any(|url| url.ends_with("/fallback")),
        "the failing page should be attempted: {rendered:?}"
    );
    assert!(
        !rendered.iter().any(|url| url.ends_with("/static")),
        "a page with enough server-rendered text must not be rendered: {rendered:?}"
    );

    let options = website::WebsiteChunkOptions {
        render_javascript: true,
        ..Default::default()
    };
    let chunks =
        website::process_website_with_progress(&crawled, &Map::new(), None, &options, None, None)
            .await
            .expect("embed js pages");
    let _ = shutdown.send(());

    assert_eq!(
        std::fs::read_to_string(&render_log).unwrap(),
        renders,
        "embedding must reuse the pages cached by the crawl"
    );
    assert_eq!(shell_hits.load(Ordering::SeqCst), 1);
    assert_eq!(static_hits.load(Ordering::SeqCst), 1);
    let text = chunks
        .iter()
        .map(|c| c.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for expected in ["Rendered Heading", "Static Heading", "Fallback Heading"] {
        assert!(text.contains(expected), "missing {expected:?} in chunks");
    }
}

#[cfg(unix)]
const JS_SHELL: &str = r#"<html><head><script src="/app.js"></script></head><body><div id="root"></div></body></html>"#;

/// When the browser refuses to start with its sandbox enabled, the page is
/// rendered again without it.
#[cfg(unix)]
#[tokio::test]
async fn render_retries_without_sandbox_when_the_browser_refuses_it() {
    let _browser_guard = BROWSER_LOCK.lock().await;
    let browser_dir = write_fake_browser(|_| {
        format!(
            r#"#!/bin/sh
sandboxed=1
for arg in "$@"; do
    [ "$arg" = "--no-sandbox" ] && sandboxed=0
    url="$arg"
done
if [ "$sandboxed" = 1 ]; then
    echo "FATAL: No usable sandbox! See https://chromium.googlesource.com/chromium/src/+/HEAD/docs/linux/sandbox_development.md." >&2
    exit 1
fi
printf '%s' '{rendered}'
"#,
            rendered = rendered_page(),
        )
    });
    let _env = use_fake_browser(&browser_dir);

    let (origin, shutdown) = spawn_static_site(vec![("/", JS_SHELL.to_string())]).await;
    let crawled = website::crawl_website_with_options_and_cancellation(
        &format!("{origin}/"),
        1,
        true,
        true,
        None,
        None,
    )
    .await
    .expect("js crawl");
    let _ = shutdown.send(());

    assert!(
        crawled.iter().any(|url| url.ends_with("/static")),
        "the page should still be rendered after the sandboxed start failed: {crawled:?}"
    );
}

#[tokio::test]
#[ignore = "requires a Chromium-family browser on PATH or in WEBSITE_BROWSER_PATH"]
async fn js_shell_is_rendered_by_an_installed_browser() {
    let browser_names = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "msedge",
    ];
    let installed = std::env::var_os("WEBSITE_BROWSER_PATH").is_some()
        || std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path)
                .any(|dir| browser_names.iter().any(|name| dir.join(name).is_file()))
        });
    if !installed {
        eprintln!("skipping: no Chromium-family browser installed");
        return;
    }

    let shell = r#"<html><head><title>SPA</title></head><body><div id="root"></div><script>
document.getElementById("root").innerHTML = '<h1>Rendered Heading</h1><p>' + "rendered body text ".repeat(40) + '</p><a href="/static">Static page</a>';
</script></body></html>"#;
    let static_body = format!(
        "<html><head><title>Static</title></head><body><h1>Static Heading</h1><p>{}</p></body></html>",
        "static body text ".repeat(40)
    );
    let (origin, shutdown) =
        spawn_static_site(vec![("/", shell.to_string()), ("/static", static_body)]).await;
    let crawled = website::crawl_website_with_options_and_cancellation(
        &format!("{origin}/"),
        1,
        true,
        true,
        None,
        None,
    )
    .await
    .expect("js crawl");
    let _ = shutdown.send(());

    assert!(
        crawled.iter().any(|url| url.ends_with("/static")),
        "the link written by JavaScript was not discovered: {crawled:?}"
    );
}

#[tokio::test]
async fn crawl_populates_html_cache_and_scrape_consumes_it_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let _cache_guard = CACHE_LOCK.lock().await;
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_handler = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/cached",
        get(move || {
            let hits = hits_handler.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    (
                        axum::http::StatusCode::OK,
                        Html(
                            "<html><head><title>Cached</title></head>\
                             <body><h1>Cached Heading</h1><p>From crawl cache.</p></body></html>",
                        ),
                    )
                } else {
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Html("server error"),
                    )
                }
            }
        }),
    );
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .ok();
    });

    let url = format!("http://{addr}/cached");
    let crawled =
        website::crawl_website_with_options_and_cancellation(&url, 0, true, false, None, None)
            .await
            .expect("crawl");
    assert_eq!(crawled, vec![url.clone()]);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let chunks = website::process_website_with_progress(
        &crawled,
        &Map::new(),
        None,
        &default_options(),
        None,
        None,
    )
    .await
    .expect("scrape from cache");
    assert_eq!(chunks.len(), 1);
    assert!(chunks[0].content.contains("From crawl cache."));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "scrape should consume cached HTML without hitting server a second time"
    );

    let second = website::process_website_with_progress(
        &crawled,
        &Map::new(),
        None,
        &default_options(),
        None,
        None,
    )
    .await
    .expect("second scrape after cache entry was consumed");
    assert!(
        second.is_empty(),
        "cache entry must be evicted once consumed so second scrape hits the 500 response"
    );
    website::clear_html_cache();
    let _ = shutdown.send(());
}

#[tokio::test]
async fn process_website_with_progress_aborts_on_cancellation() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/slow",
        get(|| async {
            sleep(Duration::from_secs(5)).await;
            Html("<html><body><h1>Slow</h1><p>Content</p></body></html>")
        }),
    );
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .ok();
    });

    let cancellation = CancellationToken::new();
    let cancel_for_task = cancellation.clone();
    let urls = vec![format!("http://{addr}/slow")];
    let started = std::time::Instant::now();
    let handle = tokio::spawn(async move {
        website::process_website_with_progress(
            &urls,
            &Map::new(),
            None,
            &website::WebsiteChunkOptions::default(),
            None,
            Some(&cancel_for_task),
        )
        .await
    });
    sleep(Duration::from_millis(80)).await;
    cancellation.cancel();

    let err = handle.await.unwrap().unwrap_err();
    let _ = shutdown.send(());
    assert!(
        mcp_nano_lib::worker::is_job_cancelled(&err),
        "expected JobCancelled, got {err:#}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "cancellation should abort in-flight request promptly"
    );
}

#[tokio::test]
#[ignore = "requires network access to gojs.net"]
async fn crawl_website_gojs_api_discovers_symbol_pages() {
    let start = "https://gojs.net/latest/api/";
    let urls = match website::crawl_website_with_options_and_cancellation(
        start, 1, true, false, None, None,
    )
    .await
    {
        Ok(u) => u,
        Err(e) => {
            eprintln!("skipping live gojs crawl: {e:#}");
            return;
        }
    };

    let symbols: Vec<_> = urls
        .iter()
        .filter(|u| u.contains("/api/symbols/") && u.ends_with(".html"))
        .collect();
    assert!(
        symbols.len() >= 200,
        "expected ~225 GoJS symbol pages at depth=1, got {} total urls, {} symbols. sample={:?}",
        urls.len(),
        symbols.len(),
        urls.iter().take(15).collect::<Vec<_>>()
    );
    assert!(
        symbols.iter().any(|u| u.ends_with("/symbols/Diagram.html")),
        "missing Diagram.html in {symbols:?}"
    );
    assert!(
        symbols.iter().any(|u| u.ends_with("/symbols/Node.html")),
        "missing Node.html"
    );
    assert!(
        symbols
            .iter()
            .any(|u| u.ends_with("/symbols/Adornment.html")),
        "missing Adornment.html"
    );
}

#[tokio::test]
#[ignore = "requires network access to gojs.net"]
async fn process_website_gojs_diagram_has_content() {
    let urls = vec!["https://gojs.net/latest/api/symbols/Diagram.html".to_string()];
    let chunks = match website::process_website_with_progress(
        &urls,
        &Map::new(),
        None,
        &default_options(),
        None,
        None,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            eprintln!("skipping live gojs scrape: {e:#}");
            return;
        }
    };
    assert!(!chunks.is_empty(), "expected chunks from Diagram page");
    assert!(
        chunks
            .iter()
            .any(|c| c.content.to_lowercase().contains("diagram")),
        "Diagram page body missing expected text; chunks={chunks:?}"
    );
}

#[tokio::test]
#[ignore = "requires network access to gojs.net"]
async fn process_website_gojs_produces_chunks() {
    let urls = vec![
        "https://gojs.net/latest/api/".to_string(),
        "https://gojs.net/latest/api/symbols/Diagram.html".to_string(),
        "https://gojs.net/latest/api/symbols/Node.html".to_string(),
    ];
    let mut md = Map::new();
    md.insert("group".into(), serde_json::json!("gojs-api-test"));
    let chunks = match website::process_website_with_progress(
        &urls,
        &md,
        None,
        &default_options(),
        None,
        None,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping live gojs process_website: {e:#}");
            return;
        }
    };
    assert!(
        chunks.len() >= 2,
        "expected chunks from gojs pages, got {}",
        chunks.len()
    );
    assert!(chunks.iter().all(|c| c.doc_type == "website"));
    assert!(chunks.iter().any(|c| {
        c.content.to_lowercase().contains("diagram")
            || c.metadata
                .get("page_title")
                .and_then(|v| v.as_str())
                .is_some_and(|t| t.to_lowercase().contains("diagram"))
    }));
}

/// Full crawl of GoJS API index (depth=1) then scrape+chunk+embed+upsert.
#[tokio::test]
#[ignore = "requires network access to gojs.net"]
async fn gojs_api_crawl_and_embed_e2e() {
    use common::{create_test_collection, load_embedders, models_dir, spawn_qdrant};
    use mcp_nano_lib::services::embedders::EncodeQuery;
    use mcp_nano_lib::services::ingestion_service::IngestionService;
    use mcp_nano_lib::services::qdrant_service::{Include, QdrantService};
    use mcp_nano_lib::worker::noop_progress;
    use qdrant_client::qdrant::{Condition, Filter};

    let Some((qdrant_client, _guard)) = spawn_qdrant().await else {
        eprintln!("skipping: could not spawn qdrant");
        return;
    };
    let Some(embedders) = load_embedders() else {
        eprintln!("skipping: embedder models missing");
        return;
    };

    let collection = "general";
    create_test_collection(&qdrant_client, collection, embedders.dense.dim())
        .await
        .ok();

    let urls = website::crawl_website_with_options_and_cancellation(
        "https://gojs.net/latest/api/",
        1,
        true,
        false,
        None,
        None,
    )
    .await
    .expect("crawl gojs api");
    let symbol_count = urls
        .iter()
        .filter(|u| u.contains("/api/symbols/") && u.ends_with(".html"))
        .count();
    assert!(
        symbol_count >= 200,
        "crawl under-discovered symbol pages: {} symbols / {} urls",
        symbol_count,
        urls.len()
    );

    let db_dir = tempfile::tempdir().expect("db tempdir");
    let pool = mcp_nano_lib::controllers::debug::open_sqlite_pool(db_dir.path()).await;
    let qdrant_service = QdrantService::new(qdrant_client.clone());
    let ingest = IngestionService::new(embedders.clone(), qdrant_service, pool, &models_dir())
        .expect("build ingestion service");

    let group = format!("gojs-api-itest-{}", std::process::id());

    // Embed a representative subset so the test finishes in reasonable time,
    // while still proving the crawl discovered the full link set above.
    let embed_urls: Vec<String> = {
        let mut v = vec!["https://gojs.net/latest/api/".to_string()];
        for name in ["Diagram", "Node", "Link", "GraphObject", "Animation"] {
            if let Some(u) = urls
                .iter()
                .find(|u| u.ends_with(&format!("/symbols/{name}.html")))
            {
                v.push(u.clone());
            }
        }
        for u in urls.iter().filter(|u| u.contains("/api/symbols/")).take(10) {
            if !v.contains(u) {
                v.push(u.clone());
            }
        }
        v
    };

    let result = ingest
        .process_website_embed(
            serde_json::json!({
                "urls": embed_urls,
                "group": group,
            }),
            noop_progress(),
            CancellationToken::new(),
        )
        .await
        .expect("embed gojs pages");
    assert!(
        result.to_lowercase().contains("embedded"),
        "unexpected result: {result}"
    );

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    let svc = QdrantService::new(qdrant_client.clone());
    let q_emb = embedders
        .dense
        .encode_query("GoJS Diagram class nodes and links")
        .expect("encode query");
    let filter = Filter::must([Condition::matches("group", group.clone())]);
    let hits = svc
        .query_items(
            collection,
            &q_emb,
            Some("GoJS Diagram class nodes and links"),
            5,
            Some(filter),
            Include::all(),
            Some(&embedders.bm25),
        )
        .await
        .expect("query");
    assert!(!hits.is_empty(), "expected searchable website vectors");
    assert!(
        hits.documents[0].iter().any(|d| {
            let l = d.to_lowercase();
            l.contains("diagram") || l.contains("node") || l.contains("gojs")
        }),
        "unexpected hit docs: {:?}",
        hits.documents[0]
    );

    let cleanup = Filter::must([Condition::matches("group", group)]);
    let _ = svc.delete_items(collection, None, Some(cleanup)).await;
}
