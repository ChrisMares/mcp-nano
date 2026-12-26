# mcp-nano — React to Native Rust (`egui`) Conversion Plan

## Goals & Locked Decisions

1. **Full native Rust UI in `egui` (`eframe` + `wgpu`):** Convert the entire React/TypeScript frontend (`src/` and `public/splashscreen.html`) to native Rust using `eframe` / `egui` (already pinned at `0.38.1` in `src-tauri/Cargo.toml`).
2. **Drop Tauri completely:** Eliminate Tauri, OS WebView (`webkit2gtk` / WebView2), Node.js, npm, Vite, and Tailwind once feature and visual parity are verified.
3. **Thorough React testing & positioning baselines first (`@playwright/test` + Vitest):** Lock down real-browser layout/positioning invariants, visual screenshots, design tokens, and full interaction tests on the React app before porting any screen.
4. **Code Graph stays in a separate window:** Keep `src-tauri/src/graph_viewer/` opening in a separate native OS window (migrated to an in-process `egui` deferred viewport via `ctx.show_viewport_deferred`, eliminating subprocess spawn and IPC).
5. **Comprehensive automated testing of the real finished native app:** Verify the finished Rust executable across four automated layers—headless UI/positioning tests, real `wgpu` visual snapshots, full-stack UI + real Qdrant/SQLite/ONNX/MCP E2E tests, and compiled-binary black-box process/window tests.

---

## Current Application Inventory (Port Scope)

### Windows & Shell
- **Splashscreen (`public/splashscreen.html`):** `600×440`, frameless, centered, always-on-top, black background, dual-layer scrolling starfield, hovering pixel-art rocket, flickering flame, drifting exhaust puffs, `LOADING...` cycling dots; stays visible for a minimum of `3.5s` (or up to `10s` timeout) until `qdrant_ready && db_ready && embedders_ready` (or `qdrant_error`).
- **Main Window (`src-tauri/tauri.conf.json`, `AppLayout.tsx`):** `1100×950` default.
  - `AppSidebar.tsx`: fixed `225px` width on the left; `BlockLogo` card at top, `Dashboard` highlighted nav item + divider, `Embed` (`Upload Files`, `Data Management`), `Query` (`Fetch Context`), `MCP` (`Create`, `Manage`, `Connect`), divider, `Code Graph` button (opens separate window) + inline error display.
  - `AppHeader.tsx`: fixed `64px` (`h-16`) height at top right of sidebar; right-aligned controls in order: `EmbeddingDeviceBadge` → `ThemeToggleButton` → `UserDropdown` (with `Local` header and `Settings` link).
  - `BackendStatusBanner.tsx`: conditional banner directly below header when backend is starting or in error; hidden once Qdrant, SQLite, embedders, and worker are all ready.
  - Main content area: scrollable viewport with `16px` (`p-4`) padding.

### Pages (8 Routes)
1. **Dashboard (`/dashboard`, `Dashboard.tsx`):** Welcome card, 3-column Getting Started grid (steps 2 & 3 disabled with `"Embed data first"` hint when no repos/documents exist), Overview stat cards (`Repositories`, `Documents`, `MCP Servers`, `MCP Tools`) linking to Data Management / MCP Manage.
2. **Upload Files (`/embed/upload`, `UploadFiles.tsx`):** 3-step wizard (`StepIndicator`) with 3 branches:
   - *Codebase* (`ConfigureCodeStep` → zip or individual repo mode via `NamePicker` → `UploadStep` with `Code files only` and `Filter out test files` checkboxes + `Dropzone`).
   - *Documents* (`ConfigureDocsStep` with `NamePicker` for existing/new group → `UploadStep` + `Dropzone`).
   - *Website* (`ConfigureWebsiteStep` with URL, depth, same-domain, render-JS, chunk size/overlap, live crawl progress & cancel → `WebsiteProcessingStep` with collapsible `PathTreeList`, selection, embed trigger, start another).
   - Persistent `JobStatusPanel` below the wizard (`JobStatusRow` with monotonic progress bar, queue position/spinner, message, and `Cancel job` confirmation modal; `JobStatusCompleteRow` for `FINISHED`/`FAILED`/`CANCELLED`).
