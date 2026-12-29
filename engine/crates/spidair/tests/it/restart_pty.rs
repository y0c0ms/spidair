//! The engine restart end to end, in a pty against the Anthropic mock: `/restart` and the `restart_engine` tool hand
//! the session over to a second build of the binary, and the same session keeps working in the same terminal.
//!
//! Unix only (pseudo-terminals). The "second build" is a copy of the built `spidair` (another file on disk, so the
//! candidate check accepts it); a real session rebuilds the binary in place instead.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, user_texts};
use crate::support::session::holds_entry;

/// How long the restart (preflight, exec, the new engine's first frame) may take.
const RESTART_WAIT: Duration = Duration::from_secs(30);
/// How often the restart's answer is read.
const POLL: Duration = Duration::from_millis(50);

/// The session files of the harness's agent dir, sorted.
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

/// The one session file of this harness; panics when there is none or several.
fn only_session(h: &Harness) -> PathBuf {
    let files = session_files(h);
    assert_eq!(files.len(), 1, "one session file, got {files:?}");
    files[0].clone()
}

/// Waits until a request to the mock carries `needle` in one of its user messages.
fn a_request_carries(h: &Harness, needle: &str) -> String {
    let deadline = Instant::now() + RESTART_WAIT;
    loop {
        for body in h.mock.requests() {
            let texts = user_texts(&body);
            if let Some(text) = texts.iter().find(|text| text.contains(needle)) {
                return text.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "no request carried {needle:?}; the requests so far: {:#?}",
            h.mock.requests()
        );
        thread::sleep(POLL);
    }
}

/// `/restart <second build>`: the terminal is restored, the new engine resumes the same session, writes its entry
/// and keeps taking prompts.
#[test]
fn the_operator_restarts_into_a_second_build_and_the_session_continues() {
    let h = Harness::new(vec![
        Reply::Text("first answer".into()),
        Reply::Text("second answer".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("first answer");
    let session = only_session(&h);
    let before = std::fs::read_to_string(&session).unwrap();

    let next = h.second_build();
    term.type_line(&format!("/restart {}", next.display()));
    term.wait_for("engine restarted:");
    assert!(
        term.screen().contains("preflight"),
        "the line names the preflight:\n{}",
        term.screen()
    );

    // The same session file, still the only one, now holding the restart entry and the earlier conversation.
    let files = session_files(&h);
    assert_eq!(files, vec![session.clone()], "the session did not change");
    // No second session directory: the new engine's identity is the resumed file's, its checkpoints under that folder.
    let folder = session.parent().expect("session folder");
    let dirs: Vec<PathBuf> = std::fs::read_dir(folder)
        .expect("session folder")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(
        dirs,
        vec![session.with_extension("")],
        "the restart made no other session directory"
    );
    let after = std::fs::read_to_string(&session).unwrap();
    assert!(
        holds_entry(&after, "engine_restart"),
        "the new engine writes the restart entry:\n{after}"
    );
    assert!(after.contains("first answer"), "the conversation carried over");
    assert!(after.len() > before.len(), "the restart entry was appended");

    // The resumed engine is live: a prompt typed now is answered on the same pty.
    term.type_line("second prompt");
    term.wait_for("second answer");
    assert_eq!(
        session_files(&h),
        vec![session],
        "still one session: the restart resumed it, it did not fork"
    );
    term.quit();
}

/// The agent's `restart_engine`: the tool's result is saved, the engine restarts at the end of the turn, and the new
/// engine continues the run by itself with the line and the reason.
#[test]
fn the_agent_restarts_the_engine_and_the_run_continues() {
    let dir = tempfile::tempdir().unwrap();
    let next = dir.path().join("spidair-next");
    std::fs::copy(crate::interactive_pty::binary(), &next).unwrap();
    let h = Harness::new(vec![
        Reply::ToolUse {
            id: "toolu_restart_1".into(),
            // The mock's model is not a native-tool-change model, so a loaded tool is called through `use_tool`.
            name: "use_tool".into(),
            input: json!({
                "name": "restart_engine",
                "arguments": {"path": next.display().to_string(), "reason": "the parser fix is built"},
            }),
            then_text: "restarting".into(),
        },
        Reply::Text("continued after the restart".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    // The prompt loads the dormant `restart` bundle, so the model's call reaches a declared tool.
    term.type_line("restart the engine into the new build, the parser fix is built");
    term.wait_for("engine restarted:");

    // The new engine starts a run by itself: a request carries the line and the agent's reason, with nothing typed.
    let continuation = a_request_carries(&h, "engine restarted:");
    assert!(
        continuation.contains("the parser fix is built"),
        "the continuation carries the reason: {continuation}"
    );

    let session = only_session(&h);
    let text = std::fs::read_to_string(&session).unwrap();
    assert!(
        holds_entry(&text, "engine_restart"),
        "the new engine writes the restart entry:\n{text}"
    );
    // The tool's result was saved before the hand-over: the new engine resumes a session that has it.
    assert!(
        text.contains("restart scheduled"),
        "the tool result is in the session before the restart:\n{text}"
    );
    term.wait_for("restarting");
    term.quit();
}

/// `/restart` with no path on the build that runs: nothing is handed over, the notice says so and names the way to run
/// another build, and the session keeps taking prompts on the same pty.
#[test]
fn restart_without_a_path_on_the_running_build_says_so() {
    let h = Harness::new(vec![
        Reply::Text("still here".into()),
        Reply::Text("after the notice".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("still here");
    term.type_line("/restart");
    term.wait_for("already running this build");
    assert!(
        !term.screen().contains("restart refused") && !term.screen().contains("engine restarted:"),
        "no refusal and no hand-over:\n{}",
        term.screen()
    );
    term.type_line("are you still there?");
    term.wait_for("after the notice");
    term.quit();
}

/// A candidate that fails its preflight keeps the old engine running: the refusal carries its output, nothing is
/// handed over, and the session keeps taking prompts.
#[test]
fn a_candidate_that_cannot_start_keeps_the_old_engine() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new(vec![
        Reply::Text("still here".into()),
        Reply::Text("after the refusal".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("still here");
    let bad = h.cwd.join("bad-spidair");
    std::fs::write(&bad, "#!/bin/sh\necho 'models.json: broken' >&2\nexit 3\n").unwrap();
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
    term.type_line(&format!("/restart {}", bad.display()));
    term.wait_for("restart refused");
    // The refusal carries what the candidate printed.
    term.wait_for("models.json: broken");
    // No hand-over happened: the same engine answers the next prompt on the same pty.
    term.type_line("are you still there?");
    term.wait_for("after the refusal");
    assert!(
        !term.screen().contains("engine restarted:"),
        "the failed preflight did not restart:\n{}",
        term.screen()
    );
    term.quit();
}

/// A bare start (no session file yet), then `/resume` of a session the folder already has, in the same process: the
/// recall tool reads the switched file, the herdr pane file names it, and the checkpoints go under its folder, not the
/// folder of the session the process started with (which never gets a directory, having no turn).
#[test]
fn a_session_switched_in_the_process_is_the_one_recall_checkpoints_and_the_pane_file_follow() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new(vec![
        Reply::Text("the zebra answer".into()),
        Reply::ToolUse {
            id: "toolu_write".into(),
            name: "write".into(),
            input: json!({"path": "note.txt", "content": "switched"}),
            then_text: "noted".into(),
        },
        Reply::ToolUse {
            id: "toolu_recall".into(),
            name: "use_tool".into(),
            input: json!({"name": "recall", "arguments": {"query": "zebra"}}),
            then_text: "recalled".into(),
        },
    ]);
    let mut first = h.spawn(&[]);
    first.wait_for(MODEL);
    first.type_line("the zebra prompt");
    first.wait_for("the zebra answer");
    first.quit();
    let old = only_session(&h);

    let state = h.agent.join("xdg-state");
    std::fs::create_dir_all(&state).unwrap();
    let herdr = h.agent.join("herdr");
    std::fs::write(&herdr, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (herdr, state) = (herdr.display().to_string(), state.display().to_string());
    let mut bare = h.spawn_with(
        &[],
        &[
            ("HERDR_ENV", "1"),
            ("HERDR_BIN_PATH", herdr.as_str()),
            ("HERDR_PANE_ID", "w9:p1"),
            ("XDG_STATE_HOME", state.as_str()),
        ],
    );
    bare.wait_for(MODEL);
    // `/resume` lists the folder's sessions; the bare start has no file, so the first row is the old one.
    bare.type_line("/resume");
    bare.wait_for("the zebra prompt");
    bare.send(b"\r");
    bare.wait_for("the zebra answer");

    // The pane file names the switched session's file.
    wait_for_pane_file(&PathBuf::from(&state).join("spidair/herdr-panes/w9_p1.json"), &old);

    // A write in the switched session: its turn lands under the old session's folder, and no other folder appears.
    bare.type_line("write the note");
    bare.wait_for("noted");
    let folder = old.parent().unwrap();
    let dirs: Vec<PathBuf> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(dirs, vec![old.with_extension("")], "a checkpoint folder went elsewhere");
    let turns = std::fs::read_dir(old.with_extension("").join("checkpoints/turns"))
        .unwrap()
        .count();
    assert!(
        turns >= 2,
        "the write's turn is not under the switched session: {turns} turns"
    );

    // Recall reads the switched file: a recall that still named the bare start's file answers "cannot read".
    bare.type_line("recall the zebra");
    bare.wait_for("recalled");
    // What recall found, not only that it did not fail: the answer is in the switched file alone.
    let found = h
        .mock
        .requests()
        .iter()
        .flat_map(crate::support::mock::tool_results)
        .any(|r| r.contains("the zebra answer"));
    assert!(found, "recall found nothing of the switched session");
    assert!(
        !h.mock
            .requests()
            .iter()
            .any(|body| body.to_string().contains("recall cannot read the session")),
        "recall read the file the process started with"
    );
    bare.quit();
}

/// Waits until the pane file at `pane` names `session` as its `sessionFile`.
fn wait_for_pane_file(pane: &Path, session: &Path) {
    let deadline = Instant::now() + RESTART_WAIT;
    loop {
        let record = std::fs::read_to_string(pane)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if record
            .as_ref()
            .is_some_and(|r| r["sessionFile"] == json!(session.display().to_string()))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the pane file does not name the switched session: {record:?}"
        );
        thread::sleep(POLL);
    }
}

/// A session file of about `bytes` bytes in `dir`: a header and custom entries, chained by their parent. It opens and
/// loads as any session does; the entries are not messages, so the transcript stays empty.
#[expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]
pub(crate) fn big_session(dir: &Path, bytes: usize) -> PathBuf {
    use std::fmt::Write as _;
    let path = dir.join("big-session.jsonl");
    let pad = "x".repeat(1000);
    let mut text = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"big\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":\"{}\"}}\n",
        dir.display()
    );
    let mut parent = String::new();
    let mut i = 0;
    while text.len() < bytes {
        let id = format!("e{i}");
        let parent_field = if parent.is_empty() {
            String::new()
        } else {
            format!("\"parentId\":\"{parent}\",")
        };
        writeln!(
            text,
            "{{\"type\":\"custom\",\"id\":\"{id}\",{parent_field}\"timestamp\":\"2026-01-01T00:00:00Z\",\"customType\":\"fixture\",\"data\":{{\"pad\":\"{pad}\"}}}}"
        )
        .expect("the fixture line is written");
        parent = id;
        i += 1;
    }
    std::fs::write(&path, text).expect("the fixture session is written");
    path
}

/// `/restart` of a candidate that takes two seconds to refuse: the status line is on screen within half a second of
/// Enter, a key typed while the check runs is not taken by the old engine (no answer comes before the refusal), and it
/// reaches the old engine once the refusal is said, so nothing typed during the restart is lost.
#[test]
fn the_restart_check_shows_its_status_at_once_and_keeps_the_keys_typed_meanwhile() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new(vec![
        Reply::Text("still here".into()),
        Reply::Text("after the refusal".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("still here");
    let slow = h.cwd.join("slow-spidair");
    std::fs::write(&slow, "#!/bin/sh\nsleep 2\necho 'models.json: broken' >&2\nexit 3\n").unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
    let entered = Instant::now();
    term.type_line(&format!("/restart {}", slow.display()));
    term.wait_for("checking the new build");
    assert!(
        entered.elapsed() < Duration::from_millis(500),
        "the status line is drawn within 500 ms of Enter: {:?}",
        entered.elapsed()
    );
    // Typed while the candidate is checked: the old engine does not read it until the refusal is said.
    term.type_line("kept");
    term.wait_for("restart refused");
    assert!(
        !term.screen().contains("after the refusal"),
        "no answer comes before the refusal: the key waited:\n{}",
        term.screen()
    );
    // The status line is removed after the refusal is sent (the check task ends on its own): the line is waited for, not
    // read at the moment the refusal shows, which a loaded runner draws first.
    term.wait_until_gone("checking the new build");
    // The key the old engine kept is now read: it is the prompt the mock answers last.
    term.wait_for("after the refusal");
    term.quit();
}

/// A start that loads a session of tens of megabytes: the loading frame is on the screen before the transcript, and it
/// shows the progress of the load (a percentage below 100 while the bytes are read).
#[test]
fn a_big_session_shows_its_loading_frame_before_the_load() {
    let h = Harness::new(vec![Reply::Text("unused".into())]);
    let session = big_session(&h.cwd, 60 << 20);
    let session = session.display().to_string();
    let started = Instant::now();
    let mut term = h.spawn(&["--session", &session]);
    term.wait_for("Loading session (");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "the first frame comes within 500 ms of the start: {:?}",
        started.elapsed()
    );
    assert!(
        !term.screen().contains(MODEL),
        "the loading frame is the first frame:\n{}",
        term.screen()
    );
    let mut seen_progress = false;
    let deadline = Instant::now() + RESTART_WAIT;
    while Instant::now() < deadline {
        let screen = term.screen();
        if screen.contains(MODEL) {
            break;
        }
        // The digits before each " %": a figure that moved is above 0, and the load is not over below 100.
        seen_progress |= screen.match_indices(" %").any(|(at, _)| {
            let before = &screen[..at];
            let digits = &before[before.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
            digits.parse::<u8>().is_ok_and(|percent| (1..100).contains(&percent))
        });
        thread::sleep(POLL);
    }
    assert!(
        seen_progress,
        "the loading frame shows a percentage between 0 and 100:\n{}",
        term.screen()
    );
    term.wait_for(MODEL);
    term.quit();
}

/// Alt+Enter: the prompt's text is queued for after the run.
const ALT_ENTER: &[u8] = b"\x1b\r";

/// A turn that streams for a few seconds, with `/restart next` accepted and one message queued during it.
fn restart_during_a_turn(h: &Harness, next: &Path) -> crate::interactive_pty::Term {
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("start the long answer");
    term.wait_for("streamed words");
    term.type_line(&format!("/restart {}", next.display()));
    term.wait_for("restarts when this turn ends");
    term.send(b"queued meanwhile");
    term.send(ALT_ENTER);
    term.wait_for("queued meanwhile");
    term
}

/// A reply that streams long enough for a restart to be checked during it.
fn long_reply() -> Reply {
    Reply::Slow {
        text: "streamed words ".repeat(120),
        chunk_delay: Duration::from_millis(30),
    }
}

/// The checked build is gone when the turn ends: the engine stopped itself first and quit without a word, and the queued message
/// was lost.
#[test]
fn a_build_removed_before_the_turn_ends_leaves_the_engine_running() {
    let h = Harness::new(vec![long_reply(), Reply::Text("answer to the queued one".into())]);
    let next = h.second_build();
    let mut term = restart_during_a_turn(&h, &next);
    std::fs::remove_file(&next).unwrap();
    term.wait_for("restart cancelled: the new build changed or is gone");
    a_request_carries(&h, "queued meanwhile");
    term.wait_for("answer to the queued one");
    term.quit();
}

/// The new build passes its check and cannot be started (its interpreter is gone): the engine has stopped by then. It says why
/// on the normal screen, and the next start of the session gives the queued message back.
#[test]
fn a_restart_that_fails_to_start_the_build_says_why_and_keeps_the_queued_message() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new(vec![long_reply()]);
    let interpreter = h.cwd.join("shell");
    std::fs::copy("/bin/sh", &interpreter).unwrap();
    let next = h.cwd.join("next-spidair");
    let script = format!("#!{}\necho 'spidair 0.2.0 (feed)'\n", interpreter.display());
    std::fs::write(&next, script).unwrap();
    std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut term = restart_during_a_turn(&h, &next);
    std::fs::remove_file(&interpreter).unwrap();
    term.wait_for("restart failed:");
    term.wait_for("Resume this session");
    let deadline = Instant::now() + RESTART_WAIT;
    while term.is_running() {
        assert!(Instant::now() < deadline, "the engine ends:\n{}", term.screen());
        thread::sleep(POLL);
    }

    let mut again = h.spawn(&["-c"]);
    again.wait_for("The last restart failed");
    again.wait_for("queued meanwhile");
    again.quit();
}
