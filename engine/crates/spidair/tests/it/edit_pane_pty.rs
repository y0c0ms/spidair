//! The edit pane in a real terminal: `/edit <file>` draws the pane's title and the file's first line in the main
//! area, and an empty diff says "(no changes)" instead of leaving the body blank.
//!
//! The pty tests run the built `spidair` binary (see [`crate::interactive_pty`] for the harness): the screen is read
//! through a terminal parser, so these assert what an operator sees, not what the `App` holds.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::interactive_pty::{ENTER, Harness, MODEL, WAIT};

/// `git add` + `git commit` a file into the harness repository, so the file is tracked and clean when the session's
/// baseline is captured at spawn. The git environment is dropped, so a hook's `GIT_DIR` cannot point the calls at the
/// live repository.
fn commit(h: &Harness, name: &str, body: &str) {
    let path = h.cwd.join(name);
    std::fs::write(path, body).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=spidair test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .current_dir(&h.cwd)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["add", name]);
    git(&["commit", "-q", "-m", name]);
}

/// Types `/edit <path>` and Enter.
fn edit(term: &mut crate::interactive_pty::Term, path: &str) {
    term.send(format!("/edit {path}").as_bytes());
    term.send(ENTER);
}

#[test]
fn edit_draws_the_panes_title_and_the_files_first_line() {
    let h = Harness::new(vec![]);
    commit(&h, "notes.txt", "first line\nsecond line\n");
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);

    edit(&mut term, "notes.txt");
    term.wait_for("first line");

    let screen = term.screen();
    assert!(
        screen.contains("notes.txt"),
        "the pane's title names the file:\n{screen}"
    );
    assert!(
        screen.contains("first line"),
        "the pane's body shows the file's first line:\n{screen}"
    );
    term.quit();
}

/// The pane's `e` hands the file to `$EDITOR` on the terminal and the app takes the keys back when it returns, so Ctrl+C
/// twice quits after it. The editor is a script that only leaves a marker: an editor left running (nano, the operator's
/// fallback) would swallow the quit keys, which is what the chaos storm found. The keys wait for the marker and for the
/// screen to settle: a Ctrl+C that reaches the terminal while the editor holds it is a SIGINT to the app, not a key.
#[test]
fn e_runs_the_editor_and_the_quit_keys_work_after_it() {
    let h = Harness::new(vec![]);
    commit(&h, "notes.txt", "first line\n");
    let tools = tempfile::tempdir().unwrap();
    let ran = tools.path().join("editor-ran");
    let editor = tools.path().join("editor.sh");
    std::fs::write(&editor, format!("#!/bin/sh\ntouch {}\n", ran.display())).unwrap();
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    let editor = editor.display().to_string();
    let mut term = h.spawn_with(&[], &[("VISUAL", editor.as_str()), ("EDITOR", editor.as_str())]);
    term.wait_for(MODEL);

    edit(&mut term, "notes.txt");
    term.wait_for("first line");
    term.send(b"e");
    let ran_by = Instant::now() + WAIT;
    while !ran.exists() {
        assert!(Instant::now() < ran_by, "the editor did not run:\n{}", term.screen());
        sleep(Duration::from_millis(20));
    }
    term.wait_settled(Duration::from_millis(500));

    let deadline = Instant::now() + WAIT;
    while term.is_running() {
        assert!(
            Instant::now() < deadline,
            "Ctrl+C did not quit after the editor returned:\n{}",
            term.screen()
        );
        term.send(b"\x03");
        sleep(Duration::from_millis(100));
        term.send(b"\x03");
        sleep(Duration::from_millis(100));
    }
    assert_eq!(
        term.exit_code(),
        Some(0),
        "the app exits cleanly after the quit keys (its last screen, where an error is printed):\n{}",
        term.screen()
    );
}

#[test]
fn edit_opens_an_absolute_path_the_same_way() {
    let h = Harness::new(vec![]);
    commit(&h, "notes.txt", "absolute first line\n");
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);

    let absolute = h.cwd.join("notes.txt");
    edit(&mut term, &absolute.to_string_lossy());
    term.wait_for("absolute first line");

    let screen = term.screen();
    assert!(
        screen.contains("notes.txt"),
        "the pane's title names the file:\n{screen}"
    );
    assert!(
        screen.contains("absolute first line"),
        "the pane's body shows the file:\n{screen}"
    );
    term.quit();
}

#[test]
fn an_empty_diff_draws_no_changes_instead_of_a_blank_body() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    // Written after spawn, so the session's baseline does not know it: it is a change of the session, and an empty one at
    // that, whose diff has no lines, so the body must say "(no changes)". The baseline is captured beside the first frame: on
    // a busy machine it can still take in the first file, and then the next one is the change.
    for i in 0..10 {
        let name = format!("empty{i}.txt");
        std::fs::write(h.cwd.join(&name), "").unwrap();
        edit(&mut term, &name);
        // The title is drawn with the first frame; the body note lands when the diff job is drained a tick later.
        term.wait_for(&name);
        term.wait_settled(Duration::from_millis(500));
        if term.screen().contains("(no changes)") {
            break;
        }
        // Back to the prompt.
        term.send(b"\x1b");
        term.wait_settled(Duration::from_millis(500));
    }

    let screen = term.screen();
    assert!(
        screen.contains("(no changes)"),
        "an empty diff says so instead of a blank body:\n{screen}"
    );
    assert!(
        screen.contains("empty"),
        "the pane's title still names the file:\n{screen}"
    );
    term.quit();
}
