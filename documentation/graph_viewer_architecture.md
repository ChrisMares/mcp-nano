# Native Code Graph Viewer — Architecture & How It Works

This document describes the architecture, data flow, layout engine, GPU rendering pipeline, and UI subsystems of **mcp-nano's native Code Graph Viewer** (`mcp-nano --graph-viewer`).

For the underlying SQLite schema, Tree-sitter extraction, and MCP traversal tools, see [`code_graph_architecture.md`](./code_graph_architecture.md).

---

## 1. High-Level Overview

Instead of rendering tens of thousands of nodes and edges inside the Tauri WebView (DOM/Canvas/WebGL overhead and WebKitGTK memory/compositor constraints), mcp-nano launches a **dedicated native desktop window** from the same `mcp-nano` binary using **`eframe` / `egui`** and a custom **`wgpu` instanced GPU renderer**.

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│                     Main Tauri App (React + WebView)                         │
│   apicalls.ts: invoke("open_graph_viewer", { repo, nodeId })                 │
└────────────────────────────────────┬─────────────────────────────────────────┘
                                     │
                                     ▼
┌──────────────────────────────────────────────────────────────────────────────┐
│              controllers/graph.rs (`open_graph_viewer`)                      │
│  - Single-instance manager (`GraphViewerState`)                              │
│  - If already running: sends JSON `ViewerCommand::Focus` over child stdin    │
│  - Otherwise spawns `mcp-nano --graph-viewer --db ... --qdrant-grpc ...`     │
└────────────────────────────────────┬─────────────────────────────────────────┘
                                     │ child process (separate native window)
                                     ▼
