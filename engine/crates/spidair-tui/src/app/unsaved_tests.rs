//! Tests of what a user's typed text survives in the app: the discard questions, the walk between files, quitting and
//! saving over a file that changed; and of the edit tabs' wiring to the repository and the changed-file list.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::EditBaselines;
use crate::panel::edit::Mode;
use crate::panel::side::ViewRequest;
use crate::panel::tabs::Current;
use crate::theme::Theme;

/// `git args` in `dir`, with git's environment dropped and no commit signature.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, body).expect("write");
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read")
}

/// A repository with `files` committed, each holding its own name and a newline.
fn repo(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "commit.gpgsign", "false"]);
    for name in files {
        write(&dir.path().join(name), &format!("{name}\n"));
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

/// The app on a session in `dir`, once the session knows which files were changed before it.
fn app_in(dir: &Path) -> App {
    let mut app = App::new(Theme::default()).with_session_cwd(dir.to_path_buf());
    app.refresh_files_now();
    app
}

/// Ticks the app until `done` holds: reads, diffs and writes answer on threads of their own.
#[track_caller]
fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
    let start = Instant::now();
    while !done(app) {
        assert!(start.elapsed() < Duration::from_secs(20), "it never happened");
        app.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn press_with(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    press_with(app, code, KeyModifiers::NONE)
}

fn ctrl(app: &mut App, c: char) -> Option<AppCommand> {
    press_with(app, KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn open(app: &mut App, path: &Path) {
    let request = ViewRequest::OpenEditView {
        path: path.to_path_buf(),
        line: None,
    };
    app.apply_view_request(request, Instant::now());
    wait(app, |app| app.edit.path() == Some(path) && app.edit.is_loaded());
}

/// Types `text` at the start of the buffer on show and goes back to the pane's own keys.
fn type_into(app: &mut App, text: &str) {
    if app.edit.mode() != Mode::File {
        press(app, KeyCode::Char('t'));
        wait(app, |app| app.edit.is_loaded());
    }
    press(app, KeyCode::Char('i'));
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Esc);
    assert!(app.edit.dirty(), "the buffer holds unsaved text");
}

/// The buffer of `path`'s tab.
fn text_of(app: &mut App, path: &Path) -> String {
    app.edit.view_of(path).expect("a tab").text()
}

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..40)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `a.txt` and `b.txt` in tabs of their own, each with typed text, `a.txt` on show.
fn two_dirty_tabs() -> (tempfile::TempDir, App, PathBuf, PathBuf) {
    let dir = repo(&["a.txt", "b.txt"]);
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    let mut app = app_in(dir.path());
    write(&a, "a changed\n");
    write(&b, "b changed\n");
    open(&mut app, &a);
    open(&mut app, &b);
    type_into(&mut app, "+");
    app.show_main(Current::File(a.clone()));
    type_into(&mut app, "!");
    (dir, app, a, b)
}

/// Alt+M: the main view's next tab, which the app takes before any dialog.
fn next_tab(app: &mut App) {
    press_with(app, KeyCode::Char('m'), KeyModifiers::ALT);
}

#[test]
fn a_discard_confirm_drops_the_file_it_named_whatever_tab_is_on_show() {
    let (dir, mut app, a, b) = two_dirty_tabs();
    let c = dir.path().join("c.txt");
    write(&c, "c\n");
    app.apply_view_request(
        ViewRequest::OpenEditView {
            path: c.clone(),
            line: None,
        },
        Instant::now(),
    );
    assert_eq!(app.dialogs.len(), 1, "asked about a.txt");
    next_tab(&mut app);
    assert_eq!(app.main_view(), &Current::File(b.clone()));
    press(&mut app, KeyCode::Char('y'));

    assert!(!app.edit.has(&a), "the named file's tab went");
    assert_eq!(text_of(&mut app, &b), "+b changed\n", "the other one kept its text");
    assert_eq!(app.edit.path(), Some(c.as_path()));
}

#[test]
fn the_note_question_drops_the_file_it_named_too() {
    let (dir, mut app, a, b) = two_dirty_tabs();
    let note = dir.path().join("note.md");
    write(&note, "note\n");
    app.open_note(note.clone(), "Shopping".to_owned(), Instant::now());
    assert_eq!(app.dialogs.len(), 1);
    next_tab(&mut app);
    press(&mut app, KeyCode::Char('y'));

    assert!(!app.edit.has(&a));
    assert_eq!(text_of(&mut app, &b), "+b changed\n");
    assert_eq!(app.edit.path(), Some(note.as_path()));
}

#[test]
fn a_note_asks_nothing_about_its_own_text_and_a_missing_one_discards_nothing() {
    let dir = repo(&["a.txt"]);
    let (a, note) = (dir.path().join("a.txt"), dir.path().join("note.md"));
    write(&note, "note\n");
    let mut app = app_in(dir.path());
    open(&mut app, &a);
    app.open_note(note.clone(), "Shopping".to_owned(), Instant::now());
    wait(&mut app, |app| app.edit.is_loaded());
    press(&mut app, KeyCode::Char('!'));
    app.open_note(note.clone(), "Shopping".to_owned(), Instant::now());
    assert!(app.dialogs.is_empty(), "the same note is no question");
    assert_eq!(text_of(&mut app, &note), "!note\n");

    app.show_main(Current::File(a.clone()));
    type_into(&mut app, "+");
    app.open_note(dir.path().join("gone.md"), "Gone".to_owned(), Instant::now());
    assert!(app.dialogs.is_empty(), "nothing to open, so nothing to discard for");
    assert_eq!(text_of(&mut app, &a), "+a.txt\n");
}

#[test]
fn a_walk_onto_a_tab_with_unsaved_text_shows_that_text() {
    let (_dir, mut app, a, b) = two_dirty_tabs();
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.dialogs.len(), 1, "asked about a.txt");
    press(&mut app, KeyCode::Char('y'));

    assert!(!app.edit.has(&a));
    assert_eq!(app.main_view(), &Current::File(b.clone()));
    assert_eq!(text_of(&mut app, &b), "+b changed\n", "b.txt was not read again");
}

#[test]
fn the_walk_question_drops_the_file_it_named_after_the_tab_changed() {
    let (_dir, mut app, a, b) = two_dirty_tabs();
    press(&mut app, KeyCode::Char(']'));
    next_tab(&mut app);
    press(&mut app, KeyCode::Char('y'));
    assert!(!app.edit.has(&a));
    assert_eq!(text_of(&mut app, &b), "+b changed\n");
}

#[test]
fn a_walk_takes_the_tab_strip_with_it() {
    let dir = repo(&["a.txt", "b.txt"]);
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    let mut app = app_in(dir.path());
    write(&a, "a changed\n");
    write(&b, "b changed\n");
    open(&mut app, &a);
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.main_view(), &Current::File(b.clone()));
    assert_eq!(app.edit.paths().collect::<Vec<_>>(), [b.as_path()]);

    // Onto a file that has a tab already: that tab is shown, never a second one of it.
    open(&mut app, &a);
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.main_view(), &Current::File(b.clone()));
    assert_eq!(app.edit.paths().collect::<Vec<_>>(), [b.as_path(), a.as_path()]);
}

