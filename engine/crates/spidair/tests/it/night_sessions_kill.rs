//! Night 2026-12-13 (track C): kill -9 of the real binary in a terminal, at random points of a turn, then a resume.
//!
//! Each round runs one session through a completed turn, starts a second turn in a scenario (a streamed reply, a tool
//! call, a checkpoint write), kills the process with SIGKILL, and resumes the file with `--session`. Checks after every
//! kill: each newline-terminated line of the session file is a JSON object, and every complete line that was on disk
//! before the kill is still there, in order (a completed entry is never lost). Checks after the resume: the file opens,
//! the earlier conversation is on the screen, and the request the resumed turn sends passes the API's request-shape
//! rules (the mock answers a body that breaks one with a 400, which the screen would show) and carries the earlier user
//! prompts.
//!
//! Rounds per scenario: `NIGHT_KILL_ROUNDS` (default 2, the gate's share). The night run uses 28 per scenario (112).
//! Unix only (SIGKILL, pseudo-terminals).
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failure should fail the test loudly"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;
use spidair_testkit::request_shape;

use crate::interactive_pty::{Harness, MODEL, Term, user_texts};

/// How long a round waits for one screen text or one exit.
const STEP: Duration = Duration::from_secs(20);

/// The reply texts of the scripted turns; the resumed screen and request are checked against them.
const FIRST_ANSWER: &str = "first answer";
const RESUMED_ANSWER: &str = "resumed answer";
const FIRST_PROMPT: &str = "first prompt";
const SECOND_PROMPT: &str = "second prompt";
const THIRD_PROMPT: &str = "third prompt";

/// The second turn's interruption point.
#[derive(Clone, Copy, Debug)]
enum Scenario {
    /// SIGKILL while the reply streams.
    Stream,
    /// SIGKILL while a bash tool call runs (the assistant's `tool_use` is saved, its result is not).
    ToolCall,
    /// SIGKILL while a write tool call runs (the checkpoint of the turn is written before the file).
    CheckpointWrite,
}

/// A small deterministic generator, so a failing round can be replayed from its seed.
pub(crate) struct Lcg(pub(crate) u64);

impl Lcg {
    pub(crate) fn next_ms(&mut self, max: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % max.max(1)
    }
}

/// The scripted replies of a round for `scenario`: the first turn, the interrupted turn, the resumed turn. A tool call's
/// `then_text` goes to the request after the call whatever the script holds (see `Reply::ToolUse`); it is the resumed
/// answer, so the resumed request gets it when the killed run did not send that request.
fn script(scenario: Scenario) -> Vec<Reply> {
    let second = match scenario {
        Scenario::Stream => Reply::Slow {
            text: "streamed words ".repeat(120),
            chunk_delay: Duration::from_millis(25),
        },
        Scenario::ToolCall => Reply::ToolUse {
            id: "toolu_night_bash".into(),
            name: "bash".into(),
            input: json!({"command": "sleep 3; echo tool-done"}),
            then_text: RESUMED_ANSWER.into(),
        },
        Scenario::CheckpointWrite => Reply::ToolUse {
            id: "toolu_night_write".into(),
            name: "write".into(),
            input: json!({"path": "night-notes.txt", "content": "checkpointed line\n".repeat(20_000)}),
            then_text: RESUMED_ANSWER.into(),
        },
    };
    // The killed run may already have sent the request after a tool call (it takes the `then_text`); the resumed
    // request then takes this one.
    vec![
        Reply::Text(FIRST_ANSWER.into()),
        second,
        Reply::Text(RESUMED_ANSWER.into()),
    ]
}

