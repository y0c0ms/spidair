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

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use spidair_session::{Entry, MessageEntry};
use spidair_testkit::mock_anthropic::Reply;
use spidair_testkit::request_shape;
use spidair_types::ids::{new_entry_id_unique, now_iso, now_ms};
use spidair_types::{AssistantMessage, ContentBlock, Extra, Message, StopReason, TextContent, UserMessage};

use crate::interactive_pty::{Harness, MODEL, binary, user_texts};
use crate::night_sessions_kill::{request_with, the_session_file};

/// Entries in the session (prompts and answers).
const ENTRIES: usize = 50_000;
/// Wall time the resume may take, debug build.
const WALL_BUDGET: Duration = Duration::from_secs(60);
/// Peak resident memory of the resume, in kB (a 16 MB session should not need more).
const RSS_BUDGET_KB: u64 = 1_000_000;

/// Appends prompts and answers to the session at `path` until it has [`ENTRIES`] entries. The lines are written straight
/// to the file, each one serialised as a session entry is (`Entry::Message`), not through `Session::append_message`: that
/// append takes the lock and rescans the file per entry, which took 33 s under coverage and is not what this test
/// measures. The resume below reads the file through `Session::open`, the path a session takes in use.
fn write_entries(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap();
    let mut parent = text.lines().last().map(|line| {
        let entry: serde_json::Value = serde_json::from_str(line).unwrap();
        entry["id"].as_str().unwrap().to_owned()
    });
    let mut ids: std::collections::HashSet<String> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|v| v["id"].as_str().map(str::to_owned))
        .collect();
    let mut lines = String::new();
    for i in 0..ENTRIES / 2 {
        let messages = [
            Message::User(UserMessage {
                timestamp: now_ms(),
                ..UserMessage::new(format!("entry {}: a prompt", i * 2))
            }),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text(TextContent {
                    text: format!("reply {}: an answer of a few words", i * 2 + 1),
                    ..TextContent::default()
                })],
                provider: "anthropic".into(),
                model: MODEL.into(),
                stop_reason: StopReason::Stop,
                timestamp: now_ms(),
                ..AssistantMessage::default()
            }),
        ];
        for message in messages {
            let id = new_entry_id_unique(|id| ids.contains(id));
            let entry = Entry::Message(MessageEntry {
                id: id.clone(),
                parent_id: parent.take(),
                timestamp: now_iso(),
                message,
                extra: Extra::new(),
            });
            lines.push_str(&serde_json::to_string(&entry).unwrap());
            lines.push('\n');
            ids.insert(id.clone());
            parent = Some(id);
        }
    }
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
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
    let written = Instant::now();
    write_entries(&file);
    println!("wrote {} entries in {:?}", ENTRIES, written.elapsed());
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
