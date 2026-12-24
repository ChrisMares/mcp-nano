# Code Knowledge Graph — Architecture & Execution Flows (v1.0.0)

This document describes the exact architectural changes made in **mcp-nano v1.0.0** to add a SpannerCG-inspired SQLite code knowledge graph alongside the existing Qdrant hybrid RAG engine, along with every ingestion, deletion, and MCP query flow end-to-end.

---

## 1. Architectural Shift: Before vs. After

### Before (`0.2.5`)
- Code ingestion parsed source files with Tree-sitter into chunks (`code_chunker`), embedded them (dense ONNX Arctic + sparse BM25), and stored them in Qdrant (`codebase` collection).
- SQLite (`app.db`) only stored app metadata (`file_metadata`, `mcp_servers`, `tool_definitions`, scopes, and background `jobs`).
- MCP servers exposed only configured semantic search tools. Multi-hop call tracing, React render trees, blast-radius impact analysis, and shortest-path queries were not possible without repeated broad vector searches.

### After (`1.0.0`)
- A dedicated **SQLite Code Knowledge Graph** (`src-tauri/src/services/graph/`) now runs alongside Qdrant inside the existing `app.db` via additive migration `0004_code_graph.sql`.
- **No source code is duplicated in SQLite.** SQLite stores only structural metadata (nodes, edges, file records, imports, unresolved refs). Qdrant remains the sole store for code text and embeddings.
- The two stores are joined by a deterministic, repo-scoped **`node_id`** stamped into Qdrant chunk payloads and indexed as a Qdrant `Keyword` payload index.
- Every MCP server with active code search scopes automatically exposes two shared graph tools — **`code_graph_traverse`** and **`code_graph_path`** — and semantic search results are enriched with `Node ID`, line spans, and live caller/callee/importer counts.

```text
                      ┌────────────────────────────────────────────┐
                      │         Upload / Ingestion Worker          │
                      │   (ZIP repo or single code file upload)    │
                      └─────────────────────┬──────────────────────┘
                                            │
                                            ▼
                     ┌─────────────────────────────────────────────┐
                     │       IngestionService::ingest_file         │
                     │  1. code_chunker  -> DocumentChunk[]        │
                     │  2. graph::extract_file -> FileExtraction   │
                     │  3. match_chunk_node -> stamps node_id,     │
                     │     start_line, end_line onto each chunk    │
                     └──────────────┬──────────────────┬───────────┘
                                    │                  │
               dense + sparse embed │                  │ repo-wide or incremental
                   & Qdrant upsert  ▼                  ▼ SQLite write + resolution
         ┌──────────────────────────────┐    ┌────────────────────────────────┐
         │   Qdrant (`codebase`)        │    │   SQLite (`app.db`)            │
         │   - Code chunks & vectors    │    │   - graph_nodes                │
         │   - Keyword index: `node_id` │◄──►│   - graph_edges                │
         │   - Payload: `node_id`,      │join│   - graph_files                │
         │     `start_line`, `end_line` │key │   - graph_imports              │
         └──────────────┬───────────────┘    │   - graph_unresolved_refs      │
                        │                    └──────────────┬─────────────────┘
                        │                                   │
                        ▼                                   ▼
         ┌────────────────────────────────────────────────────────────────────┐
         │                    MCP Server (`mcp/handler.rs`)                   │
         │                                                                    │
         │  Step 1: Configured semantic search tool                           │
         │    -> Qdrant hybrid search + SQLite node degree lookup             │
         │    -> Returns chunks with `Node ID`, line spans, `Graph:` counts   │
         │                                                                    │
         │  Step 2: `code_graph_traverse` / `code_graph_path`                 │
         │    -> SQLite level-batched BFS traversal (scoped to server repos)  │
         │    -> Optional `include_code: true` scrolls Qdrant by `node_id`    │
         └────────────────────────────────────────────────────────────────────┘
```

---

## 2. Storage & Schema Changes

### 2.1 SQLite Migration (`src-tauri/migrations/0004_code_graph.sql`)
Added 5 tables (all repo-scoped via `repo_name`) and 12 indexes to `app.db`, with foreign key enforcement (`ON DELETE CASCADE`) already enabled by the SQLite pool:

