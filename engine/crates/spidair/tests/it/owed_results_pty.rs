//! The result of a subagent run that finished while no engine could deliver it: the next start hands it to the model, and
//! the session file and the screen have it too. The built binary in a pty against the Anthropic mock. Unix only.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;

use crate::cache_switch_pty::{answered_session, price_models_with_native};
use crate::interactive_pty::{ESC, Harness, MODEL, wait_for_requests};
use crate::night_sessions_kill::{complete_lines, the_session_file, wait_for_file};
use crate::support::IsolateState as _;

const REPORT: &str = "REPORT-OF-THE-WORKER: all four tests pass.";

/// Whether the record of that run says that its report reached the model.
fn delivered(h: &Harness) -> bool {
    let text = fs::read_to_string(h.agent.join("subagents/runs/run-0badcafe/run.json")).unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["delivered"]
        .as_bool()
        .unwrap()
}

/// Writes the record of a finished run of session `session` whose result was not delivered.
fn leave_a_finished_run(h: &Harness, session: &str) {
    let dir = h.agent.join("subagents/runs/run-0badcafe");
    fs::create_dir_all(&dir).unwrap();
    let output = dir.join("output.md");
    fs::write(&output, format!("## done 2026-12-20T10:00:04.000Z\n\n{REPORT}\n")).unwrap();
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let record = json!({
        "owner": {"pid": pid, "start": 1},
        "node": {"id": "run-0badcafe", "agent": "worker", "task": "t", "status": "done", "depth": 1, "cwd": h.cwd,
                 "output": output, "startedMs": 1, "endedMs": 2, "turns": 1, "toolCalls": 0, "tokens": 10, "activity": "x"},
        "parent_session": session,
        "delivered": false,
        "worktree_requested": false,
    });
    fs::write(dir.join("run.json"), record.to_string()).unwrap();
}

#[test]
fn a_result_recovered_at_a_start_is_in_the_session_file_and_on_the_screen() {
    let h = Harness::new(vec![
        Reply::Text("first answer".into()),
        Reply::Text("the report is noted".into()),
    ]);
    let mut first = h.spawn(&[]);
    first.wait_for(MODEL);
    first.type_line("first prompt");
    first.wait_for("first answer");
    first.quit();
    let file = the_session_file(&h.agent);
    let header: Value = serde_json::from_str(&complete_lines(&file)[0]).unwrap();
    leave_a_finished_run(&h, header["id"].as_str().unwrap());

    let mut second = h.spawn(&["-c"]);
    second.wait_for("the report is noted");
    // The message is one closed line: its first words name the run.
    second.wait_for("Background job run-0badcafe (subagent) done");
    wait_for_file(&file, "the report is noted");
    second.quit();
    let results = complete_lines(&file)
        .iter()
        .filter(|line| line.contains("\"job_result\"") && line.contains(REPORT))
        .count();
    assert_eq!(results, 1, "the model has read it, so the file must hold it");
}

/// Line mode (no terminal, no `-p`) hands an owed report to the model as soon as it starts, before anything is typed.
#[test]
fn line_mode_delivers_an_owed_report_at_its_start() {
    let h = Harness::new(vec![Reply::Text("noted".into())]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "owed", 40_000, 10_000, None);
    leave_a_finished_run(&h, "owed");
    let scratch = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(crate::interactive_pty::binary())
        .args(["--session", session.to_str().unwrap()])
        .current_dir(&h.cwd)
        .isolate_state(scratch.path())
        .env("HOME", scratch.path())
        .env("SPIDAIR_AGENT_DIR", &h.agent)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let requests = wait_for_requests(&h.mock, 1);
    assert!(requests[0]["messages"].to_string().contains(REPORT), "{}", requests[0]);
    wait_for_file(&session, "noted");
    drop(child.stdin.take());
    child.wait().unwrap();
}

/// "Not now" to the report's question, then `/new`: the report went to the new conversation, and its own never got it.
#[test]
fn a_report_put_off_does_not_go_to_the_session_opened_next() {
    let h = Harness::new(vec![Reply::Text("fresh answer".into())]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "owed", 40_000, 10_000, None);
    leave_a_finished_run(&h, "owed");
    let mut term = h.spawn_sized(&["--session", session.to_str().unwrap()], &[], 160, 40);
    term.wait_for("Go on now");
    term.send(ESC);
    term.wait_until_gone("Go on now");
    term.type_line("/new");
    term.wait_for("New session started");
    term.type_line("fresh prompt");
    term.wait_for("fresh answer");
    let requests = wait_for_requests(&h.mock, 1);
    term.quit();
    assert!(!requests[0].to_string().contains(REPORT), "{}", requests[0]);
    assert!(!delivered(&h), "the next start of its session delivers it");
}

/// `spidair -p` without a prompt gave the report to the model's conversation and ended before the file had it: it was lost.
#[test]
fn print_mode_without_a_prompt_leaves_an_owed_report_for_the_next_start() {
    let h = Harness::new(vec![Reply::Text("one answer".into())]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "owed", 40_000, 10_000, None);
    leave_a_finished_run(&h, "owed");
    let file = session.to_str().unwrap();
    let term = h.spawn(&["-p", "--session", file]);
    term.wait_for("no prompt");
    assert!(!delivered(&h), "nobody has it yet");

    // With a prompt the report joins its run: one request, one answer.
    let term = h.spawn(&["-p", "--session", file, "what did it say?"]);
    term.wait_for("one answer");
    let requests = wait_for_requests(&h.mock, 1);
    let sent = requests[0]["messages"].to_string();
    assert!(sent.contains(REPORT) && sent.contains("what did it say?"), "{sent}");
    wait_for_file(&session, REPORT);
}
