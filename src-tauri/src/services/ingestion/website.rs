//! Website crawler + section-aware scraper. Direct port of
//! `embedding/website_embedder/website_embedder.py`.
//!
//! Exposed entry points:
//! - [`crawl_website`]: BFS crawl, returns the list of visited URLs.
//! - [`scrape_website`]: fetch one page, returns `(title, sections)`.
//! - [`process_website`]: combine the two → produce `DocumentChunk`s ready
//!   for embedding.
//!
//! Default limits match the Python constants:
//! - `HEADERS`: a desktop UA
//! - `REQUEST_TIMEOUT = 3s`
//! - `CRAWL_DELAY = 100ms`
//! - `MERGE_MIN_TOKENS = 512`
//! - `MAX_PAGES = 1000` (env-configurable via `WEBSITE_CRAWL_MAX_PAGES`)

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use futures_util::stream::StreamExt;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{Map, Value};
use text_splitter::TextSplitter;
use tokenizers::Tokenizer;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::types::DocumentChunk;
use crate::worker::ProgressCallback;

/// Live crawl progress pushed to the UI while `crawl_website` runs.
#[derive(Debug, Clone, Serialize)]
pub struct CrawlProgressEvent {
    /// URL currently being fetched, or the URL just found / finished.
    pub url: String,
    /// `fetching` | `found` | `done`
    pub phase: String,
    /// Pages successfully crawled so far.
    pub found_count: usize,
}

/// Optional callback invoked from crawl workers (may be concurrent).
pub type CrawlProgressCallback = Arc<dyn Fn(CrawlProgressEvent) + Send + Sync>;

const REQUEST_TIMEOUT_SECS: u64 = 3;
const SITEMAP_DISCOVERY_CONCURRENCY: usize = 8;
const MAX_PAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_SITEMAP_BYTES: usize = 52_428_800;
const MAX_DECODED_SITEMAP_BYTES: usize = 104_857_600;
const MAX_CACHED_PAGE_BYTES: usize = 4 * 1024 * 1024;
const HTML_CACHE_TTL_SECS: u64 = 300;
const MERGE_MIN_TOKENS: usize = 384;
const MIN_ANCHOR_LEN: usize = 4;

/// Domains that social sharing / analytics / app-store pages live on which
/// the crawler intentionally skips.
const IGNORED_DOMAINS: &[&str] = &[
    "facebook.com",
    "fb.com",
    "instagram.com",
    "threads.net",
    "twitter.com",
    "x.com",
    "t.co",
    "linkedin.com",
    "youtube.com",
    "youtu.be",
    "tiktok.com",
    "reddit.com",
    "redd.it",
    "snapchat.com",
    "pinterest.com",
    "pin.it",
    "tumblr.com",
    "twitch.tv",
    "discord.com",
    "discord.gg",
    "telegram.org",
    "t.me",
    "whatsapp.com",
    "wa.me",
    "weibo.com",
    "vk.com",
    "mail.google.com",
    "gmail.com",
    "outlook.live.com",
    "outlook.com",
    "mail.yahoo.com",
    "protonmail.com",
    "proton.me",
    "zendesk.com",
    "freshdesk.com",
    "freshservice.com",
    "helpscout.net",
    "helpscoutdocs.com",
    "intercom.com",
    "intercom.io",
    "statuspage.io",
    "atlassian.net",
    "google-analytics.com",
    "googletagmanager.com",
    "doubleclick.net",
    "facebook.net",
    "hotjar.com",
    "clarity.ms",
    "apps.apple.com",
    "play.google.com",
    "addthis.com",
    "sharethis.com",
    "disqus.com",
];
/// Tag names that emit a leaf text section.
const LEAF_TEXT_TAGS: &[&str] = &[
    "p",
    "li",
    "h3",
    "h4",
    "h5",
    "h6",
    "td",
    "th",
    "blockquote",
    "figcaption",
    "dd",
    "dt",
    "caption",
    "summary",
];

/// Maximum pages fetched in a single crawl. Sitemap discovery is not limited
/// by this value; [`MAX_RESULT_URLS`] caps how many URLs are handed to the UI.
const MAX_PAGES: usize = 1000;
const MAX_RESULT_URLS: usize = 5000;
const MAX_PENDING_URLS: usize = 20_000;
/// Max sitemap files followed per crawl (sitemap indexes count too).
const MAX_SITEMAPS: usize = 512;
const MAX_SITEMAP_URLS: usize = 250_000;
/// Headless browser virtual time budget and hard per-page timeout.
const RENDER_VIRTUAL_TIME_MS: u64 = 3000;
const RENDER_TIMEOUT_MS: u64 = 15_000;
/// In-memory HTML cache shared from crawl to embed so crawled pages are not
/// fetched/rendered a second time.
const HTML_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;

/// Concurrent page scrapes while embedding a website. Browser renders are
/// CPU-heavy, so JavaScript sites use fewer workers.
fn scrape_concurrency(render_javascript: bool) -> usize {
    if render_javascript {
        4
    } else {
        8
    }
}

/// Concurrent page fetches during a crawl, lower for JavaScript crawls.
fn crawl_concurrency(render_javascript: bool) -> usize {
    if render_javascript {
        4
    } else {
        16
    }
}

#[derive(Clone)]
struct CachedPage {
    content_type: String,
    response_url: Url,
    body: String,
}

#[derive(Default)]
struct HtmlCache {
    entries: HashMap<String, CachedPage>,
    order: VecDeque<String>,
    total_bytes: usize,
    generation: u64,
}

static HTML_CACHE: OnceLock<Mutex<HtmlCache>> = OnceLock::new();

fn html_cache() -> &'static Mutex<HtmlCache> {
    HTML_CACHE.get_or_init(|| Mutex::new(HtmlCache::default()))
}

fn cache_key(url_str: &str) -> Option<String> {
    let normalized = normalize_website_url(url_str).ok()?;
    let parsed = Url::parse(&normalized).ok()?;
    Some(canonical_url(&parsed))
}

pub fn clear_html_cache() {
    if let Ok(mut cache) = html_cache().lock() {
        cache.entries.clear();
        cache.entries.shrink_to_fit();
        cache.order.clear();
        cache.order.shrink_to_fit();
        cache.total_bytes = 0;
        cache.generation = cache.generation.wrapping_add(1);
    }
}

fn current_cache_generation() -> u64 {
    html_cache().lock().map(|c| c.generation).unwrap_or(0)
}

fn schedule_html_cache_ttl(expected_generation: u64) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(Duration::from_secs(HTML_CACHE_TTL_SECS)).await;
            if let Ok(mut cache) = html_cache().lock() {
                if cache.generation == expected_generation && !cache.entries.is_empty() {
                    cache.entries.clear();
                    cache.entries.shrink_to_fit();
                    cache.order.clear();
                    cache.order.shrink_to_fit();
                    cache.total_bytes = 0;
                }
            }
        });
    }
}

fn store_cached_page(url_str: &str, content_type: &str, response_url: &Url, body: &str) {
    if body.is_empty() || body.len() > MAX_CACHED_PAGE_BYTES {
        if body.len() > MAX_CACHED_PAGE_BYTES {
            tracing::warn!(
                "crawl: cache skip url={url_str} bytes={} reason=too_large",
                body.len()
            );
        }
        return;
    }
    let Some(key) = cache_key(url_str) else {
        return;
    };
    let Ok(mut cache) = html_cache().lock() else {
        return;
    };
    let entry_bytes = body.len() + key.len();
    if entry_bytes > HTML_CACHE_MAX_BYTES {
        return;
    }
    if let Some(old) = cache.entries.remove(&key) {
        cache.total_bytes = cache.total_bytes.saturating_sub(old.body.len() + key.len());
    }
    while cache.total_bytes + entry_bytes > HTML_CACHE_MAX_BYTES {
        let Some(oldest_key) = cache.order.pop_front() else {
            break;
        };
        if let Some(removed) = cache.entries.remove(&oldest_key) {
            cache.total_bytes = cache
                .total_bytes
                .saturating_sub(removed.body.len() + oldest_key.len());
        }
    }
    cache.order.push_back(key.clone());
    cache.total_bytes += entry_bytes;
    cache.entries.insert(
        key,
        CachedPage {
            content_type: content_type.to_string(),
            response_url: response_url.clone(),
            body: body.to_string(),
        },
    );
}

fn peek_cached_page(url_str: &str) -> Option<(String, Url, String)> {
    let key = cache_key(url_str)?;
    let cache = html_cache().lock().ok()?;
    let page = cache.entries.get(&key)?;
    Some((
        page.content_type.clone(),
        page.response_url.clone(),
        page.body.clone(),
    ))
}

fn take_cached_page(url_str: &str) -> Option<(String, Url, String)> {
    let key = cache_key(url_str)?;
    let mut cache = html_cache().lock().ok()?;
    let page = cache.entries.remove(&key)?;
    cache.total_bytes = cache
        .total_bytes
        .saturating_sub(page.body.len() + key.len());
    if cache.entries.is_empty() {
        cache.entries.shrink_to_fit();
        cache.order.clear();
        cache.order.shrink_to_fit();
        cache.total_bytes = 0;
    }
    Some((page.content_type, page.response_url, page.body))
}