| Table | Purpose | Key Constraints / Indexes |
| --- | --- | --- |
| `graph_nodes` | Files, modules, classes, structs, traits, interfaces, functions, methods, React components, etc. | `PRIMARY KEY (id)`; indexed on `(repo_name, kind)`, `(repo_name, name)`, `(repo_name, lower(name))`, `(repo_name, qualified_name)`, `(repo_name, file_path, start_line)` |
| `graph_edges` | Directed relationships (`contains`, `calls`, `imports`, `exports`, `extends`, `implements`, `references`, `type_of`, `returns`, `instantiates`, `overrides`, `decorates`) with `provenance` and JSON `metadata` | `FOREIGN KEY (source/target) REFERENCES graph_nodes(id) ON DELETE CASCADE`; unique dedup index `ux_graph_edges_identity` on `(source, target, kind, IFNULL(line, -1), IFNULL(col, -1))`; indexed on `(source, kind)`, `(target, kind)`, `(repo_name, kind)`, `(provenance)` |
| `graph_files` | Per-file indexing metadata (`content_hash`, `language`, `size`, `indexed_at`, `node_count`) | `PRIMARY KEY (repo_name, path)`; indexed on `(repo_name, language)` |
| `graph_unresolved_refs` | Extracted cross-file references pending or failed resolution, including `name_tail` for fast incremental retry | `FOREIGN KEY (from_node_id) REFERENCES graph_nodes(id) ON DELETE CASCADE`; partial index `idx_graph_unresolved_failed_tail` on `(repo_name, name_tail) WHERE status = 'failed'` |
| `graph_imports` | Normalized import bindings per file (`source_specifier`, `imported_name`, `local_name`, `is_default`, `is_namespace`, `line`) | Indexed on `(repo_name, file_path)` |

`src-tauri/src/db/mod.rs` schema verification tests were updated to assert all 5 new tables are present after migration.

### 2.2 Deterministic Repo-Scoped Node IDs (`src-tauri/src/services/graph/ids.rs`)
- **File nodes:** `file:{repo_name}:{file_path}`
- **Symbol nodes:** `{kind}:{first_16_bytes_hex_of_sha256(repo_name:file_path:kind:name:start_line)}` (32 hex chars)

Because IDs include `repo_name`, two repositories with identical file paths and symbol names never collide in SQLite or Qdrant.

### 2.3 Qdrant Payload & Index Bridge (`src-tauri/src/qdrant.rs`, `src-tauri/src/services/rag/mod.rs`)
- Added `("codebase", "node_id", FieldType::Keyword, false)` to `PAYLOAD_INDEXES` in `src-tauri/src/qdrant.rs` (created idempotently at startup without wiping existing collections).
- During code ingestion, each Qdrant chunk receives `node_id`, `start_line`, and `end_line` in its payload metadata.
- Added `RagService::fetch_chunks_by_node_ids(node_ids, max_chunks)` in `src-tauri/src/services/rag/mod.rs` using a `Filter::should(Condition::matches("node_id", ...))` scroll query sorted by `chunk_index`.

---

## 3. Code Graph Service (`src-tauri/src/services/graph/`)

### 3.1 Core Types (`types.rs`)
- **22 `NodeKind`s:** `file`, `module`, `class`, `struct`, `interface`, `trait`, `protocol`, `function`, `method`, `property`, `field`, `variable`, `constant`, `enum`, `enum_member`, `type_alias`, `namespace`, `parameter`, `import`, `export`, `route`, `component`.
- **12 `EdgeKind`s:** `contains`, `calls`, `imports`, `exports`, `extends`, `implements`, `references`, `type_of`, `returns`, `instantiates`, `overrides`, `decorates`.
- **4 `EdgeProvenance` values:** `tree-sitter`, `import`, `heuristic`, `scip`.
- **`RefStatus`:** `pending`, `failed`.

### 3.2 Tree-sitter Graph Extractors (`extract/`)
`graph::extract_file(repo_name, file_path, lang, source)` parses source code with the existing bundled Tree-sitter grammars (no compiler or LSP required) and produces a `FileExtraction` containing nodes, intra-file `contains` edges, `GraphImport` rows, and `UnresolvedRef` rows:

