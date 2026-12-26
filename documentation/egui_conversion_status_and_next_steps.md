# mcp-nano — Pure-Rust `egui` Conversion Status & Next Steps

**Baseline commit:** `8f37e67` (`initial try of pure rust UI`)  
**Companion plan:** `documentation/egui_rewrite_plan.md`

---

## 1. What Has Been Done

### Phase 0 — React Testing, Positioning Contracts & Design Extraction
- Added `@playwright/test` (`playwright.config.ts`) targeting the Vite dev server on `http://localhost:18674` using system Chrome.
- Built a browser Tauri IPC mock harness (`e2e/mocks/tauri.ts`) supporting `invoke`, live events (`backend_status`, `job_queued`, `job_progress`, `job_finished`, `job_failed`, `job_cancelled`, `crawl_progress`), dialog `open`, and synthetic `tauri://drag-drop` events.
- Wrote 9 Playwright suites (`e2e/tests/01_shell_and_navigation.spec.ts` through `09_splashscreen.spec.ts`) covering shell geometry (`225px` sidebar, `64px` header), right-aligned header controls, drag-and-drop hover bounds and validation, monotonic progress bar advancement, centered modals, Data Management, Fetch Context, MCP pages, Settings, and Splashscreen.
- Fixed a real async listener cleanup race discovered by Playwright in `src/hooks/use-local-upload.ts` (missing `cancelled` guard on `onDragDropEvent`).
- Extracted `e2e/baselines/design-spec.json` (exact computed sRGB hex tokens for Light/Dark mode, `.logo-block-1..9`, and shell bounding boxes) and captured golden PNG screenshots in `e2e/baselines/{light,dark}/` and `e2e/baselines/splashscreen.png`.
- Verified before cutover: **20/20 Playwright tests** and **47/47 Vitest tests** passed.

### Phase 1 — Decoupled Pure-Rust Backend & Tauri Removal
- Created `src-tauri/src/runtime/`:
  - `paths.rs`: OS local data directory via `dirs`, `MCP_NANO_DATA_DIR` env override, and paths for SQLite, Qdrant storage, uploads, logs, and `ui_prefs.json`.
  - `backend.rs`: Tauri-free `BackendRuntime` owning the Tokio runtime, `InstanceLock`, Qdrant sidecar lifecycle, SQLite pool, ONNX `EmbedderState`, `RagService`, Axum `/mcp` server, background worker, `AppEvent` broadcast channel, UI wakeup callback, and all async backend operations (RAG, jobs, data, MCP config, website crawl/embed).
- Added Tauri-free helpers in:
  - `src-tauri/src/db/mod.rs` (`init_at_path`)
  - `src-tauri/src/qdrant.rs` (`lock_data_dir_path`, `start_with_data_dir`, `shutdown_child`)
  - `src-tauri/src/worker/progress.rs` (`JobEventSink`, `progress_for_job_with_sink`)
  - `src-tauri/src/worker/mod.rs` (`start_with_sink`)
  - `src-tauri/src/services/embedder_state.rs` (`default_models_dir` with `MCP_NANO_MODELS_DIR` override)
- Removed **all** Tauri code and crates:
  - Deleted `src-tauri/src/controllers/{data,graph,jobs,mcpconfig,rag,website}.rs`, `src-tauri/build.rs`, and `src-tauri/tauri.conf.json`.
  - Removed `tauri`, `tauri-build`, `tauri-plugin-dialog`, and `tauri-plugin-single-instance` from `src-tauri/Cargo.toml`.
  - Kept `src-tauri/src/controllers/debug.rs` as pure Rust so all existing integration tests continue working without churn.
  - Added `dirs`, `rfd` (`gtk3` feature), and `image` (`png` feature) to `src-tauri/Cargo.toml` and enabled `egui_kittest` `features = ["wgpu"]` for dev tests.
  - Replaced `src-tauri/src/lib.rs` and `src-tauri/src/main.rs` with pure-Rust `eframe` startup (`run_native_app()`).
  - Added `src-tauri/Packager.toml` for `cargo-packager` (`.deb`, `.AppImage`, `.msi`).