/// Default headers applied to every outbound request.
fn headers() -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    let _ = map.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("Mozilla/5.0 (Windows NT 10.0; Win64; x64)"),
    );
    map
}

fn http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .default_headers(headers())
        .build()?)
}

fn browser_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("WEBSITE_BROWSER_PATH") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let names = [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "msedge",
    ];
    std::env::var_os("PATH")
        .and_then(|path| names.iter().find_map(|name| find_on_path(&path, name)))
        .or_else(|| {
            windows_browser_candidates(
                std::env::var_os("ProgramFiles"),
                std::env::var_os("ProgramFiles(x86)"),
                std::env::var_os("LOCALAPPDATA"),
            )
            .into_iter()
            .find(|path| path.is_file())
        })
}

fn resolve_browser(render_javascript: bool) -> Option<PathBuf> {
    if !render_javascript {
        return None;
    }
    let found = browser_path();
    if found.is_none() {
        tracing::warn!(
            "JavaScript rendering requested but no Chromium-family browser was found; using HTTP HTML"
        );
    }
    found
}

fn resolve_document_base(requested_url: &str, response_url: Url) -> Url {
    if requested_url.ends_with('/') && !response_url.path().ends_with('/') {
        Url::parse(requested_url).unwrap_or(response_url)
    } else {
        response_url
    }
}

/// Resolve `name` against each directory of `path_value` (a `PATH` string).
/// Windows also tries the `.exe` suffix.
fn find_on_path(path_value: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path_value).find_map(|directory| {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) {
            let exe = directory.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        None
    })
}

/// Chromium-family browsers in their default Windows install locations,
/// most preferred first. Pure function over the roots so it is testable
/// without Windows.
fn windows_browser_candidates(
    program_files: Option<std::ffi::OsString>,
    program_files_x86: Option<std::ffi::OsString>,
    local_appdata: Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let chrome_tail = PathBuf::from("Google").join("Chrome").join("chrome.exe");
    let edge_tail = PathBuf::from("Microsoft").join("Edge").join("msedge.exe");
    let chromium_tail = PathBuf::from("Chromium").join("chrome.exe");
    [
        program_files
            .clone()
            .map(|root| PathBuf::from(root).join(&chrome_tail)),
        program_files_x86
            .clone()
            .map(|root| PathBuf::from(root).join(&chrome_tail)),
        local_appdata
            .clone()
            .map(|root| PathBuf::from(root).join(&chrome_tail)),
        program_files.map(|root| PathBuf::from(root).join(&edge_tail)),
        program_files_x86.map(|root| PathBuf::from(root).join(&edge_tail)),
        local_appdata.map(|root| PathBuf::from(root).join(&chromium_tail)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

async fn render_page(url: &str, browser: &PathBuf) -> anyhow::Result<String> {
    let profile = tempfile::tempdir().context("creating browser profile")?;
    let output = tokio::time::timeout(
        Duration::from_millis(RENDER_TIMEOUT_MS),
        tokio::process::Command::new(browser)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                "--no-sandbox",
                "--no-first-run",
                "--disable-extensions",
                "--disable-background-networking",
                "--disable-sync",
                "--disable-default-apps",
                "--mute-audio",
                "--blink-settings=imagesEnabled=false",
                "--dump-dom",
            ])
            .arg(format!("--virtual-time-budget={RENDER_VIRTUAL_TIME_MS}"))
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .arg(url)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("browser timed out after {RENDER_TIMEOUT_MS}ms"))??;
    if !output.status.success() {
        anyhow::bail!("browser exited with status {}", output.status);
    }
    if output.stdout.len() > MAX_PAGE_BYTES {
        anyhow::bail!(
            "rendered DOM too large ({} bytes, cap {MAX_PAGE_BYTES})",
            output.stdout.len()
        );
    }
    String::from_utf8(output.stdout).context("browser returned non-UTF-8 HTML")
}

fn same_scope(url: &Url, start: &Url) -> bool {
    if url.host_str().map(str::to_ascii_lowercase) != start.host_str().map(str::to_ascii_lowercase)
        || url.port_or_known_default() != start.port_or_known_default()
    {
        return false;
    }

    let start_path = start.path().trim_end_matches('/');
    if start_path.is_empty() {
        return true;
    }
    let url_path = url.path().trim_end_matches('/');
    url_path == start_path || url_path.starts_with(&format!("{start_path}/"))
}

fn is_ignored_domain(host: &str) -> bool {
    let host = host.to_lowercase();
    IGNORED_DOMAINS
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

/// Canonical form used for visited/seen/results identity.
/// Strips fragment and trailing slashes (except `scheme://host` root stays valid).
fn canonical_url(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    let mut s = u.to_string();
    while s.ends_with('/') {
        s.pop();
    }
    s
}

fn origin_url(start: &Url) -> Url {
    let mut origin = start.clone();
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    origin
}

fn sitemap_seed_urls(start: &Url) -> Vec<Url> {
    let origin = origin_url(start);
    let mut seeds = vec![
        origin
            .join("sitemap.xml")
            .unwrap_or_else(|_| origin.clone()),
        origin
            .join("sitemap_index.xml")
            .unwrap_or_else(|_| origin.clone()),
    ];

    for name in ["sitemap.xml", "sitemap_index.xml"] {
        if let Ok(url) = start.join(name) {
            if !seeds
                .iter()
                .any(|candidate| canonical_url(candidate) == canonical_url(&url))
            {
                seeds.push(url);
            }
        }
    }
    seeds
}

fn sitemap_urls_from_robots(body: &[u8], base: &Url) -> Vec<Url> {
    let text = String::from_utf8_lossy(body);
    text.lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            let (key, value) = line.split_once(':')?;
            if !key.trim().eq_ignore_ascii_case("sitemap") {
                return None;
            }
            let value = value.trim();
            if value.is_empty() {
                return None;
            }
            base.join(value).ok()
        })
        .collect()
}

fn sitemap_urls_from_html(html: &str, base: &Url) -> Vec<Url> {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("link[href]").unwrap();
    document
        .select(&selector)
        .filter_map(|element| {
            let rel = element.value().attr("rel").unwrap_or_default();
            if !rel
                .split_ascii_whitespace()
                .any(|value| value.eq_ignore_ascii_case("sitemap"))
            {
                return None;
            }
            normalize_url(element.value().attr("href")?, base).and_then(|url| Url::parse(&url).ok())
        })
        .collect()
}

/// Parse a sitemap URL set or sitemap index, returning whether its locations
/// refer to nested sitemaps and the contained URLs.
fn parse_sitemap(xml: &[u8]) -> Option<(bool, Vec<String>)> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut is_index = false;
    let mut root = None;
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut in_loc = false;
    let mut locations = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => {
                let name = event.local_name();
                if root.is_none() {
                    root = Some(name.as_ref().to_vec());
                    is_index = name.as_ref() == b"sitemapindex";
                }
                match name.as_ref() {
                    b"loc"
                        if matches!(stack.last().map(Vec::as_slice), Some(b"sitemap" | b"url")) =>
                    {
                        in_loc = true
                    }
                    b"link" if matches!(root.as_deref(), Some(b"rss") | Some(b"feed")) => {
                        in_loc = true
                    }
                    _ => {}
                }
                stack.push(name.as_ref().to_vec());
            }
            Ok(Event::Text(event)) if in_loc => {
                let location =
                    event
                        .decode()
                        .map_err(|error| error.to_string())
                        .and_then(|value| {
                            quick_xml::escape::unescape(value.as_ref())
                                .map_err(|error| error.to_string())
                                .map(|value| value.into_owned())
                        });
                if let Ok(location) = location {
                    let location = location.trim();
                    if !location.is_empty() {
                        locations.push(location.to_string());
                    }
                }
            }
            Ok(Event::End(event)) => {
                if matches!(event.local_name().as_ref(), b"loc" | b"link") {
                    in_loc = false;
                }
                let _ = stack.pop();
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
        buf.clear();
    }

    (!locations.is_empty()).then_some((is_index, locations))
}

/// Await `future` unless `cancellation` fires first.
async fn cancel_aware<F: Future>(
    future: F,
    cancellation: Option<&CancellationToken>,
) -> Option<F::Output> {
    match cancellation {
        Some(token) => tokio::select! {
            output = future => Some(output),
            _ = token.cancelled() => None,
        },
        None => Some(future.await),
    }
}

async fn request_response(
    client: &reqwest::Client,
    url: Url,
    cancellation: Option<&CancellationToken>,
) -> Option<reqwest::Response> {
    let url_str = url.to_string();
    let Some(result) = cancel_aware(client.get(url).send(), cancellation).await else {
        tracing::warn!("crawl: request cancelled url={url_str}");
        return None;
    };
    match result {
        Ok(response) if response.status().is_success() => Some(response),
        Ok(response) => {
            tracing::debug!(
                "crawl: request status url={url_str} status={}",
                response.status()
            );
            None
        }
        Err(error) => {
            tracing::warn!("crawl: request error url={url_str}: {error:#}");
            None
        }
    }
}

