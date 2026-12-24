# Code Knowledge Graph Plan (`mcp-nano`)

## 1. Goal & Architectural Summary

Add a persistent, multi-hop **code knowledge graph** stored in `mcp-nano`'s existing SQLite database (`app.db`) alongside the existing Qdrant vector database (`codebase` / `general`).

- **Semantic Search stays untouched:** Qdrant hybrid retrieval (384-dim Cosine dense + BM25 sparse + cross-encoder reranker in `src-tauri/src/services/rag/mod.rs`) remains the semantic entry point for natural-language queries across both code and documents.
- **SQLite becomes the structural graph engine:** Following Google's SpannerCG architecture (`/home/chris/git/spannercg`), a dedicated modular Rust service (`src-tauri/src/services/graph/`) owns schema persistence, AST graph extraction, cross-file reference resolution (no compiler required), and level-batched BFS traversal.
- **Shared Bridge (`node_id`):** Every indexed symbol node gets a deterministic `node_id` stored as `graph_nodes.id` in SQLite and stamped onto its corresponding Qdrant point payload(s) (`node_id`, `start_line`, `end_line`) with a Qdrant keyword index on `node_id`.
- **Two-Step Agent Workflow:** Agents run semantic search first, receive code chunks enriched with `Node ID` and caller/callee/importer counts, and follow chains up or down via dedicated MCP graph traversal tools (`code_graph_traverse`, `code_graph_path`).
- **Clean Backwards Compatibility:** Existing Qdrant vectors and SQLite rows remain valid. Existing repos stay searchable via Qdrant and `services/rag/symbols.rs`; re-uploading a repo populates its SQLite graph incrementally without wiping other data.

---

## 2. SpannerCG Research Findings & What We Borrow

Direct review of `/home/chris/git/spannercg` surfaced the exact design patterns and subtle correctness invariants that make its graph fast and reliable without compiling code:

### 2.1 Data Model & Node Identity
- **22 Node Kinds** (`src/types.ts`, `codegraph-kernel/src/buffers.rs`):
  `file`, `module`, `class`, `struct`, `interface`, `trait`, `protocol`, `function`, `method`, `property`, `field`, `variable`, `constant`, `enum`, `enum_member`, `type_alias`, `namespace`, `parameter`, `import`, `export`, `route`, `component`.
- **12 Edge Kinds** (`src/types.ts`):
  `contains`, `calls`, `imports`, `exports`, `extends`, `implements`, `references`, `type_of`, `returns`, `instantiates`, `overrides`, `decorates`.
- **Dynamic Dispatch / React JSX Modeling** (`src/resolution/callback-synthesizer.ts`, `src/context/index.ts`):
  React `<ChildComponent />` renders are stored as `calls` edges with `provenance = "heuristic"` and `metadata = { "synthesizedBy": "jsx-render", "via": "<Child>" }`. Because they use `calls`, `getCallers`, `getCallees`, `getCallGraph`, `getImpactRadius`, and `findPath` traverse React component render trees automatically while formatters still label them distinctly as `renders <Child>`.
- **Deterministic Node IDs** (`codegraph-kernel/src/ids.rs`):
  - File nodes: `file:{repo_name}:{file_path}` (adapted from `file:{filePath}` to isolate multiple repos inside one `app.db`).
  - Symbol nodes: `{kind}:{sha256("{repo_name}:{file_path}:{kind}:{name}:{line}")[..16 bytes as 32 hex chars]}`.

### 2.2 SQLite Schema & Query Invariants (`src/db/schema.sql`, `src/db/queries.ts`, `src/db/driver.ts`)
- **Foreign-key cascade lifecycle:** `graph_edges.source`, `graph_edges.target`, and `graph_unresolved_refs.from_node_id` reference `graph_nodes(id) ON DELETE CASCADE`. Deleting a file's or repo's nodes cleans up all connected edges and unresolved refs atomically.
- **Composite edge indexes only (Migration v4):** `(source, kind)` and `(target, kind)` cover both filtered and unfiltered adjacency lookups via SQLite left-prefix scans; narrow single-column `source`/`target` indexes are omitted to cut write overhead.
- **Unique edge identity index (Migration v6 / `#1034`):**
  `CREATE UNIQUE INDEX ux_graph_edges_identity ON graph_edges(source, target, kind, IFNULL(line, -1), IFNULL(col, -1))`
  so `INSERT OR IGNORE` genuinely deduplicates even when `line`/`col` are `NULL` (SQLite treats `NULL != NULL` in unique indexes otherwise).
