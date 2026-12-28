# mcp-nano Agent Instructions

`mcp-nano` is the native desktop Rust rewrite of VectorFlow. It is a Tauri 2
application with a React/TypeScript frontend and a Rust backend. The goal is a
local-only application with no Docker, Python, or runtime network dependency
after installation.

## Sources Of Truth

- Implementation architecture and migration decisions:
  `documentation/rust_rewrite.md`.
- Behavioral reference for features being ported:
  `/home/chris/git/VectorFlowDocker`.
- Do not copy the original Python/FastAPI deployment architecture into this
  repository. Translate its observable behavior into the native architecture
  described in the rewrite plan.
- When the two sources differ, follow `documentation/rust_rewrite.md` for
  architecture and use VectorFlow to determine feature semantics, validation,
  response shapes, data relationships, and edge cases.

## Project Layout

| Path | Purpose |
| --- | --- |
| `src/` | Ported React 19, TypeScript, Vite, and Tailwind frontend. |
| `src/utils/apicalls.ts` | The sole UI-to-backend boundary: typed Tauri `invoke()` calls. |
| `src/types/` | TypeScript request and response contracts used by the UI. |
| `src-tauri/src/controllers/` | Thin `#[tauri::command]` wrappers over Rust core services. |
| `src-tauri/src/controllers/debug.rs` | `#[cfg(debug_assertions)]` shared scenario helpers (spawn_qdrant, load_embedders, cosine, etc.) used by integration tests in `src-tauri/tests/`. Stripped from release builds. |
| `src-tauri/src/models/` | Serde request, response, business, and future SQLite entity types. |
| `src-tauri/src/services/` | Core business logic: `embedders/` (dense, reranker, BM25), `embedder_state.rs`, `qdrant_service.rs`, `ingestion_service.rs`. |
| `src-tauri/src/db/` | SQLite pool setup and access; migrations in `src-tauri/migrations/`. |
| `src-tauri/src/worker/` | Background job worker: poll loop, `TaskRegistry`, async `ProgressCallback`. |
| `src-tauri/src/qdrant.rs` | Qdrant sidecar lifecycle, client connect/retry, and startup collection/index init. |
| `src-tauri/tests/` | Integration tests (separate crates; see Testing table for counts and skip-safe external deps). `common/mod.rs` re-exports `controllers::debug`. |

## Current Status

- The frontend and its 27-command IPC surface are ported and fully wired.
- Qdrant startup is wired: `setup()` spawns the sidecar, then a background task
  connects with retry, ensures the `codebase`/`general` collections (dense 384
  Cosine + sparse BM25 vectors) and payload indexes exist, and registers
  `QdrantState` in Tauri managed state.
- SQLite is wired: `setup()` spawns `db::init`, which opens
  `app_local_data_dir()/app.db` (foreign keys on), runs the sqlx migrations in
  `src-tauri/migrations/`, and registers `DbState` in Tauri managed state. The
  schema mirrors the VectorFlow tables (`file_metadata`, `job_status`,
  `mcp_servers`, `tool_definitions`, `tool_code_search`,
  `tool_document_search`) with all `user_id` columns and indexes dropped for
  single-user local mode.
- All ingestion paths (zip, documents, code files, website crawl/embed), the
  RAG query pipeline (dense + BM25 hybrid, rerank), MCP tool config + dynamic
  streamable-HTTP endpoint, and the background worker are implemented.
- The command surface is exactly the documented 27-command contract in
  `rust_rewrite.md`; commands the plan excluded (`get_collections`,
  `get_metadata_keys`, `get_embedders_status`, `get_all_jobs`, `retry_job`,
  `delete_pending_jobs`, `delete_all_jobs`, `get_worker_status`,
  `update_mcp_server`, `toggle_mcp_server`) are intentionally not registered.
- Known frontend gap: browser-only dev has no `invoke()` mock (`npm run dev`
  outside Tauri fails on Tauri API calls); the vitest suite mocks
  `@tauri-apps/api/event`/`core` and `@/icons` instead.

## Architecture Rules

- The React application communicates with Rust only through
  `src/utils/apicalls.ts` and Tauri `invoke()`. Do not add a local REST API for
  UI operations or reintroduce `/api/` fetch calls.
- Keep controller commands thin. Put reusable business logic in the relevant
  core module and have Tauri commands call it.
- Preserve the established IPC contract: command names are snake_case; JS
  invokes them with camelCase arguments; Rust responses serialize snake_case
  fields matching the existing TypeScript interfaces.
- Tauri commands should return `Result<T, String>` so UI failures reject with a
  useful message.
- Use SQLite for metadata, jobs, MCP configuration, and file registry data.
  Use Qdrant only for vectors and vector payloads.
- Persist application data only in the OS-standard app data directory, never in
  the repository or temporary working directory.
- Qdrant is a bundled Tauri sidecar configured with `QDRANT__*` environment
  variables. Do not depend on an externally installed Qdrant server.
- The only HTTP listener is the localhost-bound MCP endpoint at `/mcp`.
  It must bind to `127.0.0.1`, not a public interface.
- MCP tools are dynamic per `server_id`; expose only active tools belonging to
  an active server, and execute them through the shared RAG pipeline.

## Behavior Parity

- Treat the original app as a behavioral specification, especially its
  `vector-flow/src/webapi/routers/`, `src/query/`, `src/embedding/`,
  `src/data/`, and `src/mcp/protocol.py` modules.
- Preserve user-visible request validation, default values, job states,
  metadata/filter semantics, MCP tool scope behavior, and response envelopes
  unless the rewrite plan explicitly changes them.
- The desktop app is single-user local mode. Do not add remote authentication,
  billing, legacy user-ID route aliases, or unused FastAPI endpoints.