/// Read at most `max_bytes` from a response body, streaming so an oversized or
/// decompression-bomb response is skipped instead of exhausting memory.
async fn read_body_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
    cancellation: Option<&CancellationToken>,
    url: &str,
) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let Some(result) = cancel_aware(response.chunk(), cancellation).await else {
            tracing::debug!("crawl: body read cancelled url={url}");
            return None;
        };
        let chunk = match result {
            Ok(chunk) => chunk,
            Err(error) => {
                tracing::warn!("crawl: body read error url={url}: {error:#}");
                return None;
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        if body.len() + chunk.len() > max_bytes {
            tracing::warn!(
                "crawl: body exceeds cap url={url} cap={max_bytes} partial={}",
                body.len()
            );
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

fn decode_body(body: &[u8], content_type: &str) -> String {
    let encoding = content_type
        .split(';')
        .find_map(|part| {
            let (key, value) = part.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches('"'))
        })
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(body).0.into_owned()
}

async fn response_bytes(
    response: reqwest::Response,
    cancellation: Option<&CancellationToken>,
    url: &str,
) -> Option<Vec<u8>> {
    read_body_capped(response, MAX_SITEMAP_BYTES, cancellation, url).await
}

/// Fetch `url`, returning the body and the final (post-redirect) URL when
/// the response succeeds.
async fn fetch_body(
    client: &reqwest::Client,
    url: Url,
    cancellation: Option<&CancellationToken>,
) -> Option<(Vec<u8>, Url)> {
    let url_str = url.to_string();
    let response = request_response(client, url, cancellation).await?;
    let response_url = response.url().clone();
    let body = response_bytes(response, cancellation, &url_str).await?;
    tracing::debug!(
        "crawl: body url={url_str} final={response_url} bytes={}",
        body.len()
    );
    Some((body, response_url))
}

/// Fetch a page over HTTP, optionally rendering it with a headless browser.
///
/// With `browser` set, renders directly with the headless browser first and
/// falls back to plain HTTP if rendering fails.
async fn fetch_page(
    client: &reqwest::Client,
    url_str: &str,
    browser: Option<&PathBuf>,
    cancellation: Option<&CancellationToken>,
) -> Option<(String, Url, String)> {
    if browser.is_none() {
        if let Some(cached) = peek_cached_page(url_str) {
            tracing::debug!("crawl: cache hit url={url_str} bytes={}", cached.2.len());
            return Some(cached);
        }
    }
    if let Some(browser) = browser {
        match cancel_aware(render_page(url_str, browser), cancellation).await? {
            Ok(rendered) if !rendered.trim().is_empty() => {
                tracing::info!("crawl: rendered url={url_str} bytes={}", rendered.len());
                let parsed = Url::parse(url_str).ok()?;
                return Some(("text/html".to_string(), parsed, rendered));
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!("crawl: render failed url={url_str}: {error:#}");
            }
        }
    }
    let Some(response) = cancel_aware(client.get(url_str).send(), cancellation).await else {
        tracing::warn!("crawl: fetch cancelled url={url_str}");
        return None;
    };
    let resp = match response {
        Ok(resp) => resp,
        Err(error) => {
            tracing::warn!("crawl: fetch error url={url_str}: {error:#}");
            return None;
        }
    };
    let status = resp.status();
    if !status.is_success() {
        tracing::warn!("crawl: fetch status url={url_str} status={status}");
        return None;
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let response_url = resp.url().clone();
    tracing::info!(
        "crawl: fetch url={url_str} status={} content_type={content_type:?} final={response_url}",
        status.as_u16()
    );
    let body = match read_body_capped(resp, MAX_PAGE_BYTES, cancellation, url_str).await {
        Some(bytes) => decode_body(&bytes, &content_type),
        None => return None,
    };
    if body.len() > MAX_CACHED_PAGE_BYTES {
        tracing::warn!(
            "crawl: large body url={url_str} final={response_url} bytes={}",
            body.len()
        );
    } else {
        tracing::debug!(
            "crawl: body url={url_str} final={response_url} bytes={}",
            body.len()
        );
    }
    Some((content_type, response_url, body))
}

async fn discover_sitemap_urls(
    client: &reqwest::Client,
    start: &Url,
    render_javascript: bool,
    cancellation: Option<CancellationToken>,
    on_progress: Option<&CrawlProgressCallback>,
) -> Vec<String> {
    let origin = origin_url(start);
    let mut pending: VecDeque<Url> = sitemap_seed_urls(start).into();
    tracing::debug!(
        "sitemap: discover origin={origin} render_javascript={render_javascript} seeds={}",
        pending.len()
    );

    let robots_url = origin.join("robots.txt").unwrap_or_else(|_| origin.clone());
    let start_str = start.to_string();
    if let Some(cb) = on_progress {
        cb(CrawlProgressEvent {
            url: start_str.clone(),
            phase: "fetching".into(),
            found_count: 1,
        });
    }
    let (robots_res, start_res) = tokio::join!(
        fetch_body(client, robots_url, cancellation.as_ref()),
        fetch_page(client, &start_str, None, cancellation.as_ref()),
    );
    tracing::debug!(
        "sitemap: probes origin={origin} robots={} start_page={} pending={}",
        robots_res.is_some(),
        start_res.is_some(),
        pending.len()
    );

    if let Some((body, _)) = robots_res {
        for sitemap in sitemap_urls_from_robots(&body, &origin) {
            pending.push_back(sitemap);
        }
    }

    // Some sites advertise a sitemap only through the HTML head. This is a
    // discovery hint, not a replacement for robots.txt or conventional paths.
    if let Some((content_type, response_url, html)) = start_res {
        for sitemap in sitemap_urls_from_html(&html, &response_url) {
            pending.push_back(sitemap);
        }
        if !render_javascript && is_html_response(&content_type, &html) {
            let document_base = resolve_document_base(&start_str, response_url);
            let result_key = canonical_url(&document_base);
            store_cached_page(&result_key, &content_type, &document_base, &html);
        }
    }

    let mut seen_sitemaps = HashSet::new();
    let mut urls = Vec::new();

    while !pending.is_empty() {
        if cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            break;
        }
        let mut batch = Vec::with_capacity(SITEMAP_DISCOVERY_CONCURRENCY);
        while batch.len() < SITEMAP_DISCOVERY_CONCURRENCY {
            let Some(sitemap) = pending.pop_front() else {
                break;
            };
            let sitemap_key = canonical_url(&sitemap);
            if seen_sitemaps.len() >= MAX_SITEMAPS || !seen_sitemaps.insert(sitemap_key) {
                continue;
            }
            if let Some(cb) = on_progress {
                cb(CrawlProgressEvent {
                    url: sitemap.to_string(),
                    phase: "fetching".into(),
                    found_count: urls.len().max(1),
                });
            }
            batch.push(sitemap);
        }
        if batch.is_empty() {
            break;
        }

        let fetched: Vec<Option<(Vec<u8>, Url)>> = futures_util::stream::iter(batch)
            .map(|sitemap| fetch_sitemap_body(client, sitemap, cancellation.as_ref()))
            .buffered(SITEMAP_DISCOVERY_CONCURRENCY)
            .collect()
            .await;

        for item in fetched.into_iter().flatten() {
            let (body, response_url) = item;
            match parse_sitemap(&body) {
                Some((is_index, locations)) => {
                    for location in locations {
                        let Some(url) = normalize_url(&location, &response_url)
                            .and_then(|value| Url::parse(&value).ok())
                        else {
                            continue;
                        };
                        if is_index {
                            pending.push_back(url);
                        } else if urls.len() < MAX_SITEMAP_URLS {
                            let canonical = canonical_url(&url);
                            urls.push(canonical.clone());
                            if let Some(cb) = on_progress {
                                cb(CrawlProgressEvent {
                                    url: canonical,
                                    phase: "found".into(),
                                    found_count: urls.len(),
                                });
                            }
                        }
                    }
                }
                None => {
                    for url in plain_text_sitemap_urls(&body, &response_url) {
                        if urls.len() >= MAX_SITEMAP_URLS {
                            break;
                        }
                        urls.push(url.clone());
                        if let Some(cb) = on_progress {
                            cb(CrawlProgressEvent {
                                url,
                                phase: "found".into(),
                                found_count: urls.len(),
                            });
                        }
                    }
                }
            }
        }
        if urls.len() >= MAX_SITEMAP_URLS {
            break;
        }
    }

    urls.sort();
    urls.dedup();
    tracing::info!(
        "sitemap: discovered urls={} sitemaps={}",
        urls.len(),
        seen_sitemaps.len()
    );
    if urls.len() >= MAX_SITEMAP_URLS {
        tracing::warn!("sitemap: url cap reached cap={MAX_SITEMAP_URLS}");
    }
    if seen_sitemaps.len() >= MAX_SITEMAPS {
        tracing::warn!("sitemap: sitemap cap reached cap={MAX_SITEMAPS}");
    }
    urls
}

/// Fetch + decode a single sitemap, enforcing the size cap and transparent
/// gzip decompression (`.xml.gz` files are served without Content-Encoding).
async fn fetch_sitemap_body(
    client: &reqwest::Client,
    url: Url,
    cancellation: Option<&CancellationToken>,
) -> Option<(Vec<u8>, Url)> {
    let (body, response_url) = fetch_body(client, url, cancellation).await?;
    if body.len() > MAX_SITEMAP_BYTES {
        return None;
    }
    Some((gunzip(body)?, response_url))
}

fn gunzip(body: Vec<u8>) -> Option<Vec<u8>> {
    if !body.starts_with(&[0x1f, 0x8b]) {
        return Some(body);
    }
    use std::io::Read;
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(body.as_slice())
        .take(MAX_DECODED_SITEMAP_BYTES as u64 + 1)
        .read_to_end(&mut decoded)
        .ok()?;
    if decoded.len() > MAX_DECODED_SITEMAP_BYTES {
        tracing::warn!("sitemap: decoded body exceeds cap cap={MAX_DECODED_SITEMAP_BYTES}");
        return None;
    }
    Some(decoded)
}

/// Parse a plain-text sitemap: one URL per line, resolved against the
/// sitemap's own URL.
fn plain_text_sitemap_urls(body: &[u8], response_url: &Url) -> Vec<String> {
    String::from_utf8_lossy(body)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let url = normalize_url(line, response_url)?;
            Some(canonical_url(&Url::parse(&url).ok()?))
        })
        .collect()
}

