# mcp-nano Full Codebase Review & Remediation Plan

**Date:** 2026-12-27
**Repository:** `/home/chris/git/mcp-nano`
**Baseline Commit:** `5837b4d` (`flow module in the graph page`)
**Status:** Proposed — not yet implemented

---

## 1. Purpose & Scope

This document turns the full read-only codebase review (covering the new Flow view in `graph_viewer/`, the SQLite code graph and MCP server, the ingestion/embedding/Qdrant/RAG pipeline, Tauri backend glue, and the React/TypeScript frontend) into an ordered, actionable implementation plan.

### Constraints & Guardrails
- **Follow `agents.md`:** keep Tauri commands thin, keep `src/utils/apicalls.ts` as the sole UI-to-backend boundary, preserve snake_case/camelCase IPC contracts, and treat `src-tauri/src/controllers/debug.rs` (`#[cfg(debug_assertions)]`) as intentional test-support code.
- **Protect existing integration tests:** verify every cleanup against `src-tauri/tests/` (`qdrant_e2e.rs`, `code_chunker.rs`, `mcp_endpoint.rs`, etc.) before removing public methods or Cargo features.
- **Avoid breaking persisted user data:** changes to `node_id` / chunk IDs / SQLite schema must be backward-compatible or cleanly migrated without silently stranding existing Qdrant payloads or SQLite graphs.
- **Ship in verifiable slices:** each phase below is independently testable and leaves `cargo test`, `npm test`, and `npm run build` green.

---

## 2. Roadmap Overview

| Phase | Focus | Primary Impact | Main Areas |
| --- | --- | --- | --- |
| **Phase 1** | Correctness, Data Safety & Flow View Fixes | Eliminates data-loss bugs, shutdown/job races, UI regressions, and Flow chart inaccuracies | `controllers/`, `worker/`, `lib.rs`, `file_filters.rs`, `graph_viewer/`, `services/graph/`, `src/` |
| **Phase 2** | High-ROI Performance & Latency Optimizations | Cuts MCP query latency, speeds up ingestion/embedding, and eliminates per-frame UI/physics stalls | `mcp/`, `services/graph/`, `ingestion_service.rs`, `embedders/`, `qdrant_service.rs`, `graph_viewer/`, `src/` |
| **Phase 3** | Embedding ↔ Code Graph Synergy | Turns the one-way `node_id` tag into a two-way semantic + structural engine (better RAG + smarter Graph Viewer) | `code_chunker/`, `ingestion_service.rs`, `rag/`, `services/graph/`, `graph_viewer/` |
| **Phase 4** | Verified Dead Code, Dependencies & Architecture Refactor | Shrinks build/code footprint and breaks up the 6,308-line `graph_viewer/app.rs` monolith | `graph_viewer/`, `services/graph/`, `Cargo.toml`, `controllers/`, `src/` |

---

## 3. Phase 1 — Critical Correctness, Data Safety & Flow View Fixes

Ship this phase first. Every item here fixes a real bug, silent data corruption, race condition, or broken user interaction.

### 3.1 Backend Data Integrity, Concurrency & Ingestion Safety

1. **Fix cross-repo vector deletion in `delete_document`**
   - **Location:** `src-tauri/src/controllers/data.rs:174-208`
   - **Bug:** When `collection == "codebase"`, Qdrant deletion filters by `file_name` (+ optional `group`) without `repo_name`. Deleting `main.rs` deletes vectors for `main.rs` across *every* indexed repo while removing only one repo's graph entry.
   - **Fix:** When `collection == "codebase"`, add `Condition::matches("repo_name", repo.to_string())` (using the same `row.repo_name` / `STANDALONE_REPO` resolution already used for the graph delete at lines 195–199). Add a regression test with two repos sharing `main.rs`.

2. **Fix shutdown race and hung worker exit**
   - **Location:** `src-tauri/src/lib.rs:498,525,578-584`, `src-tauri/src/worker/mod.rs:140-148,191-200`
   - **Bug:** Worker and MCP `JoinHandle`s are dropped; `RunEvent::Exit` calls `cancel.cancel()` and immediately terminates Qdrant without waiting for the worker. Meanwhile the worker awaits `inflight` tasks without cancelling their per-job cancellation tokens.
   - **Fix:**
     - On shutdown in `worker/mod.rs`, iterate `cancellations` and cancel every active per-job token before awaiting `inflight` (with a bounded drain timeout, e.g. 5 s).
     - Store worker and MCP shutdown handles in Tauri state so `RunEvent::Exit` cancels, waits briefly for worker drain, then stops `graph_viewer` and Qdrant in order.

3. **Guard job terminal state transitions and fix event ordering**
   - **Location:** `src-tauri/src/worker/mod.rs:271-310,402`, `src-tauri/src/worker/progress.rs:189-208`
   - **Bug:** `set_job_status` has no `WHERE status = 'RUNNING'` guard, allowing `FINISHED`/`FAILED`/`CANCELLED` to overwrite one another. `job_finished` is also emitted at `:288` *before* SQLite writes `FINISHED` at `:300`, so a UI refresh triggered by the event can still read `RUNNING`.
   - **Fix:**
     - Add `AND status = 'RUNNING'` to `set_job_status` for terminal transitions and return `rows_affected() > 0`.
     - Combine `progress_percentage = 100` and `status = 'FINISHED'` into one SQL update, run `post_process_file_status`, and emit `job_finished` *after* the DB write succeeds (and only if the row transitioned from `RUNNING`).

4. **Surface startup failures in `BackendStatus`**
   - **Location:** `src-tauri/src/lib.rs:410,448-460,516`, `src-tauri/src/models/response.rs`, `src/contexts/BackendStatusContext.tsx`
   - **Bug:** Failures in `db::init`, embedder loading, or `IngestionService::new` are only logged; `BackendStatus` has no error field, leaving the UI stuck on `"Starting..."`.
   - **Fix:** Add `startup_error: Option<String>` to `BackendStatus`, publish it when any startup stage fails, and render an actionable error state in the frontend status banner/splash.