#[test]
fn an_open_from_elsewhere_leaves_the_panes_their_changed_files() {
    let dir = repo(&["a.txt", "b.txt"]);
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    let mut app = app_in(dir.path());
    write(&a, "a changed\n");
    write(&b, "b changed\n");
    open(&mut app, &a);
    // The Git tab's `enter` brings no list of its own.
    app.apply_view_request(ViewRequest::OpenMarked { path: b.clone() }, Instant::now());
    app.show_main(Current::File(a));
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(app.main_view(), &Current::File(b));
    assert_eq!(app.editor.text(), "", "the bracket did not reach the prompt");
}

#[test]
fn in_a_subfolder_the_walk_and_a_bare_edit_open_the_listed_files() {
    let dir = repo(&["sub/x.txt", "sub/y.txt"]);
    let (x, y) = (dir.path().join("sub/x.txt"), dir.path().join("sub/y.txt"));
    let mut app = app_in(&dir.path().join("sub"));
    write(&x, "x changed\n");
    write(&y, "y changed\n");
    app.open_edit_view(None, None, Instant::now());
    let first = app.edit.path().expect("a file").to_path_buf();
    assert_eq!(
        fs::canonicalize(&first).expect("x is there"),
        fs::canonicalize(&x).expect("x")
    );
    press(&mut app, KeyCode::Char(']'));
    let next = app.edit.path().expect("a file").to_path_buf();
    assert_eq!(
        fs::canonicalize(&next).expect("y is there"),
        fs::canonicalize(&y).expect("y")
    );
}