/// Turn a user-entered website address into an absolute HTTP URL.
///
/// Browsers commonly accept `example.com` in an address bar, but the URL
/// parser and HTTP client require a scheme. HTTPS is the default for bare
/// addresses; explicit HTTP/HTTPS URLs are preserved.
pub fn normalize_website_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("website URL cannot be empty");
    }

    let candidate = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).map_err(|e| anyhow::anyhow!("invalid URL {raw:?}: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        anyhow::bail!(
            "unsupported URL scheme {:?}; use http or https",
            parsed.scheme()
        );
    }
    if parsed.host_str().is_none() {
        anyhow::bail!("website URL has no domain: {raw:?}");
    }
    Ok(parsed.to_string())
}

/// Resolve `href` against the document base URL and remove its fragment.
///
/// Important: `base` must be the document URL *as the browser sees it*
/// (typically `response.url()` after redirects, which preserves a trailing
/// slash on directory indexes). Joining relative paths like `symbols/X.html`
/// against `https://example.com/api` (no slash) incorrectly yields
/// `https://example.com/symbols/X.html` per URL RFC 3986.
pub fn normalize_url(href: &str, base: &Url) -> Option<String> {
    let mut joined = base.join(href).ok()?;
    if !matches!(joined.scheme(), "http" | "https") {
        return None;
    }
    joined.set_fragment(None);
    Some(joined.to_string())
}

fn is_html_response(content_type: &str, body: &str) -> bool {
    let content_type = content_type.to_ascii_lowercase();
    content_type.contains("text/html")
        || content_type.contains("application/xhtml+xml")
        || (content_type.is_empty()
            && body
                .trim_start()
                .get(..64)
                .map(|prefix| {
                    let prefix = prefix.to_ascii_lowercase();
                    prefix.contains("<html") || prefix.contains("<!doctype html")
                })
                .unwrap_or(false))
}

/// BFS-crawl a website starting from `start_url`, returning the list of
/// discovered page URLs.
///
/// Uses a tokio task set capped at `CRAWL_CONCURRENCY` concurrent fetches,
/// with a 100ms inter-fetch delay. Sitemap URLs are returned as soon as they
/// are discovered; `WEBSITE_CRAWL_MAX_PAGES` limits validation fetches only.
///
/// When `on_progress` is set, emits `fetching` / `found` / `done` events so
/// the UI can show the live URL list (same idea as zip file embedding status).
pub async fn crawl_website(
    start_url: &str,
    depth: usize,
    same_domain_only: bool,
    on_progress: Option<CrawlProgressCallback>,
) -> anyhow::Result<Vec<String>> {
    crawl_website_with_options_and_cancellation(
        start_url,
        depth,
        same_domain_only,
        false,
        None,
        on_progress,
    )
    .await
}

/// Shared state for one crawl run: options plus the synchronized queues and
/// sets the worker tasks mutate.
struct CrawlRun {
    client: reqwest::Client,
    start: Url,
    browser: Option<PathBuf>,
    cancellation: Option<CancellationToken>,
    on_progress: Option<CrawlProgressCallback>,
    depth: usize,
    same_domain_only: bool,
    max_pages: usize,
    max_results: usize,
    max_pending: usize,
    bfs_in_flight: AtomicUsize,
    notify: tokio::sync::Notify,
    visited: Arc<tokio::sync::Mutex<HashSet<String>>>,
    seen: Arc<tokio::sync::Mutex<HashSet<String>>>,
    results: Arc<tokio::sync::Mutex<Vec<String>>>,
    queue: Arc<tokio::sync::Mutex<VecDeque<(String, usize)>>>,
    sitemap_queue: Arc<tokio::sync::Mutex<VecDeque<(String, usize)>>>,
}

pub async fn crawl_website_with_options_and_cancellation(
    start_url: &str,
    depth: usize,
    same_domain_only: bool,
    render_javascript: bool,
    cancellation: Option<CancellationToken>,
    on_progress: Option<CrawlProgressCallback>,
) -> anyhow::Result<Vec<String>> {
    let started = Instant::now();
    let normalized_start = normalize_website_url(start_url)?;
    let start = Url::parse(&normalized_start)?;
    tracing::info!(
        "crawl: start url={} depth={depth} same_domain_only={same_domain_only} render_javascript={render_javascript}",
        start
    );
    let start_key = canonical_url(&start);

    let browser = resolve_browser(render_javascript);
    tracing::debug!(
        "crawl: browser={:?}",
        browser.as_ref().map(|path| path.display().to_string())
    );
    let client = http_client()?;
    let sitemap_urls = discover_sitemap_urls(
        &client,
        &start,
        render_javascript,
        cancellation.clone(),
        on_progress.as_ref(),
    )
    .await;
    tracing::info!(
        "crawl: sitemap discovery done url={} urls={}",
        start,
        sitemap_urls.len()
    );

    // The queue stores the fetch URL (directory paths keep their trailing
    // slash, which affects relative link resolution) + depth.
    let run = Arc::new(CrawlRun {
        client,
        start: start.clone(),
        browser,
        cancellation,
        on_progress,
        depth,
        same_domain_only,
        max_pages: MAX_PAGES,
        max_results: MAX_RESULT_URLS,
        max_pending: MAX_PENDING_URLS,
        bfs_in_flight: AtomicUsize::new(0),
        notify: tokio::sync::Notify::new(),
        visited: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
        seen: Arc::new(tokio::sync::Mutex::new(HashSet::from([start_key.clone()]))),
        results: Arc::new(tokio::sync::Mutex::new(vec![start_key])),
        queue: Arc::new(tokio::sync::Mutex::new(VecDeque::from([(
            start.to_string(),
            0,
        )]))),
        sitemap_queue: Arc::new(tokio::sync::Mutex::new(VecDeque::new())),
    });
    enqueue_sitemap_urls(&run, sitemap_urls).await;

    let concurrency = crawl_concurrency(render_javascript);
    tracing::info!(
        "crawl: queue start url={} concurrency={concurrency} max_pages={}",
        start,
        run.max_pages
    );
    let semaphore = Arc::new(tokio::sync::Semaphore::new(concurrency));
    let mut handles = Vec::new();

    loop {
        if run
            .cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            break;
        }
        let notified = run.notify.notified();
        let (item, from_bfs) = {
            let mut q = run.queue.lock().await;
            if let Some(item) = q.pop_front() {
                (Some(item), true)
            } else if run.bfs_in_flight.load(Ordering::Acquire) == 0 {
                drop(q);
                (run.sitemap_queue.lock().await.pop_front(), false)
            } else {
                (None, false)
            }
        };
        let Some((url_str, cur_depth)) = item else {
            // Nothing queued; done when no fetch is in flight either.
            if semaphore.available_permits() == concurrency
                && run.queue.lock().await.is_empty()
                && run.sitemap_queue.lock().await.is_empty()
            {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(25), notified).await;
            continue;
        };

        let visit_key = Url::parse(&url_str)
            .map(|u| canonical_url(&u))
            .unwrap_or_else(|_| url_str.trim_end_matches('/').to_string());
        {
            let mut visited = run.visited.lock().await;
            if visited.contains(&visit_key) {
                continue;
            }
            if visited.len() >= run.max_pages {
                break;
            }
            visited.insert(visit_key);
        }

        if from_bfs {
            run.bfs_in_flight.fetch_add(1, Ordering::AcqRel);
        }
        let Ok(permit) = semaphore.clone().acquire_owned().await else {
            if from_bfs {
                run.bfs_in_flight.fetch_sub(1, Ordering::AcqRel);
            }
            break;
        };
        if let Some(cb) = run.on_progress.as_ref() {
            cb(CrawlProgressEvent {
                url: url_str.clone(),
                phase: "fetching".into(),
                found_count: run.results.lock().await.len(),
            });
        }

        let task_run = run.clone();
        handles.push(tokio::spawn(async move {
            let _permit = permit;
            crawl_page(task_run.clone(), url_str, cur_depth).await;
            if from_bfs {
                task_run.bfs_in_flight.fetch_sub(1, Ordering::AcqRel);
            }
            task_run.notify.notify_waiters();
        }));
    }

    for handle in handles {
        let _ = handle.await;
    }
    if run
        .cancellation
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        clear_html_cache();
        tracing::warn!(
            "crawl: cancelled url={} elapsed_ms={}",
            start,
            started.elapsed().as_millis()
        );
        anyhow::bail!("website crawl cancelled");
    }
    schedule_html_cache_ttl(current_cache_generation());
    let urls = run.results.lock().await.clone();
    tracing::info!(
        "crawl: done url={} urls={} elapsed_ms={}",
        start,
        urls.len(),
        started.elapsed().as_millis()
    );
    if let Some(cb) = run.on_progress.as_ref() {
        cb(CrawlProgressEvent {
            url: String::new(),
            phase: "done".into(),
            found_count: urls.len(),
        });
    }
    Ok(urls)
}

