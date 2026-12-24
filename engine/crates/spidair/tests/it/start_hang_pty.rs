//! A start whose surroundings do not answer, in a pty (issue #108): a folder on a share whose host is gone. There is a picture
//! at once, it says what the start waits for, and spidair.log names the step.
//!
//! The dead share is real (`engine/tools/dead-share.py`: a FUSE file system nobody serves), so it is Linux only, and needs
//! unprivileged user namespaces. The Windows cases are in `start_hang_windows.rs`.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term, binary};

/// The picture comes this fast whatever holds the start. The limit of the issue is 2 s; a debug build on a busy machine
/// needs part of it only to start.
pub(crate) const PICTURE: Duration = Duration::from_secs(4);
/// The watchdog's first line comes after 5 s.
const LOGGED: Duration = Duration::from_secs(12);
const CTRL_C: &[u8] = b"\x03";

/// A share whose host is gone, and the harness of the app that meets it.
struct Dead {
    h: Harness,
    share: PathBuf,
}

/// `None` (and a line that says why) where the share cannot be made. The gate's machine must be able to.
fn dead_share() -> Option<Dead> {
    let h = Harness::new(vec![Reply::Text("hello".into())]);
    let share = h.agent.with_file_name("share");
    std::fs::create_dir(&share).unwrap();
    let probe = std::process::Command::new("python3")
        .args([tool().as_os_str(), share.as_os_str(), "--".as_ref(), "true".as_ref()])
        .output();
    let failed = match probe {
        Ok(out) if out.status.success() => return Some(Dead { h, share }),
        Ok(out) => String::from_utf8_lossy(&out.stderr).into_owned(),
        Err(e) => e.to_string(),
    };
    assert!(std::env::var_os("CI").is_none(), "the gate runs these tests: {failed}");
    eprintln!("skipped: {failed}");
    None
}

fn tool() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/dead-share.py")
}

impl Dead {
    fn path(&self, below: &str) -> String {
        self.share.join(below).display().to_string()
    }

    fn spawn(&self, options: &[&str], args: &[&str], env: &[(&str, &str)]) -> Term {
        let (tool, share, exe) = (tool().display().to_string(), self.path(""), binary());
        let share = share.trim_end_matches('/');
        let mut all = vec![tool.as_str()];
        all.extend_from_slice(options);
        all.extend([share, "--", exe.as_str()]);
        all.extend_from_slice(args);
        self.h.spawn_program("python3", &all, env)
    }
}