5. **Fix concurrent website crawl clobbering & metadata key injection**
   - **Location:** `src-tauri/src/controllers/website.rs:32-37,54-56,90,99`, `src-tauri/src/services/ingestion/website.rs:2244`, `src-tauri/src/services/ingestion_service.rs:1205-1219`
   - **Bug:**
     - Starting a second crawl overwrites `crawl_state` and clears `HTML_CACHE` without cancelling the first crawl; when the first crawl ends, it clears the second crawl's token and cache.
     - Unfiltered website metadata can inject reserved Qdrant payload keys (`node_id`, `start_line`, `end_line`, `symbol`, `qualified_symbol`, `calls`, `members`, `type`, `source`).
   - **Fix:**
     - Assign each crawl a monotonic `crawl_id: u64`; cancel any prior crawl before starting a new one, and only clear `crawl_state` on exit if the stored `crawl_id` still matches.
     - Strip reserved system keys from user/website metadata in `DocumentChunk::chunk_metadata` (or enforce an explicit reserved-key blocklist in `embed_and_upsert_documents`) so user metadata can never shadow structural/graph payload fields.

6. **Fix `file_filters::is_junk` absolute-path check & Qt `.ts` BOM detection**
   - **Location:** `src-tauri/src/services/file_filters.rs:416,512-515`
   - **Bug:** `is_junk` runs `contains_dir_segment` on the full absolute `path` instead of `relative`. If a repo or temp extraction directory lives under `/build/`, `/bin/`, `/target/`, `/dist/`, `/vendor/`, or `/coverage/`, every file is silently dropped. Also `.ts` XML detection misses UTF-8 BOM-prefixed Qt Linguist files.
   - **Fix:** Pass `relative` (not `path`) to `contains_dir_segment`, and strip leading `\u{feff}` before checking `<TS` / `<?xml` on `.ts` files. Add unit tests for both.

7. **Make CRUD, job enqueue, DB backup, and incremental graph updates atomic**
   - **Locations:**
     - `src-tauri/src/services/mcp_config.rs:109-218,465-527`: wrap `delete_server`, `create_tool`, and `update_tool` + `replace_tool_scopes` in SQLite transactions; enforce the `^[A-Za-z0-9_]+$` tool-name regex on both `create_tool` and `update_tool`.
     - `src-tauri/src/controllers/jobs.rs:341-423`: wrap `job_status` + `file_metadata` inserts in a transaction; return `Err(...)` instead of swallowing `serde_json` failures into `"{}"`; only apply the `repo_name` fallback when `collection == "codebase"`.
     - `src-tauri/src/controllers/data.rs:70-88,133-147,185-215,251-275`: add deterministic `ORDER BY created_at DESC` to `get_files`; guard `clear_user_collection` against active running jobs (or cancel them first); delete SQLite/graph consistently and report partial errors cleanly.
     - `src-tauri/src/db/mod.rs:49-59`: clean up the copied `.db` backup file if copying `-wal`/`-shm` fails (or use SQLite `VACUUM INTO`).
     - `src-tauri/src/services/graph/mod.rs:156-171` & `store.rs:419-431`: run single-file replace + incremental resolve + metrics update inside a single transaction, and recompute repo metrics (at least `fan_in`, `fan_out`, `impact_count`, `pagerank`, `in_cycle`, `hotspot_score`) after `delete_file`.

8. **Stop silently swallowing graph indexing failures during ingestion**
   - **Location:** `src-tauri/src/services/ingestion_service.rs:552-573,706-726`
   - **Bug:** Graph indexing errors are logged while the job reports `FINISHED` with no indication to the user.
   - **Fix:** Surface graph indexing failure in the job completion message/warning (or fail the job when graph write fails on a codebase repo) so broken graphs are never invisible.

9. **Fix remaining graph ID & resolution correctness gaps**
   - **Delimiter safety (`src-tauri/src/services/graph/ids.rs:5-37`):**
     - *Compatibility constraint:* Do not break existing `node_id`s for repos/paths without `:` unless triggering a re-index.
     - *Fix:* Escape `:` (or use length-prefixed hashing) when any component contains `:`, or introduce a `graph_schema_version` flag if choosing a clean universal length-prefixed hash. Add collision unit tests.
   - **Dotted-call bare-tail false positives (`src-tauri/src/services/graph/resolve/name_match.rs:198-205`, `resolve/jsx.rs:16,42`):**
     - Do not fall back to global bare-tail `Method` lookup when a dotted call's receiver (`obj.get()`, `logger.info()`) failed to resolve; restrict JSX fallback when a dotted root segment is unresolved.
   - **Incremental barrel / re-export retry & C# wildcard scope (`src-tauri/src/services/graph/resolve/mod.rs:251-259,291-302,509-557`):**
     - Propagate incremental retry across transitive re-export/barrel importers (bounded depth), populate external wildcards in `external_imports_by_file`, and scope C# wildcard retries to matching namespaces instead of reloading every failed C# ref in the repo.
   - **Import resolver edge cases (`src-tauri/src/services/graph/resolve/imports.rs:314,783-803`):**
     - Match full path segments rather than `/{pkg_seg}/` substring, and check `search.budget` inside the re-export traversal loop.

### 3.2 Graph Viewer & Flow View Correctness

1. **Fix false cycle back-edges in rooted Flow mode**
   - **Location:** `src-tauri/src/graph_viewer/flow_layout.rs:164-167,256-322`
   - **Bug:** First-visit BFS depth flags `ls >= ld` as a cycle back-edge, so cycle-free DAG diamonds (`A -> B -> C` + `A -> C`) and same-layer sibling calls (`X -> Y` both at `-1`) render as dashed coral "cycle back-edges" and inflate `cycle_edge_count`.
   - **Fix:**
     - Separate **true cycle back-edges** from **same-layer / forward-skip edges**: run Tarjan SCC (or DFS cycle-edge identification on the selected subgraph, or longest-path DAG layering after breaking actual feedback edges) to classify edges into `Forward`, `SameLayer`, and `BackEdge`.
     - Only count and style `BackEdge` as dashed coral overhead cycle arcs; render `SameLayer` edges as subtle vertical/side arcs in their normal edge color.
     - Add unit tests for DAG diamonds (`A -> B -> C`, `A -> C`), same-layer caller edges (`X -> Y`, both calling `root`), and genuine 2-node/3-node cycles.

