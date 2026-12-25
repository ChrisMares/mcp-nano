# mcp-nano Website Scraping — Detailed Plan

**Date:** 2026-12-25 (corrected after a review of the first implementation)
**Repository:** `/home/chris/git/mcp-nano`
**Scope:** Web scraping, JavaScript rendering, and website embedding only.
**Goal:** Simple, clean, faster solution. No behaviour change for non-JS sites except bug fixes.
**Constraint:** No new crates. No websocket/CDP. `Cargo.toml` untouched.
**Status:** All three phases are implemented and reviewed. Open decisions are listed in section 9.

---

## 1. Current architecture

```
UI (UploadFiles / ConfigureWebsiteStep)
   -> Tauri: crawl_website(url, depth, same_domain_only, render_javascript)
   -> ingestion::website::crawl_website_with_options_and_cancellation()
        -> discover_sitemap_urls()          (robots.txt, sitemap.xml, HTML <link rel=sitemap>)
        -> BFS crawl (semaphore, Notify, visited/seen/results)
        -> fetch_page() -> HTTP first; render_page() (Chromium --dump-dom) only for JS shells
        -> store_cached_page() into global HTML_CACHE
   -> UI: embed_website(urls, group, render_javascript, chunk_size, chunk_overlap)
   -> worker job: process_website_scrape
   -> IngestionService::process_website_embed()
        -> process_website_with_progress()  (buffered scrape, rayon chunking)
        -> embed_and_upsert_documents()    (dense ONNX + BM25 -> Qdrant, collection "general")
```

Key files:

| File | Role |
|---|---|
| `src-tauri/src/services/ingestion/website.rs` | Crawler, renderer, cache, sectionizer, chunking |
| `src-tauri/src/controllers/website.rs` | Tauri commands, progress throttling, job enqueue |
| `src-tauri/src/services/ingestion_service.rs` | `process_website_embed`, shared embed/upsert |
| `src-tauri/tests/website.rs` | Crawler and chunking integration tests |
| `src/components/uploadfiles/ConfigureWebsiteStep.tsx` | URL, depth, same-domain, render-JS, chunk size/overlap UI |
| `src/pages/UploadFiles.tsx` | Crawl -> embed orchestration |
| `src/utils/apicalls.ts` | `crawlWebsite`, `embedWebsite` |

## 2. How JavaScript rendering works

`fetch_page()` fetches every URL over HTTP first. Without a browser that is the
whole fetch. With a browser (JS mode), the browser is started only when the HTTP
response is HTML with too little content: fewer than 500 visible characters or
fewer than 3 links (`http_body_is_sufficient`). Whitespace and `script`, `style`,
`noscript` and `template` text do not count, so an inline bundle or a padded shell
still triggers rendering.

`render_page()` spawns a fresh Chromium process per rendered page:

- Flags: `--headless=new --disable-gpu --disable-dev-shm-usage --no-first-run --disable-extensions --disable-background-networking --disable-sync --disable-default-apps --mute-audio --blink-settings=imagesEnabled=false --dump-dom`
- The browser sandbox is left enabled. If the browser refuses to start with it
  (its error mentions the sandbox), the page is rendered again with
  `--no-sandbox`, and later pages skip the sandboxed attempt.
- `--virtual-time-budget=3000` (3 s virtual time), hard timeout 15 s (`RENDER_TIMEOUT_MS`).
- Fresh `tempfile::tempdir()` profile per page; `kill_on_drop(true)`.
- Output capped at 10 MB (`MAX_PAGE_BYTES`); non-UTF-8 output is an error.
- If rendering fails, the HTTP body that was already fetched is used instead.

Callers:

| Caller | Behaviour |
|---|---|
| `fetch_page()` (crawl and embed) | Cache first, then HTTP, then the browser for JS shells. Render failure falls back to the HTTP body. |
| `discover_sitemap_urls()` | The start page goes through `fetch_page`, so JS-only sitemap links and page links are seen. Sitemaps and robots.txt are always plain HTTP. |

Concurrency: crawl 16 (HTTP) / 4 (JS); embed scrape 8 (HTTP) / 4 (JS).

No CDP crate exists in `Cargo.toml` (only `reqwest`, `scraper`, `text-splitter`), and
none was added. Rendering is CLI-only.

