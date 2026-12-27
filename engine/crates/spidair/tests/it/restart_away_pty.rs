//! Away mode across an engine restart, in a pty against the Anthropic mock: the agent turns away mode on, restarts
//! the engine into a second build while the operator is away, and the new engine keeps working as the same away run.
//!
//! What the operator sees on return is the "while you were away" report, and it has to cover both engines: away is
//! still on in the new engine (the question tool is refused with away's reason and the settle nudges keep coming), and
//! the report counts the events of the engine that handed the session over and of the one that took it.
//!
//! Unix only (pseudo-terminals). The "second build" is a copy of the built `spidair` (another file on disk, so the
//! candidate check accepts it); a real session rebuilds the binary in place instead.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, binary};
use crate::support::session::holds_entry;

/// How long any step of the restart may take (preflight, exec, the new engine's first frame).
const WAIT: Duration = Duration::from_secs(30);
/// How often the mock's requests are read.
const POLL: Duration = Duration::from_millis(50);
/// The prompt that loads both bundles the script calls into: the lazy `restart_engine` and `ask_user_question`.
const PROMPT: &str = "I am going to bed: keep going while I am away, ask the user only if you must, and restart the engine into the new \
     build once the fix is built";

/// How every reminder of away's starts.
const REMINDER: &str = "Away mode: the user is still away";

/// The one session file of this harness; panics when there is none or several.
fn only_session(h: &Harness) -> PathBuf {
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
    assert_eq!(out.len(), 1, "one session file, got {out:?}");
    out[0].clone()
}