3. **Data Management (`/embed/data`, `DataManagement.tsx`):** `max-w-[788px]`; Repos table, Documents grouped accordion (`default` sorted first, GUID prefix stripped, type/size/date), Websites grouped accordion (URL, chunk count); single-item delete confirmation modal and type-`'delete'`-to-confirm modal for collection clears and group deletes.
4. **Fetch Context (`/query/fetch`, `FetchContext.tsx`):** `max-w-3xl`; Collection radios (`codebase`/`general`), Semantic vs. Symbol mode segmented control (codebase only), multi-select `FilterSelect` (`Repos`/`Groups`), Symbol + Relation inputs (symbol mode), Query textarea, Results Limit slider (`5..100`, step `5`), `Expand callees` checkbox, `RagResultsPanel` (`JsonView` tree, `Open in Graph`, `Expand All`/`Collapse`, `Copy`).
5. **MCP Create (`/mcp/create`, `McpCreate.tsx`):** `max-w-2xl`; 3-step wizard (`ServerSelectStep` with regex/duplicate validation → `DataSelectStep` with `DataSelectList` for repos/groups/websites → `ToolDetailsStep` with name, description, `NumberStepper` max chunks, save → navigates to `/mcp/manage`).
6. **MCP Manage (`/mcp/manage`, `McpManage.tsx`):** `max-w-3xl`; `ExpandableCard` per server (auto-expands when exactly 1 server exists), `Connect` and `Delete` server actions, tool rows with inline `NumberStepper` (`1..50`) for Max Chunks, Enable/Disable toggle, Edit (`ToolWizard`), Delete tool modal, Add tool (`ToolWizard`), type-`'delete'` server modal.
7. **MCP Connect (`/mcp/connect`, `McpConnect.tsx`):** `max-w-3xl`; `ExpandableCard` per server (auto-expands when 1 server), `ConnectionInfoPanel` showing Server URL + 4 config snippets (Claude Desktop, OpenCode, VS Code, OpenAI Codex TOML) with per-block `Copy` / `Copied` buttons.
8. **Settings (`/settings`, `Settings.tsx`):** Application Version pill, per-model status rows (role, model name, GPU/CPU badge, `cpu_reason` fallback explanation), local storage paths (Qdrant, SQLite, Logs + formatted log size).

### Visual Assets & Styling
- **Theme Tokens (`src/index.css`):** Full Light (`:root`) and Dark (`.dark`) palettes defined in `oklch(...)`, including semantic, status (`success`, `warning`, `info`, `destructive`), brand (`brand-gold`, `brand-gold-bright`, `brand-cyan`, `brand-cyan-light`, `brand-surface`), and sidebar tokens.
- **Wordmark (`BlockLogo.tsx`):** 7×5 pixel-block grid (`viewBox="0 0 217 35"`) with 9 themed fill shades (`.logo-block-1`..`9`).
- **Icons:** ~30 `lucide-react` icons + 5 custom SVGs in `src/icons/` (`folder.svg`, `chat.svg`, `plug-in.svg`, `trash.svg`, `user-circle.svg`) + inline sun/moon/chevron/gear SVGs in `ThemeToggleButton.tsx` and `UserDropdown.tsx`.

---

## Phase 0: Thorough React Testing, Positioning Contracts & Visual Baselines

### Why Playwright + Vitest (and Not jsdom Alone)
The existing 14 Vitest tests (`src/test/`) run in `jsdom` with `css: false`, where `getBoundingClientRect()` always returns zeros and Tailwind styles are not computed. To test **real screen positioning, computed styles, drag-and-drop hit-testing, and visual appearance**, Playwright must render the live Vite app in Chromium.