#[test]
fn a_bare_edit_after_a_closed_compare_tab_opens_a_file() {
    let dir = repo(&["a.txt"]);
    let a = dir.path().join("a.txt");
    let mut app = app_in(dir.path());
    write(&a, "a changed\n");
    app.open_compare(dir.path().to_path_buf(), "main".to_owned(), "main".to_owned());
    app.close_tab(1);
    assert_eq!(app.edit.count(), 0);
    app.open_edit_view(None, None, Instant::now());
    assert_eq!(app.edit.path(), Some(a.as_path()));
}

#[test]
fn the_panes_follow_the_changed_files_as_the_list_moves() {
    let dir = repo(&["a.txt"]);
    let a = dir.path().join("a.txt");
    let mut app = app_in(dir.path());
    write(&a, "a changed\n");
    open(&mut app, &a);
    assert_eq!(app.edit.mode(), Mode::Diff);
    wait(&mut app, |app| app.edit.foot_lines() > 0);
    git(dir.path(), &["commit", "-q", "-a", "-m", "agent"]);
    app.refresh_files_now();
    assert!(screen(&mut app).contains("(no changes)"), "{}", screen(&mut app));
}

/// `a.txt` open with typed text, the file view still holding the keys, in Nav.
fn one_dirty_tab() -> (tempfile::TempDir, App, PathBuf) {
    let dir = repo(&["a.txt"]);
    let a = dir.path().join("a.txt");
    let mut app = app_in(dir.path());
    open(&mut app, &a);
    type_into(&mut app, "!");
    (dir, app, a)
}

#[test]
fn quitting_with_unsaved_text_asks_and_only_a_yes_quits() {
    let (_dir, mut app, a) = one_dirty_tab();
    assert_eq!(ctrl(&mut app, 'd'), None);
    assert!(!app.should_quit());
    let shown = screen(&mut app);
    assert!(shown.contains("Quit and lose the unsaved changes?"), "{shown}");
    assert!(shown.contains("a.txt"), "{shown}");
    assert_eq!(ctrl(&mut app, 'd'), None);
    assert_eq!(app.dialogs.len(), 1, "asked once");
    press(&mut app, KeyCode::Enter);
    assert!(app.dialogs.is_empty() && !app.should_quit(), "enter is no");
    assert_eq!(read(&a), "a.txt\n", "quitting saves nothing");
}

#[test]
fn slash_quit_and_a_second_ctrl_c_ask_the_same_question() {
    let (_dir, mut app, _a) = one_dirty_tab();
    press(&mut app, KeyCode::Esc);
    assert_eq!(ctrl(&mut app, 'c'), None);
    assert_eq!(ctrl(&mut app, 'c'), None);
    assert!(!app.should_quit());
    press(&mut app, KeyCode::Char('n'));
    assert!(app.dialogs.is_empty());

    app.handle_ui(UiRequest::PrefillEditor("/quit".to_owned()), Instant::now());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(!app.should_quit());
    assert_eq!(press(&mut app, KeyCode::Char('y')), Some(AppCommand::Quit));
    assert!(app.should_quit());
}

