# Production Build Guide (Linux & Windows 11)

How to produce installers for **mcp-nano** with ONNX models baked into the package and **Qdrant** shipped as a Tauri sidecar. Also documents what lands on the user's machine and where runtime data lives.

Bundle identity (from `src-tauri/tauri.conf.json`):

| Field | Value |
| --- | --- |
| Product name | `mcp-nano` |
| Version | `0.1.0` |
| Identifier | `com.mcpquick.mcp-nano` |

After install there is **no Docker, no Python, and no first-run model download**. Everything needed to run is in the installer except optional GPU runtimes (CUDA/cuDNN on Linux).

---

## What Gets Baked Into The Build

Configured in `tauri.conf.json` under `bundle`:

```json
"externalBin": ["binaries/qdrant"],
"resources": {
  "resources/models/arctic-embed-xs/*": "models/arctic-embed-xs/",
  "resources/models/minilm-l6-v2/*": "models/minilm-l6-v2/"
}
```

| Asset | Build-time source (gitignored) | Role |
| --- | --- | --- |
| Dense embedder | `src-tauri/resources/models/arctic-embed-xs/` | Snowflake arctic-embed-xs ONNX + tokenizer (384-dim) |
| Reranker | `src-tauri/resources/models/minilm-l6-v2/` | ms-marco-MiniLM-L6-v2 ONNX + tokenizer |
| Qdrant sidecar | `src-tauri/binaries/qdrant-<target-triple>[.exe]` | Local vector DB process |

BM25 stopwords are compiled into the Rust binary (no separate file).

Approximate sizes:

| Component | Size |
| --- | --- |
| Models (both ONNX + tokenizers) | ~174 MB |
| Qdrant binary | ~85 MB |
| App binary + UI | ~40 MB |
| **Installed footprint (typical)** | **~300 MB** |
| Compressed installer | ~180–200 MB |

---

## Build Machine Prerequisites

### Shared (both OS)