Rather than brittle exact-pixel checks on text baselines (which differ slightly between Chromium and `egui` font rasterizers), Phase 0 establishes a **3-layer specification** that transfers cleanly to `egui`:

1. **Structural Geometry & Positioning Assertions** (fixed dimensions + relative spatial invariants + no-overlap checks).
2. **Extracted Design Token & Geometry Manifest (JSON)** (exact sRGB hex values converted from computed `oklch(...)` styles, font sizes/weights, radii, paddings, and bounding boxes).
3. **Golden Visual Screenshots** (Light & Dark mode at `1100×950` and `900×700` for every route and key state).

### Phase 0 Deliverables

#### 0.1 Browser Tauri IPC Mock Harness (`e2e/mocks/tauri.ts`)
- Add `@playwright/test` as a devDependency and configure `playwright.config.ts` to boot Vite (`npm run dev`, port `18674`) automatically.
- Inject `window.__TAURI_INTERNALS__` and `window.__TAURI_EVENT_PLUGIN_INTERNALS__` via `page.addInitScript()`:
  - Route all 32 Tauri commands (`src-tauri/src/lib.rs`) to deterministic, programmable mock handlers per test scenario.
  - Mock `@tauri-apps/plugin-dialog` (`open`) to return configured file paths.
  - Expose helpers on `window.__MOCK_TAURI__` so Playwright tests can emit live events (`backend_status`, `job_progress`, `crawl_progress`, and `tauri://drag-drop` with `{ type: "enter" | "over" | "leave" | "drop", position: { x, y }, paths }`).

#### 0.2 Playwright Layout, Positioning & Functional Suite (`e2e/tests/`)
Organize tests by screen/journey so each file maps 1-to-1 to a future `egui_kittest` module:

- **`01_shell_and_navigation.spec.ts`**:
  - Verify window layout at `1100×950` and `900×700`: sidebar left-pinned (`width === 225`), header top-pinned to the right of sidebar (`height === 64`, `left === 225`), `<main>` below header and right of sidebar with zero overlap.
  - Verify header controls are right-aligned in exact horizontal order: `EmbeddingDeviceBadge` → `ThemeToggleButton` → `UserDropdown`.
  - Verify `EmbeddingDeviceBadge` states (loading `…`, GPU green, CPU muted, CPU fallback amber + tooltip).
  - Verify `BackendStatusBanner` appears between header and `<main>` during startup/error and disappears when ready.
  - Verify sidebar vertical order (`BlockLogo` → `Dashboard` → divider → `Embed` / `Query` / `MCP` with indented sub-items → divider → `Code Graph`), active link styling, `Code Graph` invoke + error message, `ThemeToggleButton` light/dark toggle, and `UserDropdown` open/outside-click-close/navigate to `/settings`.
  - Verify all icons and `BlockLogo` render with non-zero visible bounding boxes.
- **`02_dashboard.spec.ts`**:
  - Verify Welcome card, 3-column Getting Started grid alignment (`row` on `1100×950`), disabled steps 2–3 when empty vs. enabled when data exists, and Overview stat card counts & navigation links.
- **`03_upload_wizard_and_dropzone.spec.ts`**:
  - Verify `StepIndicator` centered above step content and `wizardNav` with `Back` on left / `Next` on right.
  - Test all 3 wizard branches: Codebase (zip + individual with repo name validation), Documents (existing + new group), Website (URL, depth, options, live crawl progress, cancel crawl, URL tree selection, embed).
  - **Drag & drop tests**:
    - Compute the dropzone's real `getBoundingClientRect()`, emit `enter`/`over` inside bounds → assert active highlight classes & border; emit `over` outside bounds and `leave` → assert highlight clears.
    - Emit `drop` with `.zip` files in zip mode → assert file rows render inside dropzone; drop non-`.zip` in zip mode → assert invalid-type error and disabled Upload button.
    - Test mixing `.zip` + non-`.zip` auto-removal & warning message, `maxFiles` (10) limit, duplicate path deduplication, per-file `X` remove button, partial failure vs. full success → `"Upload More"` reset, and Browse/dialog picker fallback.
    - Verify `Code files only` and `Filter out test files` checkboxes are forwarded in `embeddingOptions`.