2. **Fix barycenter vertical bias, dead `root` swap, and depth-unfair BFS cap**
   - **Location:** `src-tauri/src/graph_viewer/flow_layout.rs:267-323,488-564`
   - **Fixes:**
     - Normalize neighbor coordinates around each column's vertical midpoint: `r as f32 - (col_len - 1) as f32 * 0.5` so short columns don't drift upward toward row 0.
     - Remove the broken `bucket.swap(idx, mid)` at `:560` (insert/keep root centered only if layer 0 ever holds >1 node, preserving sorted order of the rest).
     - Expand rooted BFS level-by-level (distance 1 in & out, then distance 2 in & out, etc., ordered by score within each ring) instead of alternating 1 pop from `q_in` and 1 from `q_out` regardless of hop depth.

3. **Prevent inspect clicks in Flow mode from mutating the graph and shifting layout**
   - **Location:** `src-tauri/src/graph_viewer/app.rs:1743-1757,4623-4648`
   - **Bug:** Single-clicking a Flow card (and the first click of a double-click) calls `select_node_index(hit)`, triggering `LoadNodeConnections`. Merging newly loaded nodes bumps `geometry_rev`, invalidating `FlowLayoutSig` and shifting the Flow chart under the cursor.
   - **Fix:** Do not trigger `LoadNodeConnections` auto-expansion when `canvas_mode == CanvasMode::Flow` (keep `LoadNodeDetails` for the right inspector). Only run `LoadNodeConnections` when explicitly requested (e.g., `Expand neighbors` or in `Graph` mode).

4. **Render canvas HUD/banners in Flow mode**
   - **Location:** `src-tauri/src/graph_viewer/app.rs:4594,5034-5180`
   - **Bug:** `render_flow_canvas` never calls `render_canvas_hud`, hiding `status_error`, `loading` spinner, `active_path_summary` (+ `Clear` button), and `risk_map_selection` in Flow mode.
   - **Fix:** Call `render_canvas_hud` (with Flow-aware bottom-left legend positioning so nothing overlaps) inside `render_flow_canvas`.

5. **Preserve Graph camera on `Flow -> Graph` switch & reset `flow_root` on repo switch**
   - **Location:** `src-tauri/src/graph_viewer/app.rs:1568-1586,2047-2048`
   - **Fix:** Remove `self.needs_fit = true;` from the `Graph` toggle button (only fit if Graph camera has never been fitted for the current repo). Clear `self.flow_root = None; self.flow_sig = None; self.flow_needs_fit = true;` inside `switch_repo` just like `reset_all`.

6. **Make source code preview truly read-only**
   - **Location:** `src-tauri/src/graph_viewer/app.rs:3586-3593`
   - **Fix:** Display source code as selectable read-only text (immutable `&str` `TextEdit` / `egui::Label::selectable` or read-only `TextEdit::multiline(&mut snippet_slice)` without mutating a cloned buffer every frame).

7. **Guard `ipc.rs` CLI flag parsing against missing arguments**
   - **Location:** `src-tauri/src/graph_viewer/ipc.rs:54-90`
   - **Fix:** Check that the next arg exists and does not start with `--` before consuming it as the value for `--repo`, `--node`, etc.

### 3.3 Frontend (`src/`) Correctness & Race Fixes

1. **Fix `McpManage.tsx` toast immediately wiped on save**
   - **Location:** `src/pages/McpManage.tsx:73-81,101-104`
   - **Fix:** Do not clear `success` inside `resetToList()` when returning from a successful save; also guard the auto-expand effect so it runs once on initial load rather than re-triggering on every state update (same guard in `src/pages/McpConnect.tsx:25-34`).

2. **Fix non-atomic server + tool creation in `McpCreate.tsx`**
   - **Location:** `src/pages/McpCreate.tsx:88-97`, `src-tauri/src/services/mcp_config.rs`
   - **Fix:** Either:
     - *(Preferred, zero IPC surface change)* If `createMcpTool` fails right after `createMcpServer`, roll back by calling `deleteMcpServer(server.id)` (or keep the newly created `serverId` in component state so retry attaches the tool to the already-created server instead of re-creating the server), **or**
     - Add an atomic backend transaction helper if expanding the IPC contract is acceptable (update `agents.md` / `rust_rewrite.md` if adding a command).

3. **Fix job tracking & backend status event/fetch races**
   - **Location:** `src/hooks/use-job-tracking.ts:34-45,80-135`, `src/contexts/BackendStatusContext.tsx:41-54`
   - **Fix:**
     - In `BackendStatusContext.tsx`, register `listen("backend_status", ...)` *before* calling `getBackendStatus()` and track monotonicity/latest timestamp so an earlier IPC response can't overwrite a fresher event.
     - In `use-job-tracking.ts`, merge initial `getActiveJobs()` by preferring terminal/higher-progress live events over stale snapshots, never overwrite an already-`RUNNING`/`FINISHED` job back to `PENDING` in `trackUploadedJobs`, and prevent terminal jobs from being resurrected.

4. **Fix key/path/group collisions**
   - `src/components/uploadfiles/WebsiteProcessingStep.tsx:159-184,222-229`: key tree nodes by `${origin}${pathname}` instead of bare `fullPath` so multi-domain crawls never collide on `/docs` or `/`.
   - `src/hooks/use-local-upload.ts:199-214` & `src/components/ui/dropzone.tsx:76-81`: match files by `file.path` (falling back to `file.name` only when path is absent) instead of `file.name`.
   - `src/hooks/useScopeOptions.ts:22` & `src/types/mcp.ts:91-97`: namespace or tag document vs website groups separately (e.g. `{ kind, name }`) so a shared group name like `"default"` does not collide.

5. **Fix listener leaks & missing UI guards**
   - `src/hooks/use-local-upload.ts:111-132`: track `cancelled = true` on unmount so `onDragDropEvent` immediately unregisters its listener if it resolves after unmount.
   - `src/pages/DataManagement.tsx:98-101`: gate initial load on `backendReady`, keep `loading = true` until *both* `fetchFiles` and `fetchWebsites` finish, and clarify the warning copy when clearing `"general"` (websites are preserved).
   - `src/pages/UploadFiles.tsx:141-151,241-286`: call `cancelWebsiteCrawl()` when stepping back during an active crawl.
   - `src/components/rag/RagResultsPanel.tsx:51`: catch and display `openGraphViewer` errors (also inspect `data.related` when locating graph targets).
   - `src/pages/Settings.tsx:9`: classify GPU device case-insensitively and match `"CUDA"` / `"DirectML"` / `"GPU"` via a shared helper used by both `Settings` and `EmbeddingDeviceBadge`.
   - `src/components/ui/NumberStepper.tsx:56`: replace `parseInt(...) || min` with `Number.isNaN(parsed) ? min : parsed` so `0` works properly.