| Module | Languages | Key Extractions |
| --- | --- | --- |
| `ts_js_react.rs` | TypeScript, TSX, JavaScript, JSX | Functions, arrow/const functions, classes, methods, interfaces, type aliases, enums, React `Component` detection (PascalCase functions/arrows returning JSX), ES `import`/`export` bindings, `extends`/`implements`, `new` instantiations, call expressions, and JSX `<Child />` renders tagged with `JSX_RENDER_MARKER = "jsx-render"` |
| `rust_lang.rs` | Rust | Modules, structs, enums, traits, type aliases, functions, `impl` methods & `implements` trait edges, `use` imports, call & macro invocations |
| `python.rs` | Python | Classes (with base `extends`), functions/methods, decorators, `import` / `from ... import`, calls |
| `java_cs.rs` | Java, C# | Classes, interfaces, enums, structs, records, methods, constructors, inheritance (`extends`/`implements`), `import`/`using`, calls & `new` instantiations |
| `c_cpp.rs` | C, C++ | Functions, classes, structs, enums, methods, `#include` imports, inheritance, calls |

*(SQL files return an empty extraction and remain indexed semantically in Qdrant.)*

### 3.3 Non-Compiler Resolution Engine (`resolve/`)
`resolve_repo` (full repo) and `resolve_file_incremental` (single file) load an in-memory `ResolutionIndex` for the target repository and resolve each `UnresolvedRef` through a strict 5-step precedence order:

1. **File-to-File Imports (`imports.rs`):** Resolves relative paths, index files (`index.ts`/`mod.rs`/`__init__.py`), path aliases (`@/`, `~/`), Rust `crate::`/`super::`/`self::`, Python/Java/C# dotted module paths, and basename fallback into `file -> file` `imports` edges (`provenance = import`).
2. **React JSX Render Synthesis (`jsx.rs`):** Refs marked with `jsx-render` resolve PascalCase component tags via file imports, same-file components, or repo-wide component/function matches, emitting `calls` edges with `metadata: {"synthesizedBy": "jsx-render", "via": "<TagName>"}`.
3. **Imported Symbol Resolution (`imports.rs`):** Resolves calls/references matching a local or namespace import binding (`foo()`, `ns.bar()`) to the exported/matching symbol in the imported file (`provenance = import`).
4. **Same-File & Same-Class Resolution (`name_match.rs`):** Matches sibling functions, methods on the same class/struct (`this.foo`, `self.foo`), or same-file definitions (`provenance = tree-sitter`).
5. **Kind-Gated Proximity / Name Fallback (`name_match.rs`):** Filters candidate symbols by `allowed_target_kinds(edge_kind)` and ranks by qualified-name match, same-directory/path proximity, and exported visibility (`provenance = heuristic`).

Refs that resolve become `graph_edges` rows and are deleted from `graph_unresolved_refs`. Refs that do not resolve are marked `status = 'failed'` with their `name_tail` indexed so future single-file uploads can retry them automatically.

### 3.4 SQLite Store & Level-Batched Traversal (`store.rs`, `traverse.rs`)
- **Batched queries (`store.rs`):** Adjacency lookups (`get_edges_for_nodes`) and node fetches (`get_nodes_by_ids`) pass frontier IDs as a JSON array to SQLite `json_each(?)` rather than issuing N+1 queries per node, using canonical ordering (`id ASC`) and edge-kind priority (`contains` -> `calls` -> others).
- **Traversal operations (`traverse.rs`):**
  - `traverse_bfs`: Generic level-batched BFS with `direction`, `max_depth`, `edge_kinds`, `node_kinds`, and `limit`.
  - `get_callers` / `get_callees` / `expand_chain_with_kinds`: Multi-hop incoming/outgoing chains over `[calls, references, imports, instantiates]` (or caller-supplied `edge_kinds`).
  - `get_impact_radius`: Blast-radius traversal that expands container nodes (`class`, `struct`, `interface`, `trait`, `protocol`, `module`, `enum`) to include their `contains` members before walking incoming callers/references.
  - `get_type_hierarchy`: Walks `extends` and `implements` edges in both directions.
  - `find_shortest_path`: Level-batched BFS returning the shortest ordered `Vec<PathStep>` between two nodes.
  - `get_children` / `get_ancestors`: Walks `contains` edges downward or upward.

---

## 4. Exact End-to-End Flows

### Flow A: Repository ZIP Ingestion (`process_zip_upload`)
Implemented in `src-tauri/src/services/ingestion_service.rs`:

