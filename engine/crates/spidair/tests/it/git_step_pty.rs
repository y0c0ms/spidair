//! The Git tab's next step in the real terminal (issue #116), one test per state of the repository: the words above the
//! list, the button, and what its key, `enter` and a click do, on a terminal of 40 columns (the tab has the whole screen)
//! and of 100 (the tab is a column beside the chat). The remote is a bare repository on disk.
//!
//! Unix only (pseudo-terminals); `panel/git/step_tests.rs` has the same states on every system.
#![cfg(unix)]
#![expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{BRANCH, ENTER, Harness, MODEL, Term, WAIT};
use crate::side_focus_pty::{click, git, glyph_cell};

/// The Git tab's `alt+4`.
const ALT_FOUR: &[u8] = &[0x1b, b'4'];
/// The two sizes of the acceptance.
const COLUMNS: [u16; 2] = [40, 100];

/// A session whose repository follows `origin`, a bare repository on disk that has its first commit.
struct Fixture {
    h: Harness,
    origin: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let h = Harness::new(vec![Reply::Text("ready".to_owned())]);
    let origin = tempfile::tempdir().expect("tempdir");
    git(origin.path(), &["init", "-q", "--bare"]);
    // The app commits with the repository's own identity.
    git(&h.cwd, &["config", "user.name", "spidair test"]);
    git(&h.cwd, &["config", "user.email", "test@example.invalid"]);
    git(&h.cwd, &["config", "commit.gpgsign", "false"]);
    commit(&h.cwd, "notes.txt", "notes");
    git(&h.cwd, &["remote", "add", "origin", &origin.path().to_string_lossy()]);
    git(&h.cwd, &["push", "-q", "-u", "origin", BRANCH]);
    Fixture { h, origin }
}

fn write(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), format!("{name}\n")).expect("write");
}

fn commit(dir: &Path, name: &str, subject: &str) {
    write(dir, name);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", subject]);
}