---

## 4. Phase 2 — High-ROI Performance & Latency Optimizations

### 4.1 Graph Backend, SQLite & MCP Hot Paths

1. **Share one `GraphService` on `McpAppState` and batch MCP degree summaries**
   - **Location:** `src-tauri/src/mcp/handler.rs:30-33,120,205-228`, `src-tauri/src/services/graph/store.rs:1180-1239`
   - **Problem:** `GraphService::new(pool.clone())` is called per MCP tool invocation, creating a fresh `OnceCell<bool>` for `has_metrics_table` every time. Worse, `load_graph_summaries` calls `get_node_degree_summary(&id)` sequentially per result (~6 SQL queries × 10 results = ~60 queries per search).
   - **Fix:**
     - Hold `pub graph: Arc<GraphService>` inside `McpAppState`.
     - Add `GraphStore::get_node_degree_summaries(&self, node_ids: &[String]) -> Result<HashMap<String, NodeDegreeSummary>>` using `json_each(?)` + `GROUP BY` (3–4 batched queries total instead of `6 * N`, or join `graph_node_metrics` for caller/callee degrees where equivalent).

2. **Push `get_repo_hotspots` filtering and sorting into SQL**
   - **Location:** `src-tauri/src/services/graph/store.rs:1920-2009`, `src-tauri/migrations/0006_code_metrics.sql:22-29`
   - **Problem:** Currently loads every matching `graph_nodes` row + metrics into Rust and sorts in memory, leaving all 4 indexes in `0006_code_metrics.sql` unused.
   - **Fix:** Issue a single `JOIN graph_node_metrics m ON m.node_id = n.id` with SQL `WHERE` predicates (`m.cognitive >= ?`, `m.cyclomatic >= ?`, `m.fan_in >= ?`, `m.in_cycle != 0`), SQL `ORDER BY` matching `NodeSortBy`, and `LIMIT ?`, plus one lightweight aggregate query for `(total_scanned, total_in_cycles)`. Verify query plans with `EXPLAIN QUERY PLAN`.

3. **Optimize `ResolutionIndex::load` and `find_edges_in_repo_between`**
   - **Location:** `src-tauri/src/services/graph/resolve/mod.rs:60-123`, `src-tauri/src/services/graph/store.rs:838-845,1139-1158,1584-1636,1803`
   - **Fixes:**
     - Add a lean node projection query for `ResolutionIndex::load` and `load_filtered_graph_with_extensions` that skips `get_repo_metrics_map` and JSON deserialization of unused `decorators`/`type_parameters`.
     - Store `usize` node indices (or `Arc<str>`) inside `ResolutionIndex`'s 6 lookup maps instead of cloning strings across every map.
     - Replace the `node_ids.len() > 2000` full-repo Rust edge scan in `find_edges_in_repo_between` with a `WITH ids(id) AS (SELECT value FROM json_each(?))` CTE (binding JSON once instead of twice) or chunked temp-table join.
     - Batch `upsert_file_tx` (`store.rs:195,206`) with multi-row `INSERT` chunks instead of row-by-row inserts.
     - Stop cloning adjacency `Vec<GraphEdge>` per popped BFS node in `services/graph/traverse.rs:136,272` (index by slice or store edges in a `Vec<GraphEdge>` indexed by `usize`).

4. **Add missing SQLite indexes & connection pragmas**
   - **Location:** new migration `src-tauri/migrations/0007_perf_indexes.sql`, `src-tauri/src/db/mod.rs:97-149`, `src-tauri/src/graph_viewer/data.rs:209-219`
   - **Fixes:**
     - Add indexes: `job_status(status, created_at)`, `file_metadata(repo_name)`, `file_metadata(group_id)`, `file_metadata(collection)`.
     - Configure `busy_timeout = 5000`, `cache_size = -32000` (~32 MB), `temp_store = MEMORY`, and `mmap_size` on both the main pool and `open_readonly_graph`.
     - Avoid opening and closing SQLite twice during `db::init` (`db/mod.rs:97-125`).

5. **Eliminate polling loops and backend N+1 queries**
   - `src-tauri/src/worker/mod.rs:183-186`: add a `tokio::sync::Notify` triggered when jobs are enqueued or finished so the worker wakes immediately instead of sleeping `POLL_INTERVAL` (2 s).
   - `src-tauri/src/lib.rs:629-702`: replace 100 ms startup polling loops with `tokio::sync::watch`.
   - `src-tauri/src/controllers/data.rs:48`: run `repair_empty_repo_names_from_zip` once at startup/migration instead of on every `get_files` call.
   - `src-tauri/src/services/mcp_config.rs:55-67,284-329,405-449`: batch scope queries in `list_servers`, `list_active_tools`, and `find_active_tool_by_name` using `IN (...)` / `JOIN` instead of N+1 queries.

### 4.2 Ingestion, Embedding & Qdrant Throughput

1. **Eliminate triple Tree-sitter parsing per code file (Single-Pass Parse)**
   - **Location:** `src-tauri/src/services/ingestion/code_chunker/mod.rs:284`, `code_chunker/calls.rs:249`, `src-tauri/src/services/ingestion_service.rs:948`
   - **Problem:** Each code file is parsed by Tree-sitter once for chunking, once *per chunk* inside `calls.rs` (creating a fresh `Parser::new()` every time), and a third time for graph extraction.
   - **Fix:**
     - Maintain a `thread_local!` pool of Tree-sitter `Parser`s keyed by `Language`.
     - Parse each file **once** into a `tree_sitter::Tree`.
     - Feed that single `Tree` + source into both `extract_file_from_tree(...)` (graph) and `chunk_code_from_tree(...)` (chunker).
     - Derive per-chunk `calls` directly from the `FileExtraction` references whose line/byte range falls inside each chunk's span, deleting the per-chunk `Parser::new()` re-parse in `calls.rs`.

