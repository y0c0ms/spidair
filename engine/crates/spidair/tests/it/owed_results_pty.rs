//! The result of a subagent run that finished while no engine could deliver it: the next start hands it to the model, and
//! the session file and the screen have it too. The built binary in a pty against the Anthropic mock. Unix only.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL};
use crate::night_sessions_kill::{complete_lines, the_session_file, wait_for_file};

const REPORT: &str = "REPORT-OF-THE-WORKER: all four tests pass.";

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