- **`04_job_progress_bar.spec.ts`**:
  - Verify `JobStatusPanel` renders directly beneath the upload wizard card.
  - Verify `JobStatusRow` horizontal alignment: status dot → filename → status label → flex progress track (`6px` height) → right-aligned `%` text → cancel `X` button.
  - Emit sequential `job_progress` events (`0% → 25% → 60% → 40% (stale) → 100%`): assert rendered fill bar width matches track width × percentage and **never rewinds** on stale lower values.
  - Verify `PENDING` queue position (`#2 of 5 in queue`) vs. spinner when null, status message truncation, `Cancel job` centered modal (Keep running vs. Confirm cancel vs. cancel error retry), and `JobStatusCompleteRow` states (`FINISHED`, `FAILED`, `CANCELLED`).
- **`05_data_management.spec.ts`**:
  - Verify `max-w-[788px]` container, Repos / Documents / Websites cards, empty states, `default` group sorted first, GUID prefix stripping, group expand/collapse, single-click delete modal centered in viewport, and type-`'delete'`-to-confirm modal (disabled until exact match, case-insensitive).
- **`06_fetch_context.spec.ts`**:
  - Verify `max-w-3xl` form, Collection radios (`codebase`/`general`), Semantic vs. Symbol segmented toggle, `FilterSelect` multi-select dropdown, Symbol + Relation fields, Results Limit slider (`5..100`, step `5`), `Expand callees` checkbox, `RagResultsPanel` JSON rendering, `Expand All`/`Collapse`, `Copy` → `Copied`, and `Open in Graph` button visibility & args.
- **`07_mcp_pages.spec.ts`**:
  - `McpCreate`: 3-step wizard, server name regex/duplicate validation, `DataSelectList` checkboxes & select-all/clear, `NumberStepper`, save & redirect to `/mcp/manage`.
  - `McpManage`: auto-expand single server, tool list layout, inline `NumberStepper` (`1..50`) saving max chunk limit, Enable/Disable toggle, Add/Edit `ToolWizard`, Delete tool modal, type-`'delete'` server modal.
  - `McpConnect`: auto-expand single server, `ConnectionInfoPanel` URL + 4 config snippets + per-section `Copy`/`Copied` clipboard verification.
- **`08_settings.spec.ts`**:
  - Verify Application Version, model status rows (GPU/CPU pill colors & `cpu_reason`), storage paths, and formatted log size.
- **`09_splashscreen.spec.ts`**:
  - Open `/splashscreen.html` at `600×440`, verify black background, starfield layers, centered rocket stage (`72×96`), `LOADING` text, and capture reference screenshot.

#### 0.3 Design Token & Geometry Manifest + Visual Golden Capture (`e2e/scripts/extract-design-spec.spec.ts`)
- Capture golden PNGs into `e2e/baselines/{light,dark}/` for every route and key state (modals, drag-active, progress bars, splashscreen) at `1100×950`.
- Extract `e2e/baselines/design-spec.json` directly from Chromium `getComputedStyle()` and `getBoundingClientRect()`:
  - Exact sRGB `#RRGGBB` / `rgba(...)` values for every CSS custom property in `src/index.css` (Light + Dark) and `.logo-block-1..9`.
  - Exact font sizes, line heights, weights, border radii, paddings, gaps, and key container dimensions.

#### 0.4 Fill Remaining Vitest Unit Test Gaps (`src/test/`)
- Add fast unit tests for `use-local-upload.ts`, `JobStatusRow.tsx` (progress bar & monotonic behavior) + `JobStatusCompleteRow.tsx`, `DataManagement.tsx`, `FetchContext.tsx`, `McpCreate.tsx`, `McpManage.tsx`, and `McpConnect.tsx`.

---

## Phase 1: Decouple Rust Core from Tauri (Side-by-Side Architecture)

