//! Night 2026-12-13 (track C): a 50k-entry session resumed in print mode, measured.
//!
//! The session has 50 000 entries (25 000 prompts and answers, about 16 MB). It resumes with `-p` and sends one prompt:
//! the run must finish within the wall-time budget, the peak resident memory of the process must stay within its budget
//! (`/usr/bin/time`, Unix only), and the request must pass the request-shape rules. The measured numbers are printed
//! for the night report. Unix only.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failure should fail the test loudly"
)]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use spidair_session::Session;
use spidair_testkit::mock_anthropic::Reply;
use spidair_testkit::request_shape;
use spidair_types::ids::now_ms;
use spidair_types::{AssistantMessage, ContentBlock, Message, StopReason, TextContent, UserMessage};

use crate::interactive_pty::{Harness, MODEL, binary, user_texts};
use crate::night_sessions_kill::{request_with, the_session_file};

/// Entries in the session (prompts and answers).
const ENTRIES: usize = 50_000;
/// Wall time the resume may take, debug build.
const WALL_BUDGET: Duration = Duration::from_secs(60);
/// Peak resident memory of the resume, in kB (a 16 MB session should not need more).
const RSS_BUDGET_KB: u64 = 1_000_000;

/// Appends prompts and answers to the session at `path` until it has [`ENTRIES`] entries.
fn grow(path: &Path) {
    let mut session = Session::open(path).expect("the seeded session opens");
    for i in 0..ENTRIES / 2 {
        session
            .append_message(Message::User(UserMessage {
                timestamp: now_ms(),
                ..UserMessage::new(format!("entry {}: a prompt", i * 2))
            }))
            .expect("a prompt");
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text(TextContent {
                    text: format!("reply {}: an answer of a few words", i * 2 + 1),
                    ..TextContent::default()
                })],
                provider: "anthropic".into(),
                model: MODEL.into(),
                stop_reason: StopReason::Stop,
                timestamp: now_ms(),
                ..AssistantMessage::default()
            }))
            .expect("an answer");
    }
}

#[test]
fn a_fifty_thousand_entry_session_resumes_in_print_mode_within_budget() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("big print answer".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    let grown = Instant::now();
    grow(&file);
    println!("grew {} entries in {:?}", ENTRIES, grown.elapsed());
    let bytes = std::fs::metadata(&file).unwrap().len();
    assert!(bytes > 10_000_000, "a session worth measuring: {bytes} bytes");

    // The seed ran in the terminal, this run in print mode: the tool descriptions differ, so the prefix moves (a bust the
    // mode change makes, declared to the mock).
    h.mock.expect_bust("the print run");
    let home = h.agent.parent().unwrap().join("home");
    let started = Instant::now();
    let output = Command::new("/usr/bin/time")
        .args(["-f", "%e %M"])
        .arg(binary())
        .args(["-p", "after the big session", "--session"])
        .arg(&file)
        .env_clear()
        .envs([
            ("HOME", home.as_os_str()),
            ("SPIDAIR_AGENT_DIR", h.agent.as_os_str()),
            ("SPIDAIR_BOOT", std::ffi::OsStr::new("0")),
            ("TERM", std::ffi::OsStr::new("dumb")),
            ("LANG", std::ffi::OsStr::new("C.UTF-8")),
        ])
        .current_dir(&h.cwd)
        .output()
        .unwrap();
    let wall = started.elapsed();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let measured = stderr.lines().last().unwrap_or_default().to_owned();
    let mut fields = measured.split_whitespace();
    let elapsed: f64 = fields.next().and_then(|v| v.parse().ok()).expect("the elapsed time");
    let rss_kb: u64 = fields.next().and_then(|v| v.parse().ok()).expect("the peak memory");
    println!("50k-entry print resume: wall {wall:?} (time {elapsed} s), peak RSS {rss_kb} kB, output {stdout:?}");
    assert!(output.status.success(), "the print run failed: {stderr}");
    assert!(stdout.contains("big print answer"), "the answer is printed: {stdout:?}");
    assert!(wall < WALL_BUDGET, "the resume took {wall:?}");
    assert!(rss_kb < RSS_BUDGET_KB, "the resume peaked at {rss_kb} kB");
    let body = request_with(&h, "after the big session");
    request_shape::check(&body).unwrap();
    assert!(
        user_texts(&body).iter().any(|t| t.contains("entry 49998")),
        "the newest prompt is in the request"
    );
}
