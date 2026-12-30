//! Scenario group 9: SIGTERM and SIGHUP while a reply streams, and right after a submit (while the session is being written).
//! Afterwards the app has exited with its signal's code, every line of its session file parses as JSON, and the terminal
//! was restored: each alternate screen, bracketed-paste and cursor mode it switched on was switched off again, in the
//! last bytes it wrote.
//!
//! Unix only (pseudo-terminals, signals). Slow: each case is a separate app run (run with the pty group).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term, wait_for_requests};

/// How long the app may take to exit after a signal.
const EXIT_WAIT: Duration = Duration::from_secs(10);
/// Exit code of a SIGTERM stop and of a SIGHUP stop (`128 + signal`, see `signals.rs`).
const TERM_CODE: u32 = 143;
const HUP_CODE: u32 = 129;

/// Sends `signal` (`TERM` or `HUP`) to the app.
fn signal(term: &Term, signal: &str) {
    let Some(pid) = term.pid() else {
        panic!("the app has no pid");
    };
    let status = Command::new("kill")
        .args([format!("-{signal}"), pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -{signal} {pid} failed");
}

/// Waits for the app to exit; its exit code, or the failure with the screen.
fn wait_exit(term: &mut Term) -> u32 {
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        if let Some(code) = term.exit_code() {
            return code;
        }
        assert!(
            Instant::now() < deadline,
            "the app did not exit within {EXIT_WAIT:?}:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// Every `.jsonl` file under the agent dir's sessions folder.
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
    out
}

/// Every line of every session file parses as a JSON object.
fn assert_sessions_valid(h: &Harness) {
    for file in session_files(h) {
        let text = std::fs::read_to_string(&file).unwrap();
        for (number, line) in text.lines().enumerate() {
            let value: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{}:{} is not JSON ({e}): {line:?}", file.display(), number + 1));
            assert!(value.is_object(), "{}:{} is not an object", file.display(), number + 1);
        }
    }
}

/// The last bytes restore the terminal: for each mode the app switched on, the matching off comes after its last on.
fn assert_terminal_restored(raw: &str) {
    assert!(
        raw.contains("\x1b[?25l") || raw.contains("\x1b[?2004h") || raw.contains("\x1b[?1049h"),
        "the app switched no terminal mode on: the check below would pass for nothing"
    );
    for (on, off) in [
        ("\x1b[?1049h", "\x1b[?1049l"),
        ("\x1b[?2004h", "\x1b[?2004l"),
        ("\x1b[?25l", "\x1b[?25h"),
    ] {
        if let Some(last_on) = raw.rfind(on) {
            let last_off = raw.rfind(off);
            assert!(
                last_off.is_some_and(|off_at| off_at > last_on),
                "{on:?} at byte {last_on} is not switched off again ({off:?} last at {last_off:?})"
            );
        }
    }
}

/// A long streamed reply, so the signal lands mid-stream.
fn long_reply() -> Reply {
    Reply::Slow {
        text: "streamed words ".repeat(80),
        chunk_delay: Duration::from_millis(30),
    }
}

/// One run: a prompt, a signal (after the stream has started, or right after the submit), then the checks.
fn stop_run(sig: &str, expect: u32, after_stream_starts: bool) {
    let h = Harness::new(vec![long_reply()]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("write the long answer");
    if after_stream_starts {
        term.wait_for("streamed words");
    } else {
        // The request is the sign that the app has taken the submit; a signal before that has nothing to save.
        wait_for_requests(&h.mock, 1);
    }
    signal(&term, sig);
    let code = wait_exit(&mut term);
    assert_eq!(
        code, expect,
        "SIG{sig} (stream started: {after_stream_starts}) exits with {expect}, got {code}"
    );
    assert_sessions_valid(&h);
    let files = session_files(&h);
    assert_eq!(files.len(), 1, "one session file after SIG{sig}: {files:?}");
    let saved = std::fs::read_to_string(&files[0]).unwrap();
    assert!(
        saved.contains("write the long answer"),
        "the submitted prompt is not in the session after SIG{sig}:\n{saved}"
    );
    assert_terminal_restored(&term.raw());
    assert!(!term.raw().contains("panicked"), "a panic on the terminal on SIG{sig}");
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log on SIG{sig}:\n{log}");
}

#[test]
fn sigterm_while_a_reply_streams_exits_and_leaves_valid_files() {
    stop_run("TERM", TERM_CODE, true);
}

#[test]
fn sighup_while_a_reply_streams_exits_and_leaves_valid_files() {
    stop_run("HUP", HUP_CODE, true);
}

#[test]
fn sigterm_right_after_the_submit_leaves_valid_files() {
    stop_run("TERM", TERM_CODE, false);
}

#[test]
fn sighup_right_after_the_submit_leaves_valid_files() {
    stop_run("HUP", HUP_CODE, false);
}