Keep the existing Tauri + React app fully working while decoupling backend services from Tauri so both apps can share the exact same Rust core during migration.

### 1.1 Pure-Rust `BackendRuntime`
Refactor startup and shared state out of `src-tauri/src/lib.rs` into a Tauri-free runtime module (e.g., `src-tauri/src/runtime/`):
- **Path resolution (`paths.rs`):**
  - App data dir: `MCP_NANO_DATA_DIR` env override → OS standard local data dir via `dirs::data_local_dir()/mcp-nano` (matching `~/.local/share/mcp-nano` on Linux and `%LOCALAPPDATA%\mcp-nano` on Windows).
  - Models dir: dev `CARGO_MANIFEST_DIR/resources/models`, release executable-relative `models/` (or OS package resource path).
  - Qdrant sidecar binary: dev `CARGO_MANIFEST_DIR/binaries/qdrant-<target-triple>`, release next to executable (`qdrant` / `qdrant.exe`).
- **Event bus (`events.rs`):**
  - Replace `app.emit("backend_status" | "job_progress" | "crawl_progress", ...)` with a typed `tokio::sync::broadcast::Sender<AppEvent>` (and optional UI repaint notifier `Arc<dyn Fn() + Send + Sync>` calling `egui::Context::request_repaint()`).
- **Lifecycle (`runtime.rs`):**
  - Owns Tokio `Runtime`, `DbState` (`SqlitePool`), `QdrantChild` + `QdrantService`, `Arc<EmbedderState>`, `Arc<RagService>`, `Arc<IngestionService>`, `McpState`, `Worker` + `JobCancellation`, `WebsiteCrawlState`, `BackendStatus` (`Arc<RwLock<BackendStatus>>`), and `CancellationToken`.
  - Clean `shutdown()` method cancelling worker/MCP, resetting running jobs, and terminating Qdrant cleanly (with Unix `SIGTERM`/`SIGINT`/`SIGHUP` handler and Windows job-object teardown).
- **Direct Rust Service Facade:**
  - Ensure all 32 operations currently exposed in `controllers/` delegate to clean Rust methods on `BackendRuntime` / `services/` with zero `tauri::State` or `tauri::AppHandle` types in their signatures.

### 1.2 Dependency Mapping (Replacing Tauri & Web Stack)

| Current (Tauri + React) | Pure-Rust Replacement |
|---|---|
| `tauri` + OS WebView | `eframe 0.38.1` (`wgpu`, `accesskit`, `clipboard`, `default_fonts`, `x11`, `wayland`) |
| `tauri-plugin-dialog` | `rfd` (native OS file picker dialogs) |
| `tauri-plugin-single-instance` | `single-instance` crate + local focus socket (or lockfile + focus IPC) |
| `app.path().app_local_data_dir()` | `dirs` crate + `MCP_NANO_DATA_DIR` env override |
| `tauri-plugin-shell` / Qdrant sidecar | `std::process::Command` (already used in `qdrant.rs`) |
| `react-dropzone` / Tauri drag-drop | Native `egui` `ctx.input(|i| i.raw.hovered_files / dropped_files)` |
| `react-json-view-lite` | Custom recursive `JsonTreeView` (`CollapsingHeader` + syntax colors + Copy) |
| `lucide-react` + custom SVGs | Embedded Lucide `.ttf` icon font + `egui_extras` SVG loader for 5 custom SVGs |
| `BlockLogo.tsx` SVG | Custom `egui::Painter::rect_filled` widget |
| `public/splashscreen.html` | Native `egui` splash window / startup view painted with `Painter` |
| Tauri bundler (`.deb`/`.AppImage`/`.msi`) | `cargo-packager` |

### 1.3 Side-by-Side `eframe` Binary Target
- Add `src-tauri/src/ui/` and a binary target `src-tauri/src/bin/mcp_nano_egui.rs`.
- Both `npm run tauri dev` (old React app) and `cargo run --bin mcp_nano_egui` (new native app) run side-by-side against the same Rust backend until cutover.