/// The index of the first request to the mock that carries `needle` anywhere in its body: a user message, a tool
/// result or the messages the extensions sent.
/// Waits up to `WAIT` for it: the screen can show a line before the request it starts reaches the mock (seen under the
/// coverage-instrumented gate, 2026-12-06).
fn request_at(h: &Harness, needle: &str) -> Option<usize> {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(at) = h
            .mock
            .requests()
            .iter()
            .position(|body| body.to_string().contains(needle))
        {
            return Some(at);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Waits for a request at or after `from` that carries `needle`; its body as one line of JSON.
fn request_after(h: &Harness, from: usize, needle: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let requests = h.mock.requests();
        for body in requests.iter().skip(from) {
            let text = body.to_string();
            if text.contains(needle) {
                return text;
            }
        }
        assert!(
            Instant::now() < deadline,
            "no request after {from} carried {needle:?}; the requests so far: {:#?}",
            h.mock.requests()
        );
        thread::sleep(POLL);
    }
}

/// Away on, the agent restarts the engine, and the new engine is the same away run: the question is refused, the
/// nudges go on, and the report at the end counts both engines.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scripted conversation end to end: the six model turns are the test"
)]
fn an_away_run_restarts_the_engine_and_keeps_working() {
    let dir = tempfile::tempdir().unwrap();
    let next = dir.path().join("spidair-next");
    std::fs::copy(binary(), &next).unwrap();
    let question = json!({
        "questions": [{
            "header": "Parser",
            "question": "Which parser should the fix use?",
            "options": [
                {"label": "The new one", "description": "Hand-written, recursive descent"},
                {"label": "The old one", "description": "The table-driven one it replaces"},
            ],
        }]
    });
    let h = Harness::new(vec![
        // The model turns away mode on, as it does for a real night run.
        Reply::ToolUse {
            id: "toolu_afk".into(),
            name: "afk".into(),
            input: json!({"note": "gone to bed, keep going"}),
            then_text: "away mode is on".into(),
        },
        // Away's first nudge (the list is empty): the model writes the plan into the todo list.
        Reply::ToolUse {
            id: "toolu_todo".into(),
            name: "todo".into(),
            input: json!({"action": "set", "items": [{"text": "ship the parser fix", "status": "in_progress"}]}),
            then_text: "the plan is in the list".into(),
        },
        // Away's nudge with the open item: the model restarts the engine into the new build.
        Reply::ToolUse {
            id: "toolu_restart".into(),
            name: "use_tool".into(),
            input: json!({
                "name": "restart_engine",
                "arguments": {"path": next.display().to_string(), "reason": "the parser fix is built"},
            }),
            then_text: "restarting".into(),
        },
        // The continuation in the new engine: progress on the carried plan, which is what away's unchanged-progress
        // rule counts (a turn that only loads a tool is not progress).
        Reply::ToolUse {
            id: "toolu_todo2".into(),
            name: "todo".into(),
            input: json!({"action": "add", "text": "write the release note", "status": "pending"}),
            then_text: "the release note is on the list".into(),
        },
        // The new engine's registry is fresh, so its own nudge brings the question tool back before it is used.
        Reply::ToolUse {
            id: "toolu_enable".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "ask_user"}),
            then_text: "the question tool is loaded".into(),
        },
        // The model tries to ask the away operator a question.
        Reply::ToolUse {
            id: "toolu_ask".into(),
            name: "use_tool".into(),
            input: json!({"name": "ask_user_question", "arguments": question}),
            then_text: "asked nobody, decided myself".into(),
        },
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(PROMPT);
    // Away is on: the extension's own footer line, in the engine that will hand over.
    term.wait_for("afk since");
    // The restart happens at the end of the turn the tool was called in, and the new engine says so.
    term.wait_for("engine restarted:");
    assert!(
        term.screen().contains("preflight"),
        "the line names the preflight:\n{}",
        term.screen()
    );

    // The new engine continued the run by itself: a request carries the restart line and the agent's reason.
    let continuation = request_at(&h, "engine restarted:").expect("the continuation reached the mock");
    let text = request_after(&h, continuation, "engine restarted:");
    assert!(text.contains("the parser fix is built"), "{text}");

    // Away is on in the new engine: the question the model asked was refused with away's reason, unseen by anyone.
    let refusal = request_after(&h, continuation, "The user is away (away mode), so nobody can answer");
    assert!(
        refusal.contains("Which parser"),
        "the refusal is the answer to the question the model asked: {refusal}"
    );
    // And the nudges go on: the carried todo list is still the plan, so the new engine keeps the run moving.
    let nudge = request_after(&h, continuation, "the user is still away");
    assert!(nudge.contains("ship the parser fix"), "{nudge}");
    // The footer line is back in the new engine: away never went off.
    term.wait_for("afk since");

    // The operator types when they are back. Enter is a prompt only while the agent is idle (while a run goes it
    // steers), and it is the prompt that away reads as "the user is back": wait for the last reply and a settled
    // screen, as the operator would.
    term.wait_for("asked nobody, decided myself");
    term.wait_settled(Duration::from_millis(500));
    term.type_line("back now, what happened?");
    let report = request_after(&h, 0, "Away mode off");
    assert!(report.contains("What the engine did while you were away:"), "{report}");
    assert!(
        report.contains("engine restarted") && report.contains("the parser fix is built"),
        "the report says why the engine restarted: {report}"
    );
    let nudges: u32 = report
        .split("Reminders sent to keep going: ")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    // Every reminder is a message of the conversation, so the request that carries the report holds all of them: those
    // of the engine that handed over and those of the one that took the session.
    let before = h.mock.requests()[..continuation]
        .last()
        .map_or(0, |body| body.to_string().matches(REMINDER).count());
    assert!(before >= 1, "the old engine sent no reminder: {report}");
    let sent = report.matches(REMINDER).count();
    assert!(sent > before, "the new engine sent no reminder: {report}");
    assert_eq!(
        usize::try_from(nudges).ok(),
        Some(sent),
        "the report counts the reminders of both engines: {report}"
    );

    // One session, not a fork: the restart resumed it.
    let session = only_session(&h);
    let written = std::fs::read_to_string(&session).unwrap();
    assert!(holds_entry(&written, "engine_restart"), "{written}");
    assert!(
        holds_entry(&written, "engine_restart_state"),
        "the state the hand-over carried is in the session:\n{written}"
    );
    assert!(written.contains("restart scheduled"), "{written}");
    term.quit();
}
