use tracing::{debug, error, info, warn};

const MAX_MESSAGE_CHARS: usize = 8_000;

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max).collect();
    out.push_str("... [truncated]");
    out
}

/// Record a frontend-reported error in the application log. Used for uncaught
/// React render errors and unhandled browser errors that would otherwise only
/// exist in the webview console.
#[tauri::command]
pub fn log_frontend_error(level: Option<String>, message: String, context: Option<String>) {
    let message = truncate(&message, MAX_MESSAGE_CHARS);
    let context = context.map(|value| truncate(&value, MAX_MESSAGE_CHARS));
    match level.as_deref().unwrap_or("error") {
        "debug" => {
            debug!(target: "frontend", context = context.as_deref().unwrap_or(""), "{message}")
        }
        "info" => {
            info!(target: "frontend", context = context.as_deref().unwrap_or(""), "{message}")
        }
        "warn" => {
            warn!(target: "frontend", context = context.as_deref().unwrap_or(""), "{message}")
        }
        _ => error!(target: "frontend", context = context.as_deref().unwrap_or(""), "{message}"),
    }
}