## 3. Bugs

| # | Bug | Resolution |
|---|---|---|
| B1 | Cache `order` desync: `take_cached_page()` removed an entry but not its `order` key; `store_cached_page()` pushed duplicate keys on re-store. | Fixed. `order` is updated on store, take and evict. Covered by unit tests. |
| B2 | Prose chunks got `heading_path = page_title` instead of the section heading. | Fixed. Each chunk is attributed to the section it overlaps most. |
| B3 | `merge_small_chunks()` packs neighbouring chunks up to a budget instead of merging up to a minimum. | Not a bug. This is the intentional batching of small chunks; it is kept and documented in code. |
| B4 | Inconsistent render fallback: crawl fell back to HTTP, embed failed the page. | Fixed. Both use `fetch_page`. |
| B5 | No SSRF guard: links and redirects could reach private addresses. | Addressed in part; see section 9 for what is deliberately allowed. |
| B6 | Stale docs: header claimed a `WEBSITE_CRAWL_MAX_PAGES` env and a 100 ms `CRAWL_DELAY`. | Fixed. |
| B7 | Link matching is O(chunks x links) through `content.contains(anchor)`. | Not changed. The cost is small, and keeping the exact `contains` behaviour leaves the `links` metadata unchanged. |
| B8 | A new `reqwest::Client` per crawl or embed. | Not a bug. One client per job is the intended granularity and was already the case. |
| B9 | The start page was fetched twice, and sitemap discovery could not see JS-only links. | Fixed. |

## 4. Dead code

Removed: `crawl_website()`, `scrape_website()`, `process_website()` and
`process_website_with_splitter()` had no production callers. `scrape_html()` stays
public because the integration tests use it.

`EmbeddingOptions` fields (`collection`, `filter_test_files`, `code_files_only`,
`metadata`) are never used for websites; `process_website_embed` hardcodes
collection `"general"`.

## 5. Embedding options

| Layer | Reality |
|---|---|
| UI | 3 types only (codebase / general / website). Website: URL, depth 0-5, same-domain, render-JS, chunk size, chunk overlap. |
| Tauri | `embed_website(urls, group, render_javascript, chunk_size, chunk_overlap)`, validated by `validate_chunk_options`. |
| Worker | `ProcessWebsiteParams { urls, group, metadata, render_javascript, chunk_size, chunk_overlap }`. |
| Embed | Fixed dense ONNX + BM25, collection `"general"`. Length-sorted batching in `embed_and_upsert_documents`. |

## 6. What was implemented

### Phase 1 — Correctness (no new dependencies)

1. **One fetch path.** `fetch_page()` is used by crawl and embed. Render failure
   falls back to the HTTP body in both.
2. **Cache.** The `HashMap + VecDeque` cache is kept; it is now kept in sync on
   store, take and evict. Rendered pages are cached too. 128 MB / 5 min TTL /
   4 MB per page are unchanged.
3. **Chunk metadata and batching.**
   - All sections of a page are appended to one page text before splitting, so
     short sections share a chunk. This batching is intentional.
   - `merge_small_chunks()` packs consecutive small chunks while the pack stays
     within its token budget.
   - Each chunk records the section it overlaps most, and that section's heading
     becomes its `heading_path`.
4. **Request guard.** Private, link-local and unspecified addresses are refused
   for literal IPs, for every redirect hop (checked before the hop is requested),
   and for hostnames (blocked addresses are dropped during DNS resolution). The
   browser is only started after the same check.
5. **Dead wrappers** deleted and the stale header docs fixed.

### Phase 2 — Speed, no new crates

1. **HTTP-first probe.** Static pages never start the browser; only JS shells do.
2. **Sitemap discovery in JS mode** uses the same `fetch_page`.
3. **Cache-first embed.** Embedding consumes the pages cached by the crawl, so
   nothing is fetched or rendered twice.
4. **Sandboxed browser by default**, with an automatic unsandboxed retry when the
   browser cannot start sandboxed.

### Phase 3 — Options, no new crates

`chunk_size` and `chunk_overlap` are threaded UI -> `embed_website` ->
`ProcessWebsiteParams` -> `process_website_with_progress` -> splitter. Defaults
448/50 preserve the previous behaviour. The chunk size must be 64..=512 tokens:
512 is the embedding model's sequence length, so a longer chunk would be cut off
before it is embedded. The batching budget follows the chunk size when it is set
below 384 tokens, so a small chunk size is not undone by batching.

