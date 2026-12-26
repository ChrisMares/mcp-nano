use std::process::Command;
use std::time::{Duration, Instant};

use mcp_nano_lib::qdrant;

#[test]
fn binary_smoke_single_instance_lock_and_clean_release() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // Verify instance lock blocks a second concurrent owner on the same data dir.
    let lock1 = qdrant::lock_data_dir_path(tmp.path()).expect("first lock");
    let err = qdrant::lock_data_dir_path(tmp.path()).err().expect("second lock must fail");
    assert_eq!(err, qdrant::ALREADY_RUNNING);
    drop(lock1);

    // Once released, locking succeeds again cleanly.
    let _lock2 = qdrant::lock_data_dir_path(tmp.path()).expect("relock after drop");
}

#[test]
#[ignore = "spawns the compiled mcp-nano binary under an active display (DISPLAY or xvfb-run)"]
fn compiled_binary_boots_and_exits_cleanly_on_sigterm() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bin = env!("CARGO_BIN_EXE_mcp-nano");
    let mut child = Command::new(bin)
        .env("MCP_NANO_DATA_DIR", tmp.path())
        .spawn()
        .expect("spawn mcp-nano binary");

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!("mcp-nano exited early with {status}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // Lock file must exist while running and reject a second copy.
    assert!(
        qdrant::lock_data_dir_path(tmp.path()).is_err(),
        "running binary must hold instance lock"
    );

    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    let _ = child.kill();

    let wait_deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().expect("try_wait").is_none() {
        if Instant::now() >= wait_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("mcp-nano did not exit within 10s after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