2. **Share a single `Arc<Tokenizer>` & stop re-reading files**
   - **Location:** `src-tauri/src/services/ingestion_service.rs:253-271,737-748,1103`, `src-tauri/src/services/file_filters.rs:390`
   - **Fix:** Parse `tokenizer.json` once and share `Arc<Tokenizer>` across dense embedder, chunker, and website splitter. Replace `std::fs::read(path)` in `file_filters::data_file_stats` with a buffered byte-stream line/stat counter (or compute stats from the already-loaded content buffer). Wrap `File::create` in `BufWriter` inside `unzip_to` (`ingestion_service.rs:1604-1605`).

3. **Move blocking CPU work off Tokio async worker threads**
   - **Locations:** `ingestion_service.rs:930-959` (chunk + graph extract), `data_file_stats`, `qdrant_service.rs:195` (`bm25.embed_sparse`), `rag/mod.rs:274,349` (`encode_query`, `rerank`), `controllers/jobs.rs:334` & `db/mod.rs:49-89` (`fs::copy`).
   - **Fix:** Run CPU-heavy parsing, tokenization, BM25, reranking, and file copies via `tokio::task::spawn_blocking` (or Rayon pool bridged with oneshot) so async IPC/Qdrant/MCP tasks stay responsive during large repo ingests.

4. **Cross-file GPU batching & binary GPU worker IPC**
   - **Location:** `src-tauri/src/services/ingestion_service.rs:41,1144-1188`, `src-tauri/src/services/embedders/gpu_worker.rs:36,115-143,220,278-299`
   - **Problem:** Small per-file batches serialize on one `Mutex<Option<GpuWorker>>` and spend significant CPU encoding/decoding `16×384` `f32` vectors as JSON text.
   - **Fix:**
     - Replace JSON vector payloads with length-prefixed binary framing (header + UTF-8 strings in, length + raw little-endian `f32` bytes out).
     - Add a bounded channel/micro-batcher across `ZIP_FILE_CONCURRENCY` workers so chunks from multiple files coalesce into full GPU batches before calling the worker.
     - Keep `cuda_memory.rs:93-111` primary CUDA context retained across batches instead of calling `cuDevicePrimaryCtxRetain`/`Push`/`Pop`/`Release` on every batch.

5. **Qdrant, BM25, Reranker & RAG tuning**
   - `qdrant_service.rs:188-237`: cache `ensure_collection` after startup (`AtomicBool` / `HashSet`), avoid per-point `HashMap` and dense-vector/metadata clones, and pass `.wait(true)` once at end-of-file/repo rather than on every intermediate batch.
   - `reranker.rs:133-139`: switch from sequential `tokenizer.encode` loop to `tokenizer.encode_batch`.
   - `bm25.rs:106-109,187-199`: avoid allocating an extra full-document lowercased `String`, `Vec<String>`, and key clones on existing `HashMap` entries.
   - `qdrant.rs:400-426,445-460,750-775`: seek from EOF in `tail_log` instead of reading the whole file; create payload indexes concurrently; pass a `CancellationToken` to the `/proc/{pid}` monitor loop.
   - `rag/mod.rs:147-212,270-285` & `rag/symbols.rs:212,253-269,531-542,682-741`: run batch RAG queries concurrently, return `Arc<[f32]>` from `dense_cache`, share `dense_cache` across `find_definitions` exact+fallback lookups, and avoid allocating `String`s inside `chunk_location` sort comparators.

### 4.3 Graph Viewer (`graph_viewer/`) & Frontend (`src/`) Responsiveness

1. **Cache per-frame UI derived state in `graph_viewer/app.rs`**
   - `render_left_filters` (`:2157-2283,2336-2352`): cache the sorted top-100 hottest-node entries (including formatted badge/tooltip strings) and `file_extensions` keyed on `(geometry_rev, hot_list_sort, color_mode, focus_preset, vis_hash)` instead of sorting all nodes and allocating 100+ `String`s every frame.
   - `render_right_inspector` (`:2964,2980,3586`): borrow `GraphNode` and `NodeDetails` instead of cloning them twice per frame.
   - `render_risk_map` (`:5279-5294`): cache the plotted points array keyed on `(geometry_rev, vis_hash, risk_metric_axes)`.
   - `compute_visibility()` (`:1890,1894`): invoke once per filter change, extract a single `vis_hash` helper (`:3961-3973,4491-4503`), and debounce top-bar search input (`:1989-1994`, e.g. 150 ms) before querying SQLite.
   - `data.rs:642,660-670`: pre-lowercase searchable fields on load and avoid per-node `Vec<char>`/`Vec<bool>` heap allocations in `fuzzy_score_token`.

2. **Eliminate per-node heap allocations in physics & canvas painting**
   - `layout.rs:381`: replace `Vec::with_capacity(32)` inside `QuadTree::repulsion_force` with a fixed stack buffer `[usize; 64]` (falling back to spill `Vec` only if depth exceeds 64).
   - `layout.rs:201-212,248-254`: store reusable `deg`, `forces`, and quadtree node pools on `ForceLayout` across ticks; compute `speed = vel.length()` once per node.
   - `app.rs:4031-4035,4205-4209,4296-4300`: precompute `draw_priority: Vec<u8>` before sorting nodes instead of hashing `String` IDs inside `O(N log N)` comparators.
   - `flow_layout.rs`: replace `HashMap`/`HashSet` with dense `Vec`s indexed by `node_idx`, drop unused `(ei, kind)` from adjacency lists, only re-sync `pos_in_layer` for layer `i`, replace `O(V²)` cycle-break linear scans with a degree bucket/priority structure, and avoid per-node neighbor sorting.
   - `app.rs:4779-4848` (`paint_flow_graph`): precompute world-space bezier curves and arrowheads inside `FlowLayout` (or reuse scratch `Vec<Pos2>`), stagger overlapping back-edge `arc_h` lanes so stacked cycles don't collide, use uniform arc-length dashing instead of `pts.chunks(2)`, and precompute `focus_neighbors` on hover/selection change rather than allocating a `HashSet` every frame.
   - `data.rs:149-193`: replace `backlog.remove(0)` with `VecDeque::pop_front()`, and coalesce pending `LoadNodeDetails` requests so fast clicking skips stale Qdrant scrolls.

