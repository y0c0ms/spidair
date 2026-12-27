//! A session of another folder, end to end in a pty against the Anthropic mock: the engine starts in the folder the session
//! records (its tools read its files, the footer shows it), and a folder that no longer exists keeps the start in the
//! launch folder, with one line saying so. A running engine's `/resume` of such a session moves the run into the
//! session's folder in process: its conversation is drawn, its bash tool runs there, and the next prompt goes to the
//! session's own file. A session brought over from another tool moves nothing before the operator says yes, and a restart
//! keeps the answer.
//!
//! Unix only (pseudo-terminals). The session is written into the harness's store under the folder it records; the
//! folder of the launch is the harness's own working dir.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};

use serde_json::json;
use spidair_session::{Session, default_session_dir};
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{Message, UserMessage};

use crate::imported_session_folder::{IMPORTED, imported_session};
use crate::interactive_pty::{ENTER, Harness, MODEL};

/// The file the session's folder holds and the session's bash tool reads: its text is what the mock is shown back.
const MARKER: &str = "marker-in-the-session-folder-4815";

/// A session recorded in `cwd`, written into the harness's store with one user message; returns its id.
fn session_of(h: &Harness, cwd: &Path, text: &str) -> String {
    session_file_of(h, cwd, text).0
}

/// A folder of its own with the marker file in it (the folder a session records).
fn folder_with_marker() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::Builder::new().prefix("resume-folder").tempdir().unwrap();
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("marker.txt"), MARKER).unwrap();
    let folder = folder.canonicalize().unwrap();
    (root, folder)
}

/// The mock's script for one question: a bash call that reads the marker, then a reply that names what it read.
fn read_the_marker() -> Reply {
    Reply::ToolUse {
        id: "toolu_marker".into(),
        name: "bash".into(),
        input: json!({"command": "cat marker.txt"}),
        then_text: "the marker is read".into(),
    }
}

/// Whether a request the mock received carries `text` anywhere (the tool's output goes back to the model in one).
fn a_request_carries(h: &Harness, text: &str) -> bool {
    h.mock.requests().iter().any(|body| body.to_string().contains(text))
}

/// `--session <id>` of a session another folder records: the footer shows that folder, and the bash tool reads the files
/// of that folder, not the launch folder's.
#[test]
fn a_session_of_another_folder_opens_there_and_its_tools_run_there() {
    let h = Harness::new(vec![read_the_marker()]);
    let (_root, folder) = folder_with_marker();
    let id = session_of(&h, &folder, "an earlier question");

    let mut term = h.spawn(&["--session", &id]);
    term.wait_for(&folder.display().to_string());
    term.wait_for("an earlier question");
    term.type_line("read the marker");
    term.wait_for("the marker is read");
    assert!(
        a_request_carries(&h, MARKER),
        "the tool ran in the session's folder: {:#?}",
        h.mock.requests()
    );
    term.quit();
}

/// A session whose recorded folder is gone: the engine opens it in the launch folder, and one line says so.
#[test]
fn a_session_whose_folder_is_gone_opens_here_with_one_line_saying_so() {
    let h = Harness::new(vec![Reply::Text("unused".into())]);
    let (root, _folder) = folder_with_marker();
    let gone = root.path().join("removed-project");
    let id = session_of(&h, &gone, "from a folder that was removed");

    let mut term = h.spawn(&["--session", &id]);
    term.wait_for("does not exist here");
    term.wait_for(&h.cwd.display().to_string());
    term.wait_for("from a folder that was removed");
    term.quit();
}

/// A session recorded in the launch folder itself: nothing moves and no line is shown.
#[test]
fn a_session_of_the_launch_folder_opens_without_a_notice() {
    let h = Harness::new(vec![Reply::Text("unused".into())]);
    let id = session_of(&h, &h.cwd, "a question of this folder");
    let mut term = h.spawn(&["--session", &id]);
    term.wait_for(&h.cwd.display().to_string());
    term.wait_for("a question of this folder");
    assert!(!term.screen().contains("does not exist here"), "{}", term.screen());
    term.quit();
}

/// The session file `session_of` writes, with its id.
fn session_file_of(h: &Harness, cwd: &Path, text: &str) -> (String, PathBuf) {
    let mut session = Session::create(&default_session_dir(&h.agent, cwd), cwd).unwrap();
    session.append_message(Message::User(UserMessage::new(text))).unwrap();
    (session.id().to_owned(), session.path().to_path_buf())
}