/// Queue sitemap-discovered URLs for later validation: they are only fetched
/// once the link-based crawl drains, so sitemap breadth never crowds out the
/// pages actually linked from the site.
async fn enqueue_sitemap_urls(run: &CrawlRun, sitemap_urls: Vec<String>) {
    let mut queue = VecDeque::new();
    let mut results = Vec::new();
    let mut seen = run.seen.lock().await;
    for sitemap_url in sitemap_urls {
        if results.len() >= run.max_results {
            tracing::warn!(
                "crawl: result cap reached cap={} source=sitemap",
                run.max_results
            );
            break;
        }
        let Some(url) = normalize_url(&sitemap_url, &run.start) else {
            continue;
        };
        let Ok(parsed) = Url::parse(&url) else {
            continue;
        };
        if is_ignored_domain(parsed.host_str().unwrap_or_default()) {
            continue;
        }
        if run.same_domain_only && !same_scope(&parsed, &run.start) {
            continue;
        }
        let key = canonical_url(&parsed);
        if seen.insert(key.clone()) {
            queue.push_back((parsed.to_string(), 0));
            results.push(key);
        }
    }
    drop(seen);
    tracing::debug!(
        "crawl: sitemap queue urls={} results={}",
        queue.len(),
        results.len()
    );
    *run.sitemap_queue.lock().await = queue;
    run.results.lock().await.extend(results);
}

/// Fetch one page, record it in the results, and enqueue newly found links.
async fn crawl_page(run: Arc<CrawlRun>, url_str: String, cur_depth: usize) {
    if run
        .cancellation
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        tracing::debug!("crawl: page skipped (cancelled) url={url_str}");
        return;
    }
    tracing::info!("crawl: page start url={url_str} depth={cur_depth}");
    let Some((content_type, response_url, body)) = fetch_page(
        &run.client,
        &url_str,
        run.browser.as_ref(),
        run.cancellation.as_ref(),
    )
    .await
    else {
        tracing::info!("crawl: page failed url={url_str} depth={cur_depth}");
        return;
    };
    let document_base = resolve_document_base(&url_str, response_url);
    let result_key = canonical_url(&document_base);
    if !is_html_response(&content_type, &body) {
        tracing::info!(
            "crawl: page skipped url={url_str} content_type={content_type:?} bytes={} reason=not_html",
            body.len()
        );
        return;
    }
    store_cached_page(&result_key, &content_type, &document_base, &body);

    let found_count = {
        let mut results = run.results.lock().await;
        if results.len() < run.max_results && !results.iter().any(|u| u == &result_key) {
            results.push(result_key.clone());
        }
        results.len()
    };
    tracing::info!(
        "crawl: page done url={url_str} final={result_key} depth={cur_depth} bytes={} found_count={found_count}",
        body.len()
    );
    if let Some(cb) = run.on_progress.as_ref() {
        cb(CrawlProgressEvent {
            url: result_key,
            phase: "found".into(),
            found_count,
        });
    }

    if cur_depth >= run.depth {
        return;
    }
    let found = extract_page_links(&body, &document_base, run.same_domain_only, &run.start);
    tracing::info!(
        "crawl: links url={url_str} depth={cur_depth} found={}",
        found.len()
    );
    let mut seen = run.seen.lock().await;
    let mut queue = run.queue.lock().await;
    let mut enqueued = false;
    for url in found {
        if seen.len() >= run.max_pending {
            tracing::warn!(
                "crawl: pending url cap reached cap={} url={url_str}",
                run.max_pending
            );
            break;
        }
        let Ok(parsed) = Url::parse(&url) else {
            continue;
        };
        let key = canonical_url(&parsed);
        if seen.insert(key.clone()) {
            queue.push_back((url, cur_depth + 1));
            let count = {
                let mut res = run.results.lock().await;
                if res.len() < run.max_results {
                    res.push(key.clone());
                }
                res.len()
            };
            if let Some(cb) = run.on_progress.as_ref() {
                cb(CrawlProgressEvent {
                    url: key,
                    phase: "found".into(),
                    found_count: count,
                });
            }
            enqueued = true;
        }
    }
    drop(queue);
    drop(seen);
    if enqueued {
        run.notify.notify_waiters();
    }
}

/// Resolve a document's effective base URL (`<base href>` overrides the
/// response URL).
fn base_href(document: &scraper::Html, document_base: &Url) -> Url {
    scraper::Selector::parse("base[href]")
        .ok()
        .and_then(|selector| document.select(&selector).next())
        .and_then(|element| element.value().attr("href"))
        .and_then(|href| normalize_url(href, document_base))
        .and_then(|url| Url::parse(&url).ok())
        .unwrap_or_else(|| document_base.clone())
}

/// Collect outgoing page links from an HTML body, honoring scope and
/// ignored-domain rules.
fn extract_page_links(
    body: &str,
    document_base: &Url,
    same_domain_only: bool,
    scope_start: &Url,
) -> Vec<String> {
    let document = scraper::Html::parse_document(body);
    let link_base = base_href(&document, document_base);
    let selector = scraper::Selector::parse(
        "a[href], area[href], [data-href], [data-url], link[rel~='next'][href]",
    )
    .unwrap();
    document
        .select(&selector)
        .filter_map(|element| {
            let href = element
                .value()
                .attr("href")
                .or_else(|| element.value().attr("data-href"))
                .or_else(|| element.value().attr("data-url"))?;
            let url = normalize_url(href, &link_base)?;
            let parsed = Url::parse(&url).ok()?;
            if same_domain_only && !same_scope(&parsed, scope_start) {
                return None;
            }
            if is_ignored_domain(parsed.host_str().unwrap_or_default()) {
                return None;
            }
            Some(url)
        })
        .collect()
}

/// One scraped section of an HTML page. Sections are keyed by the heading
/// path at the point of extraction (`h1 > h2`), and carry the leaf text +
/// pre-block code samples + anchor links discovered inside.
#[derive(Debug, Clone, Default)]
pub struct WebSection {
    pub heading_path: Vec<String>,
    pub content: String,
    pub code_blocks: Vec<CodeBlock>,
    pub links: Vec<Link>,
}

#[derive(Debug, Clone)]
pub struct CodeBlock {
    pub raw: String,
    pub language: String,
}

#[derive(Debug, Clone)]
pub struct Link {
    pub href: String,
    pub anchor_text: String,
}

/// One scraped page: title, sections, and navigation links.
type ScrapedPage = (String, Vec<WebSection>, Vec<Link>);

/// Fetch + sectionize a single page. Direct port of `scrape_website`.
pub async fn scrape_website(url: &str) -> anyhow::Result<(String, Vec<WebSection>)> {
    let (title, sections, _) = scrape_page(&http_client()?, None, url, None).await?;
    Ok((title, sections))
}

/// Fetch one page and return `(title, sections, navigation links)`. With
/// `browser` set the page is rendered with it first; render errors propagate
/// (the crawl path uses [`fetch_page`] to fall back to the HTTP body).
async fn scrape_page(
    client: &reqwest::Client,
    browser: Option<&PathBuf>,
    url: &str,
    cancellation: Option<&CancellationToken>,
) -> anyhow::Result<ScrapedPage> {
    let url = normalize_website_url(url)?;
    let (content_type, response_url, body) = if let Some(cached) = take_cached_page(&url) {
        cached
    } else if let Some(browser) = browser {
        let rendered = cancel_aware(render_page(&url, browser), cancellation)
            .await
            .ok_or(crate::worker::JobCancelled)??;
        ("text/html".to_string(), Url::parse(&url)?, rendered)
    } else {
        let response = cancel_aware(client.get(&url).send(), cancellation)
            .await
            .ok_or(crate::worker::JobCancelled)?;
        match response {
            Ok(resp) if resp.status().is_success() => {
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let response_url = resp.url().clone();
                let body = match read_body_capped(resp, MAX_PAGE_BYTES, cancellation, &url).await {
                    Some(bytes) => decode_body(&bytes, &content_type),
                    None if cancellation.is_some_and(CancellationToken::is_cancelled) => {
                        return Err(crate::worker::JobCancelled.into());
                    }
                    None => {
                        anyhow::bail!("page body exceeds {MAX_PAGE_BYTES} bytes or is unreadable")
                    }
                };
                (content_type, response_url, body)
            }
            Ok(resp) => anyhow::bail!("failed to load page: HTTP {}", resp.status()),
            Err(error) => return Err(anyhow::anyhow!("fetching {url}: {error}")),
        }
    };
    if !is_html_response(&content_type, &body) {
        anyhow::bail!("page is not HTML (Content-Type: {content_type})");
    }
    let (title, sections) = scrape_html_with_base(&body, Some(&response_url));
    let navigation = extract_navigation_links(&body, &response_url);
    Ok((title, sections, navigation))
}