- **Canonical adjacency ordering (`src/db/driver.ts`):**
  - Outgoing: `ORDER BY source, kind, target, line, col`
  - Incoming: `ORDER BY target, kind, source, line, col`
  Deterministic ordering prevents drift across re-indexes because traversal deduplicates parallel edges on first-hit order.
- **Level-batched queries via `json_each(?)` (`queries.ts:2015`):**
  `getEdgesForNodes` fetches all edges touching an entire BFS frontier in a single SQL statement per direction (`WHERE source IN (SELECT value FROM json_each(?))`), avoiding N+1 round trips.
- **Failed-ref retry index (`#1240`):**
  `graph_unresolved_refs` tracks `status IN ('pending', 'failed')` and `name_tail` (last segment after `.` or `:`, e.g., `util.greet` -> `greet`) with a partial index `WHERE status = 'failed'`. When a single file is uploaded/updated later, previously failed refs in unchanged files whose `name_tail` matches a newly added symbol are retried (capped by `per_name_ceiling = 500` to skip ubiquitous builtins).
- **Incoming-edge preservation on single-file re-index (`#899`):**
  Because node IDs hash `start_line`, editing a file shifts line numbers and changes IDs. Before deleting a single file's nodes, `getCrossFileIncomingEdgesWithTarget` snapshots incoming cross-file edges paired with `(target_name, target_kind)` so they can be re-attached or re-resolved after the file is re-extracted.

### 2.3 Traversal Engine Invariants (`src/graph/traversal.ts`)
- **`traverse_bfs`**:
  - Level-batched frontier expansion.
  - Separate `visited` (set on dequeue) and `enqueued` (set on enqueue) sets so parallel edges to an already-enqueued node are preserved (`#1090`).
  - Edge priority ordering: `contains` > `calls` > all other kinds, so structural containment is discovered before wide reference fan-out.
  - Per-add `limit` enforcement inside the inner neighbor loop (`#1087`) so a high-degree hub cannot overshoot the node cap.
- **`get_callers` / `get_callees` (`expand_call_chain`)**:
  - Exact mirrors (`Incoming` vs `Outgoing`) over `['calls', 'references', 'imports', 'instantiates']`. Including `instantiates` ensures `callers <Class>` surfaces constructor call sites (`#774`).
  - First-hit `seen` deduplication (`#1086`) so a node reached via two edges appears once.
- **`get_impact_radius`**:
  - Marks `visited` before checking `depth >= max_depth` (`#1089`).
  - For container nodes (`class`, `interface`, `struct`, `trait`, `protocol`, `module`, `enum`), expands outgoing `contains` children at the **same depth** so callers of contained methods appear in impact.
  - Follows all incoming edges **except `contains`** (`#536` — prevents climbing from a leaf method to its class and exploding across unrelated sibling methods).
  - Records every incoming dependency edge even if the source node was already collected (`#1089`).
- **`find_path`**:
  - Level-order BFS using batched frontier adjacency fetches; guarantees shortest hop count.
- **File-level dependencies (`get_dependent_file_paths` / `get_dependency_file_paths`)**:
  - Joins `graph_edges` + `graph_nodes` on cross-file edges (`src.file_path != tgt.file_path`) excluding `contains`, because AST `imports` edges may connect a file node to local import statements while resolved `calls`/`references`/`extends`/`implements` capture true cross-file dependencies.