1. **Prior data cleanup:** When re-uploading a ZIP for `collection == "codebase"`, deletes existing Qdrant vectors for `repo_name` **and** calls `self.graph.delete_repo(repo_name)` to clear old SQLite graph rows cleanly.
2. **Concurrent per-file processing (`ingest_file`):**
   - Runs `code_chunker::chunk_file_to_documents(...)` to produce semantic chunks.
   - In the same sync pass, reads the source file, detects its Tree-sitter `Language`, and runs `graph::extract_file(graph_repo, graph_path, lang, &src)`.
   - For every generated `DocumentChunk`, calls `graph::match_chunk_node(ext, symbol, qualified_symbol, chunk_type)` and stamps `node_id`, `start_line`, and `end_line` directly into `chunk.metadata`.
   - Embeds chunks (dense + sparse) and upserts them to Qdrant.
   - Collects the `FileExtraction` in a shared buffer across the ZIP worker tasks.
3. **Post-ingestion graph commit & resolution:**
   - Once all files finish, reports progress `99% ("Resolving code graph...")` and calls `self.graph.index_repo_extractions(repo, &collected_extractions)`.
   - `index_repo_extractions` writes all files, nodes, `contains` edges, imports, and unresolved refs in SQLite transactions, then runs `resolve_repo` across the entire repository.

### Flow B: Single Code File Upload (`process_code_file_upload`)
Implemented in `src-tauri/src/services/ingestion_service.rs` and `src-tauri/src/services/graph/resolve/mod.rs`:

1. **Repository & path resolution:**
   - Uses `p.repo_name` if provided, otherwise falls back to `STANDALONE_REPO = "__standalone__"`.
   - Strips the job prefix from the uploaded filename and calls `graph.resolve_existing_file_path(graph_repo, &clean_name)` so re-uploading a file by basename (e.g. `useAuth.ts`) updates its existing repo path (e.g. `src/hooks/useAuth.ts`) when a unique basename match exists.
2. **Chunking, extraction, and Qdrant upsert:**
   - Deletes prior Qdrant vectors for that file.
   - Runs `ingest_file` (same chunking + `extract_file` + `node_id`/`start_line`/`end_line` stamping + Qdrant upsert).
3. **Incremental graph update (`index_single_file_extraction`):**
   - **Snapshot incoming edges:** Before deleting the old file's nodes, `replace_file_extraction` snapshots all cross-file edges pointing *into* this file (`CrossFileIncomingEdge` with target symbol name + kind + source metadata).
   - **Atomic file replacement:** Deletes the old `graph_files`, `graph_imports`, and `graph_nodes` rows for `(repo_name, file_path)` (which `ON DELETE CASCADE`s old edges and outgoing unresolved refs), then inserts the new file's extraction.
   - **Reattach or resurrect incoming edges (`resolve_file_incremental`):**
     - If a previously referenced symbol still exists with the same `(name, kind)` in the updated file, its incoming cross-file edge is immediately reattached to the new `node_id` (even if its line number shifted).
     - If the symbol was removed or renamed, the incoming edge is resurrected as a `pending` `UnresolvedRef` on the calling file.
   - **Resolve this file's pending refs** via `resolve_ref_list`.
   - **Retry previously failed refs repo-wide:** Queries `get_retryable_failed_refs(repo_name, &new_symbol_names, 500)` using the partial index on `(repo_name, name_tail) WHERE status = 'failed'` so any earlier files that referenced symbols newly introduced by this upload automatically link up.

### Flow C: Deletion & Rollback Synchronization
Every path that deletes vectors from Qdrant now deletes the matching SQLite graph rows:

| Trigger | Location | Qdrant Action | SQLite Graph Action |
| --- | --- | --- | --- |
| Delete repository | `controllers/data.rs::delete_repo` | Delete points where `repo_name = X` | `GraphService::delete_repo(repo_name)` |
| Delete single code document | `controllers/data.rs::delete_document` | Delete points for document | Resolves existing path (falling back to `STANDALONE_REPO`), calls `GraphService::delete_file(repo, path)` |
| Clear `codebase` collection | `controllers/data.rs::clear_user_collection` | Delete all user points in `codebase` | `GraphService::clear_all()` |
| Re-upload repo ZIP | `services/ingestion_service.rs::process_zip_upload` | Delete prior repo points | `GraphService::delete_repo(repo_name)` before re-indexing |
| Failed / cancelled ZIP job | `services/job_cleanup.rs::cleanup_zip` (invoked by `worker/mod.rs`) | Delete partial repo points | `GraphService::delete_repo(resolved_repo)` |
| Failed / cancelled code file job | `services/job_cleanup.rs::cleanup_single_file` | Delete partial file points | `GraphService::delete_file(repo, resolved_path)` |