---

## Phase 2: `egui` Design System, Assets, Splashscreen & App Shell

Build the shared UI foundation directly from Phase 0's `e2e/baselines/design-spec.json`:

1. **`ui/theme.rs` (`ThemePalette` — Light & Dark):**
   - Strongly typed `ThemePalette` struct with exact `Color32` sRGB values from `design-spec.json` (`background`, `foreground`, `card`, `primary`, `secondary`, `muted`, `muted_foreground`, `accent`, `destructive`, `border`, `input`, `success`, `warning`, `info`, `brand_gold`, `brand_gold_bright`, `brand_cyan`, `brand_cyan_light`, `sidebar`, `sidebar_border`, and `logo_blocks[1..=9]`).
   - `apply_to_ctx(&egui::Context)` configures `egui::Visuals`, rounding (`0.625rem` / `10px` cards, `6px` buttons/inputs), strokes, selection colors, and typography sizes.
   - Persist theme preference in a small JSON config file under `app_data_dir/ui_prefs.json` (matching `localStorage` behavior).
2. **`ui/icons.rs` & `ui/widgets/block_logo.rs`:**
   - Load embedded Lucide icon font into `egui::FontDefinitions` for crisp, DPI-independent, theme-tintable rendering of all ~30 Lucide icons.
   - Embed the 5 custom SVGs from `src/icons/` (and sun/moon icons) via `egui_extras::install_image_loaders` (or Painter paths).
   - Implement `BlockLogo` directly with `egui::Painter::rect_filled` using the exact 7×5 bitmap matrix from `BlockLogo.tsx` and the 9 Light/Dark palette shades.
3. **Reusable Widgets (`ui/widgets/`):**
   - `card.rs`: `Card` & `CardInner` frames matching border, rounding, padding, and subtle shadows.
   - `step_indicator.rs`: numbered step circles (active gold, completed green with check icon, pending muted), connecting lines, clickable completed/previous steps.
   - `custom_select.rs`: searchable/keyboard-navigable dropdown matching `CustomSelect.tsx`.
   - `number_stepper.rs`: compact `[-]` / value / `[+]` stepper with `min`/`max` clamping and disabled state.
   - `modal.rs`: centered modal overlay with dimmed viewport backdrop, Escape-to-close, single-click confirm variant, and type-`'delete'`-to-confirm variant.
   - `progress_bar.rs`: `6px`-tall rounded capsule track (`muted`) + smooth animated fill (`info`) + monotonic forward-only percentage guard + right-aligned percentage label.
   - `dropzone.rs`: dashed rounded container, hover highlight when `hovered_files` is non-empty and pointer is over the dropzone rect, click-to-browse via `rfd::AsyncFileDialog`, file rows with status/error/remove-`X`, `"Upload files"` / `"Upload More"` actions.
   - `json_tree.rs`: collapsible JSON tree viewer (`Expand All`, `Collapse`, `Copy`, syntax colors for Light & Dark).
   - `badges.rs`: `EmbeddingDeviceBadge` (loading / GPU / CPU / CPU fallback + hover tooltip), status dots, alerts (`alert_success`, `alert_error`).
4. **Native Splashscreen (`ui/splash.rs`):**
   - Frameless, centered `600×440` startup view/viewport painting the exact black starfield (far + near parallax layers), hovering pixel-art rocket (`8px` grid), flickering flame, drifting exhaust particles, and `LOADING...` dot cycle while `BackendRuntime` boots asynchronously.
   - Transitions cleanly to the `1100×950` main window after `min(3.5s)` + backend ready (or `10s` timeout).