┌──────────────────────────────────────────────────────────────────────────────┐
│         Native Graph Viewer Process (`src-tauri/src/graph_viewer/`)          │
│                                                                              │
│  ┌────────────────────────────────────┐   ┌────────────────────────────────┐ │
│  │  UI Thread (`eframe` / `egui`)     │   │  Background `DataBridge`       │ │
│  │  - `GraphViewerApp` (`app.rs`)     │◄─►│  (`data.rs` + Tokio runtime)   │ │
│  │  - Visibility & HotList caches     │   │  - Request coalescing &        │ │
│  │  - Layout stepping & SpatialGrid   │   │    stale-generation dropping   │ │
│  │  - `wgpu` instanced base graph     │   │  - Builds `PreparedGraph`      │ │
│  │    + `egui` spotlight/label layer  │   │    off the UI thread           │ │
│  └─────────────────┬──────────────────┘   └──────────┬───────────┬─────────┘ │
│                    │                                 │           │           │
│                    ▼                                 ▼           ▼           │
│           GPU (`wgpu` Metal/DX12/Vulkan)     SQLite (read-only)  Qdrant gRPC │
│           Instanced edge quads + node SDF    `app.db`            `codebase`  │
│                                              (graph tables)      (code text) │
└──────────────────────────────────────────────────────────────────────────────┘
```

### Core Design Principles
- **Zero-blocking UI thread**: All SQLite queries, edge deduplication, adjacency construction, and initial force-layout seeding happen off the UI thread in `DataBridge` (`PreparedGraph`). The UI thread only swaps pre-built vectors on arrival.
- **Zero GPU rebuilds on hover, zoom, pan, or click**: The `wgpu` vertex/instance buffers encode the entire visible base graph once per geometry/filter change. Zoom and pan only update a uniform buffer (`center`, `zoom`, `viewport`). Hover and node clicks paint a dark translucent spotlight veil and only the focused neighborhood on top — leaving the GPU buffers untouched.
- **Read-only SQLite + optional Qdrant**: The viewer opens `app.db` in `read_only(true)` mode so it can never block or contend with ingestion writes. Source code previews are fetched lazily on node selection via Qdrant gRPC (when running).

---

## 2. Module Map

| Path | Responsibility |
|---|---|
| `src-tauri/src/main.rs` | Early entry check: dispatches `--graph-viewer` before WebKitGTK/Tauri initialization. |
| `src-tauri/src/controllers/graph.rs` | Tauri command `open_graph_viewer`; spawns and tracks the single viewer child process, rotates `graph-viewer.log`, and forwards `Focus` commands via stdin. |
| `src-tauri/src/graph_viewer/mod.rs` | Subprocess bootstrap (`run_if_requested`), Tokio runtime + SQLite/Qdrant init, `eframe` window setup (`wgpu` renderer with CPU fallback), and integration tests. |
| `src-tauri/src/graph_viewer/ipc.rs` | CLI flag parsing (`--db`, `--repo`, `--node`, `--qdrant-grpc`, `--log-dir`), `ViewerCommand` JSON-line protocol over stdin, and background stdin reader thread. |
| `src-tauri/src/graph_viewer/data.rs` | `DataBridge` worker thread, request coalescing/gating, `PreparedGraph` off-thread builder, fuzzy search loader, and Qdrant code snippet retrieval. |
| `src-tauri/src/graph_viewer/app.rs` | Main `eframe::App` (`GraphViewerApp`): UI layout (top bar, left filter/hottest sidebar, central canvas, right inspector, Risk Map), event handling, visibility/overlay rendering, and telemetry/benchmark hooks. |
| `src-tauri/src/graph_viewer/app/state.rs` | Pure state types: `FilterState`, `ColorMode`, `FocusPreset`, `HotListSort`, `MetricThresholds`, `CanvasMode`, `GpuBuildSig`, `VisibilityCache`, `HotListCache`. |
| `src-tauri/src/graph_viewer/app/theme.rs` | Dark slate palette, node/edge color mapping, risk/complexity ramps, and `egui::Visuals` styling. |
| `src-tauri/src/graph_viewer/layout.rs` | `Camera` (world/screen projection + cursor-pinned zoom), Barnes-Hut `QuadTree`, overdamped force-directed `LayoutState`, instant `Expand` centroid scaling, local settling for merged nodes, and `SpatialGrid` for O(1) hit-testing. |
| `src-tauri/src/graph_viewer/flow_layout.rs` | Layered left-to-right Sugiyama-style DAG layout (`FlowLayout`) for **Flow** canvas mode, with back-edge cycle detection and rooted caller/callee layering. |
| `src-tauri/src/graph_viewer/renderer.rs` | Custom `wgpu` rendering pipeline (`GraphGpuPayload`, `GraphRenderer`, WGSL shaders for instanced anti-aliased edge quads and signed-distance circle nodes) plugged into `egui` via `egui_wgpu::CallbackTrait`. |
| `src-tauri/src/services/graph/store.rs` | Viewer-optimized SQLite queries (`load_viewer_graph`, `get_node_details_fast`, `get_repo_kind_counts_filtered`, `CROSS JOIN`-tuned adjacency queries). |

---

## 3. Process Lifecycle & IPC

1. **Launch**: When the user opens the Graph View from the Tauri UI (`open_graph_viewer`), `controllers/graph.rs` checks `GraphViewerState`.
   - If a viewer subprocess is already alive, it writes a single JSON line (`{"cmd":"focus","repo":"...","node_id":"..."}`) to the child's stdin and returns immediately.
   - Otherwise, it spawns `std::env::current_exe()` with `--graph-viewer --db <app.db> [--qdrant-grpc <port>] [--repo <name>] [--node <id>] [--log-dir <dir>]` and strips `WEBKIT_DISABLE_DMABUF_RENDERER` so the native `wgpu` window gets full GPU acceleration.
2. **Entry**: `main.rs` calls `graph_viewer::run_if_requested()` at startup. If `--graph-viewer` is present, Tauri never initializes; the process runs the `eframe` native event loop directly and exits when the window closes.
3. **Stdin Command Channel**: `ipc::spawn_stdin_reader` reads newline-delimited JSON `ViewerCommand` messages on a dedicated thread and forwards them via an `mpsc::Receiver` polled each frame, calling `ctx.request_repaint()` to wake the UI immediately.
   - Production commands: `Focus { repo, node_id }`, `Close`.
   - Automation / benchmark commands: `SetNodeLimit`, `ShowAll`, `SelectNode`, `Screenshot`, `Status`, `HoverBench`, `ZoomBench`, `ClickAllFiles`.

---

## 4. Threading & Async Data Pipeline (`DataBridge`)

The UI thread never touches SQLite or Qdrant directly. All I/O goes through `DataBridge`:

```text
UI Thread (GraphViewerApp)
   │  bridge.request(DataRequest::...)
   ▼
DataBridge coordinator thread (`graph-viewer-data`)
   │  1. Drains queued requests and coalesces duplicates per category
   │     (LoadFiltered, LoadRepoCounts, LoadNodeDetails, LoadNodeConnections)
   │  2. Increments per-category AtomicU64 generation counter
   │  3. Spawns async task onto multi-threaded Tokio runtime
   ▼