### Phase 2 & 3 — Native `egui` UI & Separate Code Graph Window (`src-tauri/src/ui/`)
- **`theme.rs`**: Exact Light/Dark `ThemePalette` mapped from `e2e/baselines/design-spec.json`, `UiPrefs` persisted to `ui_prefs.json`, and layout constants (`225px` sidebar, `64px` header, container max-widths).
- **`splash.rs`**: Native `600×440` pixel-art rocket, dual-layer scrolling starfield, flickering flame, and `LOADING...` cycling dots while `BackendRuntime` initializes (`min 3.5s`, `10s` timeout).
- **`shell.rs`**: Left sidebar (`BlockLogo`, `Dashboard`, divider, `Embed`/`Query`/`MCP` groups with gold left accent bar and indented sub-items, divider, `Code Graph` button), `64px` top header (`EmbeddingDeviceBadge`, theme toggle, `Local` account menu → `Settings`), and conditional `BackendStatusBanner`.
- **Reusable widgets (`ui/widgets/`)**: `block_logo.rs` (exact 7×5 matrix), `icons.rs` (DPI-sharp `Painter` vector icons for sidebar navigation), `card.rs`, `badges.rs`, `step_indicator.rs`, `number_stepper.rs`, `modal.rs`, `progress_bar.rs`, `dropzone.rs` (native `hovered_files`/`dropped_files` + `rfd` file picker), `json_tree.rs`, and `expand_card.rs`.
- **All 8 pages (`ui/pages/`)**: `dashboard.rs`, `upload_files.rs` (3-step wizard + `JobStatusPanel`/`JobStatusRow` monotonic progress + cancel modal), `data_management.rs`, `fetch_context.rs`, `mcp_create.rs`, `mcp_manage.rs`, `mcp_connect.rs`, and `settings.rs`.
- **Separate Code Graph window**: Opened via `ctx.show_viewport_deferred` sharing `GraphService`, Tokio runtime, and optional Qdrant client in-process with zero subprocess IPC.
- **`state.rs`**: `BackendClient` trait separating `RealBackendClient` from `MockBackendClient` so tests exercise the exact production UI code path.
- Updated `README.md` and `agents.md` for pure-Rust commands.

### Verification Results (Zero Tauri Dependencies, Zero Compiler Warnings)
- `cargo check --manifest-path src-tauri/Cargo.toml`: **passed**
- **Tier 1 (`cargo test --manifest-path src-tauri/Cargo.toml --lib`)**: **307 passed, 0 failed** (includes all 9 headless `egui_kittest` UI/geometry tests: `t01`–`t09`)
- **Integration tests (`cargo test --manifest-path src-tauri/Cargo.toml --tests`)**: **all suites passed, 0 failed**
- **Tier 2 (`ui::tests::render_wgpu_visual_snapshots -- --ignored`)**: **passed**, rendered Light/Dark PNGs to `e2e/baselines/egui_{light,dark}/` and `e2e/baselines/egui_splashscreen.png`
- **Tier 3 (`egui_full_e2e -- --ignored`)**: **passed in 3.9s** (real Qdrant + SQLite + ONNX models + Axum `/mcp` + `egui` UI: booted backend, uploaded real `.zip` repo, completed indexing, verified repo in Data Management, executed live hybrid RAG query)
- **Tier 4 (`xvfb-run -a cargo test --manifest-path src-tauri/Cargo.toml --test binary_smoke -- --ignored`)**: **passed in 4.1s** (real compiled `mcp-nano` binary detected RTX 3090 `wgpu`, loaded ONNX models, bound MCP on `127.0.0.1:18651`, held single-instance lock, exited cleanly on `SIGTERM`)

---

## 2. How to Build & Run

```bash
# Dev (CPU / GPU)
cargo run --manifest-path src-tauri/Cargo.toml
cargo run --manifest-path src-tauri/Cargo.toml --features gpu

# Release (CPU / GPU)
cargo build --manifest-path src-tauri/Cargo.toml --release
cargo build --manifest-path src-tauri/Cargo.toml --release --features gpu

# Tests
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo test --manifest-path src-tauri/Cargo.toml --tests
cargo test --manifest-path src-tauri/Cargo.toml --lib ui::tests::render_wgpu_visual_snapshots -- --ignored
cargo test --manifest-path src-tauri/Cargo.toml --test egui_full_e2e -- --ignored
xvfb-run -a cargo test --manifest-path src-tauri/Cargo.toml --test binary_smoke -- --ignored
```

---

## 3. Next Steps to Refine

### High Priority — Visual & UX Parity Polish
1. **Side-by-side audit of all remaining pages** against `e2e/baselines/{light,dark}/`:
   - Only `dashboard` and `splashscreen` were visually reviewed so far. Compare `upload_step1`, `upload_dropzone_progress`, `data_management`, `fetch_context`, `mcp_create`, `mcp_manage`, `mcp_connect`, and `settings` in both Light and Dark modes.
   - Add a `upload_dropzone_progress` snapshot (with active progress bar + queued/completed rows + dropped file list) and modal snapshots to `render_wgpu_visual_snapshots`.
2. **Tighten minor visual details already noticed on Dashboard:**
   - Fix the header `GPU` pill width so it tightly hugs `• GPU` instead of stretching (`ui.set_max_width` still expands in `right_to_left` layout; render the pill inside a fixed/intrinsic `egui::Frame` or `ui.allocate_ui`).
   - Add a crisp **theme icon** (sun/moon via `icons::icon_theme`, already implemented in `ui/widgets/icons.rs`) and **user circle icon** + chevron in the header instead of the text labels `"Light"`/`"Dark"` and `"Local"`.
   - Add card icons inside Getting Started (`Database`, `Search`, `Plug`), Overview stat cards (`Code2`, `FileText`, `Server`, `Wrench`), `Dropzone`, and `Code Graph` external-link indicator via `ui/widgets/icons.rs` (or an embedded Lucide `.ttf` font).
   - Add subtle drop shadows on Light mode cards and dashed border rendering on `Dropzone` (currently solid `2px` border).
   - Ensure the `Welcome to MCP Nano` heading is bold (it appeared regular weight in the initial `egui` snapshot) and adjust font weights/sizes (`Ubuntu-Medium`/`Inter` or bold font family) to match the React typography.
   - Fix the Overview `Documents` count discrepancy in the mock test (`3` vs `4` in Playwright because `sampleWebsites` has 2 items in Playwright vs 1 in `MockBackendClient`).