5. **Main Shell (`ui/shell.rs`) & Separate Code Graph Window:**
   - `SidePanel::left("sidebar").exact_width(225.0)`
   - `TopBottomPanel::top("header").exact_height(64.0)`
   - Conditional `TopBottomPanel::top("backend_status_banner")`
   - `CentralPanel::default()` with `ScrollArea::vertical()` and `16.0` inner margin.
   - **Code Graph separate window:** Clicking `Code Graph` in the sidebar or `Open in Graph` in `RagResultsPanel` sets `graph_window_open = true` (and sends optional `{ repo, node_id }` focus target) and renders `GraphViewerApp` inside `ctx.show_viewport_deferred(ViewportId::from_hash_of("code_graph"), ViewportBuilder::default().with_title("MCP Nano — Code Graph").with_inner_size([1280.0, 840.0]), ...)`. Shares `GraphService`, Tokio runtime, and theme directly in-process with zero IPC overhead, and closes automatically on main window exit.

---

## Phase 3: Screen-by-Screen Port + `egui_kittest` Parity Suite

Port one page at a time, writing its `egui_kittest` functional, layout/positioning (AccessKit `rect()`), and `wgpu` visual snapshot tests before moving to the next page:

1. **Settings (`ui/pages/settings.rs`):**
   - Validates theme, cards, pills, monospace wrapping, and `BackendStatus` subscription.
   - Tests: `08_settings` parity (loading, loaded GPU/CPU/fallback reasons, missing models, storage paths & formatted log size, Light & Dark snapshots).
2. **Dashboard (`ui/pages/dashboard.rs`):**
   - Welcome card, 3-column Getting Started grid (auto-disabled steps 2–3 when empty), Overview stat cards.
   - Tests: `02_dashboard` parity (empty vs. populated stats, disabled CTAs, navigation clicks, 3-column geometry, snapshots).
3. **Upload Files & Job Status (`ui/pages/upload_files.rs` + `ui/components/job_status.rs`):**
   - Full 3-step wizard (Codebase zip/individual, Docs group, Website crawl + cancel + `PathTreeList` + embed), native `Dropzone` + `rfd` picker, `JobStatusPanel`/`JobStatusRow`/`JobStatusCompleteRow` + cancel confirmation modal.
   - Tests: `03_upload_wizard_and_dropzone` + `04_job_progress_bar` parity (drag hover in/out of dropzone rect, drop `.zip`/invalid/mixed/>10/dedup, progress bar width proportional to `%` and non-rewinding on stale events, cancel modal flow, crawl progress/cancel/tree selection, snapshots).
4. **Data Management (`ui/pages/data_management.rs`):**
   - `788px` max-width column, Repos / Documents / Websites cards, `default`-first collapsible groups, GUID prefix stripping, single-item and type-`'delete'` confirmation modals.
   - Tests: `05_data_management` parity (empty states, expand/collapse, single delete, type-`'delete'` gating & execution, error banner, snapshots).
5. **Fetch Context (`ui/pages/fetch_context.rs`):**
   - Collection radios, Semantic/Symbol mode toggle, multi-select `FilterSelect`, Symbol/Relation inputs, Limit slider (`5..100`, step `5`), `Expand callees` checkbox, `JsonTreeView` + `Open in Graph` (opens/focuses separate Code Graph window) + Expand/Collapse + Copy.
   - Tests: `06_fetch_context` parity (mode switching, filter toggles, query payload verification, JSON expand/collapse/copy, `Open in Graph` target handoff, snapshots).
6. **MCP Create, Manage & Connect (`ui/pages/mcp_create.rs`, `mcp_manage.rs`, `mcp_connect.rs`):**
   - Create 3-step wizard (`ServerSelectStep` regex/duplicate validation, `DataSelectStep`, `ToolDetailsStep`), Manage (`ExpandableCard` auto-expand, inline `NumberStepper` max chunks, toggle/add/edit/delete tool, type-`'delete'` server modal), Connect (`ConnectionInfoPanel` URL + 4 config snippets + Copy feedback).
   - Tests: `07_mcp_pages` parity + snapshots.

---

## Phase 4: Real-App Automated Testing, Packaging & Cutover

### 4.1 Four-Tier Automated Verification of the Real Native App