/// `/resume` of a session another folder records, from the panel of a running engine: the session opens here, in its
/// folder. Its conversation is drawn, the notice names the folder, the bash tool runs there, and the next prompt is saved
/// into the same session file.
#[test]
fn resume_from_the_panel_opens_a_session_of_another_folder_there() {
    let h = Harness::new(vec![
        Reply::Text("first answer".into()),
        read_the_marker(),
        Reply::Text("the follow-up answer".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("the first prompt");
    term.wait_for("first answer");

    let (_root, folder) = folder_with_marker();
    let (_id, file) = session_file_of(&h, &folder, "the question of the other folder");
    term.type_line("/resume");
    term.wait_for("this folder");
    term.send(b"\t");
    term.send(b"the question of the other folder");
    term.wait_for("1 msg");
    term.send(ENTER);

    term.wait_for(&format!("Resumed session in {}.", folder.display()));
    assert!(
        term.screen().contains("the question of the other folder"),
        "the conversation of the session is drawn: {}",
        term.screen()
    );
    assert!(!term.screen().contains("Session not opened"), "{}", term.screen());
    // The folder is part of the system prompt (its cwd section, its context files), so the first request in the folder
    // moves the cached prefix: declared as a bust, as a model switch is.
    h.mock.expect_bust("folder switch");
    term.type_line("read the marker");
    term.wait_for("the marker is read");
    assert!(
        a_request_carries(&h, MARKER),
        "the bash tool ran in the session's folder: {:#?}",
        h.mock.requests()
    );
    term.type_line("a follow-up question");
    term.wait_for("the follow-up answer");
    term.quit();

    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(
        saved.contains("a follow-up question"),
        "the next prompt is saved into the session's own file"
    );
    let files = std::fs::read_dir(default_session_dir(&h.agent, &folder))
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "jsonl")
        })
        .count();
    assert_eq!(files, 1, "no second session file is started in the folder");
}

/// What the start asks before it moves into the folder of an imported session.
const QUESTION: &str = "Move into the session's folder?";

/// `--session` of an imported session: the run starts in the launch folder and asks. Enter is no: the tools work in the
/// launch folder, and a restart neither moves the run nor asks again.
#[test]
fn an_imported_session_moves_nothing_on_a_no_and_a_restart_keeps_the_answer() {
    let h = Harness::new(vec![
        read_the_marker(),
        Reply::Text("after the restart".into()),
        read_the_marker(),
    ]);
    let (_root, folder) = folder_with_marker();
    imported_session(&h.agent, &folder);
    let mut term = h.spawn(&["--session", IMPORTED]);
    term.wait_for(QUESTION);
    term.send(ENTER);
    term.wait_for("The run stays in this folder");
    term.type_line("read the marker");
    term.wait_for("the marker is read");
    assert!(!a_request_carries(&h, MARKER), "the tool ran in the launch folder");

    term.type_line(&format!("/restart {}", h.second_build().display()));
    term.wait_for("engine restarted:");
    term.type_line("go on");
    term.wait_for("after the restart");
    assert!(!term.screen().contains(QUESTION), "{}", term.screen());
    term.type_line("read the marker again");
    term.wait_until_gone("Working");
    crate::interactive_pty::wait_for_requests(&h.mock, 5);
    assert!(!a_request_carries(&h, MARKER), "still in the launch folder");
    term.quit();
}

/// The same start with a yes: the run works in the session's folder, also after a restart.
#[test]
fn an_imported_session_moves_the_run_on_a_yes_and_a_restart_stays_there() {
    let h = Harness::new(vec![read_the_marker(), Reply::Text("after the restart".into())]);
    let (_root, folder) = folder_with_marker();
    imported_session(&h.agent, &folder);
    let mut term = h.spawn(&["--session", IMPORTED]);
    term.wait_for(QUESTION);
    assert!(
        term.screen().contains(&folder.display().to_string()),
        "{}",
        term.screen()
    );
    term.send(b"\x1b[A");
    term.send(ENTER);
    term.wait_for("The run moved to");
    term.type_line("read the marker");
    term.wait_for("the marker is read");
    assert!(a_request_carries(&h, MARKER), "the tool ran in the session's folder");
    term.type_line(&format!("/restart {}", h.second_build().display()));
    term.wait_for("engine restarted:");
    term.wait_for(&folder.display().to_string());
    assert!(!term.screen().contains(QUESTION), "{}", term.screen());
    term.type_line("go on");
    term.wait_for("after the restart");
    term.quit();
}

/// The home folder is never the answer to a question: the run says why it stays.
#[test]
fn an_imported_session_of_the_home_folder_opens_here_without_a_question() {
    let h = Harness::new(vec![Reply::Text("unused".into())]);
    let home = h.agent.parent().unwrap().join("home");
    imported_session(&h.agent, &home);
    let mut term = h.spawn(&["--session", IMPORTED]);
    term.wait_for("the home directory");
    term.wait_for(&h.cwd.display().to_string());
    assert!(!term.screen().contains(QUESTION), "{}", term.screen());
    term.quit();
}