### 2.4 Extraction & Non-Compiler Resolution (`codegraph-kernel/src/`, `src/resolution/`)
- SpannerCG's native Rust kernel (`codegraph-kernel/src/`, MIT-licensed) already demonstrates pure-Rust Tree-sitter extraction for all non-SQL languages supported by `mcp-nano`: `tsjs` (TS/TSX/JS/JSX), `rustlang`, `python`, `java`, `csharp`, `ccpp`.
- Resolution runs purely on SQLite + parsed source without compiling:
  1. **Import resolution (`import-resolver.ts`)**: Relative paths + extension/index probing (`.ts`, `.tsx`, `/index.ts`, `.rs`, `/mod.rs`, `.py`, `/__init__.py`), Rust `crate::`/`super::`, Java/C# namespaces, and basename fallback for single-file uploads.
  2. **Same-file & enclosing-class matching**: Local helpers and `this.*` / `self.*` calls.
  3. **React JSX render synthesis (`callback-synthesizer.ts` Phase 5)**: Capitalized `<Child />` tags inside JSX/TSX components resolve via imports/same-file/components to `calls` edges tagged `synthesizedBy: "jsx-render"` (capped at 30 per component; ignores TS generics resolving to non-callable types).
  4. **Exact / qualified name + directory proximity fallback (`name-matcher.ts`)**: Kind-gated, same-language-family preference, directory proximity scoring, and an `AMBIGUOUS_NAME_CEILING` (500) to avoid low-confidence edges on ubiquitous names.

---

## 3. SQLite Schema (`src-tauri/migrations/0004_code_graph.sql`)

All tables live in `app_local_data_dir()/app.db`, managed by `sqlx::migrate!("./migrations")` in `src-tauri/src/db/mod.rs`. Every row is scoped by `repo_name` so multiple repositories coexist cleanly.

| Table | Purpose | Primary / Unique Keys |
|---|---|---|
| `graph_nodes` | File & symbol nodes (`file`, `class`, `function`, `method`, `component`, etc.) with exact line/column spans and modifiers | `PRIMARY KEY (id)` |
| `graph_edges` | Directed typed edges with optional `line`, `col`, `provenance`, `metadata` JSON | `PRIMARY KEY (id)`, `UNIQUE (source, target, kind, IFNULL(line, -1), IFNULL(col, -1))`, `FK source/target -> graph_nodes(id) ON DELETE CASCADE` |
| `graph_files` | Tracked indexed files per repo (`content_hash`, `language`, `size`, `node_count`, `indexed_at`) | `PRIMARY KEY (repo_name, path)` |
| `graph_unresolved_refs` | Pending/failed outgoing references for repo-wide resolution and single-file retry (`status`, `name_tail`) | `PRIMARY KEY (id)`, `FK from_node_id -> graph_nodes(id) ON DELETE CASCADE` |
| `graph_imports` | Parsed per-file import bindings (`source_specifier`, `imported_name`, `local_name`, `is_default`, `is_namespace`) | `PRIMARY KEY (id)`, indexed by `(repo_name, file_path)` |

Note: SQLite FTS5 (`nodes_fts`) is intentionally omitted because Qdrant already provides hybrid dense + BM25 + cross-encoder search over code chunks.

---

## 4. Rust Module Architecture (`src-tauri/src/services/graph/`)

```text
src-tauri/src/services/graph/
├── mod.rs            # GraphService facade (owns GraphStore + GraphTraverser)
├── types.rs          # NodeKind, EdgeKind, EdgeProvenance, GraphNode, GraphEdge,
│                     # GraphFile, UnresolvedRef, GraphImport, Subgraph, traversal DTOs
├── ids.rs            # Deterministic SHA-256 node_id & file_node_id (repo-scoped)
├── store.rs          # SqlitePool CRUD, batched json_each queries, cascade deletes,
│                     # single-file incoming edge snapshot & failed-ref retry queries
├── traverse.rs       # GraphTraverser: level-batched BFS, callers, callees, call_graph,
│                     # type_hierarchy, usages, impact_radius, find_path, ancestors, children
├── extract/          # (Phase 2) Tree-sitter AST -> FileExtraction { file, nodes, edges, imports, refs }
│   ├── mod.rs        # Language dispatch (maps code_chunker::Language)
│   ├── ts_js_react.rs# TypeScript, TSX, JavaScript, JSX (components, hooks, imports, JSX tags)
│   ├── rust_lang.rs  # Rust (mods, structs, traits, impls, fns, use paths, calls)
│   ├── python.rs     # Python (classes, defs, decorators, imports, calls)
│   ├── java_cs.rs    # Java & C# (classes, interfaces, methods, imports/usings)
│   └── c_cpp.rs      # C & C++ (namespaces, classes, functions, includes)
└── resolve/          # (Phase 2) Cross-file resolver (no compiler required)
    ├── mod.rs        # Full-repo resolve + scoped single-file re-resolution
    ├── imports.rs    # Relative/index/crate/module path + basename fallback resolution
    ├── jsx.rs        # React <Child /> JSX render synthesis
    └── name_match.rs # Same-file/class + qualified/exact name + proximity scoring
```