1. **Tier 1 — Headless UI, Interaction & Positioning (`egui_kittest`, `cargo test --lib`):**
   - Mirrors every Phase 0 Playwright test (`01` through `09`) against the real `McpNanoApp` struct.
   - Verifies AccessKit rects (`225px` sidebar, `64px` header, right-aligned header order, progress bar fill proportions, centered modals, no overlapping widgets), drag-and-drop `RawInput` flows, monotonic progress bars, and keyboard/modal interactions.
2. **Tier 2 — Real `wgpu` Visual Snapshot Tests (`egui_kittest` `features = ["wgpu", "snapshot"]`):**
   - Renders every screen (Light + Dark, empty/populated/modal/progress/drag-active/splashscreen) via real `wgpu` to PNGs and diffs against committed `egui` snapshots on every run.
   - Perform a side-by-side visual sign-off comparing `egui_kittest` PNGs against the Phase 0 Playwright golden PNGs before retiring React.
3. **Tier 3 — Full-Stack UI + Real Backend E2E (`src-tauri/tests/egui_full_e2e.rs`, `#[ignore]`):**
   - Boots a real `BackendRuntime` in a `TempDir` (bundled Qdrant sidecar, SQLite `app.db`, ONNX `arctic-embed-xs` + `MiniLM-L6-v2` models, worker poll loop, Axum `/mcp` server) wired directly into `egui_kittest::Harness`.
   - Drives a complete user session through the UI: Splashscreen → Dashboard → drop real `.zip` fixture → wait for `JobStatusRow` progress bar to hit `FINISHED` → Data Management → Fetch Context real hybrid query → `Open in Graph` → MCP Create → MCP Connect → real HTTP MCP `tools/call` verification → Delete repo → clean Qdrant shutdown.
4. **Tier 4 — Compiled Binary Black-Box Smoke & Process Tests (`src-tauri/tests/binary_smoke.rs`):**
   - Launches the actual compiled `mcp-nano` executable with `MCP_NANO_DATA_DIR=<tempdir>` and a debug/test automation hook (JSON-line stdin/stdout or local socket, mirroring `graph_viewer/ipc.rs`):
     - Verifies splashscreen → main window transition, ≥ 1 rendered frame, zero panics/errors in logs, and bound Qdrant/SQLite/MCP ports.
     - Launches a second instance to verify single-instance detection and clean exit.
     - Opens and closes the separate Code Graph OS window.
     - Sends `SIGTERM` / Quit and asserts Qdrant sidecar terminates cleanly with no orphan processes.

### 4.2 Pure-Rust Packaging (`cargo-packager`)
- Configure `Packager.toml` for `.deb`, `.AppImage` (Linux), and `.msi` (Windows), bundling:
  - Main `mcp-nano` binary
  - `qdrant` sidecar binary
  - `resources/models/arctic-embed-xs/` and `resources/models/minilm-l6-v2/`
  - Application icons (`32x32.png`, `128x128.png`, `icon.ico`, `icon.icns`) and Linux `.desktop` entry
- Preserve existing GPU feature flags (`cuda`, `directml`, `gpu`) and Windows build script (`build-windows.ps1`).

### 4.3 Clean Cutover & Repo Cleanup
Once all 4 test tiers and visual comparisons pass:
1. Promote the `egui` binary to the default `mcp-nano` binary (`src/main.rs`).
2. Remove Tauri crates (`tauri`, `tauri-build`, `tauri-plugin-dialog`, `tauri-plugin-single-instance`) and `tauri.conf.json`.
3. Remove the React/Node frontend (`src/`, `public/`, `dist/`, `e2e/`, `package.json`, `package-lock.json`, `vite.config.ts`, `vitest.config.ts`, `eslint.config.js`, `tsconfig*.json`, `components.json`, `index.html`, `playwright.config.ts`).
4. Update `README.md`, `agents.md`, and `documentation/production_build.md` to reflect pure-Rust `cargo test` / `cargo run` / `cargo packager` workflows.
