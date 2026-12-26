use std::fs;
use std::path::{Path, PathBuf};

pub const APP_IDENTIFIER: &str = "com.mcpquick.mcp-nano";

pub fn data_dir() -> Result<PathBuf, String> {
    if let Some(override_dir) = std::env::var_os("MCP_NANO_DATA_DIR") {
        let dir = PathBuf::from(override_dir);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create data directory {}: {e}", dir.display()))?;
        return Ok(dir);
    }
    let base = dirs::data_local_dir()
        .ok_or_else(|| "failed to resolve OS local data directory".to_string())?;
    let dir = base.join(APP_IDENTIFIER);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create data directory {}: {e}", dir.display()))?;
    Ok(dir)
}

pub fn db_path(data_dir: &Path) -> PathBuf {
    data_dir.join("app.db")
}

pub fn qdrant_storage_path(data_dir: &Path) -> PathBuf {
    data_dir.join("qdrant")
}

pub fn uploads_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = data_dir.join("uploads");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("creating uploads dir {}: {e}", dir.display()))?;
    Ok(dir)
}

pub fn logs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

pub fn ui_prefs_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ui_prefs.json")
}

pub fn logs_size_bytes(data_dir: &Path) -> Option<u64> {
    let entries = fs::read_dir(logs_dir(data_dir)).ok()?;
    Some(
        entries
            .filter_map(Result::ok)
            .filter_map(|e| e.metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum(),
    )
}