/// The subject of the newest commit of `name` in `dir`.
fn subject(dir: &Path, name: &str) -> String {
    let out = std::process::Command::new("git")
        .args(["log", "-1", "--format=%s", name])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("git runs");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

impl Fixture {
    /// The remote gets a commit this repository does not have, and the fetch that shows it.
    fn theirs(&self) {
        commit(&self.h.cwd, "theirs.txt", "their work");
        git(&self.h.cwd, &["push", "-q"]);
        git(&self.h.cwd, &["reset", "-q", "--hard", "HEAD~1"]);
    }

    /// The Git tab on a terminal of `cols` columns, once it shows `state`.
    fn open(&self, cols: u16, state: &str) -> Term {
        let mut term = self.h.spawn_sized(&[], &[], cols, 36);
        term.wait_for(MODEL);
        say(&mut term, "hello");
        term.wait_for("ready");
        term.wait_settled(Duration::from_millis(300));
        term.send(ALT_FOUR);
        term.wait_for(state);
        term.wait_settled(Duration::from_millis(300));
        term
    }

    fn pushed(&self) -> String {
        subject(self.origin.path(), BRANCH)
    }

    fn here(&self) -> String {
        subject(&self.h.cwd, "HEAD")
    }
}

/// Types `text` and, once it is on the screen, presses Enter: in one read with the text it is the line end of a paste.
fn say(term: &mut Term, text: &str) {
    term.type_text(text);
    term.wait_for(text);
    term.wait_settled(Duration::from_millis(100));
    term.send(ENTER);
}

/// Left-clicks the first cell of `text`.
fn click_on(term: &mut Term, text: &str) {
    let screen = term.screen();
    let (column, row) = glyph_cell(&screen, text).unwrap_or_else(|| panic!("{text:?} is on the screen:\n{screen}"));
    click(term, column + 2, row);
}

/// Waits until `text` is on the screen when its line breaks and the column's edge are taken out.
fn wait_words(term: &Term, text: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let screen = term.screen();
        let column = screen
            .lines()
            .find_map(|line| line.chars().position(|c| matches!(c, '┃' | '║')));
        let words: Vec<String> = screen
            .lines()
            .map(|line| line.chars().skip(column.map_or(0, |at| at + 1)).collect())
            .collect();
        if words
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains(text)
        {
            return;
        }
        assert!(Instant::now() < deadline, "no {text:?} on the screen:\n{screen}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The screen has no button of the next step.
fn no_button(term: &Term) {
    let screen = term.screen();
    for button in ["[ Commit", "[ Push", "[ Pull", "[ Publish", "[ Cancel"] {
        assert!(!screen.contains(button), "{button} has nothing to do here:\n{screen}");
    }
}

#[test]
fn staged_files_are_committed_with_the_button() {
    for cols in COLUMNS {
        let f = fixture();
        write(&f.h.cwd, "one.txt");
        write(&f.h.cwd, "two.txt");
        git(&f.h.cwd, &["add", "-A"]);
        let mut term = f.open(cols, "2 files ready");
        term.wait_for("[ Commit 2 files  c ]");
        click_on(&mut term, "[ Commit 2 files");
        term.wait_for("enter commits");
        say(&mut term, "two new files");
        wait_words(&term, "✓ Committed");
        term.wait_for("1 commit to push");
        assert_eq!(f.here(), "two new files");
        assert_eq!(f.pushed(), "notes", "nothing is pushed by itself");
        term.quit();
    }
}

#[test]
fn unstaged_files_are_committed_together_after_a_question() {
    for cols in COLUMNS {
        let f = fixture();
        for name in ["one.txt", "two.txt", "three.txt"] {
            write(&f.h.cwd, name);
        }
        let mut term = f.open(cols, "3 files changed");
        term.wait_for("[ Commit all 3  c ]");
        term.send(b"c");
        term.wait_for("enter commits");
        say(&mut term, "all three");
        term.wait_for("commit all 3 (3 new)?");
        assert_eq!(f.here(), "notes", "it asks first");
        term.send(b"y");
        term.wait_for("1 commit to push");
        assert_eq!(f.here(), "all three");
        term.quit();
    }
}

#[test]
fn commits_ahead_are_listed_opened_and_pushed() {
    for cols in COLUMNS {
        let f = fixture();
        commit(&f.h.cwd, "csp.txt", "add CSP header");
        commit(&f.h.cwd, "hsts.txt", "add HSTS header");
        let mut term = f.open(cols, "2 commits to push");
        for text in [
            "TO PUSH (2)",
            "add HSTS header",
            "add CSP header",
            "[ Push 2 commits  P ]",
        ] {
            term.wait_for(text);
        }
        assert!(
            !term.screen().contains("╭ Commit"),
            "there is nothing to commit:\n{}",
            term.screen()
        );
        // The button and its key open the box, which pushes on `enter` or on its own button.
        if cols == 40 {
            click_on(&mut term, "[ Push 2 commits");
            term.wait_for("enter push · esc cancel");
            assert_eq!(f.pushed(), "notes", "the box asks first");
            click_on(&mut term, "[ Push ]");
        } else {
            term.send(b"P");
            term.wait_for("enter push · esc cancel");
            assert_eq!(f.pushed(), "notes", "the box asks first");
            term.send(ENTER);
        }
        wait_words(&term, &format!("✓ Pushed 2 commits to origin/{BRANCH}"));
        term.wait_for("up to date with origin");
        assert_eq!(f.pushed(), "add HSTS header");
        term.quit();
    }
}

#[test]
fn a_waiting_commit_opens_its_diff_with_enter_and_with_a_click() {
    for cols in COLUMNS {
        for by_click in [false, true] {
            let f = fixture();
            commit(&f.h.cwd, "hsts.txt", "add HSTS header");
            let mut term = f.open(cols, "[ Push 1 commit  P ]");
            if by_click {
                click_on(&mut term, "add HSTS header");
            } else {
                term.send(ENTER);
            }
            // The file the commit adds is named by its diff only.
            term.wait_for("hsts.txt");
            term.quit();
        }
    }
}

#[test]
fn a_branch_only_on_this_pc_is_published() {
    for cols in COLUMNS {
        let f = fixture();
        git(&f.h.cwd, &["switch", "-q", "-c", "security"]);
        let mut term = f.open(cols, "branch is only on this PC");
        term.wait_for("[ Publish branch  P ]");
        if cols == 40 {
            click_on(&mut term, "[ Publish branch");
        } else {
            term.send(b"P");
        }
        term.wait_for("enter publish · esc cancel");
        term.send(ENTER);
        wait_words(&term, "✓ Published security to origin");
        term.wait_for("up to date with origin");
        assert_eq!(subject(f.origin.path(), "security"), "notes");
        term.quit();
    }
}

#[test]
fn commits_behind_are_listed_and_pulled() {
    for cols in COLUMNS {
        let f = fixture();
        f.theirs();
        let mut term = f.open(cols, "1 commit to pull");
        for text in ["TO PULL (1)", "their work", "[ Pull 1 commit  p ]"] {
            term.wait_for(text);
        }
        if cols == 40 {
            click_on(&mut term, "[ Pull 1 commit");
        } else {
            term.send(b"p");
        }
        term.wait_for("enter pull · esc cancel");
        assert_eq!(f.here(), "notes", "the box asks first");
        term.send(ENTER);
        wait_words(&term, &format!("✓ Pulled 1 commit from origin/{BRANCH}"));
        assert_eq!(f.here(), "their work");
        term.quit();
    }
}

#[test]
fn new_commits_on_both_sides_have_no_button_and_say_the_way_out() {
    for cols in COLUMNS {
        let f = fixture();
        f.theirs();
        commit(&f.h.cwd, "ours.txt", "from here");
        let mut term = f.open(cols, "both sides have new commits");
        wait_words(&term, "fast-forward only");
        wait_words(&term, "git pull --rebase");
        term.wait_for("TO PUSH (1)");
        term.wait_for("TO PULL (1)");
        no_button(&term);
        // Enter is the first commit's: nothing is pushed or pulled by it.
        term.send(ENTER);
        term.wait_for("ours.txt");
        assert_eq!((f.pushed().as_str(), f.here().as_str()), ("their work", "from here"));
        term.quit();
    }
}

#[test]
fn a_level_branch_has_no_button_and_no_commit_box() {
    for cols in COLUMNS {
        let f = fixture();
        let mut term = f.open(cols, "up to date with origin");
        no_button(&term);
        assert!(!term.screen().contains("╭ Commit"), "{}", term.screen());
        // `c` and `enter` have nothing to do: no box, and no commit git refuses.
        term.send(ENTER);
        term.send(b"c");
        wait_words(&term, "nothing to commit ·");
        no_button(&term);
        term.quit();
    }
}

#[test]
fn a_switch_names_the_branch_and_what_waits_there() {
    let f = fixture();
    git(&f.h.cwd, &["switch", "-q", "-c", "security-headers"]);
    git(&f.h.cwd, &["push", "-q", "-u", "origin", "security-headers"]);
    commit(&f.h.cwd, "csp.txt", "add CSP header");
    git(&f.h.cwd, &["switch", "-q", BRANCH]);
    let mut term = f.open(100, "up to date with origin");
    term.send(b"B");
    term.wait_for("+ new branch");
    say(&mut term, "security");
    wait_words(&term, "✓ On security-headers · 1 commit to push to origin");
    term.wait_for("[ Push 1 commit  P ]");
    term.quit();
}