Tokio Worker Task
   │  - Drops stale work if generation moved on
   │  - Runs SQLite queries in parallel via `tokio::try_join!`
   │  - Builds `PreparedGraph` (adjacency, degrees, degrees ranking, initial layout)
   │  - Sends `DataResponse` back via `mpsc::Sender` and invokes `repaint_callback`
   ▼
UI Thread polls `bridge.try_recv()` at the start of every frame
```

### Startup Parallelism
When launched with `--repo <repo>` (the normal case), `GraphViewerApp::new` immediately dispatches three requests in parallel rather than waiting sequentially for `LoadRepos`:
1. `LoadRepos` — populates the repository selector dropdown.
2. `LoadRepoCounts` — computes exact deduplicated per-category node/edge counts and file-extension tallies (runs node counts, edge counts, and file paths concurrently).
3. `LoadFiltered` — loads the default view (top 200 Files + Imports) immediately so the canvas paints as soon as possible.

### `PreparedGraph` Off-Thread Construction
When `LoadFiltered` or `LoadNeighborhood` completes on a Tokio worker, it constructs a `PreparedGraph` containing:
- `nodes` (sorted deterministically by `id`) and `node_index: HashMap<String, usize>`
- Indexed `edges: Vec<(usize, usize, EdgeKind)>` and `edge_pairs: Vec<(usize, usize)>`
- Pre-sized `degrees`, deduplicated `neighbors`, and `incident_edges` (allocated via a two-pass degree count to avoid repeated `Vec` reallocations)
- `cycle_nodes` and `nodes_by_degree`
- Seeded (and optionally warmed-up) `LayoutState`
- `truncated: bool` flag indicating whether the view was capped by `max_nodes`

On the UI thread, `load_prepared_graph` simply moves those vectors into `GraphViewerApp` in O(1) time.

### Background `RepoSnapshot` Cache (`SnapshotManager`)
Right after the initial 200-file `GraphLoaded` arrives (so it never competes with startup SQLite I/O), `GraphViewerApp` dispatches `DataRequest::WarmRepoSnapshot { repo }`:
- `DataBridge` loads a single slim full-repo `Arc<RepoSnapshot>` in the background (capped at `REPO_SNAPSHOT_MAX_NODES = 250,000` so giant monorepos gracefully fall back to SQLite). For `llama.cpp-master` (35,488 nodes, 124,323 deduped edges), the snapshot uses ~15–25 MB of RAM and warms silently in ~2.1s (debug) with zero UI impact.
- Once warm, **every** subsequent `LoadFiltered` (checkbox toggles, `Max Nodes`, `Focus` presets, `File Types`, fuzzy search), `LoadRepoCounts`, and `LoadNodeConnections` slices directly from the in-memory `RepoSnapshot` using O(1) bitmasks and dense `u32` edge indices — zero SQLite round-trips.
- If the user clicks a checkbox *while* warmup is still in-flight, `LoadFiltered` awaits the shared `tokio::sync::watch` slot instead of starting a duplicate full-repo SQLite scan.
- Clicking **Reset All** sends `DataRequest::InvalidateSnapshot` so the next load refreshes from SQLite; switching repos replaces the single cached snapshot.

### Client-Side Instant Filter Toggles (`loaded_node_mask` / `loaded_edge_mask`)
When the current graph is **non-truncated** (`!view_is_truncated`, e.g. `Show All` or all 2,256 files loaded) and the user unchecks or re-checks any already-loaded node/edge category without reducing `Max Nodes`, `GraphViewerApp` skips `DataBridge` completely and flips `VisibilityCache` in-place (**~9–12 ms** in debug, keeping all node coordinates stationary with zero re-layout).

---

## 5. SQLite Query Architecture (`store.rs`)

The viewer queries `app.db` read-only (`SqliteConnectOptions::read_only(true)`), using several query-level optimizations tuned for repositories with 35k+ nodes and 190k+ edges (e.g., `llama.cpp-master`):

1. **`load_viewer_graph` & `load_repo_snapshot_raw` (Parallel 4-Way Slim Fetch)**:
   Runs four queries concurrently via `tokio::try_join!`:
   - `graph_nodes` filtered by `repo_name` (and active `NodeKind`s in `load_viewer_graph`) selecting only the **8 canvas columns** (`id, kind, name, qualified_name, file_path, language, start_line, end_line`), skipping 15 heavy inspector-only columns (`docstring`, `signature`, JSON `decorators`, JSON `type_parameters`, `return_type`, etc.).
   - `graph_node_metrics` (filtered via `CROSS JOIN` against active node kinds when Functions/Methods are unchecked, otherwise full repo scan), attached directly onto `all_nodes` by `&str` lookup without allocating an intermediate `HashMap<String, NodeMetrics>`.
   - `graph_edges`:
     - In **Files-only** mode, drives from `graph_nodes s CROSS JOIN graph_edges e ON e.source = s.id WHERE s.repo_name = ? AND s.kind = 'file' AND e.kind != 'contains'` so SQLite uses the covering index instead of scanning all 192k edges.
     - In **multi-kind** / snapshot mode, scans raw edges without SQLite `DISTINCT`, resolves `&str` endpoints directly against `id_to_idx`, packs `(src, dst, kind)` into a single `u64`, and deduplicates in Rust with `sort_unstable` + `dedup`.
   - `graph_node_semantics` (optional semantic cluster IDs and 2D projection coordinates).
   - Truncated ranking computes balanced category quotas first and uses $O(N)$ `select_nth_unstable_by` partial selection instead of full sorting.

2. **`CROSS JOIN` Planner Fix Across Traversal Queries**:
   SQLite's query planner otherwise chose to scan `graph_edges` (~192k rows) before joining `graph_nodes` (~20 rows for a single file). Switching all 7 `JOIN graph_edges` queries to `CROSS JOIN` (and removing redundant `e.repo_name = ?` predicates) forces SQLite to drive from `idx_graph_nodes_repo_file_line` into `idx_graph_edges_source` / `idx_graph_edges_target`, cutting per-click queries from ~115–150 ms to ~0.2–6 ms.

3. **Fast Node Inspection & Lazy Rich Metadata (`get_node_details_fast`)**:
   Selecting a node passes its already-known `(repo_name, file_path, kind)` to `LoadNodeDetails`, and executes degree counts, file record lookup, `LIMIT 40` child symbols, file dependency paths, and a single primary-key lookup (`WHERE id = ?`) for `NodeRichMetadata` (`docstring`, `signature`, `visibility`, flags, `decorators`, `type_parameters`, `return_type`) in parallel via `tokio::try_join!` alongside the optional Qdrant code fetch. When `NodeDetails` arrives, `NodeRichMetadata::apply_to` hydrates the selected node in place for the inspector and `Copy Info`.

4. **Truncation-Aware Instant Connections**:
   - When the current view is **not truncated** (`!self.view_is_truncated`, e.g., all 2,256 files or all 35,488 nodes are already loaded in memory) and no fuzzy search filter is active, clicking any node skips the `LoadNodeConnections` DB round-trip completely — all connections are already present in `self.neighbors` and `self.incident_edges` (**0 ms**).
   - When the view **is truncated** (e.g., showing top 200 of 35,488 nodes), clicking a node dispatches `LoadNodeConnections` to uncover off-screen neighbors, merges them smoothly around the selected node, and settles only the newly added nodes locally.

---

## 6. Layout Engine, Camera & Hit-Testing

### Force-Directed Graph Layout (`layout.rs`)
- **Seeding (`seed_for_nodes`)**: Places nodes grouped by top-level directory onto deterministic golden-angle spiral clusters, weighted by degree so hubs sit near cluster interiors.
- **Barnes-Hut `QuadTree`**: Approximates many-body node repulsion in $O(N \log N)$ with $\theta = 0.75$ using a flat arena `Vec<QuadNode>` reused across frames.
- **Overdamped Zero-Wobble Convergence**:
  - Large graphs (`> 10,000` nodes) start settled (`warmup = 0`, `layout.running = false`) so they appear immediately without blocking or jittering; users can still click **Resume** in the HUD to run physics on demand.
  - Smaller graphs run brief overdamped steps with velocity damping and overshoot braking so nodes glide smoothly into place without oscillating.
- **Instant `Expand` Slider**: Moving the **Expand** slider performs an $O(N)$ scaling of node coordinates around the graph centroid (preserving relative structure and manual drags) without restarting physics.
- **Local Settling for Merged Nodes**: When clicking a node uncovers missing connections or a shortest path adds intermediate nodes, `settle_added_nodes` relaxes only the newly added nodes while pinning existing nodes in place so the canvas never jumps.

### Camera & `SpatialGrid`
- **`Camera`**: Stores `center: Vec2` and `zoom: f32`. Scroll-wheel zooming uses `zoom_at(cursor_pos, rect, factor)` so the world point under the cursor stays pinned.
- **`SpatialGrid`**: Uniform 2D hash grid rebuilt lazily only when `geometry_rev` changes (never on pan, zoom, hover, or click). Hover and click hit-testing query only the grid cells overlapping the cursor's hit radius — $O(1)$ average time (~7–13 µs even with 35,488 nodes).

### Layered Flow Mode (`flow_layout.rs`)
Switching the top-bar toggle from **Graph** to **Flow** builds a left-to-right Sugiyama-style layered DAG layout (capped at `FLOW_MAX_NODES`):
- **Rooted mode** (when a node is focused): places upstream callers to the left, the root in the center column, and downstream callees to the right.
- **Overview mode**: computes topological layers across the visible subgraph.
- **Cycle handling**: back-edges are identified and drawn as curved dashed arcs so cyclic dependencies remain readable without breaking layer ordering.

---

## 7. Rendering Pipeline & Frame Caching

Every frame in `GraphViewerApp::update` executes through a layered caching pipeline designed so steady-state interactions stay well under a 16.6 ms (60 FPS) frame budget:

### 1. Visibility & Hot-List Caches (`app/state.rs`)
- **`VisibilityCache`**: Caches `(node_visible, edge_visible, vis_nodes, vis_edges, vis_hash)` keyed by `VisCacheSig` (`graph_rev`, active filters, search query, thresholds, excluded extensions, risk-map selection). When `selected_node` changes and the newly selected node is already visible (`pinned_selected.is_none()`), the cache is reused in O(1) without rescanning nodes or edges.
- **`HotListCache`**: Caches the ranked top-100 sidebar entries (`Hits`, `Risk`, `Complex`, `Nesting`) keyed by `(graph_rev, vis_hash, hot_list_sort, color_mode, risk_rev)`.
- **Virtualized Sidebar List**: When no hot-list accordion row is expanded, the left sidebar renders the 100 entries with `egui::ScrollArea::show_rows`, laying out only the ~20 visible rows per frame.

### 2. Custom `wgpu` Instanced Base Pass (`renderer.rs`)
When hardware rendering is active (`use_gpu_renderer == true`):
- **`GpuBuildSig`** contains only `{ geometry_rev, path_nodes, vis_nodes, vis_edges, vis_hash, color_mode }`. Notably, **`hovered_node`, `selected_node`, and `depth` are excluded**.
- Only when `GpuBuildSig` changes does `GraphGpuPayload::build` pack:
  - `EdgeInstance` buffer (2 world endpoints + packed RGBA color per visible edge)
  - `NodeInstance` buffer (world position, radius, packed RGBA color per visible node, sorted by draw priority)
- During `paint`, the `wgpu` callback uploads the small uniform buffer (`camera.center`, `camera.zoom`, viewport size, `min_node_px`, `edge_half_width_px`) and executes **two instanced draw calls**:
  1. All visible edges as screen-space anti-aliased quads.
  2. All visible nodes as anti-aliased SDF circles with crisp dark rims.

### 3. `egui` Foreground Overlay Pass (`paint_overlays`)
Drawn directly on top of the GPU canvas:
- **Spotlight Veil**: Whenever a node is hovered or selected (or a shortest path is active), a single translucent dark rectangle (`alpha = 212` over the GPU base) dims the entire background graph in one draw call without touching the GPU buffers.
- **Focused Neighborhood**: Iterates only `incident_edges[spot]` (for 1-hop hover/selection) or the bounded multi-hop BFS set to draw bright edges, arrowheads (skipped on mega-hubs with >250 edges to avoid visual clutter and CPU cost), lit neighbor circles, and focus rings.
- **Cached Label Placement (`label_galleys`)**:
  - Selects highest-priority candidates first (focus node, active path, top-degree neighbors via partial `select_nth_unstable_by` selection, then general top-degree nodes up to a zoom-scaled budget).
  - Pre-filters overlapping labels with a cheap estimated AABB check **before** shaping text.
  - Caches shaped `Arc<egui::Galley>` instances in `self.label_galleys` keyed by `(node_idx, style_key)` (bounded at 2,048 entries and invalidated on graph reload/truncation).

---

## 8. UI Anatomy & Interactive Features

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ [Reset All] [Repo ▼] [Fuzzy search...] [Color ▼] [Risk Map] [Graph|Flow]     │
│                                              [Expand ──○──] [Back] [Fit View]│
├──────────────────┬────────────────────────────────────────┬──────────────────┤
│ FILTERS          │                                        │ NODE INSPECTOR   │
│                  │                                        │ (when selected)  │
│ Show Nodes       │                                        │                  │
│  [x] Files       │                                        │ Name / Kind /    │
│  [x] Classes     │         Interactive Canvas             │ Language         │
│  [x] Functions   │                                        │ [Callers][Callees│
│  [x] Components  │    wgpu instanced base graph           │ [Isolate][Path]  │
│  > File Types    │      + spotlight veil & bright edges   │ Spread Depth 1-4 │
│                  │      + collision-free cached labels    │                  │
│ Max Nodes slider │      + optional Risk Map quadrant      │ Risk Verdict     │
│ [0][200][500]    │        scatter plot overlay            │ Blast Radius     │
│ [2000][All]      │                                        │ Complexity       │
│                  │                                        │ Overview & Size  │
│ Show Edges       │                                        │ Symbols in File  │
│  [x] Calls       │                                        │ Dependencies     │
│  [x] Imports     │                                        │ Code Preview     │
│  [x] Extends     │                                        │ (from Qdrant)    │
│                  │                                        │                  │
│ [ ] Hide unconn. │                                        │                  │
│ FOCUS presets    │                                        │                  │
│ > Thresholds     │                                        │                  │
│                  │                                        │                  │
│ HOTTEST NODES    │ [repo | visible/total nodes | edges]   │                  │
│ (virtualized)    │ [Pause / Resume]                       │                  │
└──────────────────┴────────────────────────────────────────┴──────────────────┘
```

