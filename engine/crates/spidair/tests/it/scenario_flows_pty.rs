//! Scenario group 1: the session-switching commands in quick succession. `/resume`, `/new`, `/fork` and `/tree` are typed
//! one after another without waiting for each to settle; afterwards every session file must be valid JSONL, the app must
//! be alive with no panic, and the next prompt must land in the session that was switched to last.
//!
//! Unix only (pseudo-terminals). Slow: each test spawns the binary and drives several sessions (run with the pty group).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, MODEL, Term};

/// Between two keystrokes of a quick chain: fast enough to overlap the switches, slow enough to be typed.
const KEY_GAP: Duration = Duration::from_millis(60);

/// Every `.jsonl` under the harness's sessions folder, sorted.
fn session_files(h: &Harness) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "jsonl") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&h.agent.join("sessions"), &mut out);
    out.sort();
    out
}

/// Every line of `path` parses as a JSON object (a truncated or interleaved write fails here).
fn assert_valid_jsonl(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap();
    for (number, line) in text.lines().enumerate() {
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("{}:{} is not JSON ({e}): {line:?}", path.display(), number + 1));
        assert!(value.is_object(), "{}:{} is not an object", path.display(), number + 1);
    }
}

/// Types `text` one key at a time with [`KEY_GAP`] between keys, then Enter.
fn type_fast(term: &mut Term, text: &str) {
    for ch in text.chars() {
        let mut buf = [0u8; 4];
        term.send(ch.encode_utf8(&mut buf).as_bytes());
        thread::sleep(KEY_GAP);
    }
    term.send(ENTER);
    thread::sleep(KEY_GAP);
}

/// The app is still running and has printed no panic, on the terminal or in its log.
fn assert_alive_and_quiet(h: &Harness, term: &mut Term, context: &str) {
    assert!(term.is_running(), "the app exited during {context}:\n{}", term.screen());
    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal during {context}"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(
        !log.contains("panicked"),
        "a panic in spidair.log during {context}:\n{log}"
    );
}

/// `/resume` (of the first session), `/new`, `/fork` and `/tree`, each typed as soon as the one before took effect, then
/// a prompt: every session file is valid JSONL, the app is alive, and the prompt is written to the session that was
/// switched to last (the one `/new` made).
#[test]
fn resume_new_fork_and_tree_in_quick_succession_leave_valid_sessions() {
    let h = Harness::new(vec![
        Reply::Text("first answer".into()),
        Reply::Text("second answer".into()),
        Reply::Text("chain reply".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("first prompt");
    term.wait_for("first answer");
    // The answer is drawn before its turn ends: the next prompt waits for the turn to settle, or it is typed into a run.
    term.wait_settled(Duration::from_millis(400));
    term.type_line("second prompt");
    term.wait_for("second answer");
    term.quit();
    let first = session_files(&h);
    assert_eq!(first.len(), 1, "one session after two turns: {first:?}");

    // A fresh bare start, then the chain.
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    // The chain's /new starts a new conversation: the prompt after it is not compared with the first session's last request.
    h.mock.new_session();
    type_fast(&mut term, "/resume");
    // The picker has read the folder's one session; Enter takes it.
    term.wait_for("1 of 1");
    term.send(ENTER);
    term.wait_for("Resumed session");
    type_fast(&mut term, "/new");
    term.wait_for("New session started.");
    type_fast(&mut term, "/fork");
    term.wait_for("Nothing to fork from: no messages yet.");
    type_fast(&mut term, "/tree");
    term.wait_for("No user messages to go back to.");
    term.wait_settled(Duration::from_millis(400));
    assert_alive_and_quiet(&h, &mut term, "the chain");

    // Close whatever the chain left open, then prompt.
    term.send(b"\x1b");
    thread::sleep(Duration::from_millis(300));
    term.send(b"\x1b");
    term.wait_settled(Duration::from_millis(300));
    assert_alive_and_quiet(&h, &mut term, "closing the chain's panels");

    term.type_line("after the chain prompt");
    term.wait_for("chain reply");
    assert_alive_and_quiet(&h, &mut term, "the prompt after the chain");

    let files = session_files(&h);
    assert!(!files.is_empty(), "the chain left sessions on disk");
    for file in &files {
        assert_valid_jsonl(file);
    }
    let holding: Vec<&PathBuf> = files
        .iter()
        .filter(|f| {
            std::fs::read_to_string(f)
                .unwrap_or_default()
                .contains("after the chain prompt")
        })
        .collect();
    assert_eq!(
        holding.len(),
        1,
        "the prompt went to exactly one session, the active one: {holding:?}"
    );
    let newest = files
        .iter()
        .max_by_key(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
        .unwrap();
    assert_eq!(holding[0], newest, "the active session is the last one switched to");
    assert_ne!(
        *holding[0], first[0],
        "the prompt went back into the resumed session, not the new one"
    );
    term.quit();
}
