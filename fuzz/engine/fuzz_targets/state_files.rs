//! The small state files a basemind process leaves for the next one to read: the workspace marker
//! (`workspace.json`), the status sidecar (`status.json`), the embedding progress record, the daemon
//! pidfile, and the pid probe a record's pid goes through. The first input byte picks the file; the
//! rest is its content. Invariants: a damaged file reads as absent (`None`), never a panic; the pid
//! probe answers any `u32`.

#![no_main]

use std::path::Path;

use basemind_engine::boot_identity::{pid_is_live, pid_state};
use basemind_engine::daemon_lock::recorded_daemon;
use basemind_engine::embed_progress;
use basemind_engine::store::{STATUS_SIDECAR_FILE, WORKSPACE_MARKER_FILE, read_status_sidecar, read_workspace_marker};
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;

const EMBED_PROGRESS_FILE: &str = "embed-progress.json";
const DAEMON_PID_FILE: &str = "daemon.pid";

thread_local! {
    static DIR: tempfile::TempDir = tempfile::tempdir().expect("create the state directory");
}

fn write_file(dir: &Path, name: &str, body: &[u8]) {
    std::fs::write(dir.join(name), body).expect("write the state file");
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Some((&selector, body)) = data.split_first() else {
        return;
    };
    DIR.with(|temp| {
        let dir = temp.path();
        match selector % 5 {
            0 => {
                write_file(dir, WORKSPACE_MARKER_FILE, body);
                let _ = read_workspace_marker(dir);
            }
            1 => {
                write_file(dir, STATUS_SIDECAR_FILE, body);
                let _ = read_status_sidecar(dir);
            }
            2 => {
                write_file(dir, EMBED_PROGRESS_FILE, body);
                let _ = embed_progress::read(dir);
            }
            3 => {
                write_file(dir, DAEMON_PID_FILE, body);
                let _ = recorded_daemon(dir);
            }
            _ => {
                let mut raw = [0u8; 4];
                let kept = body.len().min(raw.len());
                raw[..kept].copy_from_slice(&body[..kept]);
                let pid = u32::from_le_bytes(raw);
                let _ = pid_state(pid);
                let _ = pid_is_live(pid);
            }
        }
    });
});