- **Color Modes**: `Kind`, `Hotspot Risk`, `Complexity`, `Blast Radius`, `Cycles`, and `Semantic Cluster` (using `graph_node_semantics`).
- **Focus Presets**: `Default` (balanced degree/importance), `Hotspots`, `Complex`, `Most Hit`, `Cycles` — controls server-side ranking when `Max Nodes` truncates the repo.
- **Thresholds**: Live client-side filters for minimum Cognitive Complexity, Cyclomatic Complexity, Nesting Depth, Fan-In, and Cycles-Only.
- **Risk Map**: Interactive 2D scatter plot (Complexity vs. Blast Radius / Fan-In) with hover cross-highlighting and drag-box lasso selection synced to the canvas.
- **Navigation**: `Callers`, `Callees`, `Isolate` (neighborhood drill-down with navigation history `Back`), and `Find Path...` (shortest directed path up to 6 hops highlighted across the graph).

---

## 9. Verified Stress-Test Performance (`llama.cpp-master`)

Measured on the live native GPU binary (`mcp-nano --graph-viewer`, debug build) against `llama.cpp-master` (**35,488 total nodes**, **2,256 files**, **124,323 distinct edges**) with **all node types, all edge types, and unconnected nodes enabled**:

| Operation (All 35,488 nodes & 124,323 edges ON) | Before | After | Improvement |
|---|---|---|---|
| Initial load (default 200 files) | `1,754.95 ms` | `310.43 ms` | **5.7x faster** |
| Check `Functions + Calls` / `Classes + Extends` (warm snapshot) | `~2,500–3,500 ms` | `31.73–35.79 ms` | **~80–100x faster** |
| Full `Show All` load (35,488 nodes / 124,323 edges, warm snapshot) | `10,601.39 ms` (`1,172 ms` UI spike) | `177.49 ms` (`128 ms` UI spike) | **59.7x faster** (**9.2x** lower UI spike) |
| Toggle loaded checkboxes off/on (`Functions`, `Calls` — client-side) | `~2,500–3,958 ms` | `9.11–12.29 ms` (0 reload) | **~250–320x faster** |
| Change `Max Nodes` (`500`, warm snapshot) | `~2,500 ms` | `29.55 ms` | **~85x faster** |
| Hover across top hubs (mean frame / hit-test) | `260.35 ms` / `1,524 µs` (20 GPU rebuilds) | `4.55 ms` / `12.64 µs` (**0 GPU rebuilds**) | **57.2x faster** (**120x** faster hit-test) |
| Continuous zoom in/out (mean frame) | `61.58 ms` (`max 151 ms`) | `5.36 ms` (`max 10.4 ms`, **0 GPU rebuilds**) | **11.5x faster** |
| Click node → Connections shown | `1,103.07 ms` | `0.00 ms` (in-memory) | **Instant** |
| Click node → Inspector details loaded | `1,033.09 ms` | `18.91 ms` | **54.6x faster** |
| Click all 2,256 files stress test (frame mean / throughput) | `106.05 ms` / `0.79 files/s` | `10.38 ms` / `25.55 files/s` (**0 GPU rebuilds**) | **10.2x** frame / **32.3x** throughput |
