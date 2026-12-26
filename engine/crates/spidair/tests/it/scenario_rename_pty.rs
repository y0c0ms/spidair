//! Scenario group 2: `/rename` with hostile names. Each name is pasted (so no key is read as a command), the notice names
//! it, and the session file must stay valid JSONL with the cleaned name as its last `session_info`. A name that
//! contains a newline or a slash is stored as given, not split into two entries.
//!
//! Unix only (pseudo-terminals). Slow: each case spawns the binary (run with the pty group).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, MODEL, Term};

/// Names the operator could paste: RTL, CJK, emoji with a variation selector, a ZWJ family, a combining mark, the
/// `»«` pair, a newline, a slash, and a 500-character name. Each comes with a part of it that its notice shows and no
/// other name has.
fn hostile_names() -> Vec<(String, &'static str)> {
    vec![
        ("»quoted« name".into(), "»quoted«"),
        ("🎟\u{FE0F} ticket 🎟\u{FE0F}".into(), "ticket"),
        ("👨\u{200D}👩\u{200D}👧 family".into(), "family"),
        (
            "中文名称非常长的会话名字用于测试截断是否正确进行处理".into(),
            "中文名称",
        ),
        ("\u{200F}שלום עולם\u{200E} mixed".into(), "mixed"),
        ("e\u{301}\u{302}\u{303} stacked".into(), "stacked"),
        ("first line\nsecond line".into(), "first line second line"),
        ("path/like/name".into(), "path/like/name"),
        ("x".repeat(500), "xxxxxxxx"),
    ]
}

/// Waits until a line of the screen is the notice of a new name that holds `part`.
fn wait_for_notice(term: &Term, part: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !term
        .screen()
        .lines()
        .any(|line| line.contains("Session name set: ") && line.contains(part))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "no notice of the name with {part:?}:\n{}",
            term.screen()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Pastes `text` into the prompt (bracketed, so each byte is text, not a key) and presses Enter.
fn paste_and_enter(term: &mut Term, text: &str) {
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    term.send(&bytes);
    term.send(ENTER);
}

/// What the file stores for `name`: every CR or LF run becomes one space and the ends are trimmed (Pi's cleanup,
/// `sanitise_name`), so a multi-line name is one line.
fn stored_form(name: &str) -> String {
    let mut out = String::new();
    for run in name.split(['\r', '\n']).filter(|part| !part.is_empty()) {
        out.push_str(run);
        out.push(' ');
    }
    out.trim().to_owned()
}

/// The last `session_info` name in `path`, parsed line by line (a line that does not parse fails the test).
fn last_session_name(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).unwrap();
    let mut name = None;
    for (number, line) in text.lines().enumerate() {
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("{}:{} is not JSON ({e})", path.display(), number + 1));
        if value["type"] == "session_info" {
            name = value["name"].as_str().map(str::to_owned);
        }
    }
    name
}

/// The one session file of the harness's agent dir.
fn session_file(h: &Harness) -> PathBuf {
    let mut files = Vec::new();
    let mut stack = vec![h.agent.join("sessions")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                files.push(path);
            }
        }
    }
    assert_eq!(files.len(), 1, "one session file: {files:?}");
    files.remove(0)
}

/// Each hostile name is accepted: the app stays up, the notice is drawn, and the file keeps its name.
#[test]
fn rename_with_hostile_names_keeps_the_session_file_valid() {
    let h = Harness::new(vec![Reply::Text("ready".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("ready");
    let file = session_file(&h);

    for (name, part) in hostile_names() {
        paste_and_enter(&mut term, &format!("/rename {name}"));
        wait_for_notice(&term, part);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while last_session_name(&file).as_deref() != Some(stored_form(&name).as_str())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            term.is_running(),
            "the app exited on the name {:?}:\n{}",
            &name[..name.len().min(40)],
            term.screen()
        );
        assert!(!term.raw().contains("panicked"), "a panic on the terminal for {name:?}");
        let stored = last_session_name(&file);
        assert_eq!(
            stored.as_deref(),
            Some(stored_form(&name).as_str()),
            "the file keeps the cleaned name for {:?}",
            &name[..name.len().min(40)]
        );
    }
    term.quit();
}