---

## 5. Qdrant Bridge & Ingestion Integration (Phase 3)

### 5.1 Payload & Index Additions
- **`src-tauri/src/qdrant.rs`**: Add `("codebase", "node_id", FieldType::Keyword, false)` to `PAYLOAD_INDEXES`. `ensure_payload_indexes` creates it idempotently on existing collections at startup without modifying existing points.
- **`src-tauri/src/services/ingestion/types.rs` & `code_chunker/`**: Preserve `start_line` and `end_line` on `CodeChunk`. Before Qdrant upsert, match each chunk's `(file_path, start_line..end_line, qualified_symbol)` against its extracted `FileExtraction` nodes to attach `"node_id"`, `"start_line"`, and `"end_line"` into the Qdrant payload. Oversized split chunks all share the same enclosing `node_id`.

### 5.2 Repository Zip Ingestion (`IngestionService::process_zip_upload`)
`IngestionService` receives `SqlitePool` (already initialized in `src-tauri/src/lib.rs`).
1. **Pre-clean:** Alongside existing `qdrant.delete_items("codebase", repo_name)` (`ingestion_service.rs:354-360`), call `graph.delete_repo(repo_name)`.
2. **Per-file loop:** Run `graph::extract` alongside `code_chunker` on each code file (reading file text once), attach `node_id` + line range to Qdrant chunks, embed + upsert to Qdrant as today, and accumulate `FileExtraction`s.
3. **Post-loop graph commit & resolution (before `extract_dir` cleanup):** Persist all extracted files/nodes/edges/imports/unresolved_refs in one SQLite transaction (`replace_repo_extraction`), then run `resolve::resolve_repo(repo_name)`.

### 5.3 Individual Code File Upload (`IngestionService::process_code_file_upload`)
Single-file uploads (`controllers/jobs.rs::upload_code_files`) supply `path` (copied temp file) and optional `repo_name`, with `repo_path = None`.
1. **Repo scope:** Use `repo_name` when present; use sentinel `"__standalone__"` when absent (enabling intra-file graph traversal without cross-linking unrelated repos).
2. **File path matching:** If `repo_name` is set and a single file with the same basename already exists in `graph_files` for that repo, target that existing `file_path`; otherwise use `file_name`.
3. **Incremental update:**
   - Call `store.replace_file_extraction(...)`, which snapshots cross-file incoming edges (`#899`), replaces the file's nodes/edges/imports/refs atomically, and returns the snapshotted edges.
   - Re-attach snapshotted incoming edges whose `(target_name, target_kind)` still exists in the updated file (converting any that no longer match into pending unresolved refs).
   - Run scoped resolution on this file's pending `unresolved_refs` (using basename fallback when directory context is unavailable).
   - Query `store.get_retryable_failed_refs(repo_name, new_symbol_names, 500)` (`#1240`) and re-resolve previously failed refs in *other* files of the same repo that can now connect to symbols introduced by this file.

### 5.4 Complete Deletion & Rollback Sync
Every mutation path cleans both Qdrant and SQLite:
- **`controllers/data.rs::delete_repo`**: Calls `graph.delete_repo(&repo_name)` alongside `delete_vectors` and `DELETE FROM file_metadata`.
- **`controllers/data.rs::clear_user_collection`**: When `collection_name == "codebase"`, calls `graph.clear_all()`.
- **`controllers/data.rs::delete_document`**: When `row.collection == Some("codebase")`, calls `graph.delete_file(repo_name, file_path)`.
- **`services/job_cleanup.rs`**: Pass `&SqlitePool` into `cleanup_failed_job` as well as `cleanup_cancelled_job`. Failed/cancelled `process_zip` (codebase) calls `graph.delete_repo(repo_name)`; failed/cancelled `process_code_file_upload` calls `graph.delete_file(repo_name, file_path)`.

---

## 6. MCP Handshake, Search Enrichment & Graph Tools (Phase 4)

### 6.1 MCP `initialize` Instructions (`src-tauri/src/mcp/handler.rs`)
Update `ServerInfo.with_instructions(...)` from the single generic line to a tight playbook injected automatically into MCP clients' system prompts:
- Use semantic search tools first to locate relevant code — indexed code hits include a `Node ID` and caller/callee/importer counts.
- Pass any `Node ID` (or symbol name / file path) to `code_graph_traverse` to trace callers (up), callees/JSX renders (down), impact radius, or module imports, or use `code_graph_path` to find the shortest chain between two symbols.

