# mcp-nano

Native pure-Rust desktop application for local semantic code/document search, code knowledge graph visualization, and MCP server hosting. Built with **eframe / egui (`wgpu`)**, **SQLite (`sqlx`)**, **ONNX Runtime (`ort`)**, **Qdrant**, and **Axum + `rmcp`** — zero Tauri, zero WebView, zero Docker, zero Python, and zero Node.js runtime.

## Development & Verification

```bash
# Run the native egui desktop app
cargo run --manifest-path src-tauri/Cargo.toml

# Run all pure-Rust unit tests (includes headless egui_kittest UI & geometry tests)
cargo test --manifest-path src-tauri/Cargo.toml --lib

# Run all integration tests
cargo test --manifest-path src-tauri/Cargo.toml --tests

# Render real wgpu visual snapshots into e2e/baselines/egui_{light,dark}/
cargo test --manifest-path src-tauri/Cargo.toml --lib ui::tests::render_wgpu_visual_snapshots -- --ignored

# Full-stack E2E test (real Qdrant + SQLite + ONNX models + MCP + egui UI)
cargo test --manifest-path src-tauri/Cargo.toml --test egui_full_e2e -- --ignored

# Real compiled binary smoke test (under xvfb-run for headless CI)
xvfb-run -a cargo test --manifest-path src-tauri/Cargo.toml --test binary_smoke -- --ignored
```

## Packaging

Packaging configuration lives in `src-tauri/Packager.toml` (for `cargo-packager`: `.deb`, `.AppImage`, `.msi`).

See `documentation/egui_rewrite_plan.md` for the full migration plan and testing architecture.
