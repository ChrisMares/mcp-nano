#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Some(status) = mcp_nano_lib::services::embedders::run_gpu_worker_if_requested() {
        std::process::exit(status);
    }
    mcp_nano_lib::run();
}