### 6.2 Semantic Search Result Enrichment (`src-tauri/src/mcp/format.rs`)
When a chunk carries `node_id` in its payload (newly indexed repos), append:
- `File: src/hooks/useAuth.ts (lines 12-45)`
- `Node ID: function:8a3f9c12e4b019aa...`
- `Graph: 6 callers | 2 callees | 3 importers` (queried via `store.get_node_degree_summary`)
- Footer tip (only if at least one result has a `Node ID`): `Tip: Pass a Node ID above to code_graph_traverse to trace call/render/import chains.`

Old repos without `node_id` render identically to today with no dead hints.

### 6.3 Shared Server-Scoped Graph Tools (`src-tauri/src/mcp/handler.rs`)
For any MCP server that has at least one active code-scoped tool (`tool_code_search`), auto-expose two tools restricted to the union of that server's allowed `repo_names`:

1. **`code_graph_traverse`**
   - `target` *(string, required)*: `Node ID` from a search result (preferred), symbol name, or file path.
   - `direction` *(enum, default `"callers"`)*: `"callers"` | `"callees"` | `"both"` | `"impact"` | `"imports"` | `"importers"` | `"members"` | `"type_hierarchy"`.
   - `depth` *(integer `1..5`, default `2`, `3` for `"impact"`)*
   - `edge_kinds` *(optional array of `EdgeKind`)*
   - `repo` *(optional string — disambiguates bare symbol names on multi-repo servers; unneeded when passing a `Node ID`)*
   - `include_code` *(boolean, default `false`)*: `false` returns a compact indented tree with `file:line`, `Node ID`, edge kind, and provenance; `true` batch-fetches matching chunks from Qdrant by `node_id`.

2. **`code_graph_path`**
   - `from` *(string, required)*: Source `Node ID` or symbol.
   - `to` *(string, required)*: Target `Node ID` or symbol.
   - `max_depth` *(integer `1..8`, default `5`)*
   - `edge_kinds` *(optional array of `EdgeKind`)*
   - `repo` *(optional string)*

### 6.4 Backwards Compatibility Guard
If a graph tool targets a repo with `has_repo_graph(repo) == false`, return a clear message explaining the repo was uploaded before graph indexing and can be re-uploaded individually to enable graph traversal.

---

## 7. Phased Implementation Checklist

- [x] **Phase 1 — SQLite Migration, Store & Traversal Engine**
  - `src-tauri/migrations/0004_code_graph.sql`
  - `src-tauri/src/services/graph/{mod,types,ids,store,traverse}.rs`
  - Export `pub mod graph` in `src-tauri/src/services/mod.rs`
  - Update schema assertion in `src-tauri/src/db/mod.rs`
  - Unit tests covering migration, cascade deletes, canonical edge ordering, dedup, single-file edge snapshot, failed-ref retry, BFS/callers/callees/call_graph/impact_radius/type_hierarchy/find_path/ancestors/children
- [x] **Phase 2 — Tree-sitter Graph Extractors & Non-Compiler Resolver**
  - `src-tauri/src/services/graph/extract/` (TS/JS/React, Rust, Python, Java/C#, C/C++)
  - `src-tauri/src/services/graph/resolve/` (imports, JSX render synthesis, name/proximity matcher, scoped single-file re-resolution)
- [x] **Phase 3 — Ingestion, Qdrant Bridge & Deletion Sync**
  - Add `node_id` keyword index to `qdrant.rs` and `node_id`/`start_line`/`end_line` to code chunk metadata
  - Wire `GraphService` into `IngestionService` (`process_zip_upload` + `process_code_file_upload`)
  - Wire graph cleanup into `delete_repo`, `clear_user_collection`, `delete_document`, and `job_cleanup`
- [x] **Phase 4 — MCP Handshake, Search Enrichment & Graph Endpoints**
  - Update `ServerInfo.instructions` in `mcp/handler.rs`
  - Enrich `mcp/format.rs` with `Node ID`, line spans, and `Graph:` counts
  - Expose `code_graph_traverse` and `code_graph_path` scoped by `mcp_config`
