//! A session of another folder, end to end in a pty against the Anthropic mock: the engine runs in that folder (its tools
//! read its files, the footer shows it) whether the session is opened at the start (`--session`) or from the `/resume`
//! panel of a running engine. A folder that no longer exists keeps the start in the launch folder, with one line.
//!
//! Unix only (pseudo-terminals). The session is written into the harness's store under the folder it records; the
//! folder of the launch is the harness's own working dir.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_session::{Session, default_session_dir};
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{Message, UserMessage};

use crate::interactive_pty::{ENTER, Harness, MODEL, Term};

/// The file the session's folder holds and the session's bash tool reads: its text is what the mock is shown back.
const MARKER: &str = "marker-in-the-session-folder-4815";
/// How long the screen may take to show what a hand-over's new engine draws: it starts again (config, tools, replay), which
/// the coverage build makes slower than the harness's usual wait. Under the test's own time limit.
const HANDOVER_WAIT: Duration = Duration::from_secs(30);
/// How often the screen is read while waiting.
const POLL: Duration = Duration::from_millis(50);
/// The harness's terminal size (`interactive_pty`'s defaults).
const COLS: u16 = 120;
const ROWS: u16 = 36;

/// A session recorded in `cwd`, written into the harness's store with one user message; returns its id.
fn session_of(h: &Harness, cwd: &Path, text: &str) -> String {
    let mut session = Session::create(&default_session_dir(&h.agent, cwd), cwd).unwrap();
    session.append_message(Message::User(UserMessage::new(text))).unwrap();
    session.id().to_owned()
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

/// What the terminal drew from byte `since` of the app's output on, parsed on a screen of its own, and the first bytes
/// written there (the failure message's view of a hand-over).
fn drawn_since(term: &Term, since: usize) -> String {
    let raw = term.raw();
    let bytes = raw.as_bytes().get(since..).unwrap_or_default();
    let mut parser = vt100::Parser::new(NonZeroU16::new(ROWS).unwrap(), NonZeroU16::new(COLS).unwrap(), 0);
    parser.process(bytes);
    let head: String = String::from_utf8_lossy(bytes).chars().take(1500).collect();
    format!("{}\n-- first bytes:\n{head:?}", parser.screen().contents())
}

/// Waits until the screen shows `text` after a hand-over (the output from byte `since` on), up to [`HANDOVER_WAIT`].
/// Otherwise panics with the screen, what the hand-over's engine drew, and its log, so the cause is in the failure.
fn screen_shows_after_handover(h: &Harness, term: &Term, since: usize, text: &str) {
    let deadline = Instant::now() + HANDOVER_WAIT;
    loop {
        let screen = term.screen();
        if screen.contains(text) {
            return;
        }
        if Instant::now() >= deadline {
            let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
            panic!(
                "{text:?} not on the screen within {HANDOVER_WAIT:?}:\n{screen}\n-- drawn by the new engine:\n{}\n-- spidair.log:\n{log}",
                drawn_since(term, since)
            );
        }
        thread::sleep(POLL);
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
    assert!(
        term.screen().contains("an earlier question"),
        "the session's conversation is shown:\n{}",
        term.screen()
    );
    term.type_line("read the marker");
    term.wait_for("the marker is read");
    assert!(
        a_request_carries(&h, MARKER),
        "the tool ran in the session's folder: {:#?}",
        h.mock.requests()
    );
    term.quit();
}

/// `/resume` in a running engine, of a session another folder records (the panel's "all" tab): the engine starts again
/// in that folder with the session, the footer shows it, and its tools run there.
#[test]
fn resume_from_the_panel_moves_the_engine_into_the_session_folder() {
    let h = Harness::new(vec![Reply::Text("first answer".into()), read_the_marker()]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("the first prompt");
    term.wait_for("first answer");

    // Written now, so it is the newest session the store holds: the panel's first row on its "all" tab.
    let (_root, folder) = folder_with_marker();
    session_of(&h, &folder, "the question of the other folder");
    term.type_line("/resume");
    term.wait_for("this folder");
    term.send(b"\t");
    term.wait_for("the question of the other folder");
    let since = term.raw().len();
    term.send(ENTER);

    screen_shows_after_handover(&h, &term, since, &folder.display().to_string());
    screen_shows_after_handover(&h, &term, since, "the question of the other folder");
    term.type_line("read the marker");
    screen_shows_after_handover(&h, &term, since, "the marker is read");
    assert!(a_request_carries(&h, MARKER), "{:#?}", h.mock.requests());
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
    let screen = term.screen();
    assert!(
        screen.contains(&h.cwd.display().to_string()),
        "the footer shows the launch folder:\n{screen}"
    );
    assert!(
        screen.contains("from a folder that was removed"),
        "the session opens:\n{screen}"
    );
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
