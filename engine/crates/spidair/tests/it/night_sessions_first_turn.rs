//! Night 2026-12-13 (track C): a kill -9 in the first turn of a new session.
//!
//! The session file is created with its first lines (the header, the model and thinking entries, the prompt). A kill
//! that lands between the file's creation and the write of those lines used to leave a session file that opens with
//! "not a session file" (`--session <file>`), and a pane's session path could point at it. Each round kills the app
//! right after the first prompt and checks that every session file left behind opens (or is not there). Unix only.
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failure should fail the test loudly"
)]

use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use spidair_session::Session;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term};

/// Rounds of the test: `NIGHT_KILL_ROUNDS` (default 2).
fn rounds() -> u64 {
    std::env::var("NIGHT_KILL_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2)
}

/// Every `.jsonl` file under the agent dir's sessions folder.
fn session_files(agent: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![agent.join("sessions")];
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
    out
}

/// SIGKILL to the app, then waits until it is gone.
fn kill9(term: &mut Term) {
    let pid = term.pid().expect("the app has a pid");
    let status = Command::new("kill").args(["-9", &pid.to_string()]).status().unwrap();
    assert!(status.success(), "kill -9 {pid} failed");
    let deadline = Instant::now() + Duration::from_secs(20);
    while term.exit_code().is_none() {
        assert!(Instant::now() < deadline, "the app did not die after SIGKILL");
        thread::sleep(Duration::from_millis(10));
    }
}

/// One round: a prompt, a kill a few milliseconds later, then every session file left must open.
fn first_turn_round(round: u64) {
    let h = Harness::new(vec![Reply::Text("first answer".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("first prompt");
    thread::sleep(Duration::from_millis(round * 7 % 40));
    kill9(&mut term);
    drop(term);
    for file in session_files(&h.agent) {
        if let Err(e) = Session::open(&file) {
            panic!(
                "round {round}: the session file a kill left does not open: {e} ({})",
                file.display()
            );
        }
    }
}

#[test]
fn kill_in_the_first_turn_leaves_an_openable_session_file() {
    for round in 0..rounds() {
        first_turn_round(round);
    }
}