3. **Frontend rendering & listener optimizations**
   - `WebsiteProcessingStep.tsx:24-46,146-211`: parse each URL once, collect leaves in a single O(N) DFS (removing O(N²) `findNode`), drop redundant `useEffect` mirrors, and use functional state updates in `toggleUrlSet` so `React.memo` on `PathTreeList` actually hits.
   - `CustomSelect.tsx:35-43` & `Dropdown.tsx:19-34`: attach document `mousedown` listeners only while `open === true`.
   - `useScopeOptions.ts:15-26`: run `getMetadataValues` and `getWebsites` in parallel via `Promise.all`.
   - `ThemeContext.tsx:16-23`, `JobStatusRow.tsx:20-32`, `use-local-upload.ts:247`, `RagResultsPanel.tsx:34-40`: remove redundant `useEffect` state mirrors, memoize `topGraphTarget`, and keep `inputRef` stable.

---

## 5. Phase 3 — Embedding ↔ Code Graph Synergy

Right now the bridge between Qdrant embeddings and the SQLite Code Graph is one-way and thin (`node_id` stamped onto chunks so `graph_viewer` can scroll source text). This phase turns them into a unified semantic + structural system.

### 5.1 Foundation: Deterministic Chunk IDs & Exact Line Spans
- **Remove random UUID v4 suffix from `generate_chunk_id`** (`src-tauri/src/services/ingestion/code_chunker/helpers.rs:247-256`, plus `oversized.rs:64`, `helpers.rs:486`, `code_chunker/mod.rs:318`, `ingestion_service.rs:1338`).
  - Use deterministic `<repo>:<rel_path>:<symbol_or_kind>:<chunk_index>` (or SHA-256 prefix of normalized span + content) fed into `Uuid::new_v5` so re-ingesting an unchanged file produces identical Qdrant point IDs instead of churning points.
  - Ensure single-file re-uploads delete stale chunks for `(repo_name, file_name)` (when chunk count shrinks) before upserting.
- **Record exact per-chunk `start_line` / `end_line` spans** instead of inheriting the parent symbol's full line span for every split chunk. This lets both MCP search output and the Graph Viewer inspector jump directly to the matching slice of oversized functions.

### 5.2 Graph → Embedding & RAG Enrichment
1. **Populate missing structural metadata on `graph_nodes` and unify with chunker payloads**
   - Populate `docstring`, `visibility`, `is_abstract`, and `type_parameters` in `services/graph/extract/mod.rs:246-255` (currently hardcoded empty).
   - Unify chunker-only metadata (`parameters`, `properties`, `props`, `hooks_used`, `component_type`, `bases`, `dependencies`, SQL `statement_type`/`object_name`/`schema_name`/`database_name`) with `FileExtraction` so both SQLite and Qdrant stay consistent from the single-pass parse (Phase 2.2).
2. **Enrich `embedding_header()` with graph context (after `match_chunk_node`)**
   - Move `embedding_header()` construction to run *after* graph extraction/matching (`ingestion_service.rs:960-986`).
   - Include: `repo_name`, full repo-relative `file_path` (currently only basename!), `qualified_name`, `visibility`/`is_exported`, compact `docstring` summary, `Extends`/`Implements` bases, and top direct callers/callees (bounded budget).
   - Clamp `header + code` against `MAX_TOKENIZE_CHARS = 6000` (`dense.rs:23`) using a reserved header budget so dense tokenization never silently tail-clips important body code.
3. **Graph-aware RAG reranking & SQL-backed symbol lookup**
   - In `rag/mod.rs:367-379`, join `graph_node_metrics` (`fan_in`, `pagerank`, `hotspot_score`, `in_cycle`) onto top reranked candidates: apply a small bounded architectural-hub tie-breaker boost and expose risk/cycle flags in MCP search output.
   - In `rag/symbols.rs:231`, route `definition` / `references` / `callees` / `members` lookups through the resolved SQLite graph first (falling back to Qdrant only when a repo has no graph), eliminating the unordered `LOOKUP_SCAN_LIMIT = 1000` Qdrant payload scan.