/// `spidair.log` has `text`, soon.
pub(crate) fn wait_logged(term: &Term, text: &str) {
    let begun = Instant::now();
    while !term.log_text().contains(text) {
        assert!(
            begun.elapsed() < LOGGED,
            "{text:?} is not in the log:\n{}\nscreen:\n{}",
            term.log_text(),
            term.screen()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The start waits for `what`, says so, and ctrl+c ends it and gives the terminal back.
fn waits_visibly_and_can_be_ended(mut term: Term, what: &str, logged: bool) {
    term.wait_within("Waiting for", PICTURE);
    let on_screen = |term: &Term| term.screen().split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(on_screen(&term).contains(what), "{what}:\n{}", term.screen());
    term.wait_for("ctrl+c quits");
    if logged {
        wait_logged(&term, &format!("waiting for {what}"));
    }
    term.send(CTRL_C);
    let begun = Instant::now();
    while term.is_running() {
        assert!(begun.elapsed() < PICTURE, "ctrl+c did not end it:\n{}", term.screen());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(term.exit_code(), Some(130));
    let said = term.raw();
    assert!(said.contains("stopped while waiting for"), "{said}");
}

#[test]
fn a_dead_home_folder_is_named_and_the_start_can_be_ended() {
    let Some(dead) = dead_share() else { return };
    let home = dead.path("me");
    let term = dead.spawn(&[], &[], &[("HOME", &home)]);
    waits_visibly_and_can_be_ended(term, "the home folder", true);
}

#[test]
fn a_dead_settings_folder_is_named_although_the_log_is_in_it() {
    let Some(dead) = dead_share() else { return };
    let agent = dead.path("agent");
    let term = dead.spawn(&[], &[], &[("SPIDAIR_AGENT_DIR", &agent)]);
    waits_visibly_and_can_be_ended(term, "the settings folder", false);
}

#[test]
fn a_folder_that_dies_while_the_user_is_in_it_is_named() {
    let Some(dead) = dead_share() else { return };
    let term = dead.spawn(&["--inside"], &[], &[]);
    waits_visibly_and_can_be_ended(term, "the folder", true);
}

/// The folder is here, and the repository it is a worktree of is on the share: the app is there without the branch, and it
/// ends when it is told to, also while git waits for the share.
#[test]
fn a_worktree_of_a_dead_repository_does_not_hold_the_app() {
    let Some(mut dead) = dead_share() else { return };
    let here = dead.h.agent.with_file_name("worktree");
    std::fs::create_dir(&here).unwrap();
    let repository = dead.path("repo/.git/worktrees/x");
    std::fs::write(here.join(".git"), format!("gitdir: {repository}\n")).unwrap();
    dead.h.cwd = here;
    let mut term = dead.spawn(&[], &[], &[]);
    term.wait_within(MODEL, PICTURE);
    term.quit();
    // Quit at once, and after the git of every part of the screen has started: a git that is left holds the process.
    let mut term = dead.spawn(&[], &[], &[]);
    term.wait_within(MODEL, PICTURE);
    wait_logged(&term, "from the git repository of");
    term.quit();
}

/// The session was recorded on the share: the start says what it waits for, then opens the session where the user is.
#[test]
fn a_session_of_a_dead_folder_opens_in_this_one_and_says_so() {
    let Some(dead) = dead_share() else { return };
    let file = dead.h.agent.join("of-the-share.jsonl");
    let head = json!({"type": "session", "version": 3, "id": "share", "timestamp": "2026-01-01T00:00:00Z",
        "cwd": dead.path("project")});
    std::fs::write(&file, format!("{head}\n")).unwrap();
    let mut term = dead.spawn(&[], &["--session", &file.display().to_string()], &[]);
    term.wait_within("Waiting for the session's folder", PICTURE);
    term.wait_within(MODEL, Duration::from_secs(20));
    term.wait_for("does not answer");
    assert!(
        term.log_text().contains("no answer from the session's folder"),
        "{}",
        term.log_text()
    );
    term.quit();
}

/// Pinned folders and other roots are only offered: the app is there without them, and the Files tab says which is silent.
#[test]
fn a_dead_pin_does_not_hold_the_app_and_says_so_in_the_files_tab() {
    let Some(dead) = dead_share() else { return };
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL,
        "files": {"pins": [dead.path("notes")]}});
    std::fs::write(dead.h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mut term = dead.spawn(&[], &[], &[]);
    term.wait_within(MODEL, PICTURE);
    wait_logged(
        &term,
        &format!("from the folder {} of the Files tab", dead.path("notes")),
    );
    // Wide enough for every button of the roots row. Alt+3 is the Files tab.
    term.resize(330, 40);
    term.send(b"\x1b3");
    term.wait_for("notes (no answer)");
    term.quit();
}

/// The Contents search in a folder that does not answer waits there by itself: the keys, the screen and the way out stay.
#[test]
fn a_contents_search_in_a_dead_pin_does_not_hold_the_app() {
    let Some(dead) = dead_share() else { return };
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL,
        "files": {"pins": [dead.path("notes")]}});
    std::fs::write(dead.h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mut term = dead.spawn(&[], &[], &[]);
    term.wait_within(MODEL, PICTURE);
    term.resize(330, 40);
    term.send(b"\x1b3");
    term.wait_for("notes (no answer)");
    // The pin is the fourth root. `/` is the search field, Tab its Contents, and the first letter starts the search.
    term.send(b"4");
    term.wait_for("no answer yet from this folder");
    term.send(b"/");
    term.send(b"\t");
    term.send(b"q");
    term.send(b"zx");
    term.wait_for("qzx");
    // The search says why it finds nothing.
    term.wait_for("no answer yet from notes");
    term.quit();
}