3. **Polish interactive edge cases:**
   - **Splashscreen window sizing/chrome**: Start the native OS window at `600×440` frameless/centered during splash and resize/show decorations to `1100×950` on transition (currently it renders the splash inside the `1100×950` main window).
   - **Drag-and-drop visual feedback & pixel tests**: Add an `egui_kittest` test that injects `egui::RawInput` with `hovered_files` / `dropped_files` + `pointer_pos` inside vs. outside the dropzone rect to verify hover glow and drop hit-testing through the actual `egui` widget (not just `upload.add_paths(...)`).
   - **Progress bar geometry assertion**: Assert in `t04` that `fill_rect.width() / track_rect.width()` matches `percent / 100.0` closely (e.g., `60%` → `0.58..=0.62`).
   - **Account menu click-outside close**: Currently closes on `Escape` and clicking `Local` or `Settings`; add click-outside dismissal matching React's `Dropdown`.
   - **Website `PathTreeList` parity**: `upload_files.rs` currently renders crawled URLs as a flat checkbox list; port the collapsible domain/path tree from `src/components/uploadfiles/PathTreeList.tsx`.
   - **MCP `ToolWizard` edit/add scope pickers**: `mcp_manage.rs` add/edit form currently edits name, description, and max chunks; add repo/group/website scope checkboxes (matching `McpCreate` step 2) and auto-dismiss the `"Tool saved!"` banner after 4 seconds.
   - **`FetchContext` & `DataManagement` polish**: Add `FilterSelect` searchable dropdown for large repo/group lists, full table columns (Type, Size, Date) in `DataManagement`, and `McpConnect` auto-scroll / wrapping for long TOML/JSON snippets.

### Medium Priority — Native OS Integration & Hardening
4. **Restore full production logging & crash breadcrumbs**: Port the rotating `flexi_logger` + panic hook (`last-panic.log`, `ingest-current.txt`) into `src-tauri/src/lib.rs`'s `init_logging`.
5. **Graceful Unix signal handling (`SIGTERM`/`SIGINT`/`SIGHUP`)**: Ensure `BackendRuntime::shutdown()` runs cleanly on signal in `main.rs` so Qdrant shuts down promptly and resets running SQLite jobs to `PENDING` (verify zero orphan `qdrant` processes in `binary_smoke.rs`).
6. **Windows single-instance & console/window behavior**: Verify `build-windows.ps1` and `windows_subsystem = "windows"`, plus `rfd` file picker and `wgpu` rendering on Windows (DirectML GPU feature too).
7. **Separate Code Graph window verification**: Test opening `Code Graph` from the sidebar and `Open in Graph` from `FetchContext` interactively (including `Focus` on an already-open window, `wgpu` shader rendering, and closing the main window while Code Graph is open).
8. **CI/CD & Packaging (`cargo-packager`):**
   - Update `.github/workflows/release.yml` to build and package with pure Cargo + `cargo-packager` instead of `npm` / Tauri CLI.
   - Verify `Packager.toml` produces working `.deb`, `.AppImage` (Linux), and `.msi` (Windows) installers with bundled `qdrant` and `models/` resolved properly outside `cargo run`.
   - Consider moving the Rust crate from `src-tauri/` to the repo root (optional, update paths in `Packager.toml`, `imports.rs`, `embedder_state.rs`, and `build-windows.ps1`).

### Low Priority — Final Repo Cleanup
9. **Remove retired React/Node/Vite/Tailwind files** once you have verified everything interactively:
   - `src/`, `public/`, `dist/`, `node_modules/`, `package.json`, `package-lock.json`, `vite.config.ts`, `vitest.config.ts`, `eslint.config.js`, `tsconfig*.json`, `components.json`, `index.html`, `playwright.config.ts`, and `e2e/{mocks,tests,scripts}/`.
   - Keep `e2e/baselines/` (or move into `snapshots/` / `documentation/`) if you want to retain the historical visual reference PNGs and `design-spec.json`.
10. **Clean up unused dependencies in `src-tauri/Cargo.toml`**: Check if `rfd` should use `xdg-portal` on Linux now that `tauri-plugin-dialog`/`gtk3` is gone, and check whether `flexi_logger` / `libloading` / `portpicker` are still all needed.
11. **Expand `egui_full_e2e.rs`** to also cover MCP server/tool creation + real HTTP `tools/call` against `127.0.0.1:{mcp_port}/mcp`, followed by deleting the repo via the Data Management modal and asserting removal from SQLite and Qdrant.
