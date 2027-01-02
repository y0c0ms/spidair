//! What a command leaves running on Windows, where a job object holds it.
#![cfg(windows)]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_tools::BashTool;
use spidair_types::{Tool, ToolContext, ToolOutcome};

/// Starts a program with `prefix` that writes to the file `name` for 30 s, and waits until it has.
async fn leave(prefix: &str, name: &str, cwd: &Path) {
    let loops = format!("for i in $(seq 300); do echo x >> {name}; sleep 0.1; done");
    std::fs::write(cwd.join(format!("{name}.sh")), loops).unwrap();
    let command =
        format!("{prefix} bash {name}.sh >/dev/null 2>&1 & until [ -s {name} ]; do sleep 0.1; done; echo started");
    let ctx = ToolContext {
        cwd: cwd.to_path_buf(),
        ..ToolContext::default()
    };
    let args = json!({ "command": command });
    let ToolOutcome::Done(out) = BashTool::default().execute("c".into(), args, ctx).await.unwrap() else {
        panic!("expected a result");
    };
    assert!(!out.is_error, "{out:?}");
}

/// Whether the file still grows.
fn grows(file: &Path) -> bool {
    let size = || std::fs::metadata(file).unwrap().len();
    let (before, start) = (size(), Instant::now());
    while start.elapsed() < Duration::from_secs(3) {
        if size() > before {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[tokio::test]
async fn the_exit_ends_what_a_command_left_running_unless_it_was_detached() {
    let dir = tempfile::tempdir().unwrap();
    let (session, detached) = (dir.path().join("session"), dir.path().join("detached"));
    leave("", "session", dir.path()).await;
    leave("nohup", "detached", dir.path()).await;
    assert!(grows(&session), "it runs on after its command, and after the next one");
    spidair_tools::process::finish_group_kills();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!grows(&session), "it outlived the engine");
    assert!(grows(&detached), "nohup did not hold");
    // Its loop reads the file name again each time: gone, the program is no harm for the rest of its 30 s.
}