## 7. File-by-file changes

| File | Change |
|---|---|
| `src-tauri/src/services/ingestion/website.rs` | Unified `fetch_page` with HTTP-first probe; cache sync; heading attribution with section batching kept; request guard; sandboxed browser; `WebsiteChunkOptions`; deleted dead wrappers. |
| `src-tauri/src/controllers/website.rs` | `embed_website` validates chunk size and overlap with `validate_chunk_options`. |
| `src-tauri/src/services/ingestion_service.rs` | `ProcessWebsiteParams` gains chunk fields; builds a custom splitter when they differ from defaults. |
| `src-tauri/Cargo.toml` | Unchanged — no new crates. |
| `src-tauri/tests/website.rs` | Updated for the new signatures; tests for chunk size, heading attribution, section batching, the tokenizer splitter, JS rendering through a stand-in browser, the sandbox retry and cache reuse. |
| `src/components/uploadfiles/ConfigureWebsiteStep.tsx` | Chunk size/overlap inputs with validation. |
| `src/test/components/uploadfiles/ConfigureWebsiteStep.test.tsx` | Covers the new inputs and validation. |
| `src/utils/apicalls.ts` | `embedWebsite` signature extended. |

## 8. Tests and verification

Unit tests in `website.rs` cover: packing within and above the budget; span
reporting of each batch; heading choice by overlap; the page text and chunk
contents being identical to the previous page-level split; blocked IPv4, IPv6 and
IPv4-mapped addresses; address filtering; loopback still resolving; the redirect
policy refusing a private target and following a local one; the HTTP-first probe
on a static page, an empty shell and a shell padded with script text; cache take
and eviction; chunk option bounds.

Integration tests in `tests/website.rs` cover: a small chunk size producing
shorter, more chunks than the default; chunks attributed to section headings and
never to the page title; small sections sharing one chunk; the same through the
tokenizer-backed splitter; JS mode rendering only the shell, skipping the static
page, falling back to HTTP when the browser fails, and embedding from the cache
without a second fetch or render; the unsandboxed retry.

Verified on 2026-12-25:

- `cargo test --lib website`: 31 passed.
- `cargo test --test website`: 19 passed, 5 ignored (4 GoJS network tests and
  `js_shell_is_rendered_by_an_installed_browser`). The browser test was run
  separately on this machine and passed with Chrome and with snap Chromium.
- `cargo clippy --locked --all-targets -- -D warnings`: clean.
- `npm run typecheck`, `npm run lint`: clean. `npm test`: 47 passed.
- Not run: `vite build`, the GoJS network tests.

## 9. Risks and open decisions

- **Probe threshold.** A page whose raw HTML has a static nav bar and plenty of
  server-rendered text, but loads its main content with JavaScript, is treated as
  complete and is not rendered. The probe ignores script and style text, which
  covers the common padded shell.
- **Loopback is allowed on purpose**, so local development servers can be crawled.
  A crawled site can therefore still link to `http://localhost:...` pages. Private
  and link-local ranges are blocked, which also means a site on the user's own
  LAN cannot be crawled. Both are policy choices to confirm.
- **The browser does its own DNS resolution.** The hostname is checked before the
  browser starts, but a name that answers differently to the browser could still
  reach a blocked address.
- **Cache TTL.** The cache is cleared 5 minutes after a crawl finishes, so an
  embed started later re-fetches the pages.
- **Rendered pages and redirects.** Links in a rendered page are resolved against
  the requested URL, not the redirect target. This predates this work and is
  unchanged.

## 10. Acceptance criteria

1. No dead wrappers remain; one fetch path; cache invariants hold under test. **Met.**
2. JS render failure falls back to HTTP in both crawl and embed. **Met, with a test.**
3. Prose chunks carry section headings; small chunks are batched within the budget. **Met, with tests.**
4. A JS crawl of a shell fixture finds rendered links; embed reuses the cached rendered pages. **Met, with a stand-in browser and with a real browser.**
5. Non-JS behaviour unchanged; all website tests pass. **Met.** Chunk contents are chunked from the same page text as before; only `heading_path` differs.