/// Sectionize an HTML body without fetching it. Direct port of `_walk_dom`.
///
/// Iterates `h1, h2, pre, p, li, h3, h4, h5, h6, td, th, blockquote,
/// figcaption, dd, dt, caption, summary` elements in document order,
/// maintaining a small walker state keyed on the most recent h1/h2.
pub fn scrape_html(html: &str) -> (String, Vec<WebSection>) {
    scrape_html_with_base(html, None)
}

fn scrape_html_with_base(html: &str, base: Option<&Url>) -> (String, Vec<WebSection>) {
    let document = scraper::Html::parse_document(html);
    let title_selector = scraper::Selector::parse("title").unwrap();
    let title = document
        .select(&title_selector)
        .next()
        .map(|e| e.text().collect::<String>().trim().to_string())
        .unwrap_or_default();

    // Find <main> or <article> or <body>; otherwise nothing.
    let container_sel = scraper::Selector::parse("main, article, body").unwrap();
    let Some(container) = document.select(&container_sel).next() else {
        return (title, Vec::new());
    };

    // Combined selector for everything we walk: h1/h2 boundaries + leaf text
    // tags + pre code blocks.
    let combined_sel_str = format!("h1, h2, pre, {}", LEAF_TEXT_TAGS.join(", "));
    let combined_sel = scraper::Selector::parse(&combined_sel_str).unwrap();
    let links_sel = scraper::Selector::parse("a[href]").unwrap();

    let mut current_h1 = String::new();
    let mut current_h2 = String::new();
    let mut raw: Vec<RawSection> = Vec::new();

    for elem in container.select(&combined_sel) {
        if is_in_noise(&elem) || has_selected_text_descendant(&elem, &combined_sel) {
            continue;
        }
        let tag = elem.value().name();
        if tag == "h1" {
            current_h1 = elem.text().collect::<String>().trim().to_string();
            current_h2 = String::new();
            raw.push(RawSection::with(&current_h1, &current_h2));
            continue;
        }
        if tag == "h2" {
            current_h2 = elem.text().collect::<String>().trim().to_string();
            raw.push(RawSection::with(&current_h1, &current_h2));
            continue;
        }
        if raw.is_empty() {
            raw.push(RawSection::with(&current_h1, &current_h2));
        }
        let last = raw.last_mut().unwrap();

        if tag == "pre" {
            let raw_text: String = elem.text().collect();
            let language = detect_code_language(&elem);
            last.code_blocks.push((raw_text, language));
            continue;
        }

        // leaf-text tag: collect text and any nested anchor links.
        let text: String = elem
            .text()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !text.is_empty() {
            last.content.push_str(&text);
            last.content.push('\n');
        }
        for a in elem.select(&links_sel) {
            let anchor_text = a.text().collect::<String>().trim().to_string();
            if anchor_text.len() < MIN_ANCHOR_LEN {
                continue;
            }
            if let Some(href) = a.value().attr("href") {
                let href = href.trim();
                if !href.is_empty() && href != "#" {
                    let href = base
                        .and_then(|base| normalize_url(href, base))
                        .unwrap_or_else(|| href.to_string());
                    last.links.push((href, anchor_text));
                }
            }
        }
    }

    let mut sections: Vec<WebSection> = Vec::new();
    for s in raw {
        let content = s.content.trim().to_string();
        if content.is_empty() && s.code_blocks.is_empty() {
            continue;
        }
        let mut heading_path: Vec<String> = Vec::new();
        if !s.h1.is_empty() {
            heading_path.push(s.h1.clone());
        }
        if !s.h2.is_empty() {
            heading_path.push(s.h2.clone());
        }
        if heading_path.is_empty() && !title.is_empty() {
            heading_path.push(title.clone());
        }
        sections.push(WebSection {
            heading_path,
            content,
            code_blocks: s
                .code_blocks
                .into_iter()
                .map(|(raw, lang)| CodeBlock {
                    raw,
                    language: lang,
                })
                .collect(),
            links: s
                .links
                .into_iter()
                .map(|(h, a)| Link {
                    href: h,
                    anchor_text: a,
                })
                .collect(),
        });
    }

    (title, sections)
}

fn extract_navigation_links(html: &str, base: &Url) -> Vec<Link> {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse(
        "nav a[href], aside a[href], [role='navigation'] a[href], [data-nav] a[href]",
    )
    .unwrap();
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for element in document.select(&selector) {
        let anchor_text = element.text().collect::<String>().trim().to_string();
        let Some(href) = element.value().attr("href") else {
            continue;
        };
        if anchor_text.len() < MIN_ANCHOR_LEN {
            continue;
        }
        let Some(href) = normalize_url(href.trim(), base) else {
            continue;
        };
        if seen.insert((href.clone(), anchor_text.clone())) {
            links.push(Link { href, anchor_text });
        }
    }
    links
}

#[derive(Default)]
struct RawSection {
    h1: String,
    h2: String,
    content: String,
    code_blocks: Vec<(String, String)>,
    links: Vec<(String, String)>,
}

impl RawSection {
    fn with(h1: &str, h2: &str) -> Self {
        Self {
            h1: h1.to_string(),
            h2: h2.to_string(),
            content: String::new(),
            code_blocks: Vec::new(),
            links: Vec::new(),
        }
    }
}

fn is_in_noise(elem: &scraper::ElementRef<'_>) -> bool {
    let mut current = Some(*elem);
    while let Some(node) = current {
        if matches!(
            node.value().name(),
            "script" | "style" | "nav" | "footer" | "header" | "aside"
        ) {
            return true;
        }
        current = node.parent().and_then(scraper::ElementRef::wrap);
    }
    false
}

fn has_selected_text_descendant(
    elem: &scraper::ElementRef<'_>,
    selector: &scraper::Selector,
) -> bool {
    elem.select(selector).any(|child| child.id() != elem.id())
}

fn language_from_element(elem: &scraper::node::Element) -> Option<String> {
    elem.attr("class")
        .unwrap_or("")
        .split_whitespace()
        .find_map(|c| c.strip_prefix("language-").map(str::to_string))
}

fn detect_code_language(elem: &scraper::ElementRef<'_>) -> String {
    language_from_element(elem.value())
        .or_else(|| {
            scraper::Selector::parse("code")
                .ok()
                .and_then(|selector| elem.select(&selector).next())
                .and_then(|code| language_from_element(code.value()))
        })
        .unwrap_or_default()
}

/// Build a `website_key` JSON serialization used in the DocumentChunk
/// metadata. Mirrors `website_metadata.make_website_key`.
pub fn make_website_key(url: &str, group: &str, embedded_at: &str) -> String {
    serde_json::json!([url, group, embedded_at]).to_string()
}

/// Merge small chunks below `min_tokens` into bigger ones. Direct port of
/// `_merge_small_chunks`.
pub fn merge_small_chunks(chunks: Vec<String>, max_tokens: usize) -> Vec<String> {
    if chunks.is_empty() {
        return Vec::new();
    }
    let max_chars = max_tokens.saturating_mul(4);
    let mut merged = Vec::new();
    let mut buffer = String::new();
    for chunk in chunks {
        if buffer.is_empty() {
            buffer = chunk;
            continue;
        }
        let candidate_len = buffer.len() + 1 + chunk.len();
        if max_chars > 0 && candidate_len > max_chars {
            merged.push(std::mem::take(&mut buffer));
            buffer = chunk;
        } else {
            buffer.push('\n');
            buffer.push_str(&chunk);
        }
    }
    if !buffer.is_empty() {
        merged.push(buffer);
    }
    merged
}

/// Build `DocumentChunk`s from a list of URLs. Fetches each, scrapes, and
/// produces prose + code chunks with prev/next id linkage.
/// Direct port of `process_website`.
pub async fn process_website(
    urls: &[String],
    metadata: &Map<String, Value>,
) -> anyhow::Result<Vec<DocumentChunk>> {
    process_website_with_splitter(urls, metadata, None, false).await
}

/// Production website path. Uses the same tokenizer-backed splitter as local
/// documents, matching the Python TokenTextSplitter behavior.
pub async fn process_website_with_splitter(
    urls: &[String],
    metadata: &Map<String, Value>,
    splitter: Option<&TextSplitter<Tokenizer>>,
    render_javascript: bool,
) -> anyhow::Result<Vec<DocumentChunk>> {
    process_website_with_progress(urls, metadata, splitter, render_javascript, None, None).await
}