- Do not transfer Python implementation details directly. Use idiomatic Rust,
  `serde`, `sqlx`, `tokio`, and the crates already selected in `Cargo.toml`.

## Implementation Notes

- Load bundled ONNX model resources (`model.onnx` + `tokenizer.json`) from disk
  via ONNX Runtime (`ort`); do not use `include_bytes!` or compile model data
  into the executable.
- GPU is optional and OS-specific: Linux uses the `cuda` feature (CUDA ≥ 12.8 +
  cuDNN ≥ 9); Windows uses `directml` (no CUDA toolkit). Convenience feature
  `gpu` enables both; runtime picks the EP for the current OS and falls back to
  CPU. Force CPU with `MCP_NANO_DEVICE=cpu`.
- The worker claims SQLite jobs with `BEGIN IMMEDIATE` and `RETURNING`, limits
  concurrency to two jobs, and resets interrupted running jobs to pending on
  shutdown as specified in the rewrite plan.
- For Tauri uploads, use native drag-drop paths or the dialog plugin. Do not
  serialize file contents over IPC.
- Keep external resource directories and platform-specific Qdrant binaries out
  of git as specified by the plan.

## Testing

Rust tests follow the standard Rust split: unit tests live inline next to
the code they test (inside `#[cfg(test)] mod tests` in each `src/` file);
integration tests live in `src-tauri/tests/` as separate crates that see
only the library's public API.

### Test layout

| Location | Type | Count | External deps |
| --- | --- | --- | --- |
| `src-tauri/src/**/mod tests` | Unit (inline) | 157 | None (temp SQLite in-process) |
| `src-tauri/tests/code_chunker.rs` | Integration (tree-sitter chunkers) | 20 | None |
| `src-tauri/tests/data_management.rs` | Integration (SQLite metadata) | 8 | None |
| `src-tauri/tests/document_loaders.rs` | Integration (loaders) | 7 | None |
| `src-tauri/tests/embedder_models.rs` | Integration | 6 | `resources/models/` files on disk (skip-safe) |
| `src-tauri/tests/mcp_config.rs` | Integration (MCP CRUD) | 8 | None |
| `src-tauri/tests/mcp_endpoint.rs` | Integration (HTTP MCP) | 2 | None |
| `src-tauri/tests/qdrant_e2e.rs` | Integration (E2E) | 2 `#[ignore]` | Bundled Qdrant binary + downloaded models |
| `src-tauri/tests/rag_response.rs` | Integration (formatting) | 2 | None |
| `src-tauri/tests/website.rs` | Integration (crawler) | 10 | Live network for one E2E test |
| `src-tauri/tests/common/mod.rs` | Shared helpers | — | Re-exports `controllers::debug` |

### Shared scenario helpers

`src-tauri/src/controllers/debug.rs` holds the single source of truth for
helpers used by integration tests (`spawn_qdrant`, `ChildGuard`,
`load_embedders`, `dense_ready`, `reranker_ready`, `open_sqlite_pool`,
`create_test_collection`, `cosine`). It is gated by
`#[cfg(debug_assertions)]` so it is stripped from release builds, and
re-exported into the `tests/` crates via `tests/common/mod.rs`. Do not
copy-paste these helpers into individual test files; extend `debug.rs`
instead.

### Public API for tests

`src-tauri/src/lib.rs` exposes all backend modules as `pub mod`
(`controllers`, `db`, `models`, `services`, `worker`, `qdrant`) so that
integration test crates can import `mcp_nano_lib::services::*` etc. Keep
these `pub`; do not re-narrow them.

### Commands

```bash
# Unit tests (inline, no external deps)
cargo test --manifest-path src-tauri/Cargo.toml --lib

# Integration tests — embedder model tests run/skip, Qdrant E2E ignored
cargo test --manifest-path src-tauri/Cargo.toml --tests

# Qdrant E2E — requires bundled binary + downloaded models
cargo test --manifest-path src-tauri/Cargo.toml --tests -- --ignored
```

Model files are fetched by `src-tauri/scripts/download-models.sh` into
`src-tauri/resources/models/` (gitignored). The 6 embedder model tests
silently skip if the files are absent; the 2 Qdrant E2E tests are
`#[ignore]`'d and require `binaries/qdrant-x86_64-unknown-linux-gnu`.

## Development And Verification

```bash
npm run lint
npm run build
npm run test
cargo check --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo test --manifest-path src-tauri/Cargo.toml --tests
cargo test --manifest-path src-tauri/Cargo.toml --tests -- --ignored

# Clippy (matches CI; run both before finishing Rust changes)
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets --features cuda -- -D warnings

npm run tauri dev
```

- Run the focused checks affected by a change. Run both frontend and Rust checks
  for cross-boundary contract changes.
- Always run both Clippy commands above before declaring Rust work complete;
  `cargo test` and `cargo check` do not replace Clippy. CI runs Clippy with
  `-D warnings` for both default features and `--features cuda`, and the CUDA
  check must pass even on CPU-only machines. A PR previously failed CI because
  local checks omitted Clippy: `clippy::neg_cmp_op_on_partial_ord` rejected the
  float pattern `!(x > threshold)` (use an explicit `!x.is_finite() || x <=
  threshold` check), and `clippy::items_after_test_module` required moving a
  `#[cfg(test)] mod tests` block to the end of the file after all helper
  functions.
- Frontend tests live in `src/test/` (vitest). `tsconfig.json` excludes
  `src/test` from `tsc -b` type-checking, matching the pre-move behavior;
  several test files have latent type errors if that exclusion is ever
  removed.
- Do not modify the original VectorFlow repository while using it as reference.
- Keep changes small, idiomatic, and focused. Avoid speculative compatibility
  layers, unnecessary abstractions, and comments that merely restate code.