/// Every `.jsonl` file under the agent dir's sessions folder.
pub(crate) fn session_files(agent: &Path) -> Vec<PathBuf> {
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

/// The single session file of the round (the harness has one folder of sessions).
pub(crate) fn the_session_file(agent: &Path) -> PathBuf {
    let files = session_files(agent);
    assert_eq!(files.len(), 1, "one session file expected, got {files:?}");
    files.into_iter().next().unwrap()
}

/// The newline-terminated lines of `path`. Each one must be a JSON object; the text after the last newline (a torn
/// write of a killed process) is not checked and not returned.
pub(crate) fn complete_lines(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    let Some(end) = text.rfind('\n') else {
        return Vec::new();
    };
    text[..end]
        .split('\n')
        .enumerate()
        .map(|(number, line)| {
            let value: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{}:{} is not JSON ({e}): {line:?}", path.display(), number + 1));
            assert!(value.is_object(), "{}:{} is not an object", path.display(), number + 1);
            line.to_owned()
        })
        .collect()
}

/// Polls until `path` holds `text` (the saver writes an answer after the screen shows it).
pub(crate) fn wait_for_file(path: &Path, text: &str) {
    let deadline = Instant::now() + STEP;
    loop {
        if std::fs::read_to_string(path).is_ok_and(|s| s.contains(text)) {
            return;
        }
        assert!(Instant::now() < deadline, "{text:?} never reached {}", path.display());
        thread::sleep(Duration::from_millis(20));
    }
}

/// SIGKILL to the app, then waits until it is gone.
pub(crate) fn kill9(term: &mut Term) {
    let pid = term.pid().expect("the app has a pid");
    let status = Command::new("kill").args(["-9", &pid.to_string()]).status().unwrap();
    assert!(status.success(), "kill -9 {pid} failed");
    let deadline = Instant::now() + STEP;
    while term.exit_code().is_none() {
        assert!(
            Instant::now() < deadline,
            "the app did not die after SIGKILL:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// The first request of the mock whose user turns contain `text`, once it has arrived (the app sends it after the
/// prompt is typed). Every request so far is in the panic message when none does.
pub(crate) fn request_with(h: &Harness, text: &str) -> serde_json::Value {
    let deadline = Instant::now() + STEP;
    loop {
        let requests = h.mock.requests();
        if let Some(found) = requests
            .iter()
            .find(|body| user_texts(body).iter().any(|t| t.contains(text)))
        {
            return found.clone();
        }
        let turns: Vec<Vec<String>> = requests.iter().map(user_texts).collect();
        assert!(
            Instant::now() < deadline,
            "no request carries {text:?}; requests' user turns: {turns:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// One round: the kill, the checks on the file, the resume, the checks on the resumed request.
fn one_round(scenario: Scenario, seed: u64) {
    let mut rng = Lcg(seed);
    let h = Harness::new(script(scenario));
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(FIRST_PROMPT);
    term.wait_for(FIRST_ANSWER);
    let file = the_session_file(&h.agent);
    wait_for_file(&file, FIRST_ANSWER);
    let before = complete_lines(&file);

    term.type_line(SECOND_PROMPT);
    match scenario {
        Scenario::Stream => {
            term.wait_for("streamed words");
            thread::sleep(Duration::from_millis(rng.next_ms(500)));
        }
        // The delay starts once the call is in the session file: before that the kill would hit no tool call.
        Scenario::ToolCall => {
            wait_for_file(&file, "toolu_night_bash");
            thread::sleep(Duration::from_millis(rng.next_ms(1500)));
        }
        Scenario::CheckpointWrite => {
            wait_for_file(&file, "toolu_night_write");
            thread::sleep(Duration::from_millis(rng.next_ms(50)));
        }
    }
    kill9(&mut term);
    drop(term);

    let after_kill = complete_lines(&file);
    assert!(
        after_kill.len() >= before.len() && after_kill[..before.len()] == before[..],
        "{scenario:?} seed {seed}: a complete line on disk before the kill is gone or changed after it"
    );
    // The command sleeps longer than the delay: the kill hit it, and no result was saved. A write is too quick to say.
    if matches!(scenario, Scenario::ToolCall) {
        assert!(
            !after_kill
                .iter()
                .any(|line| line.contains("\"toolResult\"") && line.contains("toolu_night_bash")),
            "{scenario:?} seed {seed}: the call had ended before the kill"
        );
    }

    let mut resumed = h.spawn(&["--session", file.to_str().unwrap()]);
    resumed.wait_for(FIRST_ANSWER);
    resumed.type_line(THIRD_PROMPT);
    resumed.wait_for(RESUMED_ANSWER);
    // The request that carries the typed prompt: the screen can show an answer to a request the app sent on its own
    // (a resumed run's pending turn) before this one exists.
    let body = request_with(&h, THIRD_PROMPT);
    request_shape::check(&body)
        .unwrap_or_else(|e| panic!("{scenario:?} seed {seed}: invalid request after resume: {e}"));
    let texts = user_texts(&body);
    assert!(
        texts.iter().any(|t| t.contains(FIRST_PROMPT)),
        "{scenario:?} seed {seed}: the resumed request lacks the earlier prompt: {texts:?}"
    );
    let after_resume = complete_lines(&file);
    assert!(
        after_resume.len() >= after_kill.len() && after_resume[..after_kill.len()] == after_kill[..],
        "{scenario:?} seed {seed}: the resume changed a complete line that was on disk"
    );
}

/// The rounds of the night run: `NIGHT_KILL_ROUNDS` per scenario (default 2).
fn rounds() -> u64 {
    std::env::var("NIGHT_KILL_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2)
}

#[test]
fn night_sessions_kill_mid_stream_resumes() {
    for round in 0..rounds() {
        one_round(Scenario::Stream, 1000 + round);
    }
}

#[test]
fn night_sessions_kill_mid_tool_call_resumes() {
    for round in 0..rounds() {
        one_round(Scenario::ToolCall, 2000 + round);
    }
}

#[test]
fn night_sessions_kill_mid_checkpoint_write_resumes() {
    for round in 0..rounds() {
        one_round(Scenario::CheckpointWrite, 3000 + round);
    }
}

/// A kill in the first turn of a new session: the file is created with the session's first lines, so a kill can land
/// before its header is written. Whatever is on disk must either not exist (no conversation was saved) or open again.
fn first_turn_round(seed: u64) {
    let mut rng = Lcg(seed);
    let h = Harness::new(vec![
        Reply::Text(FIRST_ANSWER.into()),
        Reply::Text(RESUMED_ANSWER.into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(FIRST_PROMPT);
    thread::sleep(Duration::from_millis(rng.next_ms(40)));
    kill9(&mut term);
    drop(term);

    let files = session_files(&h.agent);
    for file in &files {
        let len = std::fs::metadata(file).unwrap().len();
        if len == 0 {
            // A file with no bytes is a session that never got a line. Resuming it must still give a usable start.
            println!("first-turn seed {seed}: empty session file {}", file.display());
            continue;
        }
        complete_lines(file);
    }
    let Some(file) = files.first().cloned() else {
        return;
    };
    let resumed = h.spawn(&["--session", file.to_str().unwrap()]);
    resumed.wait_for(MODEL);
    let screen = resumed.screen();
    assert!(
        !screen.contains("not a session file") && !screen.contains("Error"),
        "first-turn seed {seed}: the session file does not open:\n{screen}"
    );
}

/// The first turn again, killed once the model has the request and its reply is still streaming: the prompt is on disk
/// by then, so there is a file, and it opens.
fn first_turn_after_the_request_round() {
    let h = Harness::new(vec![Reply::Slow {
        text: "streamed words ".repeat(120),
        chunk_delay: Duration::from_millis(25),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line(FIRST_PROMPT);
    request_with(&h, FIRST_PROMPT);
    term.wait_for("streamed words");
    let deadline = Instant::now() + STEP;
    while !session_files(&h.agent)
        .iter()
        .any(|f| std::fs::read_to_string(f).is_ok_and(|s| s.contains(FIRST_PROMPT)))
    {
        assert!(
            Instant::now() < deadline,
            "the first prompt never reached a session file"
        );
        thread::sleep(Duration::from_millis(20));
    }
    kill9(&mut term);
    drop(term);

    let file = the_session_file(&h.agent);
    assert!(
        complete_lines(&file).iter().any(|line| line.contains(FIRST_PROMPT)),
        "the killed session lost its prompt"
    );
    let resumed = h.spawn(&["--session", file.to_str().unwrap()]);
    resumed.wait_for(FIRST_PROMPT);
}

#[test]
fn night_sessions_kill_in_the_first_turn_leaves_an_openable_file() {
    for round in 0..rounds() {
        first_turn_round(5000 + round);
    }
    first_turn_after_the_request_round();
}