### Flow D: Two-Step MCP Agent Workflow
Implemented in `src-tauri/src/mcp/handler.rs`, `src-tauri/src/mcp/format.rs`, and `src-tauri/src/mcp/graph_tools.rs`:

1. **MCP Handshake (`initialize` -> `McpHandler::get_info`):**
   - Sends concise workflow instructions telling agents to start with a configured semantic search tool to obtain `Node ID`s and graph counts, then call `code_graph_traverse` or `code_graph_path` for multi-hop structural tracing.
2. **Dynamic Tool Discovery (`tools/list` -> `McpHandler::list_tools`):**
   - Computes `allowed_code_repos(&active_tools)` from the server's active `ToolDefinition`s.
   - Appends a hint to each code search tool's description noting that results include `Node ID`s.
   - Whenever the server has at least one active code search scope (or an unscoped default tool), automatically exposes:
     - `code_graph_traverse`
     - `code_graph_path`
   - Servers scoped strictly to `general` documents do **not** expose code graph tools.
3. **Step 1 — Enriched Semantic Search (`call_tool` on a configured search tool):**
   - Runs `RagService::run_rag_query` as before.
   - Collects unique `node_id` values from `result.results` and `result.related` and queries `GraphService::get_node_degree_summary(&id)` (caller, callee, importer, import counts).
   - Renders results via `format_rag_response_with_graph`:
     - Appends line spans: `File: src/hooks/useAuth.ts (lines 12-45)`
     - Prints `Node ID: function:<hash>`
     - Prints `Graph: X callers | Y callees | Z importers`
     - Appends a footer `Tip:` pointing to `code_graph_traverse` and `code_graph_path` (omitted when no results have `node_id`).
4. **Step 2 — Graph Traversal (`code_graph_traverse` & `code_graph_path`):**
   - Enforces the server's allowed repository scope (`resolve_effective_repos` rejects any `repo` argument outside the server's configured `repo_names`).
   - Resolves `target` (or `from`/`to`) in order: exact `id` -> `qualified_name` -> `file` path -> exact `name` -> case-insensitive `lower(name)`.
   - If multiple nodes match a bare name, returns an ambiguity list with exact `Node ID`s so the agent can pick one.
   - If no node matches and the repo has zero rows in `graph_files`, returns an explanatory message stating the repository has no code graph indexed yet and can be re-uploaded to enable graph traversal.
   - **`code_graph_traverse` modes (`direction`):**
     - `callers` (default, depth 1–5, default 2) — walks UP calls and React JSX renders (optionally filtered by `edge_kinds`).
     - `callees` — walks DOWN calls and React JSX renders (optionally filtered by `edge_kinds`).
     - `both` — callers and callees together.
     - `impact` (default depth 3) — blast radius expanding container members before walking incoming references.
     - `imports` / `importers` — module/file dependency graph in either direction.
     - `members` — direct `contains` children of a file, class, struct, interface, trait, or module.
     - `type_hierarchy` — `extends` and `implements` relationships.
     - Optional `include_code: true` fetches and appends matching source chunks from Qdrant via `RagService::fetch_chunks_by_node_ids` (capped at 10 nodes).
   - **`code_graph_path`:** Finds the shortest path (`max_depth` 1–8, default 5, optional `edge_kinds`) between `from` and `to`, formatting JSX render edges explicitly as `renders <ComponentName>`.

---

## 5. Backwards Compatibility

- **Zero forced data migration:** Existing Qdrant collections and embedded repositories keep working without wiping or re-indexing.
- **Additive SQLite migration:** `0004_code_graph.sql` only adds new tables and indexes; existing tables are untouched.
- **Additive Qdrant index:** `node_id` keyword index is created safely alongside existing indexes at startup.
- **Graceful legacy degradation:**
  - Chunks embedded before v1.0.0 simply lack `node_id`; `format_rag_response_with_graph` omits `Node ID:`, `Graph:`, and the traversal footer tip for those results.
  - Calling `code_graph_traverse` or `code_graph_path` against a repository that has not been re-uploaded returns a clear message prompting a re-upload rather than failing silently.
  - Re-uploading any existing repository ZIP replaces its Qdrant vectors and builds its SQLite code graph automatically.

---

## 6. Inventory of Added & Modified Files