### 5.3 Embedding → Graph Intelligence & Viewer Upgrades
1. **Semantic Similarity (`SimilarTo`) & Near-Duplicate / Dead-Code Signals**
   - During repo index finalization (while dense 384-dim vectors are already in memory, before dropping them), compute per-symbol pooled embeddings (mean of a node's chunks, L2-normalized) and find top-`k` cosine neighbors (`k = 5`, threshold e.g. `>= 0.82`) within the repo (or via Qdrant batch search).
   - Store high-confidence semantic links in SQLite (either a new `graph_semantic_edges` table or `EdgeKind::SimilarTo` with `EdgeProvenance::Embedding` + cosine score in metadata) so structural graph traversal stays pure while the viewer and MCP can opt in.
   - Flag **near-duplicate pairs** (high cosine similarity + zero structural path within 2 hops) and **dead-code candidates** (`fan_in == 0`, not exported/entry point, with optional semantic overlap note) in the viewer inspector and `code_graph_hotspots`.
2. **Semantic Clustering & 2D Semantic Map Layout**
   - Run lightweight k-means (or cosine community detection) over repo symbol embeddings + fast 2D projection (randomized PCA or spectral 2D embedding) once per repo ingest; label each cluster using top TF-IDF/BM25 terms from its members.
   - Persist `(cluster_id, cluster_label, sem_x, sem_y)` in a `graph_node_semantics` SQLite table.
   - Expose in `graph_viewer`:
     - A **`Semantic Cluster`** `ColorMode` option.
     - Better force-layout initial seeding (use `(sem_x, sem_y)` instead of arbitrary hash angles in `layout.rs:135`) so force convergence is faster and spatially meaningful.
     - Optional cluster hulls/labels or a 3rd canvas mode / toggle when exploring large unfamiliar repos.
3. **Hybrid Semantic Search inside `graph_viewer`**
   - Expose a lightweight query bridge (or local embedder IPC) so the viewer search bar supports both instant fuzzy symbol match *and* natural-language semantic queries (e.g. *"where do we handle GPU fallback?"*), highlighting matching subgraphs or seeding Flow mode directly from the top semantic hit.
4. **Docs & Websites ↔ Code Linking (`Documents` Edges)**
   - When indexing docs/websites or code repos, optionally run top-`k` cross-collection cosine + BM25 matching between `general` doc/website chunks and `codebase` symbol/file embeddings (high threshold + symbol-name bonus) to record `Documents` links viewable in the Graph Viewer inspector and Flow context.

---

## 6. Phase 4 — Verified Dead Code Removal, Dependency Trimming & Architecture Refactoring

### 6.1 Verified Dead Code Cleanup

Only remove items verified to have **zero** production or integration-test callers.

**Safe to remove (verified 0 callers in `src-tauri/src/` and `src-tauri/tests/`):**
- `graph_viewer/app.rs`:
  - Overwritten `radii` computation at `:1245-1248,1287-1288`
  - Unused `FlowLayoutSig.focus_preset` field at `:4518`
  - No-op `color.gamma_multiply(1.0)` at `:4829` and `let _ = StrokeKind::Outside;` at `:6021`
- `graph_viewer/flow_layout.rs`:
  - Unused `FlowEdge.edge_idx` field at `:23` and unused `(ei, kind)` tuples in `out_adj`/`in_adj`
- `services/graph/`:
  - Unused methods on `GraphService`: `recompute_repo_metrics`, `get_repo_kind_counts`, `load_filtered_graph`, `load_filtered_graph_sorted`, `get_call_graph`, `find_usages`
  - Unused methods on `GraphStore`: `pool`, `upsert_file`, `insert_imports`, `get_nodes_by_file`, `get_nodes_by_kind`, `get_nodes_by_lower_name`, `get_cross_file_incoming_edges_with_target`, `get_imports_by_file`, `get_repo_kind_counts`, `load_filtered_graph`, `load_filtered_graph_sorted`
  - Unused `resolve_repo`; narrow `compute_hotspot_score` from `pub` to `pub(crate)`
  - Unreachable `Language::Sql` arm in `extract/mod.rs:82` (after early return at `:55`)
  - Unit-test-only methods (`replace_repo_extraction`, `replace_file_extraction`, `load_file_graph`, `load_symbol_graph`, `search_nodes`, `format_rag_response`): move behind `#[cfg(test)]`
- `services/ingestion/` & `embedders/` & `qdrant_service.rs`:
  - Redundant `enforce_max_chunk_chars` (`ingestion_service.rs:1560-1585`, duplicated by `oversized.rs`)
  - `split_document_chunks` (`ingestion_service.rs:1279-1285`): gate with `#[cfg(test)]`
  - Unused `ReactFields.is_exported` (`types.rs:153`) and `is_file_remainder` (`types.rs:224-226`)
  - Stale `metadata.code` comment (`qdrant_service.rs:154-155`), unused `Include` flag variations (`:24-28`), always-`Ok(true)` return from `ensure_collection` (`:117-135`)
  - Unused `dim` (`dense.rs:117-119`, `traits.rs:44`), unreachable `seq_len == 0` (`reranker.rs:146-149`), unreachable apostrophe stopwords (`bm25.rs:32-50`), unused `on_device_change` callback (`embedder_state.rs:78`)
- Backend glue:
  - Unused `McpState.cancel` (`mcp/mod.rs:32`, `lib.rs:501`) — or wire it into Phase 1.1 graceful shutdown
  - Ignored `_msg` (`worker/progress.rs:172`), redundant `Semaphore` (`worker/mod.rs:73,105,116`), stale `BEGIN IMMEDIATE` comment (`worker/mod.rs:455`)
  - Duplicate entries in `CODE_ONLY_IGNORE_FILENAMES` + redundant `is_minified` (`file_filters.rs:277-292,326`)
- Frontend (`src/`):
  - Never-emitted `queue_position` / `total_in_queue` (`embed.ts:8-9`, `JobStatusRow.tsx:65-72`)
  - Never-rendered `lastSubmittedCount` timer (`UploadStep.tsx`, `UploadFiles.tsx`)
  - Unused `LocalUploadFile.preview` & `maxFileSize` stubs (`use-local-upload.ts`, `dropzone.tsx`)
  - Duplicate `formatBytes` (`dropzone.tsx:11-17`)
  - Unused `NamePicker.defaultOption`, `CustomSelectOption.style`, unreachable `AppSidebar.tsx:92-98`, dead `onNext={() => {}}` (`ToolWizard.tsx:84`)

**Explicitly KEEP (verified in integration tests or documented contract):**
- `QdrantService::count_items` — used by `src-tauri/tests/qdrant_e2e.rs:222,351`.
- `GraphService::get_repo_stats` — used by `src-tauri/tests/qdrant_e2e.rs:348,451`.
- `CodeChunk::chunk_embedding_text` — used by `src-tauri/tests/code_chunker.rs`.
- `controllers/jobs.rs::get_job_status` — part of the documented 27-command contract in `documentation/rust_rewrite.md` (only remove if explicitly updating the contract).
- `controllers/debug.rs` — intentional `#[cfg(debug_assertions)]` test support used by `src-tauri/tests/common/mod.rs`.
- `NodeKind` / `EdgeKind` / `EdgeProvenance` unused variants (`Protocol`, `Property`, `Field`, `Variable`, `Constant`, `EnumMember`, `Parameter`, `Import`, `Export`, `Route`, `Exports`, `TypeOf`, `Returns`, `Scip`): keep if planned for future language extractors, or remove in a dedicated schema cleanup after deciding which extractors will emit them.

### 6.2 Dependency & Index Hygiene
- **`src-tauri/Cargo.toml:37-44`:** Move `rmcp` features `"client"` and `"transport-streamable-http-client-reqwest"` to `[dev-dependencies]` (used only by `src-tauri/tests/mcp_endpoint.rs:15-16`), and drop `"transport-child-process"` completely (unused everywhere). This trims release binary size and compile time.
- **SQLite indexes (`0004_code_graph.sql`, `0006_code_metrics.sql`):** After Phase 2.1 pushes `get_repo_hotspots` into SQL, re-check `EXPLAIN QUERY PLAN` for every index; drop only genuinely unused indexes (`idx_graph_edges_provenance`, `idx_graph_files_repo_language`, or any still-unused metrics index).

### 6.3 Architecture Refactoring
1. **Split `src-tauri/src/graph_viewer/app.rs` (6,308 lines)** into cohesive submodules:
   - `state.rs` — viewer state, filters, `CanvasMode`, view history, shared `NodeCategory`/`EdgeCategory` (deduplicated with `data.rs`)
   - `theme.rs` — color palettes, badges, typography constants
   - `panels/top_bar.rs`, `panels/left_filters.rs`, `panels/inspector.rs`, `panels/risk_map.rs`
   - `canvas_graph.rs` — force-graph painting, hit-testing, hover/selection, HUD
   - `canvas_flow.rs` — Flow DAG painting, hit-testing, edge routing, Flow HUD
   - `app.rs` — thin `eframe::App` shell wiring update loop and panel layout
2. **Backend & Frontend Shared Helpers**
   - Extract shared Tauri state accessors (`pool(&app)`, `qdrant_svc(&app)`, `strip_job_prefix`) into a small `controllers/common.rs`.
   - Consolidate frontend helpers: `errorMessage`, `formatBytes`, `classifyDevice` (`EmbeddingDeviceBadge` + `Settings`), and `backendReady`-gated scope fetching (`useScopeOptions`, `Dashboard`, `DataManagement`, `UploadFiles`).
   - Add consistent error handling + per-repo Graph Viewer launch button across `AppSidebar`, `RagResultsPanel`, and `DataManagement`.

---

## 7. Appendix A — Reconciliation with `documentation/code_review_graph_chunking_embedding.md`

| Previously Reported Item | Current Status (as of `5837b4d`) | Tracked In |
| --- | --- | --- |
| Duplicate `code`/`content` payload | **Fixed** (stale comment in `qdrant_service.rs:154-155`) | Phase 4.1 |
| Dense/reranker 4th attention-mask clone | **Fixed** | — |
| `cuda_memory` hardcoded 12/384 & symbol reload | **Fixed** (per-batch ctx retain/release remains) | Phase 2.2 |
| `last_show_documents` race | **Fixed** | — |
| `gpu_worker` leak / hang | **Fixed** (minor `wait()` timeout caveat on `Drop`/`SIGKILL`) | Phase 2.2 |
| `list_repos`, `match_chunk_node`, `get_children`, `find_path`, `load_direct_connections`, `add_ref`, full-repo tx atomicity | **Fixed** | — |
| Random UUID point IDs | **Mostly fixed** (`Uuid::new_v5` added, but `c.id` still embeds random v4 suffix) | Phase 3.1 |
| Payload metadata overwrite | **Partially fixed** (`website.rs:2244` still unfiltered for reserved keys) | Phase 1.1 |
| Unordered Qdrant scroll | **Partially fixed** (silent fallback on error; `symbols.rs:231` still unordered) | Phase 3.2 |
| Repeated file reads | **Partially fixed** (`file_filters::data_file_stats` still calls `std::fs::read`) | Phase 2.2 |
| `find_edges_in_repo_between` Rust scan (>2000 IDs) | **Still open** | Phase 2.1 |
| Single-file incremental graph tx atomicity | **Still open** | Phase 1.1 |
| Bare-tail dotted fallback & incremental barrel retry | **Still open** | Phase 1.1 |
| `ids.rs` raw `:` delimiter collision | **Still open** | Phase 1.1 |
| `execute_traverse` omitting root on callers/callees | **Still open** | Phase 1.1 / follow-up |
| Per-language extractor nuances (C++ out-of-line/bases, Java/C# nested `qname`/generics, Python/Rust builtin-tail filters, TS/JS export aliases & class expressions, SQL CTE/`MERGE`/`ALTER`) | **Partially open** — worth scheduling as a dedicated extractor accuracy sprint alongside or right after Phase 2.2's single-pass Tree-sitter unification | Follow-up sprint |

---

## 8. Appendix B — Verification & Test Matrix

Run after each phase (no phase is considered complete until its checks pass):

### Automated Tests
```bash
# Rust unit tests (fast)
cd src-tauri && cargo test --lib

# Graph viewer & Flow tests
cd src-tauri && cargo test --lib graph_viewer

# Integration tests (non-GPU/skip-safe)
cd src-tauri && cargo test --tests

# Release build check (verifies dev-only rmcp features & debug.rs stripping)
cd src-tauri && cargo check --release

# Frontend typecheck, unit tests & production bundle
npm test
npm run build
```

### Targeted Verification Per Phase
- **Phase 1:**
  - New unit tests: cross-repo `delete_document` isolation; `set_job_status` terminal guard; `is_junk` under `/build/...` and BOM `.ts`; `flow_layout` DAG diamond, same-layer sibling edges, and true cycle back-edges; Flow click vs double-click not altering layout; `WebsiteProcessingStep` multi-domain keys; `McpManage` toast persistence.
  - Manual smoke: start app, switch Graph ↔ Flow ↔ repo, verify HUD/errors/path banner in Flow mode, cancel mid-ingest job, quit app cleanly and confirm no orphan Qdrant/worker process.
- **Phase 2:**
  - `EXPLAIN QUERY PLAN` check on `get_repo_hotspots`, `get_node_degree_summaries`, and `find_edges_in_repo_between`.
  - Benchmark before/after on a medium-to-large repo zip (e.g. `llama.cpp` or `mcp-nano` itself): total ingest wall time, MCP search latency, and Graph Viewer frame time (`HOTTEST NODES` top-100 + Flow panning).
- **Phase 3:**
  - Re-ingest an unchanged repo and confirm zero point-ID churn in Qdrant.
  - Spot-check RAG retrieval quality (recall@5 / MRR) on symbol, architecture, and conceptual queries before and after graph-enriched `embedding_header` + SQL-backed symbol lookup.
  - Inspect `SimilarTo` / semantic cluster overlay in `graph_viewer` on a real repo and run the two live-DB `#[ignore]` viewer tests if a local DB is present (`cargo test --lib graph_viewer -- --ignored`).
- **Phase 4:**
  - Confirm `cargo clippy --all-targets` reports no new warnings, `cargo check --release` succeeds with trimmed `rmcp` features, and `graph_viewer` tests + manual UI walk-through pass after splitting `app.rs`.