#[test]
fn quitting_with_nothing_unsaved_asks_nothing() {
    let dir = repo(&["a.txt"]);
    let mut app = app_in(dir.path());
    open(&mut app, &dir.path().join("a.txt"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(ctrl(&mut app, 'd'), Some(AppCommand::Quit));
    assert!(app.should_quit());
}

#[test]
fn ctrl_d_in_front_of_a_question_does_not_quit() {
    let mut app = App::new(Theme::default());
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let ask = UiRequest::Confirm {
        title: "Go on?".to_owned(),
        message: String::new(),
        reply,
    };
    app.handle_ui(ask, Instant::now());
    assert_eq!(ctrl(&mut app, 'd'), None);
    assert!(!app.should_quit());
}

#[test]
fn the_quit_question_counts_the_files_it_does_not_name() {
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt"];
    let dir = repo(&names);
    let mut app = app_in(dir.path());
    // All tabs first: an open while the file on show is unsaved asks.
    for name in names {
        open(&mut app, &dir.path().join(name));
    }
    for name in names {
        app.show_main(Current::File(dir.path().join(name)));
        type_into(&mut app, "!");
    }
    press(&mut app, KeyCode::Esc);
    ctrl(&mut app, 'd');
    let shown = screen(&mut app);
    assert!(shown.contains("e.txt") && shown.contains("and 2 more"), "{shown}");

    // Five are all named: there is no count to give.
    press(&mut app, KeyCode::Char('n'));
    for name in &names[5..] {
        app.close_file_tab(&dir.path().join(name), Current::Agent);
    }
    ctrl(&mut app, 'd');
    let shown = screen(&mut app);
    assert!(shown.contains("e.txt") && !shown.contains("and 0 more"), "{shown}");
}

#[test]
fn a_yes_discards_nothing_when_the_file_to_open_is_gone_by_then() {
    let dir = repo(&["a.txt", "b.txt"]);
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    let mut app = app_in(dir.path());
    open(&mut app, &a);
    type_into(&mut app, "!");
    let request = ViewRequest::OpenEditView {
        path: b.clone(),
        line: None,
    };
    app.apply_view_request(request, Instant::now());
    fs::remove_file(&b).expect("remove");
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(text_of(&mut app, &a), "!a.txt\n");
}

#[test]
fn a_save_over_another_change_asks_and_each_answer_does_what_it_says() {
    let dir = repo(&["a.txt"]);
    let a = dir.path().join("a.txt");
    let mut app = app_in(dir.path());
    open(&mut app, &a);
    type_into(&mut app, "!");
    write(&a, "the agent's line\n");
    press(&mut app, KeyCode::Char('i'));

    // Keep editing is what `enter` picks.
    ctrl(&mut app, 's');
    wait(&mut app, |app| !app.dialogs.is_empty());
    assert_eq!(read(&a), "the agent's line\n", "nothing is written before the answer");
    assert!(screen(&mut app).contains("The file changed on disk"));
    press(&mut app, KeyCode::Enter);
    assert!(app.edit.dirty());
    assert_eq!(read(&a), "the agent's line\n");

    // Write over it.
    ctrl(&mut app, 's');
    wait(&mut app, |app| !app.dialogs.is_empty());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    wait(&mut app, |app| !app.edit.dirty());
    assert_eq!(read(&a), "!a.txt\n");

    // Read it again.
    press(&mut app, KeyCode::Char('+'));
    write(&a, "a second change\n");
    ctrl(&mut app, 's');
    wait(&mut app, |app| !app.dialogs.is_empty());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    wait(&mut app, |app| app.edit.text() == "a second change\n");
    assert!(!app.edit.dirty());
    assert_eq!(read(&a), "a second change\n");
}

/// `lib`, a repository inside the session's one, both with a branch `dev` one commit ahead of `main`.
fn nested_repos() -> (tempfile::TempDir, PathBuf) {
    let outer = repo(&["a.txt"]);
    let inner = outer.path().join("lib");
    fs::create_dir(&inner).expect("mkdir");
    git(&inner, &["init", "-q", "-b", "main"]);
    git(&inner, &["config", "user.email", "test@example.com"]);
    git(&inner, &["config", "user.name", "test"]);
    git(&inner, &["config", "commit.gpgsign", "false"]);
    for dir in [outer.path(), inner.as_path()] {
        if dir == inner {
            git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
        }
        git(dir, &["switch", "-q", "-c", "dev"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "ahead"]);
        git(dir, &["switch", "-q", "main"]);
    }
    (outer, inner)
}

/// Opens the compare of `dev` as the Git tab asks for it while it shows `repo`, and waits for its read.
fn compare_dev(app: &mut App, repo: &Path) {
    let request = ViewRequest::OpenCompare {
        repo: repo.to_path_buf(),
        branch: "dev".to_owned(),
        current: "main".to_owned(),
    };
    app.apply_view_request(request, Instant::now());
    wait(app, |app| app.edit.foot_lines() > 0);
}

#[test]
fn a_merge_in_the_compare_view_runs_in_the_repository_on_show() {
    let (outer, inner) = nested_repos();
    let before = git(outer.path(), &["rev-parse", "HEAD"]);
    let dev = git(&inner, &["rev-parse", "dev"]);
    let mut app = app_in(outer.path());
    compare_dev(&mut app, &inner);
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('y'));
    wait(&mut app, |_| git(&inner, &["rev-parse", "HEAD"]) == dev);
    // The view is read again: `dev` has nothing the branch lacks any more.
    let start = Instant::now();
    while !screen(&mut app).contains("ahead of current (0)") {
        assert!(start.elapsed() < Duration::from_secs(20), "{}", screen(&mut app));
        app.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(git(outer.path(), &["rev-parse", "HEAD"]), before);
}

#[test]
fn a_merge_is_refused_after_the_branch_changed_under_the_compare_view() {
    let (outer, inner) = nested_repos();
    let before = git(&inner, &["rev-parse", "main"]);
    let mut app = app_in(outer.path());
    compare_dev(&mut app, &inner);
    git(&inner, &["switch", "-q", "-c", "other"]);
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('y'));
    wait(&mut app, |app| !app.edit.writing());
    assert_eq!(git(&inner, &["rev-parse", "other"]), before, "nothing was merged");
    assert!(
        screen(&mut app).contains("the branch is now other"),
        "{}",
        screen(&mut app)
    );
}

#[test]
fn outside_git_a_changed_file_opens_on_the_recorded_diff() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A `.git` that points nowhere: git fails here whatever the machine's own folders are.
    write(&dir.path().join(".git"), "gitdir: /nonexistent/not-a-repo\n");
    let a = dir.path().join("a.txt");
    write(&a, "one\n");
    let baselines = EditBaselines::default();
    baselines.record(dir.path(), "a.txt");
    write(&a, "one\ntwo\n");
    let mut app = app_in(dir.path()).with_edit_baselines(baselines);
    app.refresh_files_now();
    open(&mut app, &a);
    assert_eq!(app.edit.mode(), Mode::Diff);
    wait(&mut app, |app| app.edit.foot_lines() > 0);
    let shown = screen(&mut app);
    assert!(shown.contains("+two"), "{shown}");
}

#[test]
fn a_commit_opens_in_a_tab_of_its_own() {
    let dir = repo(&["a.txt"]);
    let hash = git(dir.path(), &["rev-parse", "HEAD"]);
    let mut app = app_in(dir.path());
    let request = ViewRequest::OpenCommit {
        repo: dir.path().to_path_buf(),
        hash,
        subject: "init".to_owned(),
    };
    app.apply_view_request(request, Instant::now());
    assert_eq!(app.edit.count(), 1);
    wait(&mut app, |app| app.edit.foot_lines() > 0);
    let shown = screen(&mut app);
    assert!(shown.contains("+a.txt"), "the commit's diff:\n{shown}");
}

#[test]
fn alt_up_takes_the_queue_back_only_with_no_question_in_front() {
    let mut app = App::new(Theme::default());
    let alt_up = |app: &mut App| press_with(app, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(alt_up(&mut app), Some(AppCommand::Dequeue));

    let (reply, _answer) = tokio::sync::oneshot::channel();
    let ask = UiRequest::Input {
        title: "Name".to_owned(),
        placeholder: None,
        masked: false,
        reply,
    };
    app.handle_ui(ask, Instant::now());
    assert_eq!(alt_up(&mut app), None);
}