### New Files
| Path | Role |
| --- | --- |
| `src-tauri/migrations/0004_code_graph.sql` | SQLite code knowledge graph schema (5 tables, 12 indexes) |
| `src-tauri/src/services/graph/mod.rs` | `GraphService` public facade, `match_chunk_node`, and unit/integration tests |
| `src-tauri/src/services/graph/types.rs` | `NodeKind`, `EdgeKind`, `EdgeProvenance`, `RefStatus`, graph DTOs |
| `src-tauri/src/services/graph/ids.rs` | Deterministic repo-scoped `file_node_id` and SHA-256 `node_id` helpers |
| `src-tauri/src/services/graph/store.rs` | `GraphStore` SQLite CRUD, `json_each` batched queries, incoming-edge snapshot, failed-ref retry |
| `src-tauri/src/services/graph/traverse.rs` | `GraphTraverser` level-batched BFS, callers/callees, impact radius, type hierarchy, shortest path |
| `src-tauri/src/services/graph/extract/mod.rs` | Tree-sitter extraction dispatcher and `ExtractContext` |
| `src-tauri/src/services/graph/extract/ts_js_react.rs` | TypeScript / JavaScript / React JSX graph extractor |
| `src-tauri/src/services/graph/extract/rust_lang.rs` | Rust graph extractor |
| `src-tauri/src/services/graph/extract/python.rs` | Python graph extractor |
| `src-tauri/src/services/graph/extract/java_cs.rs` | Java & C# graph extractors |
| `src-tauri/src/services/graph/extract/c_cpp.rs` | C & C++ graph extractor |
| `src-tauri/src/services/graph/resolve/mod.rs` | `ResolutionIndex`, `resolve_repo`, `resolve_file_incremental` |
| `src-tauri/src/services/graph/resolve/imports.rs` | Cross-file import path & symbol resolver |
| `src-tauri/src/services/graph/resolve/jsx.rs` | React `<Child />` JSX render edge synthesizer |
| `src-tauri/src/services/graph/resolve/name_match.rs` | Same-file, class-member, and kind-gated proximity name matcher |
| `src-tauri/src/mcp/graph_tools.rs` | `code_graph_traverse` & `code_graph_path` schemas, repo scoping, execution, and formatting |
| `documentation/graph_plan.md` | Original design blueprint and 4-phase implementation checklist |
| `documentation/code_graph_architecture.md` | This architecture and execution-flow reference |

### Modified Files
| Path | Change Summary |
| --- | --- |
| `src-tauri/src/qdrant.rs` | Added `("codebase", "node_id", FieldType::Keyword, false)` to `PAYLOAD_INDEXES` |
| `src-tauri/src/db/mod.rs` | Added schema test assertions for the 5 `graph_*` tables |
| `src-tauri/src/lib.rs` | Passed `pool.clone()` into `IngestionService::new` |
| `src-tauri/src/services/mod.rs` | Exported `pub mod graph` |
| `src-tauri/src/services/ingestion_service.rs` | Wired `GraphService` into `process_zip_upload`, `process_code_file_upload`, and `ingest_file` (extraction, chunk `node_id`/`start_line`/`end_line` stamping, repo & incremental resolution) |
| `src-tauri/src/services/rag/mod.rs` | Added `RagService::fetch_chunks_by_node_ids` for `include_code: true` |
| `src-tauri/src/controllers/data.rs` | Synced graph deletion into `delete_repo`, `delete_document`, and `clear_user_collection` |
| `src-tauri/src/services/job_cleanup.rs` | Synced partial graph rollback into `cleanup_failed_job` / `cleanup_cancelled_job` (`cleanup_zip`, `cleanup_single_file`) |
| `src-tauri/src/worker/mod.rs` | Passed SQLite `pool` to `cleanup_failed_job` |
| `src-tauri/src/mcp/mod.rs` | Registered `mod graph_tools` |
| `src-tauri/src/mcp/handler.rs` | Updated `get_info` handshake instructions, exposed graph tools in `list_tools`, dispatched graph calls and enriched search results with degree summaries in `call_tool` |
| `src-tauri/src/mcp/format.rs` | Added `format_rag_response_with_graph` printing line spans, `Node ID`, `Graph:` counts, and traversal tip |
| `package.json`, `package-lock.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `src-tauri/tauri.conf.json` | Bumped application version from `0.2.5` to `1.0.0` |