- Node.js 22+
- npm 10+
- Rust stable via [rustup](https://rustup.rs/)
- Network access once to fetch models and Qdrant (not needed on end-user machines)

### Linux (Ubuntu 24.04 example)

```bash
sudo apt update
sudo apt install -y \
  build-essential curl wget file patchelf pkg-config libxdo-dev \
  libwebkit2gtk-4.1-dev libssl-dev libgtk-3-dev \
  libayatana-appindicator3-dev librsvg2-dev libdbus-1-dev
```

For `.deb` / `.rpm` / `.AppImage` packaging, also ensure `dpkg`, `rpmbuild` (optional), and AppImage tooling that Tauri pulls in during bundle are available.

### Windows 11

1. Install Rust via `rustup-init.exe` (MSVC toolchain).
2. Install Node.js 22+.
3. Install **Visual Studio 2022 Build Tools** (or full VS) with workload **Desktop development with C++**.
4. WebView2 is present on Windows 11 by default (Edge).
5. Install Git for Windows so `bash` is on `PATH`; the root build wrapper uses the repository Bash download scripts.
6. NASM is optional. If it is unavailable, `build-windows.ps1` enables AWS-LC's prebuilt Windows assembler objects.

Cross-compiling Windows installers from Linux is not covered here; build Windows packages on Windows 11.

---

## One-Time Asset Download (Before Every Clean Build)

Models and Qdrant binaries are **not in git**. Fetch them on the build machine:

```bash
# From repo root
bash src-tauri/scripts/download-models.sh
bash src-tauri/scripts/download-qdrant.sh
# or: npm run ensure:qdrant
```

### Models (`download-models.sh`)

Writes:

```text
src-tauri/resources/models/
├── arctic-embed-xs/
│   ├── model.onnx
│   ├── tokenizer.json
│   └── config.json
└── minilm-l6-v2/
    ├── model.onnx
    ├── tokenizer.json
    └── config.json
```

Sources (Hugging Face):

- Dense: `Snowflake/snowflake-arctic-embed-xs` → `onnx/model.onnx`
- Reranker: `cross-encoder/ms-marco-MiniLM-L6-v2` → `onnx/model.onnx`

Re-runnable: skips files that already exist with non-zero size.

### Qdrant sidecar (`download-qdrant.sh`)

Pinned version: **Qdrant v1.18.3** (SHA-256 verified).

Writes both platform binaries so a single CI checkout can build either OS later:

```text
src-tauri/binaries/
├── qdrant-x86_64-unknown-linux-gnu
└── qdrant-x86_64-pc-windows-msvc.exe
```

Tauri renames the matching triple to plain `qdrant` / `qdrant.exe` next to the app binary at bundle time (`externalBin: ["binaries/qdrant"]`).

Force re-download:

```bash
npm run download:qdrant
# or
bash src-tauri/scripts/download-qdrant.sh --force
```

`npm run tauri build` already runs `beforeBuildCommand`: `npm run ensure:qdrant && npm run build`. **Models are not auto-downloaded by the raw Tauri command** — always run `download-models.sh` first, or use `build-windows.ps1` on Windows, which downloads them automatically.

---

## Build Commands

### Frontend + full native package

```bash
npm install
bash src-tauri/scripts/download-models.sh
bash src-tauri/scripts/download-qdrant.sh

# Linux CPU default
npm run tauri build
```

`targets` is `"all"` in `tauri.conf.json`, so Linux produces deb/rpm/AppImage when tooling allows; Windows produces MSI/NSIS per Tauri defaults.

### Windows adaptive build

From PowerShell in the repository root:

```powershell
.\build-windows.ps1
# or, when node_modules is already installed:
.\build-windows.ps1 -SkipInstall
```

The wrapper performs `npm ci`, downloads both ONNX model sets, ensures the
Windows Qdrant sidecar is present, and runs `tauri build --features directml`.
The resulting executable uses DirectML when available and falls back to CPU at
startup after a model capability check. It produces both MSI and NSIS bundles.

### GPU-enabled builds (advanced)

Cargo features in `src-tauri/Cargo.toml`:

| Feature | OS | Runtime requirement |
| --- | --- | --- |
| `cuda` | Linux or Windows x64 | Matching CUDA 12 or 13 runtime libraries and cuDNN 9 |
| `directml` | Windows | DirectML / recent GPU drivers (no CUDA toolkit) |
| `gpu` | both | CUDA on Linux; CUDA then DirectML on Windows; CPU fallback per model |

```bash
# Convenience script
npm run tauri:build:gpu
# Pick a specific ONNX Runtime CUDA build on Linux
ORT_CUDA_VERSION=13 npm run tauri:build:gpu
```

The packaging script selects DirectML for Windows and includes ONNX Runtime's
shared and CUDA provider libraries beside the executable for Linux x64.
For AppImage, the script adds those providers after `linuxdeploy` scans
dependencies, then packages the completed AppDir with Tauri's cached
AppImage plugin. This keeps CUDA and cuDNN on the host. To retry packaging
an existing CUDA build without recompiling, run
`npm run tauri:build:gpu -- --bundle-only --bundles appimage --verbose`.
The release workflow also builds a CPU-only Linux variant. CUDA 12 and 13 use
different provider binaries; build each variant separately. For a manual
Windows CUDA build, distribute the corresponding `onnxruntime_providers_cuda.dll`
and `onnxruntime_providers_shared.dll` beside the executable.

At startup `MCP_NANO_DEVICE=auto` tries the compiled providers in order. Set
`cuda` or `directml` to try only that GPU provider before CPU, and optionally
set `MCP_NANO_GPU_ID` to a zero-based adapter index. Settings reports the
provider for each model. Only the synthetic startup probe is profiled.

Force CPU at runtime even on a GPU build:

```bash
export MCP_NANO_DEVICE=cpu   # Linux
set MCP_NANO_DEVICE=cpu      # Windows cmd
```

### GitHub releases

Pull requests to `main` and pushes to `main` run checks for Linux CPU,
Linux CUDA 12, Linux CUDA 13 and Windows DirectML. To publish a new stable
release, update the version in `package.json`, `src-tauri/Cargo.toml` and
`src-tauri/tauri.conf.json` together, including the corresponding lockfiles.
The version must be higher than every existing stable `vX.Y.Z` tag.

On `main`, a push or manual run with a new version builds three Linux
formats per variant (`.deb`, `.rpm`, `.AppImage`) and two Windows formats
(`.msi`, `.exe`). One publish job checks all 11 assets and creates the release
at the tested commit. Existing versions only run checks. Hosted runners can
exercise CPU fallback; confirming GPU execution requires compatible hardware.

### Output artifacts

| Platform | Typical path |
| --- | --- |
| Linux `.deb` | `src-tauri/target/release/bundle/deb/mcp-nano_0.1.0_amd64.deb` |
| Linux `.AppImage` | `src-tauri/target/release/bundle/appimage/mcp-nano_0.1.0_amd64.AppImage` |
| Linux `.rpm` | `src-tauri/target/release/bundle/rpm/mcp-nano-0.1.0-1.x86_64.rpm` |
| Windows `.msi` | `src-tauri/target/release/bundle/msi/mcp-nano_0.1.0_x64_en-US.msi` |
| Windows NSIS | `src-tauri/target/release/bundle/nsis/mcp-nano_0.1.0_x64-setup.exe` |

Staging before packaging also places next to the release binary:

```text
src-tauri/target/release/
├── mcp-nano[.exe]
├── qdrant[.exe]          # sidecar (triple stripped)
└── models/
    ├── arctic-embed-xs/
    └── minilm-l6-v2/
```

---

## How Installation Works On The User's Machine

### Linux — `.deb` (recommended for Ubuntu/Debian)

```bash
sudo apt install ./mcp-nano_0.1.0_amd64.deb
# or
sudo dpkg -i mcp-nano_0.1.0_amd64.deb
```

Typical install layout (Tauri 2 Linux bundle):

```text
/usr/bin/mcp-nano              # main app
/usr/bin/qdrant                # sidecar binary (same directory as exe)
/usr/lib/mcp-nano/models/      # resource_dir()/models (ONNX + tokenizers)
/usr/share/applications/mcp-nano.desktop
/usr/share/icons/hicolor/.../apps/mcp-nano.png
```

Runtime resolution:

- Executable parent → finds `qdrant` next to `mcp-nano`
- `app.path().resource_dir()/models` → bundled ONNX trees

Uninstall:

```bash
sudo apt remove mcp-nano
# App data under ~/.local/share/ is NOT removed automatically
```

### Linux — `.AppImage`

```bash
chmod +x mcp-nano_0.1.0_amd64.AppImage
./mcp-nano_0.1.0_amd64.AppImage
```

No system install. Binary, `qdrant`, and `models/` live inside the image and are mounted when it runs. User data still goes to the normal app data directory (below).

### Linux — `.rpm`

```bash
sudo rpm -i mcp-nano-0.1.0-1.x86_64.rpm
# or dnf/zypper install ./mcp-nano-....rpm
```

Same conceptual layout as deb (`/usr/bin` + resources under `/usr/lib/mcp-nano`).

### Windows 11 — `.msi` or NSIS setup

1. Double-click the `.msi` or `*-setup.exe`.
2. Accept UAC if prompted.
3. Default install root: `C:\Program Files\mcp-nano\` (or x86 equivalent).

Typical install layout:

```text
C:\Program Files\mcp-nano\
├── mcp-nano.exe
├── qdrant.exe
├── models\
│   ├── arctic-embed-xs\
│   │   ├── model.onnx
│   │   ├── tokenizer.json
│   │   └── config.json
│   └── minilm-l6-v2\
│       ├── model.onnx
│       ├── tokenizer.json
│       └── config.json
└── (icons / uninstall metadata)
```

WebView2 is required (preinstalled on Windows 11). GPU builds use DirectML; no separate CUDA install for end users.

Uninstall via **Settings → Apps → mcp-nano**, or the MSI uninstaller. **AppData is not deleted** on uninstall.

---

## App Data Directory (Created At First Run)

All mutable state uses Tauri `app.path().app_local_data_dir()`, which follows the bundle identifier `com.mcpquick.mcp-nano`.

| OS | Path |
| --- | --- |
| **Linux** | `~/.local/share/com.mcpquick.mcp-nano/` |
| **Windows 11** | `%LOCALAPPDATA%\com.mcpquick.mcp-nano\` → typically `C:\Users\<user>\AppData\Local\com.mcpquick.mcp-nano\` |

### Layout (both platforms)

```text
com.mcpquick.mcp-nano/
├── app.db                      # SQLite (jobs, MCP config, file registry)
├── app.db-wal                  # SQLite WAL (when present)
├── app.db-shm
├── backups/                    # recent SQLite backups before migrations
│   └── app-*-before-migration-*.db
├── qdrant.pid                  # sidecar PID while running
├── qdrant/                     # Qdrant storage_path
│   ├── collections/
│   │   ├── codebase/           # code embeddings (dense 384 + sparse BM25)
│   │   └── general/            # documents / websites
│   ├── snapshots/
│   └── ...
├── uploads/                    # copies of ingested zips/files for jobs
│   └── <job_uuid>_<filename>
├── logs/
│   ├── mcp-nano_rCURRENT.log   # active rotating app log (flexi_logger)
│   ├── mcp-nano_r00000.log     # rotated app log copies (up to 3 kept)
│   ├── graph-viewer.log        # native Code Graph viewer process log
│   ├── graph-viewer.log.1      # previous graph viewer log after rotation
│   ├── qdrant-sidecar.log      # Qdrant stdout/stderr
│   ├── ingest-current.txt      # last ingestion breadcrumb
│   └── last-panic.log          # panic dumps
└── (WebKit/WebView cache dirs managed by the shell)
```

### What is *not* in app data

| Item | Location |
| --- | --- |
| ONNX models | Install / resource dir only (read-only at runtime) |
| Qdrant binary | Next to the main executable |
| App UI assets | Inside the installed package / AppImage |

Models are loaded from disk via ONNX Runtime (`ort`); they are **not** copied into app data and **not** compiled into the executable.

---

## Runtime Startup Sequence

When the user launches mcp-nano:

1. **Logging** → `logs/` under app local data.
2. **Spawn Qdrant sidecar** next to the exe, with env:
   - `QDRANT__SERVICE__HOST=127.0.0.1`
   - `QDRANT__SERVICE__HTTP_PORT` / `GRPC_PORT` → ephemeral free ports
   - `QDRANT__STORAGE__STORAGE_PATH` → `<app_local_data>/qdrant`
   - `QDRANT__STORAGE__SNAPSHOTS_PATH` → `<app_local_data>/qdrant/snapshots`
3. Wait for `http://127.0.0.1:<http>/readyz`, connect gRPC, ensure collections `codebase` + `general` and additive payload indexes.
4. **SQLite backup + migrations** → back up an existing database, then apply pending SQLx migrations without deleting rows.
5. **Embedders** → load `resource_dir()/models/{arctic-embed-xs,minilm-l6-v2}` (GPU EP if built-in and available, else CPU).
6. **MCP HTTP** → `http://127.0.0.1:18651/mcp` (fallback to an ephemeral port if busy). Clients use `?server_id=<name>`.
7. **Background worker** → polls jobs (max 2 concurrent).
8. On app exit → cancel worker, kill Qdrant, clear `qdrant.pid`.

Nothing binds on public interfaces; Qdrant and MCP are localhost-only.

---

## End-User Checklist

**After installing the package, the user should:**

1. Launch **mcp-nano** from the app menu / Start menu / AppImage.
2. Wait until backend status shows Qdrant, DB, embedders, and worker ready (first launch creates the data dir and collections).
3. Point MCP clients (e.g. OpenCode, Claude Desktop) at:
   ```text
   http://127.0.0.1:18651/mcp?server_id=<their_server_name>
   ```
4. Optional: set `MCP_NANO_DEVICE=cpu` if a GPU build misbehaves.

**They do not need to:**

- Install Docker, Python, Node, or Rust
- Download models or Qdrant
- Open firewall ports
- Configure a Qdrant URL

**GPU (optional):**

- Linux CUDA build: user must have a compatible NVIDIA driver, matching CUDA 12 or 13 libraries and cuDNN 9 on `LD_LIBRARY_PATH` / system paths.
- Windows DirectML build: current GPU drivers are enough; falls back to CPU automatically on failure.

---

## Full Clean Build Recipe (Copy-Paste)

### Linux

```bash
git clone <repo-url> mcp-nano && cd mcp-nano
npm install
bash src-tauri/scripts/download-models.sh
bash src-tauri/scripts/download-qdrant.sh

# CPU
npm run tauri build

# or GPU (CUDA EP compiled in)
npm run tauri:build:gpu

# Artifacts
ls src-tauri/target/release/bundle/deb/
ls src-tauri/target/release/bundle/appimage/
```

### Windows 11 (PowerShell)

```powershell
git clone <repo-url> mcp-nano
cd mcp-nano
.\build-windows.ps1

dir src-tauri\target\release\bundle\msi
dir src-tauri\target\release\bundle\nsis
```

---

## Wiping User Data (Dev / Support)

Stop the app first, then:

```bash
# Linux
rm -rf ~/.local/share/com.mcpquick.mcp-nano
```

```powershell
# Windows PowerShell
Remove-Item -Recurse -Force "$env:LOCALAPPDATA\com.mcpquick.mcp-nano"
```

Next launch recreates DB, Qdrant storage, and empty collections. Installed binaries and models are untouched.

---

## Troubleshooting Packaging

| Symptom | Likely cause |
| --- | --- |
| App starts but embedders fail | Forgot `download-models.sh` before build; empty `models/` in package |
| “bundled Qdrant binary not found” | Forgot `download-qdrant.sh` / wrong triple in `binaries/` |
| Huge link times / OOM | Do not embed models with `include_bytes!`; keep resource bundling |
| Migration failure | Startup stops; restore the latest file from `backups/` after resolving the migration issue |
| Port 18651 in use | MCP falls back to ephemeral port; check UI connection info |
| GPU build crashes on user PC | Missing CUDA/cuDNN (Linux) or driver issue; set `MCP_NANO_DEVICE=cpu` |

Check logs:

- Linux: `~/.local/share/com.mcpquick.mcp-nano/logs/`
- Windows: `%LOCALAPPDATA%\com.mcpquick.mcp-nano\logs\`

Especially `mcp-nano_rCURRENT.log`, `graph-viewer.log`, and `qdrant-sidecar.log`.