pub async fn process_website_with_progress(
    urls: &[String],
    metadata: &Map<String, Value>,
    splitter: Option<&TextSplitter<Tokenizer>>,
    render_javascript: bool,
    progress: Option<&ProgressCallback>,
    cancellation: Option<&CancellationToken>,
) -> anyhow::Result<Vec<DocumentChunk>> {
    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(crate::worker::JobCancelled.into());
    }

    let embedded_at = super::types::now_iso();

    let client = http_client()?;
    let browser = resolve_browser(render_javascript);

    let total_urls = urls.len().max(1);
    let completed = AtomicUsize::new(0);
    let max_pct = std::sync::atomic::AtomicI32::new(5);

    // Scrape pages concurrently: a JavaScript render takes seconds per page,
    // so a sequential loop dominates the total embed time on large sites.
    // `buffered` keeps the chunk output in input order.
    let pages: Vec<Option<ScrapedPage>> = futures_util::stream::iter(urls.iter().cloned())
        .map(|url| {
            let client = client.clone();
            let browser = browser.clone();
            let completed = &completed;
            let max_pct = &max_pct;
            async move {
                if cancellation.is_some_and(CancellationToken::is_cancelled) {
                    return None;
                }
                let result = match scrape_page(&client, browser.as_ref(), &url, cancellation).await
                {
                    Ok(page) => Some(page),
                    Err(e) => {
                        if !cancellation.is_some_and(CancellationToken::is_cancelled) {
                            tracing::warn!("failed to scrape {url}: {e:#}");
                        }
                        None
                    }
                };
                let done = completed.fetch_add(1, Ordering::AcqRel) + 1;
                if let Some(progress) = progress {
                    if !cancellation.is_some_and(CancellationToken::is_cancelled) {
                        let raw_pct = 5 + ((done as i32) * 25 / total_urls as i32);
                        let high = max_pct.fetch_max(raw_pct, Ordering::SeqCst);
                        progress(
                            raw_pct.max(high),
                            Some(format!("Scraping {} ({}/{})", url, done, urls.len())),
                        )
                        .await;
                    }
                }
                result
            }
        })
        .buffered(scrape_concurrency(render_javascript))
        .collect()
        .await;

    if cancellation.is_some_and(CancellationToken::is_cancelled) {
        return Err(crate::worker::JobCancelled.into());
    }

    let per_page_chunks: Vec<Vec<DocumentChunk>> = urls
        .par_iter()
        .zip(pages.into_par_iter())
        .filter_map(|(url, page)| {
            let (page_title, sections, navigation_links) = page?;
            if sections.is_empty() {
                return None;
            }
            let page_id =
                uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, url.as_bytes()).to_string();

            let mut link_map: HashMap<String, String> = HashMap::new();
            for link in sections
                .iter()
                .flat_map(|s| &s.links)
                .chain(&navigation_links)
            {
                link_map
                    .entry(link.anchor_text.clone())
                    .or_insert_with(|| link.href.clone());
            }

            let mut base_md: Map<String, Value> = metadata.clone();
            base_md.insert("url".into(), Value::String(url.clone()));
            base_md.insert("doc_type".into(), Value::String("website".into()));
            base_md.insert("embedded_at".into(), Value::String(embedded_at.clone()));
            base_md.insert("page_id".into(), Value::String(page_id));
            base_md.insert("page_title".into(), Value::String(page_title.clone()));
            base_md.insert(
                "navigation_links".into(),
                Value::Array(
                    navigation_links
                        .iter()
                        .map(|link| {
                            serde_json::json!({
                                "href": link.href,
                                "anchor_text": link.anchor_text,
                            })
                        })
                        .collect(),
                ),
            );
            base_md.insert(
                "website_key".into(),
                Value::String(make_website_key(
                    url,
                    base_md
                        .get("group")
                        .and_then(|v| v.as_str())
                        .unwrap_or("default"),
                    &embedded_at,
                )),
            );

            let full_page_text: String = sections
                .iter()
                .map(|s| {
                    if s.heading_path.is_empty() {
                        s.content.clone()
                    } else {
                        format!("{}\n{}", s.heading_path.join(" > "), s.content)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");

            let prose_docs = splitter
                .map(|splitter| {
                    splitter
                        .chunks(&full_page_text)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_else(|| {
                    simple_chunk(
                        &full_page_text,
                        super::DOC_CHUNK_SIZE,
                        super::DOC_CHUNK_OVERLAP,
                    )
                });
            let prose_docs = if prose_docs.len() > 1 {
                merge_small_chunks(prose_docs, MERGE_MIN_TOKENS)
            } else {
                prose_docs
            };

            let created_at = super::types::now_iso();
            let mut page_chunks: Vec<DocumentChunk> = Vec::new();
            for (idx, c) in prose_docs.iter().enumerate() {
                let mut md = base_md.clone();
                md.insert("heading_path".into(), Value::String(page_title.clone()));
                md.insert("content_type".into(), Value::String("prose".into()));
                page_chunks.push(DocumentChunk {
                    id: uuid::Uuid::new_v4().to_string(),
                    file_name: url.clone(),
                    content: c.clone(),
                    doc_type: "website".to_string(),
                    chunk_index: idx as i64,
                    page: None,
                    metadata: md,
                    created_at: created_at.clone(),
                    code_header: None,
                });
            }

            let mut code_entries: Vec<(String, String, String)> = Vec::new();
            for section in &sections {
                let hp = section.heading_path.join(" > ");
                for cb in &section.code_blocks {
                    code_entries.push((cb.raw.clone(), cb.language.clone(), hp.clone()));
                }
            }
            for (raw, lang, hp) in code_entries {
                let code_parts: Vec<String> = splitter
                    .map(|sp| sp.chunks(&raw).map(str::to_string).collect())
                    .unwrap_or_else(|| {
                        simple_chunk(&raw, super::CODE_CHUNK_SIZE, super::CODE_CHUNK_OVERLAP)
                    });
                let code_parts = if code_parts.is_empty() {
                    vec![raw]
                } else {
                    code_parts
                };
                for part in code_parts {
                    for piece in super::types::hard_split_chars(&part, 6_000) {
                        let mut md = base_md.clone();
                        md.insert("heading_path".into(), Value::String(hp.clone()));
                        md.insert("content_type".into(), Value::String("code".into()));
                        if !lang.is_empty() {
                            md.insert("language".into(), Value::String(lang.clone()));
                        }
                        let chunk_idx = page_chunks.len() as i64;
                        page_chunks.push(DocumentChunk {
                            id: uuid::Uuid::new_v4().to_string(),
                            file_name: url.clone(),
                            content: piece,
                            doc_type: "website".to_string(),
                            chunk_index: chunk_idx,
                            page: None,
                            metadata: md,
                            created_at: created_at.clone(),
                            code_header: None,
                        });
                    }
                }
            }

            if page_chunks.is_empty() {
                return None;
            }

            let total = page_chunks.len() as i64;
            let ids: Vec<String> = page_chunks.iter().map(|c| c.id.clone()).collect();
            use sha2::{Digest, Sha256};
            for (i, c) in page_chunks.iter_mut().enumerate() {
                let mut hasher = Sha256::new();
                hasher.update(c.content.as_bytes());
                let hash_hex = hasher.finalize();
                let chunk_hash = hash_hex
                    .iter()
                    .take(8)
                    .map(|b| format!("{:02x}", b))
                    .collect::<String>();
                c.metadata
                    .insert("chunk_hash".into(), Value::String(chunk_hash));
                c.metadata
                    .insert("total_chunks".into(), Value::Number(total.into()));
                c.metadata.insert(
                    "prev_chunk_id".into(),
                    if i > 0 {
                        Value::String(ids[i - 1].clone())
                    } else {
                        Value::Null
                    },
                );
                c.metadata.insert(
                    "next_chunk_id".into(),
                    if i < ids.len() - 1 {
                        Value::String(ids[i + 1].clone())
                    } else {
                        Value::Null
                    },
                );
                let matches: Vec<Value> = link_map
                    .iter()
                    .filter(|(anchor, _)| c.content.contains(anchor.as_str()))
                    .map(|(anchor, href)| serde_json::json!({"href": href, "anchor_text": anchor}))
                    .collect();
                c.metadata.insert("links".into(), Value::Array(matches));
            }

            Some(page_chunks)
        })
        .collect();

    Ok(per_page_chunks.into_iter().flatten().collect())
}

/// Approximate the Python `TokenTextSplitter` for website prose. Returns
/// chunks of roughly `chunk_size` "tokens" (approximated as chars / 4) with
/// the given overlap. The real `text-splitter` crate is configured in
/// `IngestionService` and applied during the embed stage; this keeps the
/// crawler decoupled from `Tokenizer` so it can run in tests without model
/// files.
fn simple_chunk(text: &str, chunk_size: usize, chunk_overlap: usize) -> Vec<String> {
    if chunk_size == 0 {
        return vec![text.to_string()];
    }
    let target_chars = chunk_size * 4;
    let overlap_chars = (chunk_overlap * 4).min(target_chars.saturating_sub(1));
    let char_indices: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    if char_indices.len() <= target_chars {
        return vec![text.to_string()];
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut start_ci = 0usize;
    while start_ci < char_indices.len() {
        let end_ci = (start_ci + target_chars).min(char_indices.len());
        let start_byte = char_indices[start_ci];
        let mut end_byte = if end_ci < char_indices.len() {
            char_indices[end_ci]
        } else {
            text.len()
        };
        if end_byte < text.len() {
            let mut e = end_byte;
            while e > start_byte && !text.as_bytes()[e].is_ascii_whitespace() {
                e -= 1;
            }
            while e > start_byte && !text.is_char_boundary(e) {
                e -= 1;
            }
            if e > start_byte {
                end_byte = e;
            }
        }
        chunks.push(text[start_byte..end_byte].to_string());
        if end_byte >= text.len() {
            break;
        }
        let consumed_ci = char_indices.partition_point(|&b| b < end_byte);
        let next_ci = consumed_ci.saturating_sub(overlap_chars);
        start_ci = if next_ci > start_ci {
            next_ci
        } else {
            consumed_ci.max(start_ci + 1)
        };
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrape_html_excludes_noise_and_does_not_duplicate_nested_text() {
        let html = r#"<html><head><title>Guide</title></head><body>
            <header><p>header noise</p></header><nav><p>nav noise</p></nav>
            <main><h1>Guide</h1><ul><li><p>keep once</p></li></ul>
            <pre><code class="language-python">print('hello')</code></pre></main>
            <footer><p>footer noise</p></footer></body></html>"#;
        let (_, sections) = scrape_html(html);
        let content = sections
            .iter()
            .map(|section| section.content.as_str())
            .collect::<String>();
        assert!(content.contains("keep once"));
        assert_eq!(content.matches("keep once").count(), 1);
        assert!(!content.contains("header noise"));
        assert!(!content.contains("nav noise"));
        assert!(!content.contains("footer noise"));
        assert_eq!(sections[0].code_blocks[0].language, "python");
    }

    #[test]
    fn normalize_website_url_adds_https_to_bare_domains() {
        assert_eq!(
            normalize_website_url("www.google.com").unwrap(),
            "https://www.google.com/"
        );
        assert_eq!(
            normalize_website_url("google.com/search?q=rust").unwrap(),
            "https://google.com/search?q=rust"
        );
    }

    #[test]
    fn normalize_website_url_preserves_http_and_rejects_invalid_schemes() {
        assert_eq!(
            normalize_website_url("http://localhost:3000/docs").unwrap(),
            "http://localhost:3000/docs"
        );
        assert!(normalize_website_url("ftp://example.com").is_err());
        assert!(normalize_website_url("   ").is_err());
    }

    #[test]
    fn normalize_url_joins_relative_against_directory_base() {
        let base = Url::parse("https://gojs.net/latest/api/").unwrap();
        assert_eq!(
            normalize_url("symbols/Adornment.html", &base).as_deref(),
            Some("https://gojs.net/latest/api/symbols/Adornment.html")
        );
    }

    #[test]
    fn normalize_url_strips_fragment_and_preserves_trailing_slash() {
        let base = Url::parse("https://example.com/docs/").unwrap();
        assert_eq!(
            normalize_url("page#section", &base).as_deref(),
            Some("https://example.com/docs/page")
        );
        assert_eq!(
            normalize_url("../other/", &base).as_deref(),
            Some("https://example.com/other/")
        );
    }

    #[test]
    fn normalize_url_rejects_non_http() {
        let base = Url::parse("https://example.com/").unwrap();
        assert!(normalize_url("mailto:a@b.com", &base).is_none());
        assert!(normalize_url("javascript:void(0)", &base).is_none());
    }

    #[test]
    fn normalize_url_absolute_path_from_directory() {
        let base = Url::parse("https://example.com/base").unwrap();
        assert_eq!(
            normalize_url("/page#section", &base).as_deref(),
            Some("https://example.com/page")
        );
    }

    #[test]
    fn parse_sitemap_reads_url_sets_and_indexes() {
        let urls = parse_sitemap(
            br#"<?xml version="1.0"?><urlset><url><loc>https://example.com/guide</loc></url></urlset>"#,
        );
        assert_eq!(
            urls,
            Some((false, vec!["https://example.com/guide".to_string()]))
        );

        let index = parse_sitemap(
            br#"<?xml version="1.0"?><sitemapindex><sitemap><loc>https://example.com/pages.xml</loc></sitemap></sitemapindex>"#,
        );
        assert_eq!(
            index,
            Some((true, vec!["https://example.com/pages.xml".to_string()]))
        );
    }

    #[test]
    fn parse_sitemap_ignores_nested_image_locations() {
        let urls = parse_sitemap(
            br#"<urlset><url><loc>https://example.com/page</loc><image:image><image:loc>https://example.com/image.png</image:loc></image:image></url></urlset>"#,
        );
        assert_eq!(
            urls,
            Some((false, vec!["https://example.com/page".to_string()]))
        );
    }

    #[test]
    fn robots_discovers_multiple_relative_and_absolute_sitemaps() {
        let base = Url::parse("https://example.com/docs/").unwrap();
        let urls = sitemap_urls_from_robots(
            b"Sitemap: /sitemap.xml\n sitemap: https://cdn.example.com/docs.xml\n",
            &base,
        );
        assert_eq!(
            urls.iter().map(Url::as_str).collect::<Vec<_>>(),
            vec![
                "https://example.com/sitemap.xml",
                "https://cdn.example.com/docs.xml"
            ]
        );
    }

    #[test]
    fn navigation_links_are_absolute_and_deduplicated() {
        let base = Url::parse("https://example.com/docs/page/").unwrap();
        let links = extract_navigation_links(
            r#"<nav><a href="../guide/">Guide</a><a href="../guide/">Guide</a></nav><main><p>Body</p></main>"#,
            &base,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].href, "https://example.com/docs/guide/");
    }

    #[test]
    fn same_scope_stays_under_starting_path() {
        let start = Url::parse("https://neo4j.com/docs/").unwrap();
        assert!(same_scope(
            &Url::parse("https://neo4j.com/docs/getting-started/").unwrap(),
            &start
        ));
        assert!(same_scope(
            &Url::parse("https://neo4j.com/docs").unwrap(),
            &start
        ));
        assert!(!same_scope(
            &Url::parse("https://neo4j.com/blog/").unwrap(),
            &start
        ));
        assert!(!same_scope(
            &Url::parse("https://docs.neo4j.com/docs/").unwrap(),
            &start
        ));
    }

    #[test]
    fn simple_chunk_splits_on_whitespace_when_possible() {
        let text = "word ".repeat(2000); // 10_000 bytes > 768*4 target
        let non_overlap = simple_chunk(&text, 768, 0);
        assert!(non_overlap.len() > 1);
        assert_eq!(non_overlap.concat(), text);
        for c in &non_overlap {
            assert!(c.chars().count() <= 768 * 4, "chunk over target: {}", c.len());
        }

        let overlapped = simple_chunk(&text, 768, 50);
        assert!(overlapped.len() >= non_overlap.len());
        assert!(overlapped[0].ends_with(&overlapped[1][..50]));
        for c in &overlapped {
            assert!(c.chars().count() <= 768 * 4, "chunk over target: {}", c.len());
        }
    }

    #[test]
    fn simple_chunk_multibyte_text_does_not_panic_or_lose_content() {
        // CJK text has no ASCII whitespace: the old byte-slicing version
        // panicked on non-char-boundary slices (failing whole website jobs).
        let text = "日本語のテキスト。".repeat(1000);
        let chunks = simple_chunk(&text, 1, 0); // tiny window forces splits
        assert!(chunks.len() > 1);
        let rejoined: String = chunks.concat();
        assert_eq!(rejoined, text);
    }

    #[test]
    fn simple_chunk_emoji_does_not_panic() {
        let text = "🦀".repeat(5000); // 4-byte chars, no whitespace
        let chunks = simple_chunk(&text, 1, 0);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn simple_chunk_short_text_passthrough() {
        assert_eq!(simple_chunk("hello world", 768, 50), vec!["hello world"]);
        assert_eq!(simple_chunk("anything", 0, 0), vec!["anything"]);
    }

    #[test]
    fn windows_browser_candidates_prefer_chrome_then_edge() {
        let program_files = PathBuf::from("/fake/Program Files");
        let program_files_x86 = PathBuf::from("/fake/Program Files (x86)");
        let local_appdata = PathBuf::from("/fake/LocalAppData");
        let candidates = windows_browser_candidates(
            Some(program_files.clone().into_os_string()),
            Some(program_files_x86.clone().into_os_string()),
            Some(local_appdata.clone().into_os_string()),
        );
        assert_eq!(
            candidates,
            vec![
                program_files.join("Google/Chrome/chrome.exe"),
                program_files_x86.join("Google/Chrome/chrome.exe"),
                local_appdata.join("Google/Chrome/chrome.exe"),
                program_files.join("Microsoft/Edge/msedge.exe"),
                program_files_x86.join("Microsoft/Edge/msedge.exe"),
                local_appdata.join("Chromium/chrome.exe"),
            ]
        );
    }

    #[test]
    fn windows_browser_candidates_skip_missing_roots() {
        let candidates = windows_browser_candidates(
            Some(PathBuf::from("/fake/Program Files").into_os_string()),
            None,
            None,
        );
        assert_eq!(
            candidates,
            vec![
                PathBuf::from("/fake/Program Files/Google/Chrome/chrome.exe"),
                PathBuf::from("/fake/Program Files/Microsoft/Edge/msedge.exe"),
            ]
        );
    }

    #[test]
    fn find_on_path_resolves_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("google-chrome"), b"#!/bin/sh\n").unwrap();
        let path_value = std::env::join_paths([bin.clone(), dir.path().join("missing")]).unwrap();
        assert_eq!(
            find_on_path(&path_value, "google-chrome"),
            Some(bin.join("google-chrome"))
        );
        assert_eq!(find_on_path(&path_value, "chromium"), None);
    }
}
