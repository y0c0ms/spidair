//! Scenario group 3: `/restart` into a second build. The restarted engine must resume the same session: the same single
//! session file, the earlier conversation sent to the model again, the pane file still naming that file, and the next
//! prompt answered in the same terminal.
//!
//! Unix only (pseudo-terminals). Slow: a restart spawns a second engine (run with the pty group).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, user_texts};
use crate::support::session::holds_entry;

/// How long the restart (preflight, exec, the new engine's first frame) may take.
const RESTART_WAIT: Duration = Duration::from_secs(30);

/// Every `.jsonl` under the harness's sessions folder, sorted.
fn session_files(h: &Harness) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![h.agent.join("sessions")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// The `sessionFile` the pane record at `pane` names, once it names `session`.
fn wait_for_pane_file(pane: &Path, session: &Path) {
    let deadline = Instant::now() + RESTART_WAIT;
    loop {
        let record = std::fs::read_to_string(pane)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if record
            .as_ref()
            .is_some_and(|r| r["sessionFile"] == Value::String(session.display().to_string()))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the pane file does not name {}: {record:?}",
            session.display()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// A request to the mock carries `needle` in one of its user messages.
fn a_request_carries(h: &Harness, needle: &str) -> bool {
    h.mock
        .requests()
        .iter()
        .any(|body| user_texts(body).iter().any(|text| text.contains(needle)))
}

/// A prompt, `/restart` into a second build, then a prompt: the restart keeps the one session, the new engine sends the
/// earlier prompt to the model, and the pane file still names the session.
#[test]
fn a_restart_resumes_the_same_session_and_its_pane_file() {
    let h = Harness::new(vec![
        Reply::Text("before the restart".into()),
        Reply::Text("after the restart".into()),
    ]);
    let state = h.agent.join("xdg-state");
    std::fs::create_dir_all(&state).unwrap();
    let herdr = h.agent.join("herdr");
    std::fs::write(&herdr, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (herdr, state_dir) = (herdr.display().to_string(), state.display().to_string());
    let mut term = h.spawn_with(
        &[],
        &[
            ("HERDR_ENV", "1"),
            ("HERDR_BIN_PATH", herdr.as_str()),
            ("HERDR_PANE_ID", "w9:p1"),
            ("XDG_STATE_HOME", state_dir.as_str()),
        ],
    );
    term.wait_for(MODEL);
    term.type_line("remember the heron");
    term.wait_for("before the restart");
    let files = session_files(&h);
    assert_eq!(files.len(), 1, "one session before the restart: {files:?}");
    let session = files[0].clone();

    let next = h.second_build();
    term.type_line(&format!("/restart {}", next.display()));
    term.wait_for("engine restarted:");
    assert_eq!(
        session_files(&h),
        vec![session.clone()],
        "the restart made no other session"
    );

    term.type_line("what did I ask?");
    term.wait_for("after the restart");
    assert_eq!(
        session_files(&h),
        vec![session.clone()],
        "the next prompt stayed in the session"
    );
    assert!(
        a_request_carries(&h, "remember the heron"),
        "the restarted engine sends the earlier prompt to the model"
    );
    let text = std::fs::read_to_string(&session).unwrap();
    for (number, line) in text.lines().enumerate() {
        serde_json::from_str::<Value>(line).unwrap_or_else(|e| panic!("session line {} is not JSON ({e})", number + 1));
    }
    assert!(holds_entry(&text, "engine_restart"), "the restart entry is in the file");
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log:\n{log}");
    assert!(!term.raw().contains("panicked"), "a panic on the terminal");
    wait_for_pane_file(&state.join("spidair/herdr-panes/w9_p1.json"), &session);
    term.quit();
}
